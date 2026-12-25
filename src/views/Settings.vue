<template>
  <div>
    <!-- 页面头部：标题与副标题 -->
    <PageHeader title="设置" sub="网关与界面配置" />

    <!-- 设置分类标签栏 -->
    <div class="tabs">
      <button v-for="t in tabs" :key="t.id" class="tab" :class="{ active: active === t.id }" @click="active = t.id">
        <el-icon :size="14" class="tab-icon"><component :is="t.icon" /></el-icon>{{ t.label }}
      </button>
    </div>

    <!-- 加载中占位 -->
    <div v-if="loading" class="spin-wrap p-40px text-center text-ink-4">
      <el-icon class="spin" :size="18"><Loading /></el-icon>
    </div>

    <template v-else>
      <!-- 通用设置：主题、启动端口、界面语言 -->
      <div v-if="active === 'general'" class="card section mb-[var(--gap-lg)]">
        <div class="card-head">
          <div><div class="card-title">通用</div><div class="card-sub">界面与语言</div></div>
        </div>
        <div class="card-body">
          <!-- 主题切换 -->
          <div class="setting-row">
            <div>
              <div class="setting-label">主题</div>
              <div class="setting-desc">跟随系统 / 浅色 / 深色</div>
            </div>
            <div class="radio-group">
              <button v-for="m in themes" :key="m.id" class="radio-option" :class="{ active: theme.mode.value === m.id }" @click="theme.setMode(m.id)">{{ m.label }}</button>
            </div>
          </div>
          <!-- 启动端口 -->
          <div class="setting-row">
            <div>
              <div class="setting-label">启动端口</div>
              <div class="setting-desc">网关 API 服务器监听端口，修改后重启代理生效</div>
            </div>
            <el-input-number v-model="form.proxy_port" :min="1024" :max="65535" :step="1" controls-position="right" style="width: 140px" @change="saveField('proxy_port', form.proxy_port)" />
          </div>
          <!-- 开机自启 -->
          <div class="setting-row">
            <div>
              <div class="setting-label">开机自启</div>
              <div class="setting-desc">系统启动时自动运行 Vortex</div>
            </div>
            <el-switch v-model="autoStart.enabled.value" @change="onAutoStartChange" />
          </div>
          <!-- 界面语言（当前仅中文） -->
          <div class="setting-row">
            <div>
              <div class="setting-label">界面语言</div>
              <div class="setting-desc">当前仅支持简体中文</div>
            </div>
            <StatusBadge tone="neutral" label="简体中文" :dot="false" />
          </div>
          <!-- 隐藏已映射的真实模型 -->
          <div class="setting-row">
            <div>
              <div class="setting-label">隐藏已映射的真实模型</div>
              <div class="setting-desc">开启且存在已启用的虚拟映射时，真实模型不再输出给下游，仅暴露虚拟模型名</div>
            </div>
            <el-switch v-model="form.hide_mapped_models" @change="saveField('hideMappedModels', form.hide_mapped_models)" />
          </div>
          <!-- 活动推送：与 hub 保持 gRPC 长连接（在线统计 + 薅羊毛活动实时推送），重启应用后生效 -->
          <div class="setting-row">
            <div>
              <div class="setting-label">活动推送与在线状态</div>
              <div class="setting-desc">与推送服务器保持连接，第一时间接收免费额度等新活动通知（仅上报匿名安装标识与应用版本，不上报个人信息），重启应用后生效</div>
            </div>
            <el-switch v-model="form.push_enabled" @change="saveField('pushEnabled', form.push_enabled)" />
          </div>
          <!-- Prompt 压缩级别 -->
          <div class="setting-row">
            <div>
              <div class="setting-label">Prompt 压缩级别</div>
              <div class="setting-desc">在路由前压缩消息列表以减少 token 消耗，none=不压缩，minimal=去重+截断超长文本，aggressive=额外裁剪工具输出（可能影响编码代理读取文件内容）</div>
            </div>
            <div class="radio-group">
              <button v-for="lv in compLevels" :key="lv.id" class="radio-option" :class="{ active: form.compression_level === lv.id }" @click="form.compression_level = lv.id; saveField('compressionLevel', lv.id)">{{ lv.label }}</button>
            </div>
          </div>
        </div>
      </div>

      <!-- HTTPS 与证书：TLS 开关、自定义证书上传（存应用数据目录）、接入域名绑定检测 -->
      <div v-else-if="active === 'https'" class="card section mb-[var(--gap-lg)]">
        <div class="card-head">
          <div><div class="card-title">HTTPS 与证书</div><div class="card-sub">本地 HTTPS 服务与自定义证书配置</div></div>
        </div>
        <div class="card-body">
          <!-- HTTPS 访问开关（仅桌面端） -->
          <div v-if="runtime.kind === 'desktop'" class="setting-row">
            <div>
              <div class="setting-label">HTTPS 访问</div>
              <div class="setting-desc">保留 HTTP 的同时，在 https://127.0.0.1:{端口+1} 另开 HTTPS 服务，重启应用后生效</div>
            </div>
            <el-switch v-model="form.tls_enabled" @change="onTlsChange" />
          </div>

          <!-- 证书来源：本地生成 / 自己域名的证书 -->
          <div class="setting-row">
            <div>
              <div class="setting-label">证书来源</div>
              <div class="setting-desc">本地生成的证书开箱即用；自己域名的证书（Let's Encrypt 等公共 CA 签发）客户端无需任何信任配置</div>
            </div>
            <el-radio-group :model-value="certMode" @change="(v: string) => onCertModeChange(v as 'auto' | 'custom')">
              <el-radio-button value="auto">本地生成</el-radio-button>
              <el-radio-button value="custom">自己域名的证书</el-radio-button>
            </el-radio-group>
          </div>

          <!-- 本地生成模式说明 -->
          <div v-if="certMode === 'auto'" class="mt-2px mb-4px rounded-md border border-solid border-line bg-surface-2 px-12px py-10px text-12px text-ink-3 leading-[1.7]">
            使用本地生成的 Vortex Local CA（10 年有效）签发服务器证书，持久保存在应用数据目录并自动安装到系统钥匙串，浏览器与系统应用可直接信任；Node.js / Electron 客户端需按接入指南设置 <span class="font-mono">NODE_EXTRA_CA_CERTS</span> 指向 CA 证书。
          </div>

          <template v-else>
            <!-- 证书接入域名 + 本地绑定检测 -->
            <div class="setting-row">
              <div>
                <div class="setting-label">证书接入域名</div>
                <div class="setting-desc">证书对应的域名（如 loc.htui.cc，需指向 127.0.0.1），接入信息将展示 https://域名:端口 供客户端使用；保存后自动检测本地绑定</div>
              </div>
              <div class="flex items-center gap-8px">
                <el-input v-model="form.tls_domain" placeholder="如 loc.htui.cc" style="width: 220px" @blur="onDomainSave" />
                <button class="btn" :disabled="domainChecking" @click="runDomainCheck">{{ domainChecking ? '检测中…' : '检测绑定' }}</button>
              </div>
            </div>
            <!-- 域名绑定检测结果 -->
            <div v-if="domainCheck" class="mt-2px mb-12px rounded-md border border-solid px-12px py-10px text-12px text-ink-2 leading-[1.7]" :class="domainCheck.ok ? 'border-ok bg-ok-bg' : 'border-warn bg-warn-bg'">
              <template v-if="domainCheck.ok">
                <strong>域名已绑定本机</strong>：{{ domainCheck.domain }} 解析到 {{ domainCheck.resolved_ips.join(' / ') || '127.0.0.1' }}（{{ domainCheck.hosts_configured ? '通过 /etc/hosts' : '通过 DNS 解析' }}），客户端可直接使用该域名访问。
              </template>
              <template v-else>
                <strong>域名未指向本机</strong>：当前解析结果 {{ domainCheck.resolved_ips.length ? domainCheck.resolved_ips.join(' / ') : '无（解析失败）' }}。请任选其一配置后重新检测：
                <div class="font-mono mt-4px">sudo sh -c 'echo "127.0.0.1 {{ domainCheck.domain }}" >> /etc/hosts'</div>
                <div class="mt-2px">或到 DNS 服务商添加 A 记录：<span class="font-mono">{{ domainCheck.domain }} → 127.0.0.1</span></div>
              </template>
            </div>

            <!-- 已保存证书状态 -->
            <div v-if="tlsStatus?.mode === 'custom'" class="setting-row">
              <div>
                <div class="setting-label">当前证书</div>
                <div class="setting-desc"><span class="font-mono">{{ tlsStatus.cert_path }}</span> —— 已存入应用数据目录，源文件变动不影响使用；证书续期后需重新上传</div>
              </div>
              <div class="flex items-center gap-8px">
                <StatusBadge tone="ok" label="已生效" :dot="false" />
                <button class="btn" @click="showUpload = !showUpload">{{ showUpload ? '收起' : '重新上传' }}</button>
              </div>
            </div>

            <!-- 上传/粘贴自定义证书（未配置或点击重新上传时显示） -->
            <div v-if="tlsStatus?.mode !== 'custom' || showUpload" class="rounded-md border border-solid border-line bg-surface-2 p-14px mb-4px">
              <div class="text-13px font-semibold text-ink mb-4px">上传自己域名的证书</div>
              <div class="text-12px text-ink-4 leading-[1.6] mb-12px">粘贴 PEM 内容或选择文件，保存后证书与私钥会复制到应用数据目录。适用于 Let's Encrypt 等公共 CA 签发的证书——客户端无需额外配置即可信任。</div>
              <div class="mb-10px">
                <div class="flex items-center justify-between mb-6px text-12px font-medium text-ink-3">
                  <span>证书内容（PEM，可含证书链）</span>
                  <button class="btn" @click="pickCertFile('cert')">选择文件…</button>
                </div>
                <el-input v-model="certPem" type="textarea" :rows="4" class="w-full font-mono" placeholder="-----BEGIN CERTIFICATE-----&#10;……&#10;-----END CERTIFICATE-----" />
              </div>
              <div class="mb-2px">
                <div class="flex items-center justify-between mb-6px text-12px font-medium text-ink-3">
                  <span>私钥内容（PEM）</span>
                  <button class="btn" @click="pickCertFile('key')">选择文件…</button>
                </div>
                <el-input v-model="keyPem" type="textarea" :rows="4" class="w-full font-mono" placeholder="-----BEGIN PRIVATE KEY-----&#10;……&#10;-----END PRIVATE KEY-----" />
              </div>
              <div class="flex items-center gap-10px mt-12px">
                <button class="btn accent" :disabled="certSaving" @click="onUploadCert">{{ certSaving ? '校验并保存中…' : '保存证书并应用' }}</button>
                <span class="text-12px text-ink-4">保存后需重启应用生效</span>
              </div>
            </div>
          </template>
        </div>
      </div>

      <!-- 安全与访问：Token 鉴权与 CORS -->
      <div v-else-if="active === 'security'" class="card section mb-[var(--gap-lg)]">
        <div class="card-head">
          <div><div class="card-title">安全与访问</div><div class="card-sub">控制网关访问凭据与 CORS 响应头</div></div>
        </div>
        <div class="card-body">
          <!-- Token 鉴权开关 -->
          <div class="setting-row">
            <div>
              <div class="setting-label">Token 鉴权</div>
              <div class="setting-desc">开启后，请求必须在 <span class="font-mono text-12px">Authorization</span> 头携带正确 token</div>
            </div>
            <el-switch v-model="form.security.tokenAuth" @change="(v: boolean) => onTokenAuthChange(v)" />
          </div>

          <!-- 访问令牌：展示、复制与重新生成 -->
          <div v-if="form.security.tokenAuth" class="setting-row">
            <div>
              <div class="setting-label">访问令牌</div>
              <div class="setting-desc">请妥善保管，重新生成会使旧 token 失效</div>
            </div>
            <div class="token-controls flex items-center gap-10px flex-nowrap">
              <el-input v-model="form.security.token" class="token-input w-300px flex-none" readonly placeholder="未生成" />
              <button type="button" class="btn sm" :disabled="!form.security.token" @click="copyToken">
                <el-icon :size="13"><CopyDocument /></el-icon> 复制
              </button>
              <button type="button" class="btn sm accent" @click="regenerateToken">
                <el-icon :size="13"><Refresh /></el-icon> 重新生成
              </button>
            </div>
          </div>

          <!-- CORS 跨域开关 -->
          <div class="setting-row">
            <div>
              <div class="setting-label">CORS 跨域</div>
              <div class="setting-desc">开启后，响应附加 CORS 头，允许指定跨域源访问</div>
            </div>
            <el-switch v-model="form.security.cors" @change="(v: boolean) => saveSecurity('cors', v)" />
          </div>

          <!-- 允许的来源 -->
          <div v-if="form.security.cors" class="setting-row">
            <div>
              <div class="setting-label">允许的来源</div>
              <div class="setting-desc">多个来源用逗号分隔，<span class="font-mono text-12px">*</span> 表示允许全部</div>
            </div>
            <div class="cors-controls flex items-center gap-10px flex-nowrap">
              <el-input v-model="form.security.corsOrigins" class="cors-input w-260px flex-none" placeholder="*" @blur="saveSecurity('corsOrigins', form.security.corsOrigins)" />
              <span class="header-tag font-mono text-11px text-ink-4 bg-surface-3 border border-solid border-line rounded-sm py-3px px-8px whitespace-nowrap">Access-Control-Allow-Origin</span>
            </div>
          </div>
        </div>
      </div>

      <!-- 安全与访问：模型访问权限（v-else-if 延续条件链，否则高级的 v-else 会错误配对到此处） -->
      <div v-else-if="active === 'security'" class="card section mb-[var(--gap-lg)]">
        <div class="card-head">
          <div><div class="card-title">模型访问权限</div><div class="card-sub">按 API Key 设置 allow/deny 规则，控制可访问的模型</div></div>
        </div>
        <div class="card-body">
          <!-- 添加规则表单 -->
          <div class="setting-row">
            <div class="flex items-center gap-8px flex-wrap w-full">
              <el-select v-model="newPerm.keyId" placeholder="选择 API Key" size="small" class="w-180px" filterable>
                <el-option v-for="k in apiKeys" :key="k.id" :label="k.name" :value="k.id" />
              </el-select>
              <el-select v-model="newPerm.ruleType" size="small" class="w-100px">
                <el-option label="允许" value="allow" />
                <el-option label="拒绝" value="deny" />
              </el-select>
              <el-input v-model="newPerm.pattern" placeholder="模型匹配 (如 gpt-4* 或 *)" size="small" class="w-200px" />
              <button type="button" class="btn sm primary" :disabled="!newPerm.keyId || !newPerm.pattern" @click="addPermission">添加</button>
            </div>
          </div>
          <!-- 规则列表 -->
          <div v-if="permissions.length > 0" class="mt-8px">
            <div v-for="p in permissions" :key="p.id" class="perm-row flex items-center justify-between py-6px px-8px">
              <div class="flex items-center gap-8px">
                <span class="text-12px font-mono bg-surface-3 py-2px px-6px rounded-sm" :class="{ 'text-ok': p.ruleType === 'allow', 'text-err': p.ruleType === 'deny' }">{{ p.ruleType }}</span>
                <span class="text-12px text-ink-3">{{ getKeyName(p.apiKeyId) }}</span>
                <span class="text-12px font-mono text-ink-2">{{ p.modelPattern }}</span>
              </div>
              <button type="button" class="btn sm" @click="deletePermission(p.id)">
                <el-icon :size="12"><Close /></el-icon>
              </button>
            </div>
          </div>
          <div v-else class="text-12px text-ink-4 py-12px">暂无权限规则（默认允许所有模型）</div>
        </div>
      </div>

      <!-- 高级设置：User-Agent 覆盖与危险区域 -->
      <template v-else>
        <!-- User-Agent 覆盖 -->
        <div class="card section mb-[var(--gap-lg)]">
          <div class="card-head">
            <div><div class="card-title">User-Agent 覆盖</div><div class="card-sub">自定义发往上游的 UA，清空则透传客户端原始 UA</div></div>
          </div>
          <div class="card-body">
            <!-- OpenAI 端点 UA -->
            <div class="setting-row">
              <div>
                <div class="setting-label">OpenAI 端点 UA</div>
                <div class="setting-desc">覆盖发往 OpenAI 兼容上游的 User-Agent 头</div>
              </div>
              <el-input v-model="form.openai_ua" placeholder="清空后透传客户端 UA" style="max-width: 360px" @blur="saveField('openai_ua', form.openai_ua)" />
            </div>
            <!-- Anthropic 端点 UA -->
            <div class="setting-row">
              <div>
                <div class="setting-label">Anthropic 端点 UA</div>
                <div class="setting-desc">覆盖发往 Anthropic 兼容上游的 User-Agent 头</div>
              </div>
              <el-input v-model="form.anthropic_ua" placeholder="清空后透传客户端 UA" style="max-width: 360px" @blur="saveField('anthropic_ua', form.anthropic_ua)" />
            </div>
          </div>
        </div>

        <!-- 存储维护：大表限额清理 + 运行日志 -->
        <div class="card section mb-[var(--gap-lg)]">
          <div class="card-head">
            <div><div class="card-title">存储维护</div><div class="card-sub">统计数据永久保留；压缩存档与请求日志超过预算自动清理（每 6 小时巡检）；运行日志落盘并超限自动截断</div></div>
          </div>
          <div class="card-body">
            <div class="setting-row">
              <div>
                <div class="setting-label">数据库占用</div>
                <div class="setting-desc">
                  当前 {{ storageLoading ? '…' : fmtSize(storage.stats?.dbFileBytes ?? 0) }} / 预算 {{ storage.budgetMb }}MB
                  <template v-if="storage.stats">
                    · 压缩存档 {{ storage.stats.compressedRows }} 条（{{ fmtSize(storage.stats.compressedBytes) }}）
                    · 请求明细 {{ storage.stats.usageRows }} 条
                    · 按天汇总 {{ storage.stats.usageDailyRows }} 条（统计永久保留）
                  </template>
                </div>
              </div>
              <button type="button" class="btn" :disabled="storageBusy" @click="runStorageCleanup">
                <el-icon v-if="storageBusy" class="spin" :size="13"><Loading /></el-icon>
                <el-icon v-else :size="13"><Delete /></el-icon>
                {{ storageBusy ? '清理中…' : '立即清理' }}
              </button>
            </div>
            <div class="setting-row">
              <div>
                <div class="setting-label">运行日志</div>
                <div class="setting-desc">
                  当前 {{ storageLoading ? '…' : fmtSize(storage.logFileBytes) }} / 上限 {{ fmtSize(storage.logMaxBytes) }}（超限自动截断）· 数据目录 logs/vortex.log
                </div>
              </div>
              <button type="button" class="btn" :disabled="logBusy" @click="clearLog">
                <el-icon v-if="logBusy" class="spin" :size="13"><Loading /></el-icon>
                <el-icon v-else :size="13"><Delete /></el-icon>
                {{ logBusy ? '清空中…' : '清空日志' }}
              </button>
            </div>
          </div>
        </div>

        <!-- 危险区域：恢复出厂设置 -->
        <div class="danger-card section mb-[var(--gap-lg)] border border-solid border-err rounded-lg bg-err-bg py-16px px-20px">
          <div class="danger-head flex items-center gap-6px text-13px font-semibold text-err mb-12px">
            <el-icon :size="14"><WarningFilled /></el-icon>
            <span>危险区域</span>
          </div>
          <div class="danger-body flex items-center justify-between gap-16px">
            <div>
              <div class="setting-label">恢复出厂设置</div>
              <div class="setting-desc">清空所有订阅、API Key、请求日志与设置，不可撤销</div>
            </div>
            <button type="button" class="btn danger" @click="resetOpen = true">恢复出厂设置</button>
          </div>
        </div>
      </template>
    </template>

    <!-- 恢复出厂确认弹窗 -->
    <el-dialog v-model="resetOpen" title="恢复出厂设置" width="420">
      <p class="m-0 text-14px text-ink-2 leading-[1.6]">此操作将清空所有数据且不可撤销，确定继续吗？</p>
      <template #footer>
        <button type="button" class="btn" @click="resetOpen = false">取消</button>
        <button type="button" class="btn danger" :disabled="resetting" @click="doReset">{{ resetting ? '清理中…' : '确认恢复' }}</button>
      </template>
    </el-dialog>
  </div>
