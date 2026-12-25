/**
 * 统计适配层。
 *
 * 数据源：
 * - 历史/按天统计（热力图、趋势、KPI、成本等）读取后端 `usage_daily`
 *   按天汇总表（`GET /api/usage/daily`），清理请求日志明细不会影响统计；
 * - 小时粒度趋势与请求明细仍读取 `usage_history` 明细（`GET /api/usage`）。
 *
 * 注意：后端 JSON 为 snake_case（Rust struct 未加 serde rename_all），
 * 原 `src/api/usage.ts` 里 camelCase 的 `UsageStats` 声明与实际不符；
 * `usage_daily` 汇总接口单独使用 camelCase。本模块统一解析后对组件暴露
 * 统一的统计形状。
 */
import api from './client'
import { listProviders } from './providers'
import { ymd } from '@/lib/range'
import { hourKey } from '@/lib/usageChart'

/** 后端 `usage_history` 单行（snake_case）。 */
export interface RawUsageEntry {
  id: number
  provider: string | null
  model: string | null
  connection_id: string | null
  api_key_id: string | null
  api_key_name: string | null
  tokens_input: number
  tokens_output: number
  tokens_cache_read: number
  tokens_cache_creation: number
  tokens_reasoning: number
  service_tier: string
  status: string
  success: boolean
  error_code: string | null
  latency_ms: number | null
  ttft_ms: number | null
  cost: number
  /** token 数是否为估算值（1 = 上游未返回用量，按内容估算） */
  usage_estimated: number | boolean
  timestamp: string
}

/** 后端 `usage_daily` 按天汇总行（camelCase）。 */
export interface RawUsageDaily {
  date: string
  provider: string
  model: string
  connectionId: string
  requests: number
  errors: number
  estimatedCount: number
  tokensInput: number
  tokensOutput: number
  tokensCacheRead: number
  tokensCacheCreation: number
  tokensReasoning: number
  savedTokens: number
  cost: number
  latencySumMs: number
  latencyCount: number
}

/* ============ 统计数据形状 ============ */

/** 单个端点的统计指标 */
export interface EndpointStat {
  endpointName: string // 端点名称
  requests: number // 请求数
  errors: number // 错误数
  inputTokens: number // 输入 Token 数
  outputTokens: number // 输出 Token 数
  cacheCreationTokens: number // 缓存创建 Token 数
  cacheReadTokens: number // 缓存读取 Token 数
  estimatedCount: number // 估算请求数（上游未返回用量）
}

/** 某时间段的汇总统计（含按端点拆分） */
export interface PeriodStats {
  requests: number // 总请求数
  errors: number // 总错误数
  inputTokens: number // 总输入 Token 数
  outputTokens: number // 总输出 Token 数
  cacheCreationTokens: number // 总缓存创建 Token 数
  cacheReadTokens: number // 总缓存读取 Token 数
  estimatedCount: number // 估算请求数（上游未返回用量）
  endpoints: EndpointStat[] // 按端点拆分的明细
}

/** 环比趋势对比（百分比） */
export interface TrendCompare {
  requestsPct: number // 请求数环比百分比
  inputTokensPct: number // 输入 Token 环比百分比
  outputTokensPct: number // 输出 Token 环比百分比
}

/** 统计概览：今日 / 昨日 / 本周 / 本月 + 趋势 */
export interface StatsOverview {
  today: PeriodStats // 今日统计
  yesterday: PeriodStats // 昨日统计
  thisWeek: PeriodStats // 本周统计
  thisMonth: PeriodStats // 本月统计
  trend: TrendCompare // 今日环比昨日趋势
}

/** 端点 × 日聚合行。 */
export interface DailyStat {
  endpointName: string
  date: string
  requests: number
  errors: number
  inputTokens: number
  outputTokens: number
  cacheCreationTokens: number
  cacheReadTokens: number
  estimatedCount: number
}

/** 端点 × 日聚合行分页结果 */
export interface StatsHistoryPage {
  items: DailyStat[] // 当前页数据项
  total: number // 总记录数
}

