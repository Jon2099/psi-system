<script setup lang="ts">
import type { ScopedRead, Write } from './api'
import type { Access, Item, Page } from './types'
import { computed, onMounted, onUnmounted, ref, shallowRef } from 'vue'
import { ApiError, allPages, message } from './api'
import { issuers } from './config'
import { displayLocalTime } from './format'
import { newIdempotencyKey } from './idempotency'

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
interface Option {
  code: string
  label: string
  can_add: boolean
  can_remove: boolean
}
interface WarehouseOption extends Item {
  can_add: boolean
  can_remove: boolean
}
interface GrantOptions {
  role_options: Option[]
  warehouse_options: Page<WarehouseOption>
  cost_actions: string[]
  member_version?: number
  read_at: string
}
type Editing = 'create' | 'roles' | 'status' | 'warehouse-grants' | 'cost-access'
interface Pending { method: 'POST' | 'PUT', path: string, key: string, body: string }

const props = defineProps<{ domain: 'psi' | 'finance', read: ScopedRead, write: Write }>()
const life = new AbortController()
const access = shallowRef<Access & { member_id: string }>()
const rows = shallowRef<Member[]>([])
const next = ref('')
const cursors = ref<(string | undefined)[]>([undefined])
const current = shallowRef<Member>()
const options = shallowRef<GrantOptions>()
const warehouses = shallowRef<WarehouseOption[]>([])
const history = shallowRef<{ audit_id: string, occurred_at: string, action: string, reason?: string }[]>([])
const mode = ref<Editing>()
const roles = ref<string[]>([])
const granted = ref<string[]>([])
const issuer = ref(issuers.account)
const subject = ref('')
const reason = ref('')
const enabled = ref(false)
const loading = ref(true)
const saving = ref(false)
const pending = shallowRef<Pending>()
const feedback = ref('')
const error = ref('')
const financeLabels: Record<string, string> = { admin: '财务管理员', cashier: '出纳', approver: '审批人', allocator: '核销员', viewer: '查看员', reconciler: '对账员' }
const inventoryLabels: Record<string, string> = { enterprise_admin: '企业管理员', purchaser: '采购员', salesperson: '销售员', warehouse_operator: '仓管员', warehouse_supervisor: '仓储主管', quality_inspector: '质检员', quality_supervisor: '质控主管' }
const actions: Record<Exclude<Editing, 'create'>, string> = {
  roles: 'roles.replace', status: 'status.update', 'warehouse-grants': 'warehouse_grants.replace', 'cost-access': 'cost.update',
}
const titles: Record<Editing, string> = {
  create: '添加成员', roles: '调整岗位', status: '更改成员状态', 'warehouse-grants': '调整仓库授权', 'cost-access': '调整成本权限',
}
const auditLabels: Record<string, string> = { 'member.create': '添加成员', 'member.roles': '调整岗位', 'member.status': '更改成员状态' }
const labels = computed(() => props.domain === 'finance' ? financeLabels : inventoryLabels)
const locked = computed(() => !!pending.value || saving.value || loading.value)
const canManage = computed(() => access.value?.capabilities.includes(props.domain === 'finance' ? 'member.directory.read' : 'member.manage'))
const roleOptions = computed(() => props.domain === 'psi' ? options.value?.role_options ?? [] : Object.entries(financeLabels).map(([code, label]) => ({
  code, label, can_add: mode.value === 'create' || current.value?.member_id !== access.value?.member_id,
  can_remove: true,
})))

function allowed(action: Exclude<Editing, 'create'>): boolean {
  if (!canManage.value || !current.value) return false
  if (props.domain === 'psi') return current.value.allowed_actions?.includes(actions[action]) ?? false
  if (action === 'roles') return access.value?.capabilities.includes('member.roles.replace') ?? false
  return action === 'status' && (current.value.enabled || current.value.member_id !== access.value?.member_id)
    && !!access.value?.capabilities.includes('member.status.update')
}

async function load(stack = cursors.value): Promise<void> {
  loading.value = true
  error.value = ''
  try {
    const authority = await props.read<Access & { member_id: string }>('me/access', life.signal)
    life.signal.throwIfAborted()
    access.value = authority
    if (!canManage.value) {
      rows.value = []
      current.value = undefined
      return
    }
    const page = await props.read<Page<Member>>('members', life.signal, { cursor: stack.at(-1), limit: '20' })
    life.signal.throwIfAborted()
    rows.value = page.items
    next.value = page.next_cursor ?? ''
    cursors.value = stack
  }
  catch (cause) {
    if (life.signal.aborted) return
    rows.value = []
    current.value = undefined
    error.value = message(cause)
  }
  finally {
    if (!life.signal.aborted) loading.value = false
  }
}

async function open(id: string): Promise<void> {
  mode.value = undefined
  options.value = undefined
  warehouses.value = []
  history.value = []
  current.value = undefined
  loading.value = true
  error.value = ''
  try {
    const member = await props.read<Member>(`members/${id}`, life.signal)
    life.signal.throwIfAborted()
    current.value = member
  }
  catch (cause) {
    if (!life.signal.aborted) error.value = message(cause)
  }
  finally {
    if (!life.signal.aborted) loading.value = false
  }
}