</template>

<script setup lang="ts">
/**
 * 设置页面。
 * 职责：管理网关与界面配置，分为通用（主题、端口、语言）、安全与访问
 * （Token 鉴权、CORS）、高级（User-Agent 覆盖、恢复出厂设置）三个分类。
 */
import { onMounted, reactive, ref, watch } from 'vue'
import { ElMessage, ElMessageBox } from 'element-plus'
import { runtime } from '@/lib/runtime'
import { CopyDocument, Delete, Key, Loading, Lock, Refresh, Setting, Tools, WarningFilled, Close } from '@element-plus/icons-vue'
import PageHeader from '@/components/ui/PageHeader.vue'
import StatusBadge from '@/components/ui/StatusBadge.vue'
import { useTheme } from '@/composables/useTheme'
import { useAutoStart } from '@/composables/useAutoStart'
import { getSettings, updateSettings } from '@/api/settings'
import { getTlsCustom, uploadTlsCustom, clearTlsCustom, checkTlsDomain, type TlsCustomStatus, type TlsDomainCheck } from '@/api/tls'
import { listKeys, type ApiKey } from '@/api/keys'
import { keyPermissionsApi, type KeyPermission } from '@/api/keyPermissions'
import { maintenanceApi, type StorageStats } from '@/api/maintenance'

