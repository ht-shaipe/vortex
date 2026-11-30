<template>
  <div>
    <PageHeader :title="tab === 'aliases' ? '模型映射' : '路由配置'" :sub="tab === 'aliases' ? '配置虚拟模型名，按优先级故障转移到已接入的真实模型' : '命名回退链：把多个提供方/模型串成有序目标，客户端以 auto:名称 引用'">
      <template #actions>
        <template v-if="tab === 'aliases'">
          <button type="button" class="btn" :disabled="autoGenerating" @click="autoGroup">
            <el-icon :size="14" class="spin" v-if="autoGenerating"><Loading /></el-icon>
            <el-icon :size="14" v-else><MagicStick /></el-icon> 自动归纳
          </button>
          <button type="button" class="btn accent" @click="openCreate">
            <el-icon :size="14"><Plus /></el-icon> 新建映射
          </button>
        </template>
        <button v-else type="button" class="btn accent" @click="openProfileCreate">
          <el-icon :size="14"><Plus /></el-icon> 新建配置
        </button>
      </template>
    </PageHeader>

    <div class="tabs mb-[var(--gap-lg)]">
      <button type="button" class="tab" :class="{ active: tab === 'aliases' }" @click="tab = 'aliases'">模型映射</button>
      <button type="button" class="tab" :class="{ active: tab === 'profiles' }" @click="switchTab('profiles')">路由配置</button>
    </div>

    <template v-if="tab === 'aliases'">
    <!-- auto 路由策略选择 -->
    <div class="card mb-12px py-12px px-16px">
      <div class="flex items-center gap-16px flex-wrap">
        <div class="flex items-center gap-8px">
          <el-icon :size="14" class="text-ink-4"><Guide /></el-icon>
          <span class="text-13px font-medium text-ink-2">auto 路由策略</span>
        </div>
        <el-radio-group :model-value="autoRouteStrategy" @change="(v: string) => setAutoRouteStrategy(v as 'model-first' | 'provider-first')">
          <el-radio-button value="model-first">模型优先</el-radio-button>
          <el-radio-button value="provider-first">提供方优先</el-radio-button>
        </el-radio-group>
        <span class="text-12px text-ink-4 leading-[1.6]">
          {{ autoRouteStrategy === 'model-first' ? '按模型映射中的目标顺序依次尝试，同模型内按连接优先级选择提供方' : '按连接优先级遍历提供方，每个提供方内依次尝试其模型' }}
        </span>
      </div>
    </div>

    <div v-if="loading" class="text-center text-ink-4 py-40px">
      <el-icon class="spin" :size="18"><Loading /></el-icon>
    </div>

    <div v-else-if="aliases.length === 0" class="card nil-state py-60px">
      <el-icon :size="32" class="text-ink-5"><Connection /></el-icon>
      <p class="text-ink-3 mt-12px">尚未配置虚拟模型映射</p>
      <p class="text-12px text-ink-4 mt-4px">创建虚拟模型名后，客户端用该名称请求，网关按优先级依次尝试映射的真实模型</p>
    </div>

    <!-- 模型优先视图：按虚拟模型名分组，目标列表默认折叠 -->
    <div v-else-if="autoRouteStrategy === 'model-first'" class="aliases-list flex flex-col gap-12px" @dragstart.prevent>
      <!-- 所有目标均不可用（测试失败/禁用）的映射整卡隐藏，保留真实下标（拖拽与升降序仍按原数组操作） -->
      <template v-for="(a, idx) in aliases" :key="a.id">
      <div v-if="aliasVisible(a)" class="card group py-16px px-20px"
        :class="{
          'card-dragging': cardDrag && cardDrag.started && cardDrag.fromIdx === idx,
          'drop-before': cardDropIdx !== null && cardDropIdx === idx,
          'drop-after': cardDropIdx !== null && cardDropIdx === aliases.length && idx === aliases.length - 1,
        }">
        <div class="alias-head flex items-center justify-between">
          <div class="flex items-center gap-10px cursor-pointer select-none" @click="toggleAliasFold(a.id)">
            <el-icon :size="12" class="text-ink-4 shrink-0 transition-transform">
              <CaretBottom v-if="aliasExpanded.has(a.id)" /><CaretRight v-else />
            </el-icon>
            <span class="alias-name font-mono text-15px font-semibold">{{ a.alias }}</span>
            <span class="pill" :class="a.is_active ? 'ok' : 'neutral'">{{ a.is_active ? '启用' : '停用' }}</span>
            <span class="pill" :class="a.source === 'auto' ? 'info' : 'neutral'">{{ a.source === 'auto' ? '自动' : '手动' }}</span>
            <span class="text-12px text-ink-4" :title="`共 ${a.targets.length} 个目标`">{{ aliasProviderNames(a) }}</span>
          </div>
          <div class="flex items-center gap-8px">
            <span class="cursor-move text-ink-4 hover:text-ink-2 shrink-0 touch-action-none select-none" title="按住拖拽调整列表顺序"
              @pointerdown="onCardHandleDown($event, idx)"
              @pointermove="onCardHandleMove($event)"
              @pointerup="onCardHandleUp($event)"
              @pointercancel="onCardHandleCancel">
              <el-icon :size="14"><Rank /></el-icon>
            </span>
            <button class="btn sm ghost" :disabled="idx === 0" @click="moveAlias(idx, -1)" title="上移（列表顺序）">
              <el-icon :size="13"><ArrowUp /></el-icon>
            </button>
            <button class="btn sm ghost" :disabled="idx === aliases.length - 1" @click="moveAlias(idx, 1)" title="下移（列表顺序）">
              <el-icon :size="13"><ArrowDown /></el-icon>
            </button>
            <span class="pin-actions flex items-center gap-4px opacity-0 transition-opacity duration-150 group-hover:opacity-100">
              <button class="btn sm ghost" :disabled="idx === 0" @click="pinAlias(idx, 'top')" title="置顶（列表顺序）">
                <el-icon :size="13"><Top /></el-icon>
              </button>
              <button class="btn sm ghost" :disabled="idx === aliases.length - 1" @click="pinAlias(idx, 'bottom')" title="置底（列表顺序）">
                <el-icon :size="13"><Bottom /></el-icon>
              </button>
            </span>
            <el-switch :model-value="a.is_active" @change="(v: boolean) => toggleActive(a, v)" />
            <button class="btn sm" @click="openEdit(a)">
              <el-icon :size="13"><Edit /></el-icon> 编辑
            </button>
            <button class="btn sm ghost" @click="remove(a)">
              <el-icon :size="13"><Delete /></el-icon>
            </button>
          </div>
        </div>
        <div v-show="aliasExpanded.has(a.id)" class="alias-targets mt-12px">
          <!-- 测试失败/已禁用提供方的目标行隐藏，但保留真实下标（拖拽与升降序仍按原数组操作） -->
          <template v-for="(t, i) in a.targets" :key="i">
          <div v-if="targetVisible(t)"
            class="target-row flex items-center gap-8px py-4px text-13px cursor-move"
            :data-alias="a.id"
            :class="{
              'row-dragging': rowDrag && rowDrag.started && rowDrag.aliasId === a.id && rowDrag.fromIdx === i,
              'drop-before': rowDropIdx !== null && rowDrag?.aliasId === a.id && rowDropIdx === i,
              'drop-after': rowDropIdx !== null && rowDrag?.aliasId === a.id && rowDropIdx === a.targets.length && i === a.targets.length - 1,
            }"
            :title="`按顺序故障转移：第 ${i + 1} 优先（拖拽或 ↑↓ 调整）`"
            @pointerdown="onRowPointerDown($event, a, i)"
            @pointermove="onRowPointerMove($event, a)"
            @pointerup="onRowPointerUp($event, a)"
            @pointercancel="onRowPointerCancel">
            <span class="target-idx inline-flex items-center justify-center w-20px h-20px rounded-full bg-surface-3 text-ink-4 text-11px font-semibold shrink-0">{{ i + 1 }}</span>
            <span class="pill info font-mono">{{ t.provider }}</span>
            <span class="text-13px text-ink-2 font-mono">{{ t.model }}</span>
            <span v-if="t.connection_id" class="text-11px text-ink-4">· {{ connNameMap[t.connection_id] ?? t.connection_id.slice(0, 8) }}</span>
            <span v-if="a.targets.length > 1" class="ml-auto flex items-center gap-4px shrink-0">
              <button class="btn sm ghost" :disabled="i === 0" @click="moveTargetRow(a, i, -1)" title="提高优先级">
                <el-icon :size="12"><ArrowUp /></el-icon>
              </button>
              <button class="btn sm ghost" :disabled="i === a.targets.length - 1" @click="moveTargetRow(a, i, 1)" title="降低优先级">
                <el-icon :size="12"><ArrowDown /></el-icon>
              </button>
            </span>
          </div>
          </template>
        </div>
      </div>
      </template>
      <div v-if="hiddenAliasCount > 0" class="text-center text-12px text-ink-4 pt-2px">
        已隐藏 {{ hiddenAliasCount }} 个映射（所有目标均测试失败或已禁用）
      </div>
    </div>

    <!-- 提供方优先视图：按提供方分组，模型列表默认折叠 -->
    <div v-else class="provider-list flex flex-col gap-12px" @dragstart.prevent>
      <div v-for="(g, idx) in providerGroups" :key="g.key" class="card py-16px px-20px"
        :class="{
          'card-dragging': providerDrag && providerDrag.started && providerDrag.fromIdx === idx,
          'drop-before': providerDropIdx !== null && providerDropIdx === idx,
          'drop-after': providerDropIdx !== null && providerDropIdx === providerGroups.length && idx === providerGroups.length - 1,
        }">
        <div class="flex items-center justify-between">
          <div class="flex items-center gap-10px cursor-pointer select-none" @click="toggleProviderFold(g.key)">
            <el-icon :size="12" class="text-ink-4 shrink-0 transition-transform">
              <CaretBottom v-if="providerExpanded.has(g.key)" /><CaretRight v-else />
            </el-icon>
            <ProviderLogo :name="g.provider" :size="18" class="shrink-0" />
            <span class="font-mono text-15px font-semibold">{{ g.name }}</span>
            <span class="pill" :class="g.isActive ? 'ok' : 'neutral'">{{ g.isActive ? '启用' : '停用' }}</span>
            <span class="text-12px text-ink-4">{{ g.entries.length }} 个模型</span>
          </div>
          <div class="flex items-center gap-8px">
            <span class="cursor-move text-ink-4 hover:text-ink-2 shrink-0 touch-action-none select-none" title="按住拖拽调整优先级"
              @pointerdown="onProviderHandleDown($event, idx)"
              @pointermove="onProviderHandleMove($event)"
              @pointerup="onProviderHandleUp($event)"
              @pointercancel="onProviderHandleCancel">
              <el-icon :size="14"><Rank /></el-icon>
            </span>
            <button class="btn sm ghost" :disabled="idx === 0" @click="moveProviderGroup(idx, -1)" title="上移（提高优先级）">
              <el-icon :size="13"><ArrowUp /></el-icon>
            </button>
            <button class="btn sm ghost" :disabled="idx === providerGroups.length - 1" @click="moveProviderGroup(idx, 1)" title="下移（降低优先级）">
              <el-icon :size="13"><ArrowDown /></el-icon>
            </button>
            <el-switch :model-value="g.isActive" @change="() => toggleProviderActive(g)" />
          </div>
        </div>
        <div v-show="providerExpanded.has(g.key)" class="mt-12px">
          <div v-for="(e, i) in g.entries" :key="i" class="flex items-center gap-8px py-4px text-13px">
            <span class="pill" :class="e.is_active ? 'ok' : 'neutral'">{{ e.is_active ? '启用' : '停用' }}</span>
            <span class="pill" :class="e.source === 'auto' ? 'info' : 'neutral'">{{ e.source === 'auto' ? '自动' : '手动' }}</span>
            <span class="font-mono text-13px text-ink-2">{{ e.alias }}</span>
            <span class="text-ink-4">→</span>
            <span class="font-mono text-13px text-ink-2">{{ e.model }}</span>
            <span v-if="e.connection_id" class="text-11px text-ink-4">· {{ connNameMap[e.connection_id] ?? e.connection_id.slice(0, 8) }}</span>
          </div>
        </div>
      </div>
    </div>
    </template>

    <template v-else>
    <!-- 使用说明：解释 auto:名称 引用方式 -->
    <div class="card flex items-start gap-8px py-10px px-16px mb-12px text-12px text-ink-3 leading-[1.7]">
      <el-icon :size="13" class="shrink-0 mt-3px text-ink-4"><InfoFilled /></el-icon>
      <div>
        <b class="text-ink-2">使用方式：</b>创建配置后，客户端把请求的 <span class="mono">model</span> 字段填为
        <span class="mono text-ink-2">auto:配置名</span>（如 <span class="mono text-ink-2">auto:daily-driver</span>），
        网关会按目标列表顺序依次尝试：前一个失败或熔断时自动跳到下一个，直到成功。
      </div>
    </div>

    <div v-if="profilesLoading" class="text-center text-ink-4 py-40px">
      <el-icon class="spin" :size="18"><Loading /></el-icon>
    </div>

    <div v-else-if="profiles.length === 0" class="card nil-state py-60px">
      <el-icon :size="32" class="text-ink-5"><Connection /></el-icon>
      <p class="text-ink-3 mt-12px">还没有路由配置</p>
      <p class="text-12px text-ink-4 mt-4px">创建一条命名回退链，例如：主力模型 → 备用模型 → 免费模型，故障时自动降级</p>
    </div>

    <div v-else class="flex flex-col gap-12px">
      <div v-for="p in profiles" :key="p.id" class="card py-16px px-20px">
        <div class="profile-head flex items-center justify-between">
          <div class="flex items-center gap-10px flex-wrap">
            <span class="profile-name font-mono text-15px font-semibold">{{ p.name }}</span>
            <span class="pill" :class="p.isActive ? 'ok' : 'neutral'">{{ p.isActive ? '启用' : '停用' }}</span>
            <el-tooltip content="客户端引用方式：model 字段填 auto:配置名" placement="top">
              <span class="mono text-11.5px text-ink-4 bg-surface-2 py-2px px-8px rounded-4px cursor-help">auto:{{ p.name }}</span>
            </el-tooltip>
          </div>
          <div class="flex items-center gap-8px">
            <button class="btn sm ghost" @click="removeProfile(p)">
              <el-icon :size="13"><Delete /></el-icon>
            </button>
          </div>
        </div>
        <div v-if="p.description" class="text-13px text-ink-3 mt-8px">{{ p.description }}</div>
        <!-- 回退链可视化 -->
        <div class="flex items-center flex-wrap gap-6px mt-10px">
          <template v-for="(t, i) in p.targets" :key="i">
            <el-icon v-if="i > 0" :size="12" class="text-ink-5"><ArrowRight /></el-icon>
            <span class="chain-node inline-flex items-center gap-6px py-4px px-10px bg-surface-2 border border-solid border-line rounded-sm text-12px">
              <ProviderLogo :name="t.provider" :size="16" />
              <span class="mono text-ink-2">{{ t.provider }}/{{ t.model }}</span>
              <span v-if="t.connectionId && connNameMap[t.connectionId]" class="text-11px text-ink-4">· {{ connNameMap[t.connectionId] }}</span>
            </span>
          </template>
          <span v-if="p.targets.length === 0" class="text-12px text-ink-4">无目标</span>
        </div>
      </div>
    </div>
    </template>

    <!-- 编辑/创建弹窗 -->
    <el-dialog v-model="dialogOpen" :title="editing ? '编辑映射' : '新建映射'" width="600">
      <div class="dialog-body flex flex-col gap-16px">
        <div class="form-row flex flex-col gap-6px">
          <label class="text-13px font-medium text-ink-2">虚拟模型名</label>
          <el-input v-model="form.alias" placeholder="如 my-smart-model" class="font-mono" />
        </div>
        <div class="form-row flex flex-col gap-6px">
          <label class="text-13px font-medium text-ink-2">映射目标（按顺序故障转移）</label>
          <div v-if="modelOptions.length === 0" class="text-13px text-ink-4 py-8px">
            当前没有已接入的模型，请先在「提供商管理」中添加连接并配置模型
          </div>
          <div v-for="(t, i) in form.targets" :key="i" class="target-edit flex items-center gap-8px mb-8px flex-wrap">
            <span class="target-idx inline-flex items-center justify-center w-20px h-20px rounded-full bg-surface-3 text-ink-4 text-11px font-semibold shrink-0">{{ i + 1 }}</span>
            <el-select
              v-model="t._selected"
              placeholder="选择已接入的模型"
              style="flex: 1"
              filterable
              @change="(v: string) => onTargetSelect(t, v)"
            >
              <el-option
                v-for="opt in modelOptions"
                :key="opt.key"
                :label="opt.label"
                :value="opt.key"
              />
            </el-select>
            <button class="btn sm" @click="moveTarget(i, -1)" :disabled="i === 0">
              <el-icon :size="12"><ArrowUp /></el-icon>
            </button>
            <button class="btn sm" @click="moveTarget(i, 1)" :disabled="i === form.targets.length - 1">
              <el-icon :size="12"><ArrowDown /></el-icon>
            </button>
            <button class="btn sm ghost" @click="form.targets.splice(i, 1)" :disabled="form.targets.length <= 1">
              <el-icon :size="12"><Delete /></el-icon>
            </button>
          </div>
          <button class="btn sm accent" @click="addTarget">
            <el-icon :size="12"><Plus /></el-icon> 添加目标
          </button>
        </div>
        <div class="form-row flex flex-col gap-6px">
          <el-switch v-model="form.is_active" />
          <span class="ml-8px text-13px text-ink-3">启用</span>
        </div>
      </div>
      <template #footer>
        <button class="btn" @click="dialogOpen = false">取消</button>
        <button class="btn accent" @click="save">{{ editing ? '保存' : '创建' }}</button>
      </template>
    </el-dialog>

    <el-dialog v-model="profileDialogOpen" title="新建路由配置" width="600">
      <div class="dialog-body flex flex-col gap-16px">
        <div class="form-row flex flex-col gap-6px">
          <label class="text-13px font-medium text-ink-2">名称</label>
          <el-input v-model="profileForm.name" placeholder="如 my-routing-profile" class="font-mono" />
        </div>
        <div class="form-row flex flex-col gap-6px">
          <label class="text-13px font-medium text-ink-2">描述</label>
          <el-input v-model="profileForm.description" placeholder="可选" />
        </div>
        <div class="form-row flex flex-col gap-6px">
          <label class="text-13px font-medium text-ink-2">路由目标</label>
          <div v-if="modelOptions.length === 0" class="text-13px text-ink-4 py-8px">
            当前没有已接入的模型，请先在「提供商管理」中添加连接并配置模型
          </div>
          <div v-for="(t, i) in profileForm.targets" :key="i" class="target-edit flex items-center gap-8px mb-8px flex-wrap">
            <span class="target-idx inline-flex items-center justify-center w-20px h-20px rounded-full bg-surface-3 text-ink-4 text-11px font-semibold shrink-0">{{ i + 1 }}</span>
            <el-select
              v-model="t._selected"
              placeholder="选择已接入的模型"
              style="flex: 1"
              filterable
              @change="(v: string) => onProfileTargetSelect(t, v)"
            >
              <el-option
                v-for="opt in modelOptions"
                :key="opt.key"
                :label="opt.label"
                :value="opt.key"
              />
            </el-select>
            <button class="btn sm" @click="moveProfileTarget(i, -1)" :disabled="i === 0">
              <el-icon :size="12"><ArrowUp /></el-icon>
            </button>
            <button class="btn sm" @click="moveProfileTarget(i, 1)" :disabled="i === profileForm.targets.length - 1">
              <el-icon :size="12"><ArrowDown /></el-icon>
            </button>
            <button class="btn sm ghost" @click="profileForm.targets.splice(i, 1)" :disabled="profileForm.targets.length <= 1">
              <el-icon :size="12"><Delete /></el-icon>
            </button>
          </div>
          <button class="btn sm accent" @click="addProfileTarget">
            <el-icon :size="12"><Plus /></el-icon> 添加目标
          </button>
        </div>
        <div class="form-row flex flex-col gap-6px">
          <el-switch v-model="profileForm.isActive" />
          <span class="ml-8px text-13px text-ink-3">启用</span>
        </div>
      </div>
      <template #footer>
        <button class="btn" @click="profileDialogOpen = false">取消</button>
        <button class="btn accent" @click="saveProfile">创建</button>
      </template>
    </el-dialog>
  </div>
