<script setup lang="ts">
import type { ScopedRead } from './api'
import { onUnmounted, ref, shallowRef, watch } from 'vue'
import { message } from './api'
import { displayLocalTime } from './format'

const props = defineProps<{ read: ScopedRead }>()
interface Audit {
  request_id: string
  org_id: string
  actor_member_id: string
  account_subject?: string
  action: string
  subject_id: string
  http_status: number
  occurred_at: string
}

const requestId = ref('')
const audit = shallowRef<Audit>()
const error = ref('')
const loading = ref(false)
let request = new AbortController()
const uuid = /^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$/i
const actions: Record<string, string> = {
  'instruction.read': '读取资金指令', 'member.create': '添加财务成员',
  'member.roles': '调整财务成员岗位', 'member.status': '变更财务成员状态',
}
const outcomes: Record<number, string> = { 200: '成功', 201: '成功', 400: '参数无效', 403: '权限不足', 404: '记录不可见或不存在' }

function clear(): void {
  request.abort()
  audit.value = undefined
  error.value = ''
  loading.value = false
}
watch(requestId, clear, { flush: 'sync' })
onUnmounted(() => request.abort())

async function lookup(): Promise<void> {
  clear()
  const id = requestId.value.trim()
  if (!uuid.test(id)) {
    error.value = '请输入有效的报障编号。'
    return
  }
  request = new AbortController()
  const signal = request.signal
  loading.value = true
  try {
    const record = await props.read<Audit>(`request-audit/${id}`, signal)
    if (!signal.aborted) audit.value = record
  }
  catch (cause) { if (!signal.aborted) error.value = message(cause) }
  finally { if (!signal.aborted) loading.value = false }
}
</script>

<template>
  <section class="operation-panel">
    <div class="title-row"><h2>请求审计</h2></div>
    <form class="filters" @submit.prevent="lookup">
      <label>报障编号 <input v-model="requestId" class="code" size="38" autocomplete="off" required></label>
      <button type="submit" :disabled="loading">{{ loading ? '正在查找…' : '查找审计记录' }}</button>
    </form>
    <p v-if="error" role="alert" class="notice notice-danger">{{ error }}</p>
    <dl v-if="audit" class="permissions" aria-live="polite">
      <dt>请求编号</dt><dd class="code">{{ audit.request_id }}</dd>
      <dt>企业编号</dt><dd class="code">{{ audit.org_id }}</dd>
      <dt>操作账号</dt><dd class="code">{{ audit.account_subject || audit.actor_member_id }}</dd>
      <dt>操作</dt><dd>{{ actions[audit.action] || '财务请求' }}</dd>
      <dt>对象编号</dt><dd class="code">{{ audit.subject_id }}</dd>
      <dt>处理结果</dt><dd>{{ outcomes[audit.http_status] || '请核对请求结果' }}（HTTP {{ audit.http_status }}）</dd>
      <dt>请求时间</dt><dd><time :datetime="audit.occurred_at">{{ displayLocalTime(audit.occurred_at) }}</time></dd>
    </dl>
  </section>
</template>