// 主题组合式函数
const theme = useTheme()
// 开机自启
const autoStart = useAutoStart()

/** 开机自启开关变化回调。 */
async function onAutoStartChange() {
  await autoStart.toggle()
}
// 可选主题列表
const themes = [
  { id: 'system' as const, label: '跟随系统' },
  { id: 'light' as const, label: '浅色' },
  { id: 'dark' as const, label: '深色' },
]
// Prompt 压缩级别选项
const compLevels = [
  { id: 'none', label: '关闭' },
  { id: 'minimal', label: '最小' },
  { id: 'aggressive', label: '激进' },
]
// 设置分类标签页
const tabs = [
  { id: 'general', label: '通用', icon: Setting },
  { id: 'https', label: 'HTTPS', icon: Key },
  { id: 'security', label: '安全与访问', icon: Lock },
  { id: 'advanced', label: '高级', icon: Tools },
]
// 当前选中的分类
const active = ref('general')
// 是否正在加载
const loading = ref(true)

// 表单状态
const form = reactive({
  proxy_port: 10168,
  tls_enabled: false,
  tls_domain: '',
  openai_ua: '',
  anthropic_ua: '',
  hide_mapped_models: true,
  compression_level: 'none',
  push_enabled: true,
  security: {
    tokenAuth: false,
    token: '',
    cors: false,
    corsOrigins: '*',
  },
})