</template>

<script setup lang="ts">
/**
 * 模型映射页面。
 * 管理虚拟模型别名，配置到真实模型的映射关系与故障转移优先级。
 */
import { ref, reactive, computed, onMounted } from 'vue'
import { ElMessage, ElMessageBox } from 'element-plus'
import { Plus, Edit, Delete, Loading, Connection, ArrowUp, ArrowDown, ArrowRight, InfoFilled, MagicStick, Guide, Rank, CaretBottom, CaretRight, Top, Bottom } from '@element-plus/icons-vue'
import PageHeader from '@/components/ui/PageHeader.vue'
import ProviderLogo from '@/components/ui/ProviderLogo.vue'
import { listAliases, createAlias, updateAlias, deleteAlias, autoGenerate, reorderAliases, type ModelAlias, type ModelAliasTarget } from '@/api/modelAliases'
import { listProviders, updateProvider, type ProviderConnection } from '@/api/providers'
import { routingProfilesApi, type RoutingProfile, type ProfileTarget } from '@/api/routingProfiles'
import { getSettings, updateSettings } from '@/api/settings'

/** 可选模型项：一个连接下的一个具体模型。 */
interface ModelOption {
  key: string
  label: string
  provider: string
  model: string
  connection_id: string
}

/** 表单中的目标行，带选中状态。 */
interface FormTarget extends ModelAliasTarget {
  _selected: string
}