/** 按本地小时聚合（跨端点）。`date` 为 `YYYY-MM-DD HH:00`。 */
export interface HourlyStat {
  date: string
  requests: number
  inputTokens: number
  outputTokens: number
  cacheCreationTokens: number
  cacheReadTokens: number
  estimatedCount: number
}

/** 逐条请求明细。 */
export interface RequestLog {
  id: number
  /** 请求时间（Unix 毫秒，本地解析）。 */
  ts: number
  endpointName: string
  inboundFormat: string
  transformer: string | null
  upstreamUrl: string
  inboundPath: string
  upstreamPath: string
  statusCode: number | null
  isError: boolean
  inputTokens: number
  outputTokens: number
  cacheCreationTokens: number
  cacheReadTokens: number
  model: string | null
  durationMs: number | null
  firstByteMs: number | null
  actualModel: string | null
  errorBody: string | null
  /** token 数是否为估算值（上游未返回用量时按内容估算） */
  usageEstimated: boolean
  cost: number
}

/** 请求明细分页结果 */
export interface RequestLogPage {
  items: RequestLog[] // 当前页明细项
  total: number // 总记录数
}

/** 请求明细查询参数 */
export interface RequestLogQuery {
  startMs?: number // 起始时间（毫秒，可选）
  endMs?: number // 截止时间（毫秒，可选）
  endpoint?: string // 端点名称过滤（可选）
  page: number // 页码（从 1 开始）
  pageSize: number // 每页条数
}

/* ============ 明细拉取与缓存 ============ */

/** 一次拉取上限：明细量级为千，足够覆盖近期统计。 */
const FETCH_LIMIT = 5000
/** 缓存 TTL，避免同一屏多个面板重复请求。 */
const CACHE_TTL_MS = 3000

let entriesCache: { at: number; data: RawUsageEntry[] } | null = null
let inflight: Promise<RawUsageEntry[]> | null = null
let dailyCache: { at: number; data: RawUsageDaily[] } | null = null
let dailyInflight: Promise<RawUsageDaily[]> | null = null
let dailyNormCache: { ref: RawUsageDaily[]; data: DailyEntry[] } | null = null

/** 强制下次读取重新拉取（刷新按钮 / 写操作后调用）。 */
export function invalidateStatsCache(): void {
  entriesCache = null
  inflight = null
  dailyCache = null
  dailyInflight = null
  connCache = null
  normCache = null
  dailyNormCache = null
}

/**
 * 拉取按天汇总数据并做内存缓存。
 * 热力图、趋势与 KPI 等统计读取本接口，不依赖请求日志明细。
 * @returns 按天汇总行数组
 */
async function fetchDaily(): Promise<RawUsageDaily[]> {
  const now = Date.now()
  if (dailyCache && now - dailyCache.at < CACHE_TTL_MS) return dailyCache.data
  if (dailyInflight) return dailyInflight
  dailyInflight = (async () => {
    try {
      const { data } = await api.get('/usage/daily', { timeout: 15000 })
      const list: unknown = Array.isArray(data) ? data : (data?.rows ?? data?.daily ?? [])
      const rows = Array.isArray(list) ? (list as RawUsageDaily[]) : []
      dailyCache = { at: Date.now(), data: rows }
      return rows
    } catch {
      // 后端未启动或超时时静默降级为空集，页面走空态而不是崩溃
      dailyCache = { at: Date.now(), data: [] }
      return []
    } finally {
      dailyInflight = null
    }
  })()
  return dailyInflight
}

/**
 * 拉取用量明细并做内存缓存。
 * 同一 TTL 窗口内复用缓存；并发请求合并为同一个 inflight Promise。
 * @returns 用量明细数组
 */
async function fetchEntries(): Promise<RawUsageEntry[]> {
  const now = Date.now()
  if (entriesCache && now - entriesCache.at < CACHE_TTL_MS) return entriesCache.data
  if (inflight) return inflight
  inflight = (async () => {
    try {
      const { data } = await api.get('/usage', { params: { limit: FETCH_LIMIT }, timeout: 15000 })
      const list: unknown = Array.isArray(data) ? data : (data?.usage ?? data?.records ?? [])
      const entries = Array.isArray(list) ? (list as RawUsageEntry[]) : []
      entriesCache = { at: Date.now(), data: entries }
      return entries
    } catch {
      // 后端未启动或超时时静默降级为空集，页面走空态而不是崩溃
      entriesCache = { at: Date.now(), data: [] }
      return []
    } finally {
      inflight = null
    }
  })()
  return inflight
}