// 恢复出厂弹窗是否可见
const resetOpen = ref(false)
// 是否正在执行恢复出厂
const resetting = ref(false)

// 模型访问权限
const apiKeys = ref<ApiKey[]>([])
const permissions = ref<KeyPermission[]>([])
const newPerm = reactive({ keyId: '', ruleType: 'allow', pattern: '' })

async function loadPermissions() {
  try {
    const [keysRes, rules] = await Promise.all([listKeys(), keyPermissionsApi.list()])
    apiKeys.value = keysRes.keys
    permissions.value = rules
  } catch { /* ignore */ }
}

function getKeyName(id: string): string {
  return apiKeys.value.find(k => k.id === id)?.name ?? id.slice(0, 8)
}

async function addPermission() {
  if (!newPerm.keyId || !newPerm.pattern) return
  try {
    await keyPermissionsApi.create(newPerm.keyId, newPerm.ruleType, newPerm.pattern)
    newPerm.pattern = ''
    await loadPermissions()
    ElMessage.success('权限规则已添加')
  } catch { ElMessage.error('添加失败') }
}

async function deletePermission(id: string) {
  try {
    await keyPermissionsApi.delete(id)
    await loadPermissions()
  } catch { ElMessage.error('删除失败') }
}

/**
 * 将后端返回的设置数据应用到表单。
 * @param data 后端设置对象
 */