interface ProfileFormTarget extends ProfileTarget {
  _selected: string
}

const loading = ref(true)
const aliases = ref<ModelAlias[]>([])
const dialogOpen = ref(false)
const editing = ref<string | null>(null)
const modelOptions = ref<ModelOption[]>([])
const connNameMap = ref<Record<string, string>>({})
const connections = ref<ProviderConnection[]>([])
const autoGenerating = ref(false)
const tab = ref<'aliases' | 'profiles'>('aliases')
const autoRouteStrategy = ref<'model-first' | 'provider-first'>('provider-first')

// ── 折叠/展开状态（默认全部折叠）──
const aliasExpanded = ref(new Set<string>())
const providerExpanded = ref(new Set<string>())

function toggleAliasFold(id: string) {
  const s = new Set(aliasExpanded.value)
  s.has(id) ? s.delete(id) : s.add(id)
  aliasExpanded.value = s
}
function toggleProviderFold(provider: string) {
  const s = new Set(providerExpanded.value)
  s.has(provider) ? s.delete(provider) : s.add(provider)
  providerExpanded.value = s
}

// ── 提供方优先视图：按提供方分组 ──
interface ProviderGroupEntry {
  aliasId: string
  alias: string
  model: string
  connection_id?: string
  is_active: boolean
  source: string
}

