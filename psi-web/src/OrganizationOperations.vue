<script setup lang="ts">
import type { ScopedRead, Write } from './api'
import { computed, nextTick, onMounted, onUnmounted, ref, shallowRef } from 'vue'
import { ApiError } from './api'
import { adminError, isAdminDenied, isWriteUncertain, useAdminDirectory, uuidPattern } from './admin-directory'
import { newIdempotencyKey } from './idempotency'
import AdminDirectory from './AdminDirectory.vue'

type Mode = 'first' | 'recovery' | 'additional'
interface Organization { org_id: string, name: string, timezone: string, admin_bindings: number, enabled_bindings: number }
interface Detail { organization: Organization, allowed_mode: Mode | null }
interface Account { sub: string, login_name: string }
interface Submission { path: string, key: string, body: string, creating?: boolean }

const props = defineProps<{ read: ScopedRead, write: Write, lookup: ScopedRead }>()
const emit = defineEmits<{ recheck: [] }>()
const life = new AbortController()
const base = 'platform/organizations'
const q = ref('')
const filtered = ref(false)
const org = shallowRef<Organization>()
const detail = shallowRef<Detail>()
const detailLoading = ref(false)
const accountLoading = ref(false)
const denied = ref(false)
const login = ref('')
const reason = ref('')
const pending = shallowRef<Submission>()
const editing = ref(false)
const creating = ref(false)
const organizationId = ref('')
const name = ref('')
const timezone = ref('Asia/Shanghai')
const saving = ref(false)
const error = ref('')
const feedback = ref('')
const summary = ref<HTMLElement>()
let detailRequest: AbortController | undefined
let accountRequest: AbortController | undefined
const directory = useAdminDirectory<Organization>(props.read, base, adminError, revoke)
const { page, cursors, loading, error: listError, load } = directory
const locked = computed(() => editing.value || creating.value || saving.value || !!pending.value)
const bindingTitles: Record<Mode, string> = {
  first: '绑定首任管理员', recovery: '恢复企业管理员', additional: '添加企业管理员',
}
const title = computed(() => bindingTitles[detail.value?.allowed_mode ?? 'additional'])

function showError(text: string) {
  error.value = text
  void nextTick(() => summary.value?.focus())
}

function revoke() {
  denied.value = true
  directory.clear()
  close()
}

function filter() {
  if (locked.value) return
  const search = q.value.trim()
  filtered.value = !!search
  void load([undefined], { q: search || undefined })
}

function backToDetail() {
  accountRequest?.abort()
  accountLoading.value = false
  editing.value = false
  creating.value = false
  pending.value = undefined
  login.value = ''
  reason.value = ''
  error.value = ''
}

function close() {
  detailRequest?.abort()
  detailLoading.value = false
  org.value = undefined
  detail.value = undefined
  feedback.value = ''
  backToDetail()
}

function canLeave() {
  return !saving.value && (!locked.value || window.confirm('本次企业变更尚未保存或结果待确认。确认离开？'))
}

async function readDetail(record: Organization) {
  detailRequest?.abort()
  detailRequest = new AbortController()
  const signal = AbortSignal.any([detailRequest.signal, life.signal])
  org.value = record
  detail.value = undefined
  detailLoading.value = true
  error.value = ''
  try {
    const response = await props.read<Detail>(`${base}/${record.org_id}`, signal)
    signal.throwIfAborted()
    detail.value = response
    org.value = response.organization
  }
  catch (cause) {
    if (signal.aborted) return
    if (isAdminDenied(cause)) revoke()
    else showError(adminError(cause))
  }
  finally { if (!signal.aborted) detailLoading.value = false }
}