function applySettings(data: Record<string, unknown>) {
  const g = (data.general ?? {}) as Record<string, unknown>
  if (g.proxy_port != null) form.proxy_port = Number(g.proxy_port)
  if (g.tls_enabled != null) form.tls_enabled = Boolean(g.tls_enabled)
  if (g.tls_domain != null) form.tls_domain = String(g.tls_domain)
  if (g.openai_ua != null) form.openai_ua = String(g.openai_ua)
  if (g.anthropic_ua != null) form.anthropic_ua = String(g.anthropic_ua)
  if (g.hideMappedModels != null) form.hide_mapped_models = Boolean(g.hideMappedModels)
  if (g.compressionLevel != null) form.compression_level = String(g.compressionLevel)
  if (g.pushEnabled != null) form.push_enabled = Boolean(g.pushEnabled)

  const s = (data.security ?? {}) as Record<string, unknown>
  if (s.tokenAuth != null) form.security.tokenAuth = Boolean(s.tokenAuth)
  if (s.token != null) form.security.token = String(s.token)
  if (s.cors != null) form.security.cors = Boolean(s.cors)
  if (s.corsOrigins != null) form.security.corsOrigins = String(s.corsOrigins)
}

/**
 * 加载设置数据。
 */
async function load() {
  loading.value = true
  try {
    const data = await getSettings()
    applySettings(data)
    await loadTlsStatus()
    // 自定义证书模式下已配置接入域名时自动检测本地绑定（hosts/DNS → 127.0.0.1）
    if (certMode.value === 'custom' && form.tls_domain.trim()) void runDomainCheck()
  } catch {
    /* 后端未就绪 */
  } finally {
    loading.value = false
  }
}