/** 从 axios 错误中提取后端错误详情（error.response.data.error 或 message）。 */
function apiErrMsg(e: unknown): string {
  const anyErr = e as { response?: { data?: { error?: string } }; message?: string }
  return anyErr?.response?.data?.error || anyErr?.message || '未知错误'
}

/** 判断连接是否测试失败（failed / error / invalid 均视为失败）。 */
function isConnFailed(c: ProviderConnection): boolean {
  return ['failed', 'error', 'invalid'].includes((c.testStatus || '').toLowerCase())
}

/**
 * 判断连接是否可参与模型映射展示与选择：
 * 已禁用（isActive=false）或测试失败的连接，其模型不显示在模型映射中，
 * 也不可作为新建映射/配置的目标选项（与路由引擎的候选过滤保持同一语义）。
 */
function connUsable(c: ProviderConnection): boolean {
  return c.isActive && !isConnFailed(c)
}

/** 按目标查其连接；目标未绑定 connection_id 或连接已删除时返回 undefined。 */
function targetConn(t: { connection_id?: string }): ProviderConnection | undefined {
  return t.connection_id ? connections.value.find((c) => c.id === t.connection_id) : undefined
}

/** 目标是否可展示：未绑定连接的目标保持显示，绑定的连接不可用则隐藏。 */
function targetVisible(t: { connection_id?: string }): boolean {
  const conn = targetConn(t)
  return conn ? connUsable(conn) : true
}

