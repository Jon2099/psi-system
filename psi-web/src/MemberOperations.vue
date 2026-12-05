<script setup lang="ts">
import type { ScopedRead, Write } from './api'
import type { Item, Page } from './types'
import { computed, nextTick, onMounted, onUnmounted, ref, shallowRef } from 'vue'
import { ApiError } from './api'
import { adminError, isAdminDenied, isWriteUncertain, useAdminDirectory, uuidPattern } from './admin-directory'
import { issuers } from './config'
import { displayLocalTime } from './format'
import { newIdempotencyKey } from './idempotency'
import AdminDirectory from './AdminDirectory.vue'

interface Member {
  member_id: string
  issuer: string
  subject: string
  enabled: boolean
  version: number
  roles: string[]
  allowed_actions?: string[]
  warehouse_ids?: string[]
  warehouse_ids_complete?: boolean
  field_access?: { cost?: boolean }
}
interface Option { code: string, label: string, can_add: boolean, can_remove: boolean }
interface WarehouseOption extends Item { can_add: boolean, can_remove: boolean }
interface GrantOptions {
  role_options: Option[]
  warehouse_options: Page<WarehouseOption>
  cost_actions: string[]
  member_version: number | null
}
interface Snapshot { roles: string[], enabled: boolean, version: number }
interface AuditEvent {
  audit_id: string
  occurred_at: string
  action: string
  actor_member_id?: string
  reason?: string
  before?: Snapshot | null
  after?: Snapshot | null
}
type Editing = 'create' | 'roles' | 'status' | 'warehouse-grants' | 'cost-access'
interface Command { action: Editing, id: string, method: 'POST' | 'PUT', path: string, key: string, body: string }

const props = defineProps<{ domain: 'psi' | 'finance', organization: string, access: string[], actor?: string, read: ScopedRead, write: Write }>()
const emit = defineEmits<{ recheck: [] }>()
const life = new AbortController()
const id = ref('')
const member = shallowRef<Member>()
const options = shallowRef<GrantOptions>()
const warehouses = shallowRef<WarehouseOption[]>([])
const history = shallowRef<Page<AuditEvent>>()
const historyOpen = ref(false)
const historyLoading = ref(false)
const historyError = ref('')
const mode = ref<Editing>()
const roles = ref<string[]>([])
const granted = ref<string[]>([])
const issuer = ref(issuers.account)
const subject = ref('')
const reason = ref('')
const warehouseSearch = ref('')
const roleFilter = ref('')
const statusFilter = ref('')
const filtered = ref(false)
const loadingDetail = ref(false)
const saving = ref(false)
const denied = ref(false)
const pending = shallowRef<Command>()
const feedback = ref('')
const error = ref('')
const errorField = ref('')
const summary = ref<HTMLElement>()
let detailRequest: AbortController | undefined
let historyRequest: AbortController | undefined
const financeLabels: Record<string, string> = { admin: '财务管理员', cashier: '出纳', approver: '审批人', allocator: '核销员', viewer: '查看员', reconciler: '对账员' }
const inventoryLabels: Record<string, string> = { enterprise_admin: '企业管理员', purchaser: '采购员', salesperson: '销售员', warehouse_operator: '仓管员', warehouse_supervisor: '仓储主管', quality_inspector: '质检员', quality_supervisor: '质控主管' }
const actions = { roles: 'roles.replace', status: 'status.update', 'warehouse-grants': 'warehouse_grants.replace', 'cost-access': 'cost.update' }
const auditLabels: Record<string, string> = { 'member.create': '添加成员', 'member.roles': '调整岗位', 'member.status': '更改成员状态' }
const finance = computed(() => props.domain === 'finance')
const labels = computed(() => finance.value ? financeLabels : inventoryLabels)
const canRead = computed(() => !denied.value && props.access.some(capability =>
  finance.value ? capability === 'member.directory.read' : capability === 'member.read' || capability === 'member.manage'))