async function submit() {
  const record = detail.value
  if (!record?.allowed_mode || saving.value || pending.value || accountLoading.value) return
  const loginName = login.value.trim()
  const note = reason.value.trim()
  if (!loginName) {
    showError('请输入要添加的账号登录名。')
    return
  }
  if (!note || [...note].length > 500) {
    showError('请输入办理原因，最多 500 个字符。')
    return
  }
  accountRequest = new AbortController()
  const signal = AbortSignal.any([accountRequest.signal, life.signal])
  accountLoading.value = true
  error.value = ''
  try {
    const { sub } = await props.lookup<Account>('organization-admin-candidate', signal, { login_name: loginName })
    signal.throwIfAborted()
    if (!uuidPattern.test(sub) || /^0{8}(?:-0{4}){3}-0{12}$/.test(sub)) {
      showError('无法确认目标账号，请重新提交。')
      return
    }
    pending.value = { path: `${base}/${record.organization.org_id}/administrator`, key: newIdempotencyKey(),
      body: JSON.stringify({ subject: sub, mode: record.allowed_mode, reason: note }) }
    void send()
  }
  catch (cause) {
    if (!signal.aborted) showError(cause instanceof ApiError && cause.status === 404 ? '没有找到可任命的已激活账号。' : adminError(cause))
  }
  finally { if (!signal.aborted) accountLoading.value = false }
}

function startCreate() {
  if (locked.value) return
  close()
  const random = crypto.getRandomValues(new Uint8Array(16))
  random[6] = (random[6] & 0x0f) | 0x40
  random[8] = (random[8] & 0x3f) | 0x80
  const hex = Array.from(random, byte => byte.toString(16).padStart(2, '0')).join('')
  organizationId.value = `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`
  name.value = ''
  timezone.value = 'Asia/Shanghai'
  creating.value = true
}

function create() {
  if (saving.value || pending.value) return
  const company = name.value.trim()
  const zone = timezone.value.trim()
  const note = reason.value.trim()
  if (!company || [...company].length > 128 || !zone || zone.length > 64 || !note || [...note].length > 500) {
    showError('请输入企业名称、时区和办理原因。名称最多 128 个字符，原因最多 500 个字符。')
    return
  }
  pending.value = { path: base, key: newIdempotencyKey(), creating: true,
    body: JSON.stringify({ org_id: organizationId.value, name: company, timezone: zone, reason: note }) }
  void send()
}

async function send() {
  const operation = pending.value
  const current = org.value
  if (!operation || saving.value) return
  saving.value = true
  error.value = ''
  try {
    const result = await props.write<Organization>(operation.path, operation.key, operation.body, life.signal)
    life.signal.throwIfAborted()
    backToDetail()
    feedback.value = operation.creating ? '企业已创建，可继续绑定首任管理员。' : '企业管理员关联已保存。'
    await readDetail(operation.creating ? result : current ?? result)
    if (!denied.value) await load([undefined])
  }
  catch (cause) {
    if (life.signal.aborted) return
    if (isAdminDenied(cause)) revoke()
    else if (isWriteUncertain(cause)) showError('提交结果待确认。重试将沿用原提交。')
    else {
      pending.value = undefined
      if (!operation.creating && current && cause instanceof ApiError && cause.status === 409 && cause.code !== 'IDEMPOTENCY_CONFLICT') {
        await readDetail(current)
        if (!denied.value) showError('企业管理员状态已变化，或目标成员已停用。请核对企业和目标账号。')
      }
      else showError(cause instanceof ApiError && cause.status === 422 ? (operation.creating ? '请核对企业名称、时区和办理原因。' : '目标账号必须已启用且已激活。') : adminError(cause))
    }
  }
  finally { saving.value = false }
}

defineExpose({ canLeave })
onMounted(() => { void load() })
onUnmounted(() => { life.abort(); close() })
</script>