/** 别名整卡是否可展示：所有目标均绑定不可用连接时隐藏整卡；无目标或存在任一可展示目标时保持显示。 */
function aliasVisible(a: ModelAlias): boolean {
  return a.targets.length === 0 || a.targets.some((t) => targetVisible(t))
}

/** 因所有目标不可用而被整卡隐藏的映射数量，用于列表底部提示。 */
const hiddenAliasCount = computed(() => aliases.value.filter((a) => !aliasVisible(a)).length)

/** 别名目标对应的供应商/连接名（去重，连接名优先），用 " · " 连接；隐藏不可用目标。 */
function aliasProviderNames(a: ModelAlias): string {
  const seen = new Set<string>()
  for (const t of a.targets) {
    if (!targetVisible(t)) continue
    seen.add((t.connection_id && connNameMap.value[t.connection_id]) || t.provider)
  }
  return [...seen].join(' · ')
}

const providerGroups = computed(() => {
  const map = new Map<string, { name: string; provider: string; connectionId?: string; priority: number; isActive: boolean; entries: ProviderGroupEntry[] }>()
  for (const a of aliases.value) {
    for (const t of a.targets) {
      // 测试失败或已禁用的提供方：模型不显示在模型映射中
      if (!targetVisible(t)) continue
      const key = t.connection_id || t.provider
      const conn = targetConn(t)
      const name = conn?.name ?? t.provider
      const priority = conn?.priority ?? 0
      const isActive = conn?.isActive ?? true
      if (!map.has(key)) map.set(key, { name, provider: t.provider, connectionId: t.connection_id, priority, isActive, entries: [] })
      map.get(key)!.entries.push({
        aliasId: a.id,
        alias: a.alias,
        model: t.model,
        connection_id: t.connection_id,
        is_active: a.is_active,
        source: a.source,
      })
    }
  }
  return [...map.entries()]
    .map(([key, val]) => ({ key, ...val }))
    .sort((a, b) => b.priority - a.priority)
})


// ── 排序：↑↓ 按钮 + pointer 拖拽（不依赖 HTML5 DnD：WKWebView 对其支持不完整）──

const DRAG_THRESHOLD = 5

/** 卡片上移/下移（按钮）。 */
function moveAlias(idx: number, dir: number) {
  void persistMoveAlias(idx, idx + dir)
}

/** 置顶 / 置底（列表顺序）。 */
function pinAlias(idx: number, where: 'top' | 'bottom') {
  const to = where === 'top' ? 0 : aliases.value.length - 1
  void persistMoveAlias(idx, to)
}

/** 目标行上移/下移（按钮）。 */
function moveTargetRow(a: ModelAlias, i: number, dir: number) {
  void persistMoveTarget(a, i, i + dir)
}

/** 持久化卡片顺序：from → to。 */
async function persistMoveAlias(from: number, to: number) {
  if (to < 0 || to >= aliases.value.length || from === to) return
  const arr = [...aliases.value]
  const [moved] = arr.splice(from, 1)
  arr.splice(to, 0, moved)
  aliases.value = arr
  try {
    const orders = arr.map((a, i) => ({ id: a.id, sort_order: arr.length - i }))
    await reorderAliases(orders)
  } catch (e) {
    ElMessage.error(`排序失败：${apiErrMsg(e)}`)
    await load()
  }
}

/** 持久化目标行顺序（故障转移优先级）：from → to。 */
async function persistMoveTarget(a: ModelAlias, from: number, to: number) {
  if (to < 0 || to >= a.targets.length || from === to) return
  const targets = [...a.targets]
  const [moved] = targets.splice(from, 1)
  targets.splice(to, 0, moved)
  a.targets = targets
  try {
    const updated = await updateAlias(a.id, { targets })
    a.targets = updated.targets
  } catch (e) {
    ElMessage.error(`保存优先级失败：${apiErrMsg(e)}`)
    await load()
  }
}

/** 按指针 y 坐标计算插入位置（0..rects.length，表示插到该行之前，长度表示末尾）。 */
function calcDropIdx(rects: { top: number; height: number }[], y: number): number {
  for (let i = 0; i < rects.length; i++) {
    if (y < rects[i].top + rects[i].height / 2) return i
  }
  return rects.length
}

/** 同一别名卡片下的所有目标行元素。 */
function rowElsOf(aliasId: string): HTMLElement[] {
  return [...document.querySelectorAll<HTMLElement>(`.target-row[data-alias="${aliasId}"]`)]
}

/** 克隆被拖行做跟随指针的幽灵。 */
function makeRowGhost(from: HTMLElement): HTMLElement {
  const g = from.cloneNode(true) as HTMLElement
  g.classList.remove('row-dragging', 'drop-before', 'drop-after')
  const r = from.getBoundingClientRect()
  Object.assign(g.style, {
    position: 'fixed',
    left: `${r.left}px`,
    top: `${r.top}px`,
    width: `${r.width}px`,
    margin: '0',
    zIndex: '9999',
    pointerEvents: 'none',
    opacity: '0.9',
    background: 'var(--surface-2)',
    borderRadius: '8px',
    boxShadow: '0 8px 24px rgba(0, 0, 0, 0.4)',
  })
  document.body.appendChild(g)
  return g
}

/** 卡片拖拽幽灵条（不克隆整卡，视觉更轻）。 */
function makeBarGhost(label: string): HTMLElement {
  const g = document.createElement('div')
  g.textContent = label
  Object.assign(g.style, {
    position: 'fixed',
    left: '50%',
    transform: 'translateX(-50%)',
    padding: '5px 14px',
    background: 'var(--surface-2)',
    border: '1px solid var(--accent)',
    borderRadius: '6px',
    fontSize: '12.5px',
    whiteSpace: 'nowrap',
    zIndex: '9999',
    pointerEvents: 'none',
    opacity: '0.95',
    boxShadow: '0 8px 24px rgba(0, 0, 0, 0.4)',
  })
  document.body.appendChild(g)
  return g
}

// ── 目标行拖拽：调整故障转移优先级 ──

const rowDrag = ref<{
  aliasId: string
  fromIdx: number
  ghost: HTMLElement | null
  startY: number
  started: boolean
  pointerId: number
} | null>(null)
/** 插入指示：插到该索引的行之前（等于目标数时表示末尾）。 */
const rowDropIdx = ref<number | null>(null)