/**
 * 获取 connection_id → 连接名 的映射，用于把明细里的 id 显示成可读端点名。
 * @returns 连接 ID 到连接名的 Map
 */
let connCache: Map<string, string> | null = null
async function connNames(): Promise<Map<string, string>> {
  if (connCache) return connCache
  const map = new Map<string, string>()
  try {
    const res = await listProviders()
    for (const c of res.connections ?? []) map.set(c.id, c.name)
  } catch {
    /* 后端未启动时用 provider 兜底 */
  }
  connCache = map
  return map
}

/**
 * 时间戳解析：兼容 ISO（`2026-09-10T11:41:28Z`）与 SQLite 风格（`2026-09-10 11:41:28`）。
 * 后者无时区标记，按本地时间解析，与后端 `DATE(timestamp, 'localtime')` 的本地分组语义一致。
 */
export function parseTs(ts: string | null | undefined): number {
  if (!ts) return 0
  const direct = Date.parse(ts)
  if (Number.isFinite(direct) && /[TZ]|[+-]\d{2}:?\d{2}$/.test(ts)) return direct
  const m = /^(\d{4})-(\d{2})-(\d{2})[ T](\d{2}):(\d{2})(?::(\d{2}))?/.exec(ts)
  if (m) return new Date(+m[1], +m[2] - 1, +m[3], +m[4], +m[5], +(m[6] ?? 0)).getTime()
  return Number.isFinite(direct) ? direct : 0
}

/** 统一视图：把原始行归一成带毫秒时间与端点名的中间结构。 */
interface NormEntry {
  raw: RawUsageEntry
  ts: number
  date: string
  endpointName: string
  isError: boolean
}

/**
 * 把原始明细行归一化为带毫秒时间与端点名的中间结构。
 * 结果按 entries 引做缓存，避免多个聚合函数重复 map 同一批数据。
 * @returns 归一化后的明细数组
 */
let normCache: { ref: RawUsageEntry[]; data: NormEntry[] } | null = null

async function normalized(): Promise<NormEntry[]> {
  const [entries, names] = await Promise.all([fetchEntries(), connNames()])
  if (normCache && normCache.ref === entries) return normCache.data
  const data = entries.map((raw) => {
    const ts = parseTs(raw.timestamp)
    const endpointName =
      (raw.connection_id ? names.get(raw.connection_id) : undefined) ||
      raw.provider ||
      raw.connection_id ||
      '未知端点'
    return { raw, ts, date: ymd(ts), endpointName, isError: !raw.success }
  })
  normCache = { ref: entries, data }
  return data
}

/** 按天汇总的归一化视图：附带解析后的端点名。 */
interface DailyEntry {
  raw: RawUsageDaily
  endpointName: string
}

/**
 * 把按天汇总行归一化为带端点名的中间结构（结果按行数组引用缓存）。
 * @returns 归一化后的按天汇总数组
 */
async function normalizedDaily(): Promise<DailyEntry[]> {
  const [rows, names] = await Promise.all([fetchDaily(), connNames()])
  if (dailyNormCache && dailyNormCache.ref === rows) return dailyNormCache.data
  const data = rows.map((raw) => ({
    raw,
    endpointName:
      (raw.connectionId ? names.get(raw.connectionId) : undefined) ||
      raw.provider ||
      raw.connectionId ||
      '未知端点',
  }))
  dailyNormCache = { ref: rows, data }
  return data
}

/* ============ 聚合工具 ============ */

/** 创建一个全零的 PeriodStats 空对象。 */
function emptyPeriod(): PeriodStats {
  return {
    requests: 0,
    errors: 0,
    inputTokens: 0,
    outputTokens: 0,
    cacheCreationTokens: 0,
    cacheReadTokens: 0,
    estimatedCount: 0,
    endpoints: [],
  }
}