/**
 * 保存通用设置的单个字段。
 * @param key 字段名
 * @param value 字段值
 */
async function saveField(key: string, value: unknown) {
  try {
    await updateSettings({ general: { [key]: value } })
  } catch {
    ElMessage.error('保存失败')
  }
}

/**
 * 重启确认弹窗：确认后经 Tauri relaunch 重启应用（证书/TLS 配置重启生效）。
 * @param message 提示文案
 */
async function promptRestart(message: string) {
  try {
    await ElMessageBox.confirm(message, '重启生效', {
      confirmButtonText: '立即重启',
      cancelButtonText: '稍后手动重启',
      type: 'info',
    })
    const { relaunch } = await import('@tauri-apps/plugin-process')
    await relaunch()
  } catch (e) {
    if (e === 'cancel') {
      ElMessage.info('已保存，重启应用后生效')
    } else if (e instanceof Error) {
      ElMessage.warning('已保存，但自动重启失败，请手动重启应用')
    }
  }
}

/**
 * HTTPS 开关切换：保存后提示重启（网关协议绑定在启动时决定）。
 * @param v 是否启用 HTTPS
 */
async function onTlsChange(v: boolean) {
  await saveField('tls_enabled', v)
  await promptRestart(`已保存 HTTPS${v ? '启用' : '关闭'}设置，需重启应用后生效。现在重启吗？`)
}

// ===== HTTPS 证书配置 =====
// 粘贴/上传的证书与私钥内容
const certPem = ref('')
const keyPem = ref('')
// 自定义证书状态（auto/custom）
const tlsStatus = ref<TlsCustomStatus | null>(null)
// 证书来源选择（本地生成 auto / 自己域名的证书 custom）
const certMode = ref<'auto' | 'custom'>('auto')
const certSaving = ref(false)
const certClearing = ref(false)
// 已配置证书时默认隐藏上传区，点击「重新上传」展开
const showUpload = ref(false)
// 域名本地绑定检测结果
const domainCheck = ref<TlsDomainCheck | null>(null)
const domainChecking = ref(false)

/**
 * 加载自定义证书配置状态，并同步证书来源选择。
 */
async function loadTlsStatus() {
  try {
    tlsStatus.value = await getTlsCustom()
    certMode.value = tlsStatus.value.mode === 'custom' ? 'custom' : 'auto'
  } catch {
    /* 后端未就绪时保持空 */
  }
}

/**
 * 切换证书来源：切到「本地生成」时清除已保存的自定义证书并清空接入域名。
 */