/**
 * 目标行拖拽按下：只记录起点，移动超过阈值后才进入拖拽态，
 * 避免普通点击被误判为拖动。
 */
function onRowPointerDown(e: PointerEvent, a: ModelAlias, i: number) {
  if (e.button !== 0) return
  if ((e.target as HTMLElement).closest('button')) return // 按钮区域留给点击
  rowDrag.value = { aliasId: a.id, fromIdx: i, ghost: null, startY: e.clientY, started: false, pointerId: e.pointerId }
  try {
    ;(e.currentTarget as HTMLElement).setPointerCapture(e.pointerId)
  } catch {
    /* ignore */
  }
}

/** 目标行拖拽移动：首次越过阈值时创建幽灵行，并持续计算插入指示位置。 */
function onRowPointerMove(e: PointerEvent, a: ModelAlias) {
  const st = rowDrag.value
  if (!st || st.aliasId !== a.id || e.pointerId !== st.pointerId) return
  if (!st.started) {
    if (Math.abs(e.clientY - st.startY) < DRAG_THRESHOLD) return
    st.started = true
    document.body.style.userSelect = 'none'
    document.body.style.cursor = 'move'
    const rows = rowElsOf(a.id)
    st.ghost = makeRowGhost(rows[st.fromIdx] ?? (e.currentTarget as HTMLElement))
  }
  if (st.ghost) st.ghost.style.transform = `translateY(${e.clientY - st.startY}px)`
  rowDropIdx.value = calcDropIdx(
    rowElsOf(a.id).map((r) => r.getBoundingClientRect()),
    e.clientY,
  )
}

/**
 * 目标行拖拽释放：把「插入位置」换算成目标下标后持久化。
 * 向下拖动时插入位置比原下标多 1，需要减回去。
 */
async function onRowPointerUp(e: PointerEvent, a: ModelAlias) {
  const st = rowDrag.value
  if (!st || e.pointerId !== st.pointerId) return
  const dropIdx = rowDropIdx.value
  const started = st.started
  const fromIdx = st.fromIdx
  cleanupRowDrag()
  if (!started || dropIdx === null || dropIdx === fromIdx) return
  const to = dropIdx > fromIdx ? dropIdx - 1 : dropIdx
  await persistMoveTarget(a, fromIdx, to)
}

/** 清理目标行拖拽产生的幽灵节点与全局光标/选区样式。 */
function cleanupRowDrag() {
  rowDrag.value?.ghost?.remove()
  document.body.style.userSelect = ''
  document.body.style.cursor = ''
  rowDrag.value = null
  rowDropIdx.value = null
}

/** 目标行拖拽被系统取消（如指针丢失）时清理状态。 */
function onRowPointerCancel() {
  cleanupRowDrag()
}

// ── 卡片拖拽（按住手柄）：调整列表顺序 ──

const cardDrag = ref<{ fromIdx: number; ghost: HTMLElement | null; startY: number; started: boolean; pointerId: number } | null>(null)
const cardDropIdx = ref<number | null>(null)

/** 当前别名卡片列表的 DOM 元素（顺序即展示顺序）。 */
function cardEls(): HTMLElement[] {
  return [...document.querySelectorAll<HTMLElement>('.aliases-list > .card')]
}

/** 卡片拖拽按下：记录起点并捕获指针，超过阈值后才开始拖动。 */
function onCardHandleDown(e: PointerEvent, idx: number) {
  if (e.button !== 0) return
  cardDrag.value = { fromIdx: idx, ghost: null, startY: e.clientY, started: false, pointerId: e.pointerId }
  try {
    ;(e.currentTarget as HTMLElement).setPointerCapture(e.pointerId)
  } catch {
    /* ignore */
  }
}

/** 卡片拖拽移动：创建轻量幽灵条并计算插入位置。 */
function onCardHandleMove(e: PointerEvent) {
  const st = cardDrag.value
  if (!st || e.pointerId !== st.pointerId) return
  if (!st.started) {
    if (Math.abs(e.clientY - st.startY) < DRAG_THRESHOLD) return
    st.started = true
    document.body.style.userSelect = 'none'
    document.body.style.cursor = 'move'
    const cards = cardEls()
    st.ghost = makeBarGhost(cards[st.fromIdx]?.querySelector('.alias-name')?.textContent ?? '移动映射')
  }
  if (st.ghost) st.ghost.style.top = `${e.clientY - 16}px`
  cardDropIdx.value = calcDropIdx(
    cardEls().map((c) => c.getBoundingClientRect()),
    e.clientY,
  )
}

/** 卡片拖拽释放：换算目标下标并持久化别名顺序。 */
async function onCardHandleUp(e: PointerEvent) {
  const st = cardDrag.value
  if (!st || e.pointerId !== st.pointerId) return
  const dropIdx = cardDropIdx.value
  const started = st.started
  const fromIdx = st.fromIdx
  cleanupCardDrag()
  if (!started || dropIdx === null || dropIdx === fromIdx) return
  const to = dropIdx > fromIdx ? dropIdx - 1 : dropIdx
  await persistMoveAlias(fromIdx, to)
}

/** 清理卡片拖拽的幽灵节点与全局样式。 */
function cleanupCardDrag() {
  cardDrag.value?.ghost?.remove()
  document.body.style.userSelect = ''
  document.body.style.cursor = ''
  cardDrag.value = null
  cardDropIdx.value = null
}

/** 卡片拖拽被系统取消时清理状态。 */
function onCardHandleCancel() {
  cleanupCardDrag()
}

// ── 提供方优先视图：连接优先级操作 ──

/** 切换连接启停。 */
async function toggleProviderActive(g: { connectionId?: string; isActive: boolean }) {
  if (!g.connectionId) return
  try {
    await updateProvider(g.connectionId, { isActive: !g.isActive })
    await Promise.all([loadModelOptions(), load(true)])
  } catch (e) {
    ElMessage.error(`切换失败：${apiErrMsg(e)}`)
  }
}