/** 将单个端点统计累加到目标（含端点拆分与总量）。 */
function accumulateDaily(target: { requests: number; errors: number; inputTokens: number; outputTokens: number; cacheCreationTokens: number; cacheReadTokens: number; estimatedCount: number }, r: RawUsageDaily): void {
  target.requests += r.requests
  target.errors += r.errors
  target.inputTokens += r.tokensInput
  target.outputTokens += r.tokensOutput
  target.cacheCreationTokens += r.tokensCacheCreation
  target.cacheReadTokens += r.tokensCacheRead
  target.estimatedCount += r.estimatedCount
}

/** 日期闭区间 [startDate, endDate] 内的按天汇总聚合成 PeriodStats（含按端点拆分）。 */
function aggregateDailyPeriod(rows: DailyEntry[], startDate: string, endDate: string): PeriodStats {
  const totals = emptyPeriod()
  const byEndpoint = new Map<string, EndpointStat>()
  for (const { raw, endpointName } of rows) {
    if (raw.date < startDate || raw.date > endDate) continue
    accumulateDaily(totals, raw)
    let ep = byEndpoint.get(endpointName)
    if (!ep) {
      ep = {
        endpointName,
        requests: 0,
        errors: 0,
        inputTokens: 0,
        outputTokens: 0,
        cacheCreationTokens: 0,
        cacheReadTokens: 0,
        estimatedCount: 0,
      }
      byEndpoint.set(endpointName, ep)
    }
    accumulateDaily(ep, raw)
  }
  totals.endpoints = [...byEndpoint.values()].sort((a, b) => b.requests - a.requests)
  return totals
}

/** 环比百分比：基期为 0 时，本期有值记 100%，否则 0%。 */
function pct(cur: number, prev: number): number {
  if (prev === 0) return cur > 0 ? 100 : 0
  return ((cur - prev) / prev) * 100
}

const DAY_MS = 86_400_000

/* ============ statsApi ============ */