const canManage = computed(() => !denied.value && props.access.includes(finance.value ? 'member.directory.read' : 'member.manage'))
const detailOpen = computed(() => !!id.value || mode.value === 'create')
const locked = computed(() => !!mode.value || !!pending.value || saving.value)
const directory = useAdminDirectory<Member>(props.read, 'members', adminError, revoke)
const { page, cursors, loading, error: listError, load } = directory
const roleOptions = computed(() => finance.value ? Object.entries(financeLabels).map(([code, label]) => ({
  code, label, can_add: mode.value === 'create' || member.value?.member_id !== props.actor, can_remove: true,
})) : options.value?.role_options ?? [])
const warehouseNames = computed(() => new Map(warehouses.value.map(item => [item.id, `${item.name}（${item.code}）`])))
const visibleWarehouses = computed(() => {
  const term = warehouseSearch.value.trim().toLowerCase()
  return warehouses.value.filter(item => !term || item.name.toLowerCase().includes(term) || item.code.toLowerCase().includes(term))
})
const roleChanges = computed(() => change(member.value?.roles ?? [], roles.value))
const warehouseChanges = computed(() => change(member.value?.warehouse_ids ?? [], granted.value))
const editingReady = computed(() => {
  const action = mode.value
  if (!action || !allowed(action) || loadingDetail.value) return false
  if (finance.value) return true
  if (!options.value || options.value.member_version !== (action === 'create' ? null : member.value?.version)) return false
  if (action !== 'cost-access') return true
  return options.value.cost_actions.includes(member.value?.field_access?.cost ? 'revoke' : 'grant')
})

function change(before: string[], after: string[]) {
  return { added: after.filter(value => !before.includes(value)), removed: before.filter(value => !after.includes(value)) }
}

function roleNames(values: string[]) { return values.map(role => labels.value[role] ?? role).join('、') || '—' }
function warehouseList(values: string[]) { return values.map(value => warehouseNames.value.get(value) ?? value).join('、') || '—' }

function title(action: Editing) {
  if (action === 'create') return '添加成员'
  if (action === 'roles') return '调整岗位'
  if (action === 'warehouse-grants') return '调整仓库权限'
  if (action === 'status') return member.value?.enabled ? '停用成员' : '启用成员'
  return member.value?.field_access?.cost ? '撤销成本权限' : '授予成本权限'
}

function allowed(action: Editing) {
  if (action === 'create') return canManage.value
  const current = member.value
  if (!current || denied.value || !Number.isSafeInteger(current.version) || current.version < 1) return false
  if (finance.value && action !== 'roles' && action !== 'status') return false
  if (!finance.value && !canManage.value) return false
  if (action === 'warehouse-grants' && (current.warehouse_ids_complete !== true || !Array.isArray(current.warehouse_ids))) return false
  return current.allowed_actions?.includes(actions[action]) ?? false
}

function revoke() {
  denied.value = true
  directory.clear()
  closeDetail()
}

function closeDetail() {
  detailRequest?.abort()
  historyRequest?.abort()
  id.value = ''
  member.value = undefined
  options.value = undefined
  warehouses.value = []
  history.value = undefined
  historyOpen.value = false
  historyLoading.value = false
  historyError.value = ''
  loadingDetail.value = false
  mode.value = undefined
  pending.value = undefined
  error.value = ''
  errorField.value = ''
  feedback.value = ''
  roles.value = []
  granted.value = []
  subject.value = ''
  reason.value = ''
}

function canLeave() {
  return !saving.value && (!(mode.value || pending.value) || window.confirm('成员变更尚未保存或结果待确认。确认离开？'))
}

function filter() {
  if (locked.value) return
  filtered.value = !!(roleFilter.value || statusFilter.value)
  void load([undefined], { role: roleFilter.value || undefined, enabled: statusFilter.value || undefined })
}

function showError(text: string, field = '') {
  error.value = text
  errorField.value = field
  void nextTick(() => summary.value?.focus())
}