/** 持久化提供方顺序：from → to。 */
async function persistProviderMove(from: number, to: number) {
  const groups = providerGroups.value
  if (to < 0 || to >= groups.length || from === to) return
  const arr = [...groups]
  const [moved] = arr.splice(from, 1)
  arr.splice(to, 0, moved)
  try {
    for (let i = 0; i < arr.length; i++) {
      const g = arr[i]
      if (g.connectionId) {
        await updateProvider(g.connectionId, { priority: arr.length - i })
      }
    }
    // 连接更新会触发模型自动归纳（targets 可能变化），一并静默刷新别名
    await Promise.all([loadModelOptions(), load(true)])
  } catch (e) {
    ElMessage.error(`调整优先级失败：${apiErrMsg(e)}`)
    await Promise.all([loadModelOptions(), load(true)])
  }
}

/** 提供方卡片上移/下移（按钮）。 */
function moveProviderGroup(idx: number, dir: number) {
  void persistProviderMove(idx, idx + dir)
}

// ── 提供方卡片拖拽 ──

const providerDrag = ref<{ fromIdx: number; ghost: HTMLElement | null; startY: number; started: boolean; pointerId: number } | null>(null)
const providerDropIdx = ref<number | null>(null)

/** 提供方优先视图下的卡片元素（顺序即展示顺序）。 */
function providerCardEls(): HTMLElement[] {
  return [...document.querySelectorAll<HTMLElement>('.provider-list > .card')]
}

/** 提供方卡片拖拽按下：记录起点并捕获指针。 */
function onProviderHandleDown(e: PointerEvent, idx: number) {
  if (e.button !== 0) return
  providerDrag.value = { fromIdx: idx, ghost: null, startY: e.clientY, started: false, pointerId: e.pointerId }
  try {
    ;(e.currentTarget as HTMLElement).setPointerCapture(e.pointerId)
  } catch {
    /* ignore */
  }
}

/** 提供方卡片拖拽移动：创建幽灵条并计算插入位置。 */
function onProviderHandleMove(e: PointerEvent) {
  const st = providerDrag.value
  if (!st || e.pointerId !== st.pointerId) return
  if (!st.started) {
    if (Math.abs(e.clientY - st.startY) < DRAG_THRESHOLD) return
    st.started = true
    document.body.style.userSelect = 'none'
    document.body.style.cursor = 'move'
    const cards = providerCardEls()
    st.ghost = makeBarGhost(cards[st.fromIdx]?.querySelector('.font-semibold')?.textContent ?? '移动提供方')
  }
  if (st.ghost) st.ghost.style.top = `${e.clientY - 16}px`
  providerDropIdx.value = calcDropIdx(
    providerCardEls().map((c) => c.getBoundingClientRect()),
    e.clientY,
  )
}

/** 提供方卡片拖拽释放：换算目标下标并持久化连接优先级。 */
async function onProviderHandleUp(e: PointerEvent) {
  const st = providerDrag.value
  if (!st || e.pointerId !== st.pointerId) return
  const dropIdx = providerDropIdx.value
  const started = st.started
  const fromIdx = st.fromIdx
  cleanupProviderDrag()
  if (!started || dropIdx === null || dropIdx === fromIdx) return
  const to = dropIdx > fromIdx ? dropIdx - 1 : dropIdx
  await persistProviderMove(fromIdx, to)
}

/** 清理提供方卡片拖拽的幽灵节点与全局样式。 */
function cleanupProviderDrag() {
  providerDrag.value?.ghost?.remove()
  document.body.style.userSelect = ''
  document.body.style.cursor = ''
  providerDrag.value = null
  providerDropIdx.value = null
}

/** 提供方卡片拖拽被系统取消时清理状态。 */
function onProviderHandleCancel() {
  cleanupProviderDrag()
}
const profiles = ref<RoutingProfile[]>([])
const profilesLoading = ref(false)
const profileDialogOpen = ref(false)

const form = reactive({
  alias: '',
  targets: [] as FormTarget[],
  is_active: true,
})

const profileForm = reactive({
  name: '',
  description: '',
  targets: [] as ProfileFormTarget[],
  isActive: true,
})

/** 加载别名列表。 */
/**
 * 加载别名列表。
 * @param silent - 静默模式：不切换 loading 标志（拖拽/开关后的后台刷新，
 * 避免整个列表被 spinner 顶替造成闪烁）
 */
async function load(silent = false) {
  if (silent) {
    try {
      aliases.value = await listAliases()
    } catch {
      /* ignore */
    }
    return
  }
  loading.value = true
  try {
    aliases.value = await listAliases()
  } catch {
    /* ignore */
  } finally {
    loading.value = false
  }
}

/** 加载所有已接入的模型，构建选项列表。 */
async function loadModelOptions() {
  try {
    const data = await listProviders()
    connections.value = data.connections ?? []
    const opts: ModelOption[] = []
    const nameMap: Record<string, string> = {}
    for (const c of connections.value) {
      nameMap[c.id] = c.name
      // 测试失败或已禁用的连接：模型不进入映射/配置的目标选项
      if (!connUsable(c)) continue
      for (const m of c.models ?? []) {
        const label = `${c.name} · ${m.name || m.id}`
        opts.push({
          key: `${c.id}::${m.id}`,
          label,
          provider: c.provider,
          model: m.id,
          connection_id: c.id,
        })
      }
    }
    modelOptions.value = opts
    connNameMap.value = nameMap
  } catch {
    /* ignore */
  }
}

/** 根据 provider + model + connection_id 查找选项 key。 */
function findOptionKey(t: ModelAliasTarget): string {
  if (t.connection_id) return `${t.connection_id}::${t.model}`
  const opt = modelOptions.value.find((o) => o.provider === t.provider && o.model === t.model)
  return opt?.key ?? ''
}

/** 目标选择回调：从选项 key 填充 provider/model/connection_id。 */
function onTargetSelect(t: FormTarget, key: string) {
  const opt = modelOptions.value.find((o) => o.key === key)
  if (opt) {
    t.provider = opt.provider
    t.model = opt.model
    t.connection_id = opt.connection_id
  }
}

/** 打开创建弹窗。 */
function openCreate() {
  editing.value = null
  form.alias = ''
  form.targets = [{ provider: '', model: '', _selected: '' }]
  form.is_active = true
  dialogOpen.value = true
}

/** 打开编辑弹窗。 */
function openEdit(a: ModelAlias) {
  editing.value = a.id
  form.alias = a.alias
  form.targets = a.targets.map((t) => ({ ...t, _selected: findOptionKey(t) }))
  form.is_active = a.is_active
  dialogOpen.value = true
}