async function onCertModeChange(v: 'auto' | 'custom') {
  if (v === 'custom') {
    certMode.value = 'custom'
    return
  }
  if (tlsStatus.value?.mode === 'custom') {
    await onClearCert()
    if (tlsStatus.value?.mode === 'custom') return // 清除失败，保持自定义模式
  }
  certMode.value = 'auto'
  // 本地生成证书的 SAN 不含自定义域名，接入域名一并清空
  if (form.tls_domain) {
    form.tls_domain = ''
    await saveField('tls_domain', '')
    domainCheck.value = null
  }
}

/**
 * 选择本地证书/私钥文件，读取内容填充到对应输入框。
 * @param target cert=证书 key=私钥
 */
function pickCertFile(target: 'cert' | 'key') {
  const input = document.createElement('input')
  input.type = 'file'
  input.accept = '.pem,.crt,.cer,.key,.txt'
  input.onchange = () => {
    const f = input.files?.[0]
    if (!f) return
    const reader = new FileReader()
    reader.onload = () => {
      const text = String(reader.result ?? '').trim()
      if (target === 'cert') certPem.value = text
      else keyPem.value = text
    }
    reader.readAsText(f)
  }
  input.click()
}

/**
 * 上传自定义证书：后端完整校验（可解析 + 私钥匹配）后复制到应用数据目录，
 * 成功后提示重启生效。
 */
async function onUploadCert() {
  if (!certPem.value.trim() || !keyPem.value.trim()) {
    ElMessage.warning('请先填写证书与私钥内容')
    return
  }
  certSaving.value = true
  try {
    tlsStatus.value = await uploadTlsCustom(certPem.value.trim(), keyPem.value.trim())
    certPem.value = ''
    keyPem.value = ''
    showUpload.value = false
    ElMessage.success('证书已保存')
    await promptRestart('自定义证书已保存，重启应用后生效。现在重启吗？')
  } catch (e) {
    const detail = (e as { response?: { data?: { error?: string } } })?.response?.data?.error
    ElMessage.error(detail ? `保存失败：${detail}` : '保存失败，请检查证书内容')
  } finally {
    certSaving.value = false
  }
}

/**
 * 清除自定义证书：删除应用数据目录内的副本，回退自动生成模式。
 */
async function onClearCert() {
  certClearing.value = true
  try {
    tlsStatus.value = await clearTlsCustom()
    certPem.value = ''
    keyPem.value = ''
    showUpload.value = false
    ElMessage.success('已清除自定义证书')
    await promptRestart('已清除自定义证书，重启后回退自动生成证书。现在重启吗？')
  } catch {
    ElMessage.error('清除失败')
  } finally {
    certClearing.value = false
  }
}

/**
 * 域名保存后自动触发本地绑定检测。
 */
async function onDomainSave() {
  await saveField('tls_domain', form.tls_domain)
  if (form.tls_domain.trim()) {
    await runDomainCheck()
  } else {
    domainCheck.value = null
  }
}

/**
 * 检测接入域名是否已绑定到本机（/etc/hosts 条目或系统解析指向 127.0.0.1）。
 */
async function runDomainCheck() {
  const d = form.tls_domain.trim()
  if (!d) {
    ElMessage.warning('请先填写接入域名')
    return
  }
  domainChecking.value = true
  try {
    domainCheck.value = await checkTlsDomain(d)
  } catch {
    ElMessage.error('检测失败，请稍后重试')
  } finally {
    domainChecking.value = false
  }
}

/**
 * 保存安全设置的单个字段。
 * @param key 字段名
 * @param value 字段值
 */
async function saveSecurity(key: string, value: unknown) {
  try {
    await updateSettings({ security: { [key]: value } })
  } catch {
    ElMessage.error('保存失败')
  }
}

/**
 * 生成 32 位十六进制随机 Token。
 */
function generateToken(): string {
  const bytes = new Uint8Array(16)
  crypto.getRandomValues(bytes)
  return Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('')
}

/**
 * 复制当前 Token 到剪贴板。
 */
async function copyToken() {
  if (!form.security.token) return
  try {
    await navigator.clipboard.writeText(form.security.token)
    ElMessage.success('Token 已复制到剪贴板')
  } catch {
    ElMessage.error('复制失败，请手动选择复制')
  }
}

/**
 * Token 鉴权开关变化回调。开启且尚无令牌时自动生成一个，
 * 避免出现「已开启鉴权但无令牌」的空窗状态。
 * @param v 开关状态
 */
async function onTokenAuthChange(v: boolean) {
  if (v && !form.security.token) {
    // 开启且无令牌：生成并连同开关状态一并保存
    const next = generateToken()
    form.security.token = next
    try {
      await updateSettings({ security: { tokenAuth: true, token: next } })
      ElMessage.success('已开启 Token 鉴权并自动生成访问令牌')
    } catch {
      ElMessage.error('保存失败')
    }
    return
  }
  await saveSecurity('tokenAuth', v)
}

/**
 * 重新生成 Token 并保存。
 */
