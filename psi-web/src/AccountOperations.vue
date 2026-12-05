<script setup lang="ts">
import type { ScopedRead, Write } from './api'
import { computed, nextTick, onMounted, onUnmounted, ref, shallowRef } from 'vue'
import { ApiError } from './api'
import { adminError, isAdminDenied, isWriteUncertain, useAdminDirectory } from './admin-directory'
import { displayLocalTime } from './format'
import { newIdempotencyKey } from './idempotency'
import AdminDirectory from './AdminDirectory.vue'

interface AccountRow { sub: string, login_name: string, status: 'active' | 'disabled', created_at: string }
interface Account extends AccountRow { activated_at: string | null, version: number }
interface Ticket { ticket?: string, delivery_ref?: string, expires_at: string }
type Action = 'create' | 'activate' | 'reset' | 'rename' | 'disable' | 'enable'
interface Command { action: Action, id: string, path: string, method: 'POST' | 'PUT', key: string, body: string }

const props = defineProps<{ capabilities: string[], actor: string, read: ScopedRead, write: Write }>()
const emit = defineEmits<{ recheck: [] }>()
const titles: Record<Action, string> = { create: '新建账号', activate: '签发激活票据', reset: '签发密码重置票据', rename: '修改登录名', disable: '停用账号', enable: '启用账号' }
const capability: Record<Action, string> = { create: 'account.create', activate: 'account.activation.issue', reset: 'account.password_reset.issue',
  rename: 'account.login_name.write', disable: 'account.status.write', enable: 'account.status.write' }
const life = new AbortController()
const loginSearch = ref('')
const statusFilter = ref('')
const filtered = ref(false)
const id = ref('')
const account = shallowRef<Account>()
const action = ref<Action>()
const loginName = ref('')
const reason = ref('')
const delivery = ref('manual')
const loadingDetail = ref(false)
const saving = ref(false)
const denied = ref(false)
const pending = shallowRef<Command>()
const ticket = shallowRef<Ticket>()
const copied = ref(false)
const feedback = ref('')
const error = ref('')
const errorField = ref('')
const summary = ref<HTMLElement>()
const loginField = ref<HTMLInputElement>()
const reasonField = ref<HTMLTextAreaElement>()
let detailRequest: AbortController | undefined
const canRead = computed(() => !denied.value && props.capabilities.includes('account.directory.read'))
const locked = computed(() => saving.value || !!pending.value || !!action.value || !!ticket.value?.ticket)
const detailOpen = computed(() => !!id.value || action.value === 'create')
const directory = useAdminDirectory<AccountRow>(props.read, 'accounts', adminError, revoke)
const { page, cursors, loading, error: listError, load } = directory
const availableActions = computed(() => (['activate', 'reset', 'rename', 'disable', 'enable'] as const).filter(allowed))

function allowed(value: Action): boolean {
  if (denied.value || !props.capabilities.includes(capability[value])) return false
  if (value === 'create') return true
  const target = account.value
  if (!target || !Number.isSafeInteger(target.version) || target.version < 1) return false
  if (value === 'activate' || value === 'reset') return target.status === 'active' && !!target.activated_at === (value === 'reset')
  if (value === 'rename') return true
  return target.sub !== props.actor && target.status === (value === 'disable' ? 'active' : 'disabled')
}

function revoke() {
  denied.value = true
  directory.clear()
  closeDetail()
}

function closeDetail() {
  detailRequest?.abort()
  loadingDetail.value = false
  id.value = ''
  account.value = undefined
  action.value = undefined
  pending.value = undefined
  ticket.value = undefined
  copied.value = false
  loginName.value = ''
  reason.value = ''
  error.value = ''
  errorField.value = ''
  feedback.value = ''
}

function canLeave(): boolean {
  return !saving.value && (!(action.value || pending.value) || window.confirm('账号变更尚未保存或结果待确认。确认离开？'))
}

function filter() {
  if (locked.value) return
  const name = loginSearch.value.trim()
  filtered.value = !!(name || statusFilter.value)
  void load([undefined], { login_name: name || undefined, status: statusFilter.value || undefined })
}