/** statsApi：统计概览、历史、小时聚合与请求明细查询 */
export const statsApi = {
  /** 四周期聚合（读取 usage_daily 按天汇总）+ 今日环比昨日趋势。 */
  async getStats(): Promise<StatsOverview> {
    const rows = await normalizedDaily()
    const d = new Date()
    d.setHours(0, 0, 0, 0)
    const todayStart = d.getTime()
    const today = ymd(todayStart)
    const yesterday = ymd(todayStart - DAY_MS)
    // 周一为一周起点
    const dow = (new Date(todayStart).getDay() + 6) % 7
    const weekStart = ymd(todayStart - dow * DAY_MS)
    const monthStart = ymd(new Date(d.getFullYear(), d.getMonth(), 1).getTime())

    const todayStats = aggregateDailyPeriod(rows, today, today)
    const yesterdayStats = aggregateDailyPeriod(rows, yesterday, yesterday)
    return {
      today: todayStats,
      yesterday: yesterdayStats,
      thisWeek: aggregateDailyPeriod(rows, weekStart, today),
      thisMonth: aggregateDailyPeriod(rows, monthStart, today),
      trend: {
        requestsPct: pct(todayStats.requests, yesterdayStats.requests),
        inputTokensPct: pct(todayStats.inputTokens, yesterdayStats.inputTokens),
        outputTokensPct: pct(todayStats.outputTokens, yesterdayStats.outputTokens),
      },
    }
  },

  /** 端点 × 日聚合行分页（date 倒序，同日按请求数降序），读取 usage_daily。 */
  async getStatsHistory(page: number, pageSize: number): Promise<StatsHistoryPage> {
    const rows = await normalizedDaily()
    const map = new Map<string, DailyStat>()
    for (const { raw: r, endpointName } of rows) {
      const key = `${r.date}\u0000${endpointName}`
      let cur = map.get(key)
      if (!cur) {
        cur = {
          endpointName,
          date: r.date,
          requests: 0,
          errors: 0,
          inputTokens: 0,
          outputTokens: 0,
          cacheCreationTokens: 0,
          cacheReadTokens: 0,
          estimatedCount: 0,
        }
        map.set(key, cur)
      }
      accumulateDaily(cur, r)
    }
    const items = [...map.values()].sort(
      (a, b) => (a.date < b.date ? 1 : a.date > b.date ? -1 : b.requests - a.requests),
    )
    const start = Math.max(0, (page - 1) * pageSize)
    return { items: items.slice(start, start + pageSize), total: items.length }
  },

  /** 请求明细按本地小时聚合（跨端点求和），闭区间 [startMs, endMs]。 */
  async getRequestLogsHourly(q: { startMs?: number; endMs?: number }): Promise<HourlyStat[]> {
    const rows = await normalized()
    const map = new Map<string, HourlyStat>()
    for (const e of rows) {
      if (q.startMs != null && e.ts < q.startMs) continue
      if (q.endMs != null && e.ts > q.endMs) continue
      const key = hourKey(e.ts)
      let cur = map.get(key)
      if (!cur) {
        cur = {
          date: key,
          requests: 0,
          inputTokens: 0,
          outputTokens: 0,
          cacheCreationTokens: 0,
          cacheReadTokens: 0,
          estimatedCount: 0,
        }
        map.set(key, cur)
      }
      cur.requests += 1
      cur.inputTokens += e.raw.tokens_input ?? 0
      cur.outputTokens += e.raw.tokens_output ?? 0
      cur.cacheCreationTokens += e.raw.tokens_cache_creation ?? 0
      cur.cacheReadTokens += e.raw.tokens_cache_read ?? 0
      if (e.raw.usage_estimated === true || e.raw.usage_estimated === 1) cur.estimatedCount += 1
    }
    return [...map.values()].sort((a, b) => (a.date < b.date ? -1 : 1))
  },

  /** 请求明细分页查询（时间段 + 可选端点过滤）。 */
  async getRequestLogs(q: RequestLogQuery): Promise<RequestLogPage> {
    const rows = await normalized()
    const filtered = rows
      .filter((e) => {
        if (q.startMs != null && e.ts < q.startMs) return false
        if (q.endMs != null && e.ts >= q.endMs) return false
        if (q.endpoint && e.endpointName !== q.endpoint) return false
        return true
      })
      .sort((a, b) => b.ts - a.ts)
    const start = Math.max(0, (q.page - 1) * q.pageSize)
    const items = filtered.slice(start, start + q.pageSize).map<RequestLog>((e) => {
      const r = e.raw
      const format = inferFormat(r.provider)
      return {
        id: r.id,
        ts: e.ts,
        endpointName: e.endpointName,
        inboundFormat: format,
        transformer: r.provider,
        upstreamUrl: '',
        inboundPath: '',
        upstreamPath: '',
        statusCode: statusToCode(r.status, r.success),
        isError: e.isError,
        inputTokens: r.tokens_input ?? 0,
        outputTokens: r.tokens_output ?? 0,
        cacheCreationTokens: r.tokens_cache_creation ?? 0,
        cacheReadTokens: r.tokens_cache_read ?? 0,
        model: r.model,
        durationMs: r.latency_ms,
        firstByteMs: r.ttft_ms,
        actualModel: null,
        errorBody: r.error_code,
        usageEstimated: r.usage_estimated === true || r.usage_estimated === 1,
        cost: r.cost ?? 0,
      }
    })
    return { items, total: filtered.length }
  },

  /** TODO(backend)：后端暂无保留期配置，先返回 null 让 UI 隐藏该项。 */
  async getRetentionDays(): Promise<number | null> {
    return null
  },

  /* --- 以下写操作后端尚未提供，统一抛出可读错误，UI 会 toast 出来 --- */
  async deleteDailyStat(_endpointName: string, _date: string): Promise<number> {
    throw new Error('后端暂未提供按端点删除统计的接口')
  },
  async deleteStatsByDate(_date: string): Promise<number> {
    throw new Error('后端暂未提供按日期删除统计的接口')
  },
  /* --- 请求日志清理（只删 usage_history 明细，usage_daily 汇总永久保留） --- */
  async pruneRequestLogs(keepDays = 30): Promise<number> {
    const { data } = await api.post('/maintenance/request-logs/prune', { keepDays })
    invalidateStatsCache()
    return (data?.deleted ?? 0) as number
  },
  async clearRequestLogs(): Promise<number> {
    const { data } = await api.post('/maintenance/request-logs/clear')
    invalidateStatsCache()
    return (data?.deleted ?? 0) as number
  },
}