async function regenerateToken() {
  const next = generateToken()
  form.security.token = next
  try {
    await updateSettings({ security: { token: next } })
    ElMessage.success('已重新生成 Token')
  } catch {
    ElMessage.error('生成失败')
  }
}

/**
 * 执行恢复出厂设置。
 */
async function doReset() {
  resetting.value = true
  try {
    await updateSettings({ general: { reset: true } })
    ElMessage.success('已恢复出厂设置')
    resetOpen.value = false
    await load()
  } catch {
    ElMessage.error('操作失败')
  } finally {
    resetting.value = false
  }
}

onMounted(() => {
  load()
  autoStart.init()
  void loadStorage()
})

watch(active, (v) => {
  if (v === 'security') void loadPermissions()
  if (v === 'advanced') void loadStorage()
})

// ── 存储维护（大表限额清理） ──

/** 存储占用与预算（高级设置页卡片） */
const storage = reactive<{ budgetMb: number; stats: StorageStats | null; logFileBytes: number; logMaxBytes: number }>({
  budgetMb: 200,
  stats: null,
  logFileBytes: 0,
  logMaxBytes: 5 * 1024 * 1024,
})
const storageLoading = ref(false)
const storageBusy = ref(false)
const logBusy = ref(false)

/** 字节数人类可读化 */
function fmtSize(bytes: number): string {
  if (bytes >= 1024 * 1024 * 1024) return `${(bytes / 1024 / 1024 / 1024).toFixed(2)} GB`
  if (bytes >= 1024 * 1024) return `${(bytes / 1024 / 1024).toFixed(1)} MB`
  if (bytes >= 1024) return `${(bytes / 1024).toFixed(0)} KB`
  return `${bytes} B`
}

/** 加载存储占用统计（静默失败，卡片显示占位） */
async function loadStorage() {
  storageLoading.value = true
  try {
    const r = await maintenanceApi.info()
    storage.budgetMb = r.budgetMb
    storage.stats = r.stats
    storage.logFileBytes = r.logFileBytes
    storage.logMaxBytes = r.logMaxBytes
  } catch {
    // 静默：老版本网关无此端点时卡片显示预算默认值
  } finally {
    storageLoading.value = false
  }
}

/** 立即清理：预览 → 确认 → 执行 */
async function runStorageCleanup() {
  storageBusy.value = true
  try {
    const preview = await maintenanceApi.cleanup(true)
    const r = preview.report
    if (r.expiredDeleted + r.compressedDeleted + r.callLogTrimmed + r.callLogDeleted === 0) {
      ElMessage.success(`存储占用在预算内（${fmtSize(r.beforeBytes)} / ${preview.budgetMb}MB），无需清理`)
      return
    }
    const parts: string[] = []
    if (r.expiredDeleted > 0) parts.push(`过期存档 ${r.expiredDeleted} 条`)
    if (r.compressedDeleted > 0) parts.push(`超预算存档 ${r.compressedDeleted} 条（从最旧开始）`)
    if (r.callLogTrimmed + r.callLogDeleted > 0) parts.push(`请求日志 ${r.callLogTrimmed + r.callLogDeleted} 行`)
    const proceed = await ElMessageBox.confirm(
      `将清理：${parts.join('、')}。清理后执行空间回收（VACUUM），用量统计不受影响。`,
      '立即清理存储',
      { type: 'warning', confirmButtonText: '清理', cancelButtonText: '取消' },
    ).then(() => true).catch(() => false)
    if (!proceed) return
    const done = await maintenanceApi.cleanup(false)
    const rr = done.report
    ElMessage.success(
      `清理完成：${fmtSize(rr.beforeBytes)} → ${fmtSize(rr.afterBytes)}（预算 ${done.budgetMb}MB）`,
    )
    await loadStorage()
  } catch (e: any) {
    const msg = e?.response?.data?.error || e?.message || '清理失败'
    ElMessage.error(`存储清理失败：${msg}`)
  } finally {
    storageBusy.value = false
  }
}

/** 清空运行日志：确认 → 执行 → 刷新统计 */
async function clearLog() {
  const proceed = await ElMessageBox.confirm(
    `将清空运行日志（当前 ${fmtSize(storage.logFileBytes)}），不影响数据库与其他数据。`,
    '清空运行日志',
    { type: 'warning', confirmButtonText: '清空', cancelButtonText: '取消' },
  ).then(() => true).catch(() => false)
  if (!proceed) return
  logBusy.value = true
  try {
    const r = await maintenanceApi.clearLog()
    ElMessage.success(`运行日志已清空（释放 ${fmtSize(r.beforeBytes)}）`)
    await loadStorage()
  } catch (e: any) {
    const msg = e?.response?.data?.error || e?.message || '清空失败'
    ElMessage.error(`清空运行日志失败：${msg}`)
  } finally {
    logBusy.value = false
  }
}
</script>