function focusField() {
  document.getElementById(`member-${errorField.value}`)?.focus()
}

async function readDetail(target: string, action?: Editing, reconcile = false) {
  detailRequest?.abort()
  detailRequest = new AbortController()
  const signal = AbortSignal.any([detailRequest.signal, life.signal])
  const previous = member.value
  loadingDetail.value = true
  options.value = undefined
  try {
    if (target) {
      const result = await props.read<Member>(`members/${encodeURIComponent(target)}`, signal)
      signal.throwIfAborted()
      member.value = result
    }
    if (!action || !allowed(action)) return
    const current = member.value
    if (reconcile && previous && current) {
      const apply = (base: string[], edits: { added: string[], removed: string[] }) =>
        [...new Set([...base.filter(value => !edits.removed.includes(value)), ...edits.added])]
      if (action === 'roles') roles.value = apply(current.roles, change(previous.roles, roles.value))
      if (action === 'warehouse-grants') granted.value = apply(current.warehouse_ids ?? [], change(previous.warehouse_ids ?? [], granted.value))
      if ((action === 'status' && previous.enabled !== current.enabled)
        || (action === 'cost-access' && previous.field_access?.cost !== current.field_access?.cost)) {
        mode.value = undefined
        return
      }
    }
    if (!reconcile) {
      roles.value = action === 'create' ? [] : [...current?.roles ?? []]
      granted.value = [...current?.warehouse_ids ?? []]
    }
    if (finance.value) return
    const query = { member_id: target || undefined, limit: '100' }
    const result = await props.read<GrantOptions>('members/grant-options', signal, query)
    signal.throwIfAborted()
    if (result.member_version !== (current?.version ?? null)) {
      showError('成员权限在读取期间发生变化，请重新载入办理资料。')
      return
    }
    if (action === 'warehouse-grants') {
      const visible = [...result.warehouse_options.items]
      const seen = new Set<string>()
      let cursor = result.warehouse_options.next_cursor
      while (cursor && !seen.has(cursor)) {
        seen.add(cursor)
        const next = await props.read<GrantOptions>('members/grant-options', signal, { ...query, cursor })
        signal.throwIfAborted()
        if (next.member_version !== result.member_version) break
        visible.push(...next.warehouse_options.items)
        cursor = next.warehouse_options.next_cursor
      }
      if (cursor) {
        showError('可授予仓库在读取期间发生变化，请重新载入办理资料。')
        return
      }
      warehouses.value = visible
    }
    options.value = result
  }
  catch (cause) {
    if (signal.aborted) return
    if (isAdminDenied(cause)) revoke()
    else {
      if (!action || (cause instanceof ApiError && cause.status === 404)) member.value = undefined
      showError(adminError(cause))
    }
  }
  finally { if (!signal.aborted) loadingDetail.value = false }
}

function open(target: string) {
  if (locked.value) return
  closeDetail()
  id.value = target
  void readDetail(target)
}

function start(action: Editing) {
  if (locked.value || loadingDetail.value || !allowed(action)) return
  if (action === 'create') {
    closeDetail()
    issuer.value = issuers.account
    subject.value = ''
  }
  mode.value = action
  reason.value = ''
  error.value = ''
  errorField.value = ''
  feedback.value = ''
  warehouseSearch.value = ''
  void readDetail(id.value, action)
}

async function readHistory(cursor?: string | null) {
  if (!id.value || !finance.value) return
  historyRequest?.abort()
  historyRequest = new AbortController()
  const signal = AbortSignal.any([life.signal, historyRequest.signal])
  historyOpen.value = true
  historyLoading.value = true
  historyError.value = ''
  try {
    const result = await props.read<Page<AuditEvent>>(`members/${encodeURIComponent(id.value)}/audit-events`, signal, { limit: '5', cursor: cursor || undefined })
    signal.throwIfAborted()
    history.value = result
  }
  catch (cause) {
    if (signal.aborted) return
    if (isAdminDenied(cause)) revoke()
    else if (cursor && cause instanceof ApiError && cause.status === 410) await readHistory()
    else historyError.value = adminError(cause)
  }
  finally { if (!signal.aborted) historyLoading.value = false }
}