/** provider → 入站协议（用于图标与路径推断）。 */
function inferFormat(provider: string | null): string {
  const p = (provider ?? '').toLowerCase()
  if (p.includes('anthropic') || p.includes('claude')) return 'claude'
  if (p.includes('codex') || p.includes('responses')) return 'responses'
  return 'openai'
}

/** status/success → HTTP 码近似值（明细未落库真实状态码）。 */
function statusToCode(status: string | null, success: boolean): number | null {
  if (success) return 200
  const s = (status ?? '').toLowerCase()
  if (s.includes('timeout')) return 504
  if (s.includes('rate') || s.includes('429')) return 429
  if (s.includes('auth') || s.includes('401')) return 401
  const num = Number(status)
  if (Number.isFinite(num) && num >= 100 && num < 600) return num
  return null
}

/* ============ usageApi（用量统计面板） ============ */

/** 用量汇总数据结构 */
export interface UsageSummary {
  totalRequests: number // 总请求数
  totalInputTokens: number // 总输入 Token 数
  totalOutputTokens: number // 总输出 Token 数
  totalCacheCreationTokens: number // 总缓存创建 Token 数
  totalCacheReadTokens: number // 总缓存读取 Token 数
  totalCost: number // 总花费
}

/** 按天 × 来源 × 模型聚合。 */
export interface DayModelUsage {
  date: string
  appType: string
  model: string
  requests: number
  inputTokens: number
  outputTokens: number
  cacheCreationTokens: number
  cacheReadTokens: number
}

/** 按天（或小时）× 来源聚合。 */
export interface DailyUsage {
  date: string
  appType: string
  requests: number
  inputTokens: number
  outputTokens: number
  cacheCreationTokens: number
  cacheReadTokens: number
}

/** 用量过滤参数 */
export interface UsageFilter {
  /** date 闭区间（YYYY-MM-DD，预设周期） */
  start?: string
  end?: string
  /** ts 毫秒闭区间（自定义时分范围） */
  startTs?: number
  endTs?: number
  /** 来源过滤：vortex 语义下即 provider。 */
  appType?: string
}

/** 判断单条明细是否通过过滤条件。 */
function passFilter(e: NormEntry, f: UsageFilter): boolean {
  if (f.appType && appTypeOf(e) !== f.appType) return false
  if (f.start && e.date < f.start) return false
  if (f.end && e.date > f.end) return false
  if (f.startTs != null && e.ts < f.startTs) return false
  if (f.endTs != null && e.ts > f.endTs) return false
  return true
}

/** 「来源」对应 provider。 */
function appTypeOf(e: NormEntry): string {
  return e.raw.provider || 'unknown'
}

/** 是否包含时分粒度的自定义区间过滤（此时回退读取明细以保证精确）。 */
function hasSubDayFilter(f: UsageFilter): boolean {
  return f.startTs != null || f.endTs != null
}

/** 判断日期是否落在过滤区间内（按天粒度，忽略时分）。 */
function inDateBounds(date: string, f: UsageFilter): boolean {
  if (f.start && date < f.start) return false
  if (f.end && date > f.end) return false
  if (f.startTs != null && date < ymd(f.startTs)) return false
  if (f.endTs != null && date > ymd(f.endTs)) return false
  return true
}

/** 判断按天汇总行是否通过过滤条件。 */
function passDailyFilter(r: RawUsageDaily, f: UsageFilter): boolean {
  if (f.appType && appTypeOfDaily(r) !== f.appType) return false
  return inDateBounds(r.date, f)
}

/** 「来源」对应 provider（按天汇总行）。 */
function appTypeOfDaily(r: RawUsageDaily): string {
  return r.provider || 'unknown'
}