async function start(action: Editing): Promise<void> {
  if (locked.value || !canManage.value || (action !== 'create' && !allowed(action))) return
  mode.value = action
  feedback.value = ''
  error.value = ''
  reason.value = ''
  roles.value = action === 'create' ? [] : [...current.value?.roles ?? []]
  granted.value = [...current.value?.warehouse_ids ?? []]
  enabled.value = action === 'cost-access' ? !current.value?.field_access?.cost : !current.value?.enabled
  if (props.domain === 'finance') return
  loading.value = true
  try {
    const memberId = action === 'create' ? undefined : current.value?.member_id
    const response = await props.read<GrantOptions>('members/grant-options', life.signal, { member_id: memberId, limit: '100' })
    life.signal.throwIfAborted()
    if (memberId && response.member_version !== current.value?.version) {
      await open(memberId)
      error.value = '成员权限已更新，请重新选择操作。'
      return
    }
    options.value = response
    if (action === 'warehouse-grants') {
      let page = response.warehouse_options
      const rows = [...page.items]
      while (page.next_cursor) {
        const cursor = page.next_cursor
        const reply = await props.read<GrantOptions>('members/grant-options', life.signal, { member_id: memberId, cursor, limit: '100' })
        life.signal.throwIfAborted()
        if (reply.member_version !== response.member_version || reply.warehouse_options.next_cursor === cursor) {
          throw new Error('可授予仓库已变化，请重新读取。')
        }
        page = reply.warehouse_options
        rows.push(...page.items)
      }
      warehouses.value = rows
    }
  }
  catch (cause) {
    if (!life.signal.aborted) {
      mode.value = undefined
      error.value = message(cause)
    }
  }
  finally {
    if (!life.signal.aborted) loading.value = false
  }
}

async function readHistory(): Promise<void> {
  const id = current.value?.member_id
  if (!id || props.domain !== 'finance') return
  loading.value = true
  try { history.value = await allPages((path, query) => props.read(path, life.signal, query), `members/${id}/audit-events`) }
  catch (cause) { if (!life.signal.aborted) error.value = message(cause) }
  finally { if (!life.signal.aborted) loading.value = false }
}

function submit(): void {
  const action = mode.value
  if (locked.value || !action || !reason.value.trim() || !canManage.value) return
  const note = reason.value.trim()
  if (action === 'create' && (!roles.value.length || !issuer.value.trim() || !subject.value.trim())
    || action === 'roles' && !roles.value.length) {
    error.value = '请填写成员资料并保留至少一个岗位。'
    return
  }
  let body: object
  const member = current.value
  if (action === 'create') body = { issuer: issuer.value.trim(), subject: subject.value.trim(), roles: roles.value, reason: note }
  else {
    if (!member || !allowed(action)) return
    body = { expected_version: member.version, reason: note,
      ...(action === 'roles' ? { roles: roles.value } : action === 'warehouse-grants' ? { warehouse_ids: granted.value } : { enabled: enabled.value }) }
  }
  pending.value = { method: action === 'create' ? 'POST' : 'PUT', path: action === 'create' ? 'members' : `members/${member!.member_id}/${action}`,
    key: newIdempotencyKey(), body: JSON.stringify(body) }
  void send()
}

async function send(): Promise<void> {
  const command = pending.value
  if (!command || saving.value || !canManage.value) return
  saving.value = true
  error.value = ''
  try {
    const response = await props.write<Member>(command.path, command.key, command.body, life.signal, command.method)
    life.signal.throwIfAborted()
    pending.value = undefined
    mode.value = undefined
    const memberId = response.member_id || current.value?.member_id
    await load()
    if (memberId && canManage.value) await open(memberId)
    feedback.value = '成员变更已保存。'
  }
  catch (cause) {
    if (life.signal.aborted) return
    if (cause instanceof ApiError && cause.status < 500 && cause.status !== 429) {
      pending.value = undefined
      if (current.value && [403, 404, 409].includes(cause.status)) await open(current.value.member_id)
      error.value = message(cause)
    } else {
      error.value = '提交结果待确认，请重试原提交。'
    }
  }
  finally { saving.value = false }
}

defineExpose({ canLeave: () => !saving.value && (!mode.value && !pending.value || window.confirm('成员变更尚未保存或结果待确认。确认离开？')) })
onMounted(() => { void load() })
onUnmounted(() => life.abort())
</script>