function submit() {
  const action = mode.value
  if (!action || saving.value || pending.value || !editingReady.value) return
  const note = reason.value.trim()
  const identity = subject.value.trim()
  if (action === 'create') {
    const origin = URL.parse(issuer.value.trim())
    if (!origin || origin.protocol !== 'https:' || origin.origin !== issuer.value.trim()) {
      showError('请输入完整的 HTTPS 签发方来源。', 'issuer')
      return
    }
    if (!uuidPattern.test(identity)) {
      showError('请输入完整的账号主体标识（UUID）。', 'subject')
      return
    }
  }
  if (action === 'create' || action === 'roles') {
    const valid = roleChanges.value.added.every(code => roleOptions.value.some(option => option.code === code && option.can_add))
      && roleChanges.value.removed.every(code => roleOptions.value.some(option => option.code === code && option.can_remove))
    if (!roles.value.length || !valid) {
      showError('请保留至少一个岗位，并核对可授予或撤销的岗位。', 'roles')
      return
    }
  }
  if (action === 'warehouse-grants' && (
    !warehouseChanges.value.added.every(id => warehouses.value.some(item => item.id === id && item.can_add))
    || !warehouseChanges.value.removed.every(id => warehouses.value.some(item => item.id === id && item.can_remove)))) {
    showError('请核对本次新增和撤销的仓库是否仍在可管理范围内。', 'warehouses')
    return
  }
  if (!note || [...note].length > 500) {
    showError('请输入办理原因，最多 500 个字符。', 'reason')
    return
  }
  const current = member.value
  const body = action === 'create' ? { issuer: issuer.value.trim(), subject: identity, roles: roles.value, reason: note }
    : { expected_version: current?.version, reason: note,
      ...(action === 'roles' ? { roles: roles.value } : action === 'warehouse-grants' ? { warehouse_ids: granted.value }
        : { enabled: action === 'status' ? !current?.enabled : !current?.field_access?.cost }) }
  pending.value = { action, id: id.value, method: action === 'create' ? 'POST' : 'PUT',
    path: action === 'create' ? 'members' : `members/${encodeURIComponent(id.value)}/${action}`,
    key: newIdempotencyKey(), body: JSON.stringify(body) }
  void send()
}

async function send(retry = false) {
  const command = pending.value
  if (!command || saving.value || denied.value) return
  saving.value = true
  error.value = ''
  errorField.value = ''
  try {
    if (retry && command.id) {
      await props.read<Member>(`members/${encodeURIComponent(command.id)}`, life.signal).catch((cause: unknown) => {
        if (isAdminDenied(cause)) throw cause
      })
    }
    const result = await props.write<Member>(command.path, command.key, command.body, life.signal, command.method)
    life.signal.throwIfAborted()
    if (pending.value !== command) return
    pending.value = undefined
    mode.value = undefined
    id.value = result.member_id
    member.value = result
    feedback.value = command.action === 'create' ? '成员已添加。' : '成员变更已保存。'
    await readDetail(result.member_id)
    if (canRead.value) await load([undefined])
    if (historyOpen.value) await readHistory()
  }
  catch (cause) {
    if (life.signal.aborted) return
    if (isAdminDenied(cause)) revoke()
    else if (isWriteUncertain(cause)) showError('提交结果待确认。重试将核对目标成员并沿用原提交。')
    else {
      pending.value = undefined
      const code = cause instanceof ApiError ? cause.code : undefined
      if (command.id && cause instanceof ApiError && (cause.status === 404 || code === 'VERSION_CONFLICT' || code === 'STATE_CONFLICT')) {
        await readDetail(command.id, command.action, true)
        if (denied.value || life.signal.aborted) return
      }
      const lastAdmin = finance.value && code === 'STATE_CONFLICT' && member.value?.enabled && member.value.roles.includes('admin')
        && (command.action === 'status' || command.action === 'roles' && !roles.value.includes('admin'))
      showError(lastAdmin ? '当前企业至少需要保留一名启用的财务管理员。' : adminError(cause),
        code === 'INVALID_ROLES' ? 'roles' : code === 'INVALID_REASON' ? 'reason' : '')
    }
  }
  finally { saving.value = false }
}