async function readDetail(target: string): Promise<boolean> {
  detailRequest?.abort()
  detailRequest = new AbortController()
  const signal = AbortSignal.any([life.signal, detailRequest.signal])
  loadingDetail.value = true
  try {
    const result = await props.read<Account>(`accounts/${encodeURIComponent(target)}`, signal)
    signal.throwIfAborted()
    account.value = result
    return true
  }
  catch (cause) {
    if (signal.aborted) return false
    if (isAdminDenied(cause)) revoke()
    else {
      account.value = undefined
      showError(adminError(cause))
    }
    return false
  }
  finally { if (!signal.aborted) loadingDetail.value = false }
}

function open(target: string) {
  if (locked.value) return
  closeDetail()
  id.value = target
  void readDetail(target)
}

function start(value: Action) {
  if (locked.value || !allowed(value)) return
  if (value === 'create') closeDetail()
  action.value = value
  loginName.value = value === 'rename' ? account.value?.login_name ?? '' : ''
  reason.value = ''
  delivery.value = 'manual'
  ticket.value = undefined
  error.value = ''
  errorField.value = ''
  feedback.value = ''
}

function showError(text: string, field = '') {
  error.value = text
  errorField.value = field
  void nextTick(() => summary.value?.focus())
}

function submit() {
  const value = action.value
  if (!value || saving.value || pending.value || loadingDetail.value || !allowed(value)) return
  const name = loginName.value.trim()
  const note = reason.value.trim()
  if ((value === 'create' || value === 'rename') && (!name || [...name].length > 128)) {
    showError('请输入登录名，最多 128 个字符。', 'login')
    return
  }
  if ([...note].length > 500 || (!note && value !== 'create' && value !== 'activate')) {
    showError('请输入办理原因，最多 500 个字符。', 'reason')
    return
  }
  const target = account.value
  const base = `accounts/${encodeURIComponent(target?.sub ?? '')}`
  const version = { expected_version: target?.version, reason: note || undefined }
  const isTicket = value === 'activate' || value === 'reset'
  const path = value === 'create' ? 'accounts' : `${base}/${value === 'rename' ? 'login-name'
    : value === 'activate' ? 'activation-tickets' : value === 'reset' ? 'password-reset-tickets' : 'status'}`
  const body = value === 'create' ? { login_name: name } : value === 'rename' ? { ...version, login_name: name }
    : isTicket ? { ...version, delivery: delivery.value } : { ...version, status: value === 'disable' ? 'disabled' : 'active' }
  pending.value = { action: value, id: target?.sub ?? '', path, method: value === 'create' || isTicket ? 'POST' : 'PUT',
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
    if (retry && canRead.value && command.id) await readDetail(command.id)
    if (pending.value !== command || life.signal.aborted) return
    const result = await props.write<Account | Ticket>(command.path, command.key, command.body, life.signal, command.method)
    life.signal.throwIfAborted()
    if (pending.value !== command) return
    pending.value = undefined
    action.value = undefined
    if ('login_name' in result) {
      id.value = result.sub
      account.value = result
      feedback.value = command.action === 'create' ? '账号已创建。' : '账号变更已保存。'
    }
    else {
      ticket.value = result
      copied.value = false
      feedback.value = result.delivery_ref ? '已受理外部投递。' : '一次性票据已签发。'
      if (canRead.value) await readDetail(command.id)
    }
    if (canRead.value) await load([undefined])
  }
  catch (cause) {
    if (life.signal.aborted) return
    if (isAdminDenied(cause)) revoke()
    else if (isWriteUncertain(cause)) showError('提交结果待确认。重试将核对当前账号并沿用原提交。')
    else {
      pending.value = undefined
      const code = cause instanceof ApiError ? cause.code : undefined
      if (canRead.value && command.id && cause instanceof ApiError && [404, 409].includes(cause.status) && code !== 'LOGIN_NAME_CONFLICT') {
        await readDetail(command.id)
        if (denied.value || life.signal.aborted) return
        if (code === 'TICKET_ALREADY_ISSUED' || !allowed(command.action)) action.value = undefined
      }
      if (canRead.value && code === 'TICKET_ALREADY_ISSUED') await load([undefined])
      showError(adminError(cause), code === 'LOGIN_NAME_CONFLICT' || code === 'INVALID_LOGIN_NAME' ? 'login' : code === 'INVALID_REASON' ? 'reason' : '')
    }
  }
  finally { saving.value = false }
}