/** usageApi：用量统计面板的数据接口 */
export const usageApi = {
  /** 数据本就在库里，这里等价于刷新缓存。 */
  async sync(): Promise<{ imported: number; filesScanned: number; errors: number }> {
    invalidateStatsCache()
    const rows = await fetchDaily()
    return { imported: 0, filesScanned: rows.length, errors: 0 }
  },

  /** 当前筛选下出现过的来源（供来源 Tab 动态生成）。 */
  async listAppTypes(): Promise<string[]> {
    const rows = await fetchDaily()
    return [...new Set(rows.map(appTypeOfDaily))].sort()
  },

  async getSummary(f: UsageFilter = {}): Promise<UsageSummary> {
    const s: UsageSummary = {
      totalRequests: 0,
      totalInputTokens: 0,
      totalOutputTokens: 0,
      totalCacheCreationTokens: 0,
      totalCacheReadTokens: 0,
      totalCost: 0,
    }
    if (hasSubDayFilter(f)) {
      const [rows, daily] = await Promise.all([normalized(), fetchDaily()])
      // 区间内仍有明细的日期按明细精确计算；明细已被清理的日期回退到按天汇总
      const detailDates = new Set<string>()
      for (const e of rows) {
        if (!inDateBounds(e.date, f)) continue
        detailDates.add(e.date)
        if (!passFilter(e, f)) continue
        s.totalRequests += 1
        s.totalInputTokens += e.raw.tokens_input ?? 0
        s.totalOutputTokens += e.raw.tokens_output ?? 0
        s.totalCacheCreationTokens += e.raw.tokens_cache_creation ?? 0
        s.totalCacheReadTokens += e.raw.tokens_cache_read ?? 0
        s.totalCost += e.raw.cost ?? 0
      }
      for (const r of daily) {
        if (!passDailyFilter(r, f) || detailDates.has(r.date)) continue
        s.totalRequests += r.requests
        s.totalInputTokens += r.tokensInput
        s.totalOutputTokens += r.tokensOutput
        s.totalCacheCreationTokens += r.tokensCacheCreation
        s.totalCacheReadTokens += r.tokensCacheRead
        s.totalCost += r.cost
      }
      return s
    }
    const rows = await fetchDaily()
    for (const r of rows) {
      if (!passDailyFilter(r, f)) continue
      s.totalRequests += r.requests
      s.totalInputTokens += r.tokensInput
      s.totalOutputTokens += r.tokensOutput
      s.totalCacheCreationTokens += r.tokensCacheCreation
      s.totalCacheReadTokens += r.tokensCacheRead
      s.totalCost += r.cost
    }
    return s
  },

  /** date 倒序、组内 token 降序，前端表格按 date 合并行。 */
  async getByDayModel(f: UsageFilter = {}): Promise<DayModelUsage[]> {
    const map = new Map<string, DayModelUsage>()
    const sortRows = (): DayModelUsage[] => {
      const tokensOf = (r: DayModelUsage) =>
        r.inputTokens + r.outputTokens + r.cacheCreationTokens + r.cacheReadTokens
      return [...map.values()].sort((a, b) => {
        if (a.date !== b.date) return a.date < b.date ? 1 : -1
        return tokensOf(b) - tokensOf(a)
      })
    }
    if (hasSubDayFilter(f)) {
      const [rows, daily] = await Promise.all([normalized(), fetchDaily()])
      // 区间内仍有明细的日期按明细精确计算；明细已被清理的日期回退到按天汇总
      const detailDates = new Set<string>()
      for (const e of rows) {
        if (!inDateBounds(e.date, f)) continue
        detailDates.add(e.date)
        if (!passFilter(e, f)) continue
        const app = appTypeOf(e)
        const model = e.raw.model ?? ''
        const key = `${e.date}\u0000${app}\u0000${model}`
        let cur = map.get(key)
        if (!cur) {
          cur = {
            date: e.date,
            appType: app,
            model,
            requests: 0,
            inputTokens: 0,
            outputTokens: 0,
            cacheCreationTokens: 0,
            cacheReadTokens: 0,
          }
          map.set(key, cur)
        }
        cur.requests += 1
        cur.inputTokens += e.raw.tokens_input ?? 0
        cur.outputTokens += e.raw.tokens_output ?? 0
        cur.cacheCreationTokens += e.raw.tokens_cache_creation ?? 0
        cur.cacheReadTokens += e.raw.tokens_cache_read ?? 0
      }
      for (const r of daily) {
        if (!passDailyFilter(r, f) || detailDates.has(r.date)) continue
        const app = appTypeOfDaily(r)
        const model = r.model
        const key = `${r.date}\u0000${app}\u0000${model}`
        let cur = map.get(key)
        if (!cur) {
          cur = {
            date: r.date,
            appType: app,
            model,
            requests: 0,
            inputTokens: 0,
            outputTokens: 0,
            cacheCreationTokens: 0,
            cacheReadTokens: 0,
          }
          map.set(key, cur)
        }
        cur.requests += r.requests
        cur.inputTokens += r.tokensInput
        cur.outputTokens += r.tokensOutput
        cur.cacheCreationTokens += r.tokensCacheCreation
        cur.cacheReadTokens += r.tokensCacheRead
      }
      return sortRows()
    }
    const rows = await fetchDaily()
    for (const r of rows) {
      if (!passDailyFilter(r, f)) continue
      const app = appTypeOfDaily(r)
      const model = r.model
      const key = `${r.date}\u0000${app}\u0000${model}`
      let cur = map.get(key)
      if (!cur) {
        cur = {
          date: r.date,
          appType: app,
          model,
          requests: 0,
          inputTokens: 0,
          outputTokens: 0,
          cacheCreationTokens: 0,
          cacheReadTokens: 0,
        }
        map.set(key, cur)
      }
      cur.requests += r.requests
      cur.inputTokens += r.tokensInput
      cur.outputTokens += r.tokensOutput
      cur.cacheCreationTokens += r.tokensCacheCreation
      cur.cacheReadTokens += r.tokensCacheRead
    }
    return sortRows()
  },

  async getByDay(f: UsageFilter = {}): Promise<DailyUsage[]> {
    const rows = await fetchDaily()
    const map = new Map<string, DailyUsage>()
    for (const r of rows) {
      if (!passDailyFilter(r, f)) continue
      const app = appTypeOfDaily(r)
      const key = `${r.date}\u0000${app}`
      let cur = map.get(key)
      if (!cur) {
        cur = {
          date: r.date,
          appType: app,
          requests: 0,
          inputTokens: 0,
          outputTokens: 0,
          cacheCreationTokens: 0,
          cacheReadTokens: 0,
        }
        map.set(key, cur)
      }
      cur.requests += r.requests
      cur.inputTokens += r.tokensInput
      cur.outputTokens += r.tokensOutput
      cur.cacheCreationTokens += r.tokensCacheCreation
      cur.cacheReadTokens += r.tokensCacheRead
    }
    return [...map.values()].sort((a, b) => (a.date < b.date ? -1 : 1))
  },

  /** `date` 为 `YYYY-MM-DD HH:00`；小时粒度依赖请求明细。 */
  async getByHour(f: UsageFilter = {}): Promise<DailyUsage[]> {
    return groupByBucket(await normalized(), f, (e) => hourKey(e.ts))
  },
}