/** 添加映射目标。 */
function addTarget() {
  form.targets.push({ provider: '', model: '', _selected: '' })
}

/** 移动目标顺序。 */
function moveTarget(i: number, dir: number) {
  const j = i + dir
  if (j < 0 || j >= form.targets.length) return
  const tmp = form.targets[i]
  form.targets[i] = form.targets[j]
  form.targets[j] = tmp
}

/** 保存（创建或更新）。 */
async function save() {
  if (!form.alias.trim()) {
    ElMessage.warning('请输入虚拟模型名')
    return
  }
  if (form.targets.length === 0 || form.targets.some((t) => !t.provider || !t.model)) {
    ElMessage.warning('请为每个目标选择一个已接入的模型')
    return
  }
  const payload = form.targets.map(({ _selected, ...rest }) => rest)
  try {
    if (editing.value) {
      await updateAlias(editing.value, {
        alias: form.alias,
        targets: payload,
        is_active: form.is_active,
      })
      ElMessage.success('已保存')
    } else {
      await createAlias({
        alias: form.alias,
        targets: payload,
        is_active: form.is_active,
      })
      ElMessage.success('已创建')
    }
    dialogOpen.value = false
    await load()
  } catch {
    ElMessage.error('操作失败')
  }
}

/** 切换启用状态。 */
async function toggleActive(a: ModelAlias, v: boolean) {
  try {
    await updateAlias(a.id, { is_active: v })
    a.is_active = v
  } catch {
    ElMessage.error('操作失败')
  }
}

/** 删除别名。 */
async function remove(a: ModelAlias) {
  try {
    await ElMessageBox.confirm(`确定删除映射「${a.alias}」？`, '删除确认', { type: 'warning' })
    await deleteAlias(a.id)
    ElMessage.success('已删除')
    await load()
  } catch {
    /* cancelled */
  }
}

/** 自动归纳：按模型家族分组生成虚拟别名。 */
async function autoGroup() {
  autoGenerating.value = true
  try {
    const res = await autoGenerate()
    ElMessage.success(`已归纳 ${res.total} 个虚拟模型名`)
    await load()
  } catch {
    ElMessage.error('自动归纳失败')
  } finally {
    autoGenerating.value = false
  }
}

async function loadProfiles() {
  profilesLoading.value = true
  try {
    profiles.value = await routingProfilesApi.list()
  } catch {
    /* ignore */
  } finally {
    profilesLoading.value = false
  }
}

function switchTab(t: 'aliases' | 'profiles') {
  tab.value = t
  if (t === 'profiles' && profiles.value.length === 0 && !profilesLoading.value) {
    loadProfiles()
  }
}

function onProfileTargetSelect(t: ProfileFormTarget, key: string) {
  const opt = modelOptions.value.find((o) => o.key === key)
  if (opt) {
    t.provider = opt.provider
    t.model = opt.model
    t.connectionId = opt.connection_id
  }
}

function openProfileCreate() {
  profileForm.name = ''
  profileForm.description = ''
  profileForm.targets = [{ provider: '', model: '', _selected: '' }]
  profileForm.isActive = true
  profileDialogOpen.value = true
}

function addProfileTarget() {
  profileForm.targets.push({ provider: '', model: '', _selected: '' })
}

function moveProfileTarget(i: number, dir: number) {
  const j = i + dir
  if (j < 0 || j >= profileForm.targets.length) return
  const tmp = profileForm.targets[i]
  profileForm.targets[i] = profileForm.targets[j]
  profileForm.targets[j] = tmp
}

async function saveProfile() {
  if (!profileForm.name.trim()) {
    ElMessage.warning('请输入名称')
    return
  }
  if (profileForm.targets.length === 0 || profileForm.targets.some((t) => !t.provider || !t.model)) {
    ElMessage.warning('请为每个目标选择一个已接入的模型')
    return
  }
  const payload = profileForm.targets.map(({ _selected, ...rest }) => rest)
  try {
    await routingProfilesApi.create({
      name: profileForm.name,
      description: profileForm.description || undefined,
      targets: payload,
      isActive: profileForm.isActive,
    })
    ElMessage.success('已创建')
    profileDialogOpen.value = false
    await loadProfiles()
  } catch {
    ElMessage.error('操作失败')
  }
}

async function removeProfile(p: RoutingProfile) {
  try {
    await ElMessageBox.confirm(`确定删除路由配置「${p.name}」？`, '删除确认', { type: 'warning' })
    await routingProfilesApi.delete(p.id)
    ElMessage.success('已删除')
    await loadProfiles()
  } catch {
    /* cancelled */
  }
}

/** 加载 auto 路由策略设置。 */
async function loadAutoRouteStrategy() {
  try {
    const s = await getSettings()
    const v = s.general?.autoRouteStrategy
    if (v === 'model-first' || v === 'provider-first') {
      autoRouteStrategy.value = v
    }
  } catch {
    /* ignore */
  }
}

/** 切换 auto 路由策略并保存。 */
async function setAutoRouteStrategy(v: 'model-first' | 'provider-first') {
  if (autoRouteStrategy.value === v) return
  autoRouteStrategy.value = v
  try {
    await updateSettings({ general: { autoRouteStrategy: v } })
  } catch {
    /* ignore */
  }
}

onMounted(() => {
  load()
  loadModelOptions()
  loadAutoRouteStrategy()
})
</script>

<style scoped>
/* 回退链节点：提供方/模型不换行展示 */
.chain-node {
  white-space: nowrap;
}
/* 拖拽中：原行/原卡半透明（由指针拖拽逻辑驱动） */
.row-dragging {
  opacity: 0.35;
}
.card-dragging {
  opacity: 0.4;
}
/* 插入位置指示线 */
.drop-before {
  position: relative;
}
.drop-before::before {
  content: '';
  position: absolute;
  left: 0;
  right: 0;
  top: -5px;
  height: 2px;
  background: var(--accent);
  border-radius: 1px;
  z-index: 1;
}
.drop-after {
  position: relative;
}
.drop-after::after {
  content: '';
  position: absolute;
  left: 0;
  right: 0;
  bottom: -5px;
  height: 2px;
  background: var(--accent);
  border-radius: 1px;
  z-index: 1;
}
</style>