async function copyTicket() {
  const value = ticket.value?.ticket
  if (!value) return
  try {
    await navigator.clipboard.writeText(value)
    if (ticket.value?.ticket === value) copied.value = true
  }
  catch { showError('无法复制，请选中票据正文手动复制。') }
}

async function copyBindingNumber() {
  const current = account.value
  if (!current) return
  try {
    await navigator.clipboard.writeText(current.sub)
    if (account.value === current) feedback.value = '已复制成员绑定编号。'
  }
  catch {
    if (account.value === current) showError('未能复制成员绑定编号，请重试。')
  }
}

defineExpose({ canLeave })
onMounted(() => { if (canRead.value) void load() })
onUnmounted(() => { life.abort(); closeDetail() })
</script>

<template>
  <AdminDirectory title="账号管理" scope="全局账号" list-title="账号目录" :detail-open="detailOpen"
    :can-read="canRead" :loading="loading" :error="listError" :page-number="cursors.length"
    :count="page?.items.length" :has-next="!!page?.next_cursor" :read-at="page?.read_at" :filtered="filtered" :locked="locked"
    @previous="load(cursors.slice(0, -1))" @next="page?.next_cursor && load([...cursors, page.next_cursor])" @refresh="load()">
    <template #action><button v-if="allowed('create')" type="button" class="primary" :disabled="locked" @click="start('create')">新建账号</button></template>
    <template #unavailable>
      <p class="admin-state" role="status">当前账号没有查看全局账号目录的权限。</p>
      <button type="button" @click="emit('recheck')">重新核对权限</button>
    </template>
    <template #filters>
      <form class="admin-filters" @submit.prevent="filter">
        <label class="form-label admin-search">登录名<input v-model="loginSearch" placeholder="输入完整登录名" :disabled="locked"></label>
        <label class="form-label">账号状态<select v-model="statusFilter" :disabled="locked">
          <option value="">全部状态</option><option value="active">启用</option><option value="disabled">停用</option>
        </select></label>
        <button :disabled="locked">查询</button>
        <button v-if="filtered || loginSearch || statusFilter" type="button" class="quiet" :disabled="locked" @click="loginSearch = ''; statusFilter = ''; filter()">清除</button>
      </form>
    </template>
    <div class="table-scroll admin-table" role="region" aria-label="账号目录" tabindex="0">
      <table>
        <thead><tr><th scope="col">登录名</th><th scope="col">状态</th><th scope="col" class="admin-secondary-column">创建时间</th><th scope="col"><span class="visually-hidden">操作</span></th></tr></thead>
        <tbody><tr v-for="row in page?.items" :key="row.sub" :class="{ 'selected-row': id === row.sub }">
          <th scope="row"><bdi>{{ row.login_name }}</bdi></th>
          <td><span class="admin-status" :data-status="row.status">{{ row.status === 'active' ? '启用' : '停用' }}</span></td>
          <td class="admin-secondary-column"><time :datetime="row.created_at">{{ displayLocalTime(row.created_at) }}</time></td>
          <td class="admin-row-action"><button type="button" class="text-button" :aria-label="`查看账号 ${row.login_name}`" :disabled="locked" @click="open(row.sub)">查看</button></td>
        </tr></tbody>
      </table>
    </div>
    <template #detail>
      <div class="admin-detail-heading">
        <button type="button" class="subpage-back" :disabled="saving"
          @click="action && action !== 'create' ? (action = undefined, error = '', errorField = '') : ticket ? (ticket = undefined, copied = false) : (canLeave() && closeDetail())">
          {{ (action && action !== 'create') || ticket ? '← 返回账号详情' : '← 返回账号列表' }}
        </button>
        <h2>{{ action === 'create' ? '新建账号' : action ? titles[action] : ticket ? (ticket.ticket ? '一次性票据' : '投递回执') : '账号详情' }}</h2>
      </div>
      <p v-if="loadingDetail" role="status">正在读取账号详情…</p>
      <p v-if="feedback" role="status" class="notice">{{ feedback }}</p>
      <div v-if="error" ref="summary" class="notice notice-danger" role="alert" tabindex="-1">
        <p>{{ error }}</p>
        <button v-if="errorField === 'login'" type="button" class="text-button" @click="loginField?.focus()">检查登录名</button>
        <button v-if="errorField === 'reason'" type="button" class="text-button" @click="reasonField?.focus()">检查原因</button>
      </div>
      <button v-if="pending && !saving" type="button" @click="send(true)">重试原提交</button>
      <button v-if="id && !account && !loadingDetail && !pending && canRead" type="button" @click="error = ''; readDetail(id)">重读详情</button>
      <template v-if="account && !action && !ticket">
        <dl class="admin-detail-details">
          <div><dt>登录名</dt><dd><bdi>{{ account.login_name }}</bdi></dd></div>
          <div><dt>状态</dt><dd><span class="admin-status" :data-status="account.status === 'disabled' ? 'disabled' : account.activated_at ? 'active' : 'pending'">{{ account.status === 'disabled' ? '已停用' : account.activated_at ? '已激活' : '待激活' }}</span></dd></div>
          <div><dt>创建时间</dt><dd><time :datetime="account.created_at">{{ displayLocalTime(account.created_at) }}</time></dd></div>
          <div><dt>激活时间</dt><dd><time v-if="account.activated_at" :datetime="account.activated_at">{{ displayLocalTime(account.activated_at) }}</time><span v-else>—</span></dd></div>
        </dl>
        <div v-if="!loadingDetail" class="admin-detail-actions">
          <button v-for="item in availableActions" :key="item" type="button" @click="start(item)">{{ titles[item] }}</button>
          <button type="button" class="quiet" @click="copyBindingNumber">复制成员绑定编号</button>
        </div>
      </template>
      <div v-if="ticket" class="admin-ticket">
        <output v-if="ticket.ticket">{{ ticket.ticket }}</output>
        <p v-if="ticket.delivery_ref" class="admin-id">投递编号 {{ ticket.delivery_ref }}</p>
        <p>到期时间 <time :datetime="ticket.expires_at">{{ displayLocalTime(ticket.expires_at) }}</time></p>
        <p v-if="ticket.ticket" class="subline">通过受控渠道交给目标用户。关闭后将清除票据正文。</p>
        <div class="admin-detail-actions">
          <button v-if="ticket.ticket" type="button" @click="copyTicket">{{ copied ? '已复制' : '复制票据' }}</button>
          <button type="button" @click="ticket = undefined; copied = false">关闭回执</button>
        </div>
      </div>
      <form v-if="action" novalidate @submit.prevent="submit">
        <fieldset :disabled="saving || !!pending || loadingDetail || !allowed(action)">
          <p v-if="account" class="admin-confirm">为全局账号 <strong><bdi>{{ account.login_name }}</bdi></strong> 办理「{{ titles[action] }}」。<template v-if="action === 'disable'"> 停用将关闭现有会话，影响该账号在所有企业的登录与续期。</template><template v-if="action === 'activate' || action === 'reset'"> 重新签发会作废此前未使用的票据。</template></p>
          <label v-if="action === 'create' || action === 'rename'" class="form-label">{{ action === 'rename' ? '新登录名' : '登录名' }}
            <input ref="loginField" v-model="loginName" required :aria-invalid="errorField === 'login' || undefined">
            <span v-if="errorField === 'login'" class="notice-danger">{{ error }}</span>
          </label>
          <label v-if="action === 'activate' || action === 'reset'" class="form-label">投递方式
            <select v-model="delivery"><option value="manual">人工交付</option><option v-if="capabilities.includes('account.ticket.delivery.external')" value="external">外部投递</option></select>
          </label>
          <label v-if="action !== 'create'" class="form-label">{{ action === 'activate' ? '签发说明（可选）' : '办理原因' }}
            <textarea ref="reasonField" v-model="reason" rows="2" :required="action !== 'activate'" :aria-invalid="errorField === 'reason' || undefined" />
            <span v-if="errorField === 'reason'" class="notice-danger">{{ error }}</span>
          </label>
          <button class="primary">{{ saving ? '正在提交…' : '确认' + titles[action] }}</button>
        </fieldset>
        <button type="button" :disabled="saving || !!pending" @click="action === 'create' ? closeDetail() : (action = undefined, error = '', errorField = '')">取消办理</button>
      </form>
    </template>
  </AdminDirectory>
</template>