defineExpose({ canLeave })
onMounted(() => { if (canRead.value) void load() })
onUnmounted(() => { life.abort(); closeDetail() })
</script>

<template>
  <AdminDirectory :title="finance ? '财务岗位' : '进销存成员与仓库权限'" :scope="organization" :list-title="finance ? '财务成员目录' : '进销存成员目录'"
    :detail-open="detailOpen" :can-read="canRead" :loading="loading" :error="listError" :page-number="cursors.length" :count="page?.items.length"
    :has-next="!!page?.next_cursor" :read-at="page?.read_at" :filtered="filtered" :locked="locked"
    @previous="load(cursors.slice(0, -1))" @next="page?.next_cursor && load([...cursors, page.next_cursor])" @refresh="load()">
    <template #action><button v-if="canManage" type="button" class="primary" :disabled="locked" @click="start('create')">添加成员</button></template>
    <template #unavailable>
      <p class="admin-state" role="status">当前岗位没有此企业的成员目录权限。</p>
      <button type="button" @click="emit('recheck')">重新核对权限</button>
    </template>
    <template #filters>
      <form class="admin-filters" @submit.prevent="filter">
        <label class="form-label">岗位<select v-model="roleFilter" :disabled="locked">
          <option value="">全部岗位</option><option v-for="(name, code) in labels" :key="code" :value="code">{{ name }}</option>
        </select></label>
        <label class="form-label">成员状态<select v-model="statusFilter" :disabled="locked">
          <option value="">全部状态</option><option value="true">启用</option><option value="false">停用</option>
        </select></label>
        <button :disabled="locked">查询</button>
        <button v-if="filtered || roleFilter || statusFilter" type="button" class="quiet" :disabled="locked" @click="roleFilter = ''; statusFilter = ''; filter()">清除</button>
      </form>
    </template>
    <div class="table-scroll admin-table" role="region" aria-label="成员目录" tabindex="0">
      <table>
        <thead><tr><th scope="col">成员 ID / 主体标识</th><th scope="col" class="admin-secondary-column">岗位</th><th scope="col">状态</th><th v-if="!finance" scope="col" class="admin-secondary-column">已授权仓</th><th scope="col"><span class="visually-hidden">操作</span></th></tr></thead>
        <tbody><tr v-for="row in page?.items" :key="row.member_id" :class="{ 'selected-row': id === row.member_id }">
          <th scope="row" class="admin-id"><div>{{ row.member_id }}</div><div>{{ row.subject }}</div></th>
          <td class="admin-secondary-column">{{ roleNames(row.roles) }}</td>
          <td><span class="admin-status" :data-status="row.enabled ? 'active' : 'disabled'">{{ row.enabled ? '启用' : '停用' }}</span></td>
          <td v-if="!finance" class="admin-secondary-column">{{ row.warehouse_ids?.length ?? '—' }}<template v-if="row.warehouse_ids_complete === false">（部分可见）</template></td>
          <td class="admin-row-action"><button type="button" class="text-button" :aria-label="`查看成员 ${row.member_id}`" :disabled="locked" @click="open(row.member_id)">查看</button></td>
        </tr></tbody>
      </table>
    </div>
    <template #detail>
      <div class="admin-detail-heading">
        <button type="button" class="subpage-back" :disabled="saving"
          @click="(mode && mode !== 'create') ? (mode = undefined, error = '', errorField = '') : historyOpen ? (historyOpen = false) : (canLeave() && closeDetail())">
          {{ (mode && mode !== 'create') || historyOpen ? '← 返回成员详情' : '← 返回成员列表' }}
        </button>
        <h2>{{ mode === 'create' ? '添加成员' : mode ? title(mode) : historyOpen ? '变更记录' : '成员详情' }}</h2>
      </div>
      <p v-if="loadingDetail" role="status">正在读取办理资料…</p>
      <p v-if="feedback" role="status" class="notice">{{ feedback }}</p>
      <div v-if="error" ref="summary" class="notice notice-danger" role="alert" tabindex="-1">
        <p>{{ error }}</p><button v-if="errorField" type="button" class="text-button" @click="focusField">检查输入</button>
      </div>
      <button v-if="pending && !saving" type="button" @click="send(true)">重试原提交</button>
      <button v-else-if="!loadingDetail && (mode && !editingReady || id && !member)" type="button" @click="error = ''; readDetail(id, mode, true)">重新载入资料</button>
      <template v-if="member && !mode && !historyOpen">
        <dl class="admin-detail-details">
          <div><dt>成员 ID</dt><dd class="admin-id">{{ member.member_id }}</dd></div>
          <div><dt>主体标识</dt><dd class="admin-id">{{ member.subject }}</dd></div>
          <div><dt>签发方</dt><dd>{{ member.issuer }}</dd></div>
          <div><dt>成员状态</dt><dd><span class="admin-status" :data-status="member.enabled ? 'active' : 'disabled'">{{ member.enabled ? '已启用' : '已停用' }}</span></dd></div>
          <div><dt>岗位</dt><dd>{{ roleNames(member.roles) }}</dd></div>
          <div v-if="!finance"><dt>成本权限</dt><dd>{{ member.field_access?.cost === undefined ? '—' : member.field_access.cost ? '可查看成本' : '未授予' }}</dd></div>
          <div v-if="!finance"><dt>仓库权限</dt><dd>{{ warehouseList(member.warehouse_ids ?? []) }}<p v-if="member.warehouse_ids_complete !== true" class="subline">当前仅可查看部分授权仓库。</p></dd></div>
          <div><dt>版本</dt><dd>{{ member.version ?? '—' }}</dd></div>
        </dl>
        <div v-if="!loadingDetail" class="admin-detail-actions">
          <button v-for="item in (['roles', 'status', 'warehouse-grants', 'cost-access'] as const).filter(allowed)" :key="item" type="button" @click="start(item)">{{ title(item) }}</button>
          <button v-if="finance" type="button" :disabled="historyLoading" @click="readHistory()">查看变更记录</button>
        </div>
      </template>
      <form v-if="mode" novalidate @submit.prevent="submit">
        <fieldset :disabled="!editingReady || saving || !!pending">
          <p class="admin-confirm">{{ organization }}<template v-if="member"> · {{ member.subject }}</template>
            <template v-if="mode === 'status' && member?.enabled">。停用将撤回此成员在当前企业的{{ finance ? '财务审批、核销和资金指令等' : '进销存' }}访问权限。</template>
          </p>
          <template v-if="mode === 'create'">
            <label class="form-label">账号签发方<input id="member-issuer" v-model="issuer" type="url" required :aria-invalid="errorField === 'issuer' || undefined"><span v-if="errorField === 'issuer'" class="notice-danger">{{ error }}</span></label>
            <label class="form-label">主体标识<input id="member-subject" v-model="subject" placeholder="账号目录中的主体标识" required :aria-invalid="errorField === 'subject' || undefined"><span v-if="errorField === 'subject'" class="notice-danger">{{ error }}</span></label>
          </template>
          <div v-if="mode === 'create' || mode === 'roles'" id="member-roles" tabindex="-1" role="group" aria-label="岗位选项">
            <strong>岗位</strong>
            <label v-for="role in roleOptions.filter(option => option.can_add || roles.includes(option.code) || member?.roles.includes(option.code))" :key="role.code" class="admin-choice">
              <input v-model="roles" type="checkbox" :value="role.code"
                :disabled="member?.roles.includes(role.code) ? roles.includes(role.code) && !role.can_remove : !roles.includes(role.code) && !role.can_add">
              {{ role.label }}
            </label>
            <p v-if="errorField === 'roles'" class="notice-danger">{{ error }}</p>
            <div v-if="mode === 'roles'" class="admin-confirm">
              <p>新增 {{ roleNames(roleChanges.added) }}</p><p>撤销 {{ roleNames(roleChanges.removed) }}</p>
            </div>
          </div>
          <div v-if="mode === 'warehouse-grants'" id="member-warehouses" tabindex="-1">
            <label class="form-label">查找仓库<input v-model="warehouseSearch" type="search" placeholder="仓库名称或编码"></label>
            <div class="admin-options" role="group" aria-label="授权仓库选项">
              <label v-for="warehouse in visibleWarehouses" :key="warehouse.id" class="admin-choice">
                <input v-model="granted" type="checkbox" :value="warehouse.id"
                  :disabled="member?.warehouse_ids?.includes(warehouse.id) ? granted.includes(warehouse.id) && !warehouse.can_remove : !granted.includes(warehouse.id) && !warehouse.can_add">
                {{ warehouse.name }} · {{ warehouse.code }}
              </label>
              <p v-if="!visibleWarehouses.length">没有符合条件的可管理仓库。</p>
            </div>
            <p v-if="errorField === 'warehouses'" class="notice-danger">{{ error }}</p>
            <div class="admin-confirm">
              <p>选中 {{ warehouseList(granted) }}</p><p>新增 {{ warehouseList(warehouseChanges.added) }}</p><p>撤销 {{ warehouseList(warehouseChanges.removed) }}</p>
              <p v-if="!granted.length && warehouseChanges.removed.length" class="notice-danger">保存后将撤销全部仓库权限。</p>
            </div>
          </div>
          <label class="form-label">办理原因<textarea id="member-reason" v-model="reason" required rows="2" :aria-invalid="errorField === 'reason' || undefined" /><span v-if="errorField === 'reason'" class="notice-danger">{{ error }}</span></label>
          <button class="primary">{{ saving ? '正在提交…' : '确认' + title(mode) }}</button>
        </fieldset>
        <button type="button" :disabled="saving || !!pending" @click="mode === 'create' ? closeDetail() : (mode = undefined, error = '', errorField = '')">取消办理</button>
      </form>
      <section v-if="historyOpen && member && !mode" class="admin-history">
        <p v-if="historyLoading" role="status">正在读取变更记录…</p>
        <p v-else-if="historyError" role="alert">{{ historyError }} <button type="button" @click="readHistory()">重新读取</button></p>
        <p v-else-if="!history?.items.length">暂无可读的变更记录。</p>
        <ol v-else>
          <li v-for="event in history.items" :key="event.audit_id">
            <strong>{{ auditLabels[event.action] ?? event.action }}</strong>
            <p><time :datetime="event.occurred_at">{{ displayLocalTime(event.occurred_at) }}</time></p>
            <p>操作人 <span class="admin-id">{{ event.actor_member_id ?? '—' }}</span></p><p v-if="event.reason">原因 {{ event.reason }}</p>
            <p v-if="event.before && event.after">变更前 {{ roleNames(event.before.roles) }} · {{ event.before.enabled ? '启用' : '停用' }}</p>
            <p v-if="event.after">变更后 {{ roleNames(event.after.roles) }} · {{ event.after.enabled ? '启用' : '停用' }}</p>
          </li>
        </ol>
        <button v-if="history?.next_cursor && !historyLoading && !historyError" type="button" @click="readHistory(history.next_cursor)">更早记录</button>
      </section>
    </template>
  </AdminDirectory>
</template>