<template>
  <section>
    <div class="title-row">
      <h1>{{ domain === 'finance' ? '财务成员' : '企业成员' }}</h1>
      <button v-if="canManage" type="button" class="primary" :disabled="locked" @click="start('create')">添加成员</button>
    </div>
    <p v-if="error" class="notice notice-danger" role="alert">{{ error }}</p>
    <p v-if="feedback" class="notice" role="status">{{ feedback }}</p>
    <button v-if="pending && !saving" type="button" @click="send">重试原提交</button>
    <p v-if="loading" role="status" class="subline">正在读取成员资料…</p>
    <p v-else-if="!canManage" role="status">当前岗位没有成员管理权限。</p>
    <template v-if="canManage">
      <div class="grid-frame members-list">
        <div class="table-scroll" role="region" aria-label="成员列表" tabindex="0">
          <table>
            <thead><tr><th scope="col">账号标识</th><th scope="col">岗位</th><th scope="col">状态</th><th scope="col"><span class="visually-hidden">操作</span></th></tr></thead>
            <tbody><tr v-for="member in rows" :key="member.member_id" :class="{ 'selected-row': current?.member_id === member.member_id }">
              <th scope="row" class="code">{{ member.subject }}</th>
              <td>{{ member.roles.map(role => labels[role] || role).join('、') }}</td>
              <td>{{ member.enabled ? '启用' : '停用' }}</td>
              <td><button type="button" class="text-button" :disabled="locked || !!mode" @click="open(member.member_id)">查看成员</button></td>
            </tr></tbody>
          </table>
        </div>
        <footer class="table-footer actions">
          <span>第 {{ cursors.length }} 页</span>
          <div class="actions">
            <button type="button" :disabled="locked || cursors.length === 1" @click="load(cursors.slice(0,-1))">上一页</button>
            <button type="button" :disabled="locked || !next" @click="load([...cursors,next])">下一页</button>
          </div>
        </footer>
      </div>
      <section v-if="current && mode !== 'create'" class="operation-panel">
        <h2>成员 <span class="code">{{ current.subject }}</span></h2>
        <p class="subline">{{ current.roles.map(role => labels[role] || role).join('、') }} · {{ current.enabled ? '已启用' : '已停用' }}</p>
        <p v-if="domain === 'psi' && current.warehouse_ids_complete === false" class="subline">当前只可查看部分授权仓库。</p>
        <p v-if="domain === 'psi'" class="subline">成本权限{{ current.field_access?.cost ? '已开启' : '未开启' }}</p>
        <div class="actions member-actions">
          <button v-for="action in (['roles','status','warehouse-grants','cost-access'] as const).filter(allowed)"
            :key="action" type="button" :disabled="locked || !!mode" @click="start(action)">{{ titles[action] }}</button>
          <button v-if="domain === 'finance'" type="button" :disabled="locked" @click="readHistory">查看变更记录</button>
        </div>
        <ul v-if="history.length">
          <li v-for="event in history" :key="event.audit_id">{{ auditLabels[event.action] }} · {{ displayLocalTime(event.occurred_at) }}<template v-if="event.reason"> · {{ event.reason }}</template></li>
        </ul>
      </section>
      <form v-if="mode" class="operation-panel" @submit.prevent="submit">
        <h2>{{ titles[mode] }}</h2>
        <fieldset class="receipt-fields" :disabled="locked">
          <div v-if="mode === 'create'" class="form-grid">
            <label class="form-label">账号签发方<input v-model="issuer" type="url" required></label>
            <label class="form-label">账号标识<input v-model="subject" placeholder="账号目录中的标识" required></label>
          </div>
          <fieldset v-if="mode === 'create' || mode === 'roles'" class="receipt-fields">
            <legend>岗位</legend>
            <label v-for="role in roleOptions" :key="role.code" class="choice">
              <input v-model="roles" type="checkbox" :value="role.code"
                :disabled="current?.roles.includes(role.code) && mode !== 'create' ? !role.can_remove : !role.can_add">
              {{ role.label }}
            </label>
          </fieldset>
          <fieldset v-if="mode === 'warehouse-grants'" class="receipt-fields">
            <legend>授权仓库</legend>
            <label v-for="warehouse in warehouses" :key="warehouse.id" class="choice">
              <input v-model="granted" type="checkbox" :value="warehouse.id"
                :disabled="current?.warehouse_ids?.includes(warehouse.id) ? !warehouse.can_remove : !warehouse.can_add"> {{ warehouse.name }}
            </label>
          </fieldset>
          <p v-if="mode === 'status' || mode === 'cost-access'">保存后将{{ enabled ? '开启' : '关闭' }}{{ mode === 'status' ? '该成员的工作台访问' : '成本查看权限' }}。</p>
          <label class="form-label">办理原因<textarea v-model="reason" required rows="2" maxlength="500" /></label>
          <div class="operation-actions">
            <button type="button" @click="mode = undefined">返回</button>
            <button type="submit" class="primary">保存成员变更</button>
          </div>
        </fieldset>
      </form>
    </template>
  </section>
</template>

<style scoped>
.members-list { margin-block-start: 16px; }
.choice { display: inline-flex; gap: 6px; margin-inline-end: 20px; margin-block-end: 8px; }
.member-actions { margin-block: 12px; flex-wrap: wrap; }
</style>
