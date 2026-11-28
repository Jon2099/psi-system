<script setup lang="ts">
import type { Context } from './agent-api'
import type { ScopedRead, Write } from './api'
import type { Access } from './types'
import { onMounted, onUnmounted, ref, shallowRef, watch } from 'vue'
import { message } from './api'
import { yuan } from './format'
import PurchasePayment from './PurchasePayment.vue'
import { navigate } from './navigation'

const props = defineProps<{ read: ScopedRead, write: Write, readOrder?: ScopedRead, payoutOrder?: string, agentEnabled?: boolean }>()
const emit = defineEmits<{ ask: [value: { context: Context, label: string }, trigger: HTMLButtonElement] }>()
interface Instruction { instruction_id: string, kind: string, status: string, currency: string, amount_minor: string }
const paymentPage = ref<InstanceType<typeof PurchasePayment>>()
defineExpose({
  canLeave: () => paymentPage.value?.canLeave() ?? true,
  draftStatus: () => paymentPage.value?.draftStatus(),
})

const instructionId = ref(new URLSearchParams(location.search).get('instruction') || '')
const instruction = shallowRef<Instruction>()
const instructionError = ref('')
const readingInstruction = ref(false)
let instructionRequest = new AbortController()
const uuid = /^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$/i
const instructionKinds: Record<string, string> = { payout: '付款', collection: '收款', refund: '退款' }
const instructionStates: Record<string, string> = {
  succeeded: '已确认成功', failed: '失败', draft: '草稿', approved: '已批准',
  rejected: '已驳回', processing: '处理中', review: '待复核', cancelled: '已取消',
}

async function loadInstruction(): Promise<void> {
  instructionRequest.abort()
  instructionRequest = new AbortController()
  const signal = instructionRequest.signal
  const id = instructionId.value.trim()
  instructionError.value = ''
  instruction.value = undefined
  if (!uuid.test(id)) {
    instructionError.value = '请输入有效的资金指令 ID。'
    return
  }
  readingInstruction.value = true
  try {
    const item = await props.read<Instruction>(`fund-instructions/${id}`, signal)
    signal.throwIfAborted()
    instruction.value = item
    const url = new URL(location.href)
    url.searchParams.set('instruction', id)
    navigate(url)
  }
  catch (error) { if (!signal.aborted) instructionError.value = message(error) }
  finally { if (!signal.aborted) readingInstruction.value = false }
}
const read = props.read
const data = shallowRef<Access>()
const loading = ref(true)
const error = ref('')
let request = new AbortController()
const roles: Record<string, string> = {
  cashier: '出纳', approver: '审批', allocator: '核销', viewer: '只读', reconciler: '对账', admin: '财务管理员',
}

async function load(): Promise<void> {
  request.abort()
  request = new AbortController()
  const signal = request.signal
  data.value = undefined
  error.value = ''
  loading.value = true
  try {
    data.value = await read<Access>('me/access', signal)
  }
  catch (cause) {
    if (!signal.aborted) error.value = message(cause)
  }
  finally {
    if (!signal.aborted) loading.value = false
  }
}

function foreground(): void {
  if (!document.hidden && !props.payoutOrder) {
    void load()
    if (instruction.value) void loadInstruction()
  }
}

onMounted(() => {
  if (!props.payoutOrder && instructionId.value) void loadInstruction()
  document.addEventListener('visibilitychange', foreground)
})
onUnmounted(() => {
  request.abort()
  instructionRequest.abort()
  document.removeEventListener('visibilitychange', foreground)
})
watch(() => props.payoutOrder, (order) => {
  if (order) request.abort()
  else void load()
}, { immediate: true })
</script>

<template>
  <section class="inventory">
    <template v-if="payoutOrder">
      <div class="title-row"><h1>采购付款凭证</h1></div>
      <PurchasePayment ref="paymentPage" :key="payoutOrder" :order-id="payoutOrder" :read="read" :read-order="readOrder" :write="write" />
    </template>
    <template v-else>
      <div class="title-row">
        <h1>财务权限</h1>
        <button type="button" :disabled="loading" @click="load">
          <svg class="icon" viewBox="0 0 24 24" aria-hidden="true"><path d="M21 12a9 9 0 1 1-2.64-6.36" /><path d="M21 3v6h-6" /></svg>
          <span>刷新权限</span>
        </button>
      </div>
      <p v-if="loading" role="status" class="loading-bar"><span class="spinner" aria-hidden="true" />正在读取财务岗位…</p>
      <p v-else-if="error" role="alert" class="notice notice-danger">{{ error }}</p>
      <dl v-if="data" class="permissions">
        <dt>当前岗位</dt>
        <dd>{{ data.roles.map(role => roles[role] || role).join('、') || '无' }}</dd>
        <dt>当前权限</dt>
        <dd>
          <div v-if="data.capabilities.length" class="capability-list">
            <span v-for="cap in data.capabilities" :key="cap" class="capability-chip">{{ cap }}</span>
          </div>
          <span v-else>无</span>
        </dd>
      </dl>
      <section v-if="agentEnabled || instructionId" class="operation-panel">
        <div class="title-row">
          <h2>资金指令</h2>
          <button v-if="agentEnabled && instruction" type="button" @click="emit('ask', {
            context: { reference: { kind: 'instruction', id: instruction.instruction_id } },
            label: (instructionKinds[instruction.kind] || '资金') + '指令',
          }, $event.currentTarget as HTMLButtonElement)">问这张单</button>
        </div>
        <form class="filters" @submit.prevent="loadInstruction">
          <label>指令 ID <input v-model="instructionId" class="code" size="38" placeholder="输入 36 位资金指令 UUID" autocomplete="off" required></label>
          <button type="submit" :disabled="readingInstruction">读取当前原单</button>
        </form>
        <p v-if="instructionError" role="alert" class="notice notice-danger">{{ instructionError }}</p>
        <dl v-if="instruction" class="permissions">
          <dt>类型</dt><dd>{{ instructionKinds[instruction.kind] || instruction.kind }}</dd>
          <dt>当前状态</dt><dd><span class="pill" :data-state="['failed', 'rejected', 'cancelled'].includes(instruction.status) ? 'blocked' : ['draft', 'review', 'processing'].includes(instruction.status) ? 'pending' : 'qualified'">{{ instructionStates[instruction.status] || instruction.status }}</span></dd>
          <dt>指令金额</dt><dd class="code">{{ instruction.currency === 'CNY' ? yuan(instruction.amount_minor) : instruction.amount_minor + ' (' + instruction.currency + ' 最小单位)' }}</dd>
        </dl>
      </section>
    </template>
  </section>
</template>