<template>
  <AdminDirectory title="企业管理" scope="新建企业与分配企业管理员" list-title="企业目录"
    :detail-open="!!org || creating" :can-read="!denied" :loading="loading" :error="listError" :page-number="cursors.length"
    :count="page?.items.length" :has-next="!!page?.next_cursor" :read-at="page?.read_at" :filtered="filtered" :locked="locked"
    @previous="load(cursors.slice(0, -1))" @next="page?.next_cursor && load([...cursors, page.next_cursor])" @refresh="load()">
    <template #action>
      <button v-if="!denied" type="button" class="primary" :disabled="locked" @click="startCreate">新建企业</button>
    </template>
    <template #unavailable>
      <p class="admin-state" role="status">当前授权无法查看企业管理目录。</p>
      <button type="button" @click="emit('recheck')">重新核对权限</button>
    </template>
    <template #filters>
      <form class="admin-filters" @submit.prevent="filter">
        <label class="form-label admin-search">企业名称或 ID<input v-model="q" type="search" :disabled="locked"></label>
        <button :disabled="locked">查询</button>
        <button v-if="q || filtered" type="button" class="quiet" :disabled="locked" @click="q = ''; filter()">清除</button>
      </form>
    </template>
    <div class="table-scroll admin-table" role="region" aria-label="企业目录" tabindex="0">
      <table>
        <thead><tr><th scope="col">企业 / ID</th><th scope="col">启用 / 全部绑定</th><th scope="col" class="admin-secondary-column">企业时区</th><th scope="col"><span class="visually-hidden">操作</span></th></tr></thead>
        <tbody><tr v-for="row in page?.items" :key="row.org_id" :class="{ 'selected-row': org?.org_id === row.org_id }">
          <th scope="row"><bdi>{{ row.name }}</bdi><div class="admin-id">{{ row.org_id }}</div></th>
          <td>{{ row.enabled_bindings }} / {{ row.admin_bindings }}</td>
          <td class="admin-secondary-column">{{ row.timezone }}</td>
          <td class="admin-row-action"><button type="button" class="text-button" :disabled="locked" :aria-label="`查看企业 ${row.name}`" @click="feedback = ''; readDetail(row)">查看</button></td>
        </tr></tbody>
      </table>
    </div>
    <template #detail>
      <div class="admin-detail-heading">
        <button type="button" class="subpage-back" :disabled="saving"
          @click="editing ? (canLeave() && (editing = false, error = '')) : (canLeave() && close())">
          {{ editing ? '← 返回企业详情' : '← 返回企业列表' }}
        </button>
        <h2>{{ creating ? '新建企业' : editing ? title : '企业详情' }}</h2>
      </div>
      <p v-if="detailLoading" role="status">正在核对管理员状态…</p>
      <p v-if="feedback" role="status" class="notice">{{ feedback }}</p>
      <p v-if="error" ref="summary" class="notice notice-danger" role="alert" tabindex="-1">{{ error }}</p>
      <form v-if="creating" @submit.prevent="create">
        <fieldset :disabled="saving || !!pending">
          <label class="form-label">企业名称<input v-model="name" required></label>
          <label class="form-label">企业时区<input v-model="timezone" required></label>
          <label class="form-label">办理原因<textarea v-model="reason" rows="2" required /></label>
          <button class="primary">{{ saving ? '正在创建…' : '确认新建企业' }}</button>
        </fieldset>
      </form>
      <dl v-if="org && !editing" class="admin-detail-details">
        <div><dt>企业名称</dt><dd><bdi>{{ org.name }}</bdi></dd></div>
        <div><dt>企业 ID</dt><dd class="admin-id">{{ org.org_id }}</dd></div>
        <div><dt>管理员状态</dt><dd>{{ detail ? detail.allowed_mode === 'first' ? '尚未绑定管理员' : detail.allowed_mode === 'recovery' ? '暂无有效管理员' : '已有管理员' : '—' }}</dd></div>
      </dl>
      <button v-if="pending && !saving" type="button" @click="send">重试原提交</button>
      <button v-else-if="org && !detail && !detailLoading" type="button" @click="readDetail(org)">重新核对管理员状态</button>
      <button v-if="detail?.allowed_mode && !editing" class="primary" type="button" @click="editing = true; feedback = ''; error = ''">{{ title }}</button>
      <template v-if="editing">
        <form v-if="detail?.allowed_mode" @submit.prevent="submit">
          <fieldset :disabled="saving || !!pending || detailLoading || accountLoading">
            <label class="form-label">管理员登录名
              <input v-model="login" placeholder="输入完整登录名" required>
            </label>
            <label class="form-label">办理原因<textarea v-model="reason" rows="2" required /></label>
            <div class="actions">
              <button class="primary">{{ saving ? '正在提交…' : accountLoading ? '正在核对账号…' : '确认' + title }}</button>
              <button type="button" :disabled="saving || !!pending" @click="canLeave() && (editing = false, error = '')">取消办理</button>
            </div>
          </fieldset>
        </form>
      </template>
    </template>
  </AdminDirectory>
</template>