/**
 * 按自定义分桶函数对明细进行聚合。
 * @param rows - 归一化后的明细数组
 * @param f - 过滤条件
 * @param bucket - 分桶键生成函数
 * @returns 按桶聚合的用量数组
 */
function groupByBucket(
  rows: NormEntry[],
  f: UsageFilter,
  bucket: (e: NormEntry) => string,
): DailyUsage[] {
  const map = new Map<string, DailyUsage>()
  for (const e of rows) {
    if (!passFilter(e, f)) continue
    const app = appTypeOf(e)
    const date = bucket(e)
    const key = `${date}\u0000${app}`
    let cur = map.get(key)
    if (!cur) {
      cur = {
        date,
        appType: app,
        requests: 0,
        inputTokens: 0,
        outputTokens: 0,
        cacheCreationTokens: 0,
        cacheReadTokens: 0,
      }
      map.set(key, cur)
    }
    cur.requests += 1
    cur.inputTokens += e.raw.tokens_input ?? 0
    cur.outputTokens += e.raw.tokens_output ?? 0
    cur.cacheCreationTokens += e.raw.tokens_cache_creation ?? 0
    cur.cacheReadTokens += e.raw.tokens_cache_read ?? 0
  }
  return [...map.values()].sort((a, b) => (a.date < b.date ? -1 : 1))
}
