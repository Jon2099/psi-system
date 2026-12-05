<script setup lang="ts">
import type { Context } from './agent-api'
import type { ScopedRead, Write } from './api'
import type { Access } from './types'
import { computed, onMounted, onUnmounted, ref, shallowRef, watch } from 'vue'
import { ApiError, message } from './api'
import { yuan } from './format'
import PurchasePayment from './PurchasePayment.vue'
import FinanceRequestAudit from './FinanceRequestAudit.vue'
import { navigate } from './navigation'

const props = defineProps<{ read: ScopedRead, write: Write, readOrder?: ScopedRead, payoutOrder?: string, agentEnabled?: boolean }>()
const emit = defineEmits<{ ask: [value: { context: Context, label: string }, trigger: HTMLButtonElement], openSource: [href: string] }>()
interface Instruction {
  instruction_id: string
  request_id?: string
  kind: string
  status: string
  currency: string
  amount_minor: string
  original_payment_id?: string | null
  failure_code?: string | null
  merchant_id?: string | null
  channel?: {
    coverage: 'complete' | 'partial'
    missing?: string
    simulated?: boolean
    refund_balance?: { currency: string, refunded_minor: string, refundable_minor: string }
  }
}
const paymentPage = ref<InstanceType<typeof PurchasePayment>>()
defineExpose({
  canLeave: () => paymentPage.value?.canLeave() ?? true,
  draftStatus: () => paymentPage.value?.draftStatus(),
})

const instructionId = ref(new URLSearchParams(location.search).get('instruction') || '')
const normalizedInstructionId = computed(() => instructionId.value.trim().toLowerCase())
const instruction = shallowRef<Instruction>()
const instructionError = ref('')
const instructionRequestId = ref('')
const copyStatus = ref('')
const readingInstruction = ref(false)
let instructionRequest = new AbortController()
const uuid = /^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$/i
const instructionKinds: Record<string, string> = { payout: '付款', collection: '收款', refund: '退款' }
const instructionStates: Record<string, string> = {
  succeeded: '已确认成功', failed: '失败', draft: '草稿', approved: '已批准',
  rejected: '已驳回', processing: '处理中', review: '待复核', cancelled: '已取消', unknown: '待核实',
}
const failureLabels: Record<string, string> = {
  REFUND_UNAVAILABLE: '退款金额超过当前可退款余额。',
  INVALID_PAYMENT_COMMAND: '渠道无法处理这笔指令。',
  RETRY_STOPPED: '已停止重试，指令未能完成。',
}
const channelLimits: Record<string, string> = {
  restricted: '当前权限无法核实渠道结果。',
  not_yet_observed: '渠道尚未返回可核实的结果。',
  source_unavailable: '渠道暂不可读，请稍后重新查询。',
}
const instructionTone = computed(() => {
  const status = instruction.value?.status
  if (status === 'failed' || status === 'rejected' || status === 'cancelled') return 'blocked'
  return status === 'succeeded' ? 'qualified' : 'pending'
})

function clearInstruction(): void {
  instructionRequest.abort()
  instruction.value = undefined
  instructionError.value = ''
  instructionRequestId.value = ''
  copyStatus.value = ''
  readingInstruction.value = false
}

watch(normalizedInstructionId, (id) => {
  clearInstruction()
  const url = new URL(location.href)
  const loaded = url.searchParams.get('instruction')
  if (loaded && loaded.toLowerCase() !== id) {
    url.searchParams.delete('instruction')
    navigate(url)
  }
}, { flush: 'sync' })

async function loadInstruction(): Promise<void> {
  if (loading.value || !canReadInstructions.value) return
  clearInstruction()
  instructionRequest = new AbortController()
  const signal = instructionRequest.signal
  const id = normalizedInstructionId.value
  if (!uuid.test(id)) {
    instructionError.value = '请输入有效的资金指令 ID。'
    return
  }
  readingInstruction.value = true
  try {
    const item = await props.read<Instruction>(`fund-instructions/${id}`, signal, { include_channel: 'true' })
    signal.throwIfAborted()
    instruction.value = item
    instructionRequestId.value = item.request_id ?? ''
    const url = new URL(location.href)
    url.searchParams.set('instruction', id)
    navigate(url)
  }
  catch (error) {
    if (!signal.aborted) {
      instructionError.value = message(error)
      if (error instanceof ApiError) instructionRequestId.value = error.requestId ?? ''
    }
  }
  finally { if (!signal.aborted) readingInstruction.value = false }
}

async function openOriginal(id: string): Promise<void> {
  instructionId.value = id
  await loadInstruction()
}

async function copyRequestId(): Promise<void> {
  const id = instructionRequestId.value
  if (!id) return
  try {
    await navigator.clipboard.writeText(id)
    if (instructionRequestId.value === id) copyStatus.value = '已复制报障编号。'
  }
  catch {
    if (instructionRequestId.value === id) copyStatus.value = '请选择编号文字后复制。'
  }
}

function instructionAmount(amount: string, currency: string): string {
  return currency === 'CNY' ? yuan(amount) : `${amount} (${currency} 最小单位)`
}
const read = props.read
const data = shallowRef<Access>()
const loading = ref(true)
const error = ref('')
let request = new AbortController()
const roles: Record<string, string> = {
  cashier: '出纳', approver: '审批', allocator: '核销', viewer: '只读', reconciler: '对账', admin: '财务管理员',
}
const capabilityLabels: Record<string, string> = {
  'member.directory.read': '查看财务成员',
  'member.roles.replace': '调整财务成员岗位',
  'member.status.update': '启用或停用财务成员',
  'bank_account.write': '维护银行账户',
  'settlement.create': '登记收付款凭证',
  'instruction.create': '创建资金指令',
  'instruction.retry': '重试资金指令',
  'opening.create': '录入财务期初',
  'instruction.approve': '审批资金指令',
  'instruction.reject': '驳回资金指令',
  'instruction.confirm': '确认资金指令结果',
  'settlement.review': '复核收付款凭证',
  'payee.verify': '核验收款方',
  'opening.approve': '审批财务期初',
  'allocation.create': '登记核销',
  'allocation.reverse': '撤销核销',
  'reconciliation.read': '查看对账记录',
  'reconciliation.resolve': '处理对账差异',
  'open_item.read': '查看应收应付',
  'settlement.read': '查看收付款凭证',
  'instruction.read': '查看资金指令',
  'allocation.read': '查看核销记录',
}
const capabilities = computed(() => [...new Set(data.value?.capabilities)])
const labeledCapabilities = computed(() => capabilities.value.filter(cap => Object.hasOwn(capabilityLabels, cap)))
const canReadInstructions = computed(() => capabilities.value.includes('instruction.read'))

async function load(): Promise<void> {
  request.abort()
  request = new AbortController()
  const signal = request.signal
  const id = normalizedInstructionId.value
  const restoreInstruction = !!id && (instruction.value?.instruction_id === id
    || new URLSearchParams(location.search).get('instruction')?.toLowerCase() === id)
  clearInstruction()
  data.value = undefined
  error.value = ''
  loading.value = true
  try {
    const access = await read<Access>('me/access', signal)
    signal.throwIfAborted()
    data.value = access
  }
  catch (cause) {
    if (!signal.aborted) error.value = message(cause)
  }
  finally {
    if (!signal.aborted) loading.value = false
  }
  if (!signal.aborted && restoreInstruction && normalizedInstructionId.value === id) {
    await loadInstruction()
  }
}

function foreground(): void {
  if (!document.hidden && !props.payoutOrder) void load()
}

onMounted(() => {
  document.addEventListener('visibilitychange', foreground)
})
onUnmounted(() => {
  request.abort()
  instructionRequest.abort()
  document.removeEventListener('visibilitychange', foreground)
})
watch(() => props.payoutOrder, (order) => {
  if (order) {
    request.abort()
    clearInstruction()
  }
  else void load()
}, { immediate: true })
</script>

<template>
  <section class="inventory">
    <template v-if="payoutOrder">
      <div class="title-row"><h1>采购付款凭证</h1></div>
      <PurchasePayment ref="paymentPage" :key="payoutOrder" :order-id="payoutOrder" :read="read" :read-order="readOrder" :write="write"
        @open-source="emit('openSource', $event)" />
    </template>
    <template v-else-if="instruction">
      <header class="subpage-bar">
        <div class="subpage-leading">
          <button type="button" class="subpage-back" @click="instruction = undefined; instructionRequestId = ''; copyStatus = ''">← 返回财务权限</button>
          <div class="subpage-title">
            <h1>资金指令 <span class="code">{{ instruction.instruction_id }}</span></h1>
          </div>
        </div>
        <button v-if="agentEnabled" type="button" @click="emit('ask', {
          context: { reference: { kind: 'instruction', id: instruction.instruction_id } },
          label: (instructionKinds[instruction.kind] || '资金') + '指令 ' + instruction.instruction_id,
        }, $event.currentTarget as HTMLButtonElement)">问这张单</button>
      </header>
      <div v-if="instructionRequestId" class="instruction-request-reference">
        <span>报障编号 <code>{{ instructionRequestId }}</code></span>
        <button type="button" class="quiet" @click="copyRequestId">复制报障编号</button>
        <span v-if="copyStatus" role="status">{{ copyStatus }}</span>
      </div>
      <dl class="detail-grid">
        <div><dt>已读取指令号</dt><dd class="code">{{ instruction.instruction_id }}</dd></div>
        <div><dt>类型</dt><dd>{{ instructionKinds[instruction.kind] || instruction.kind }}</dd></div>
        <div><dt>当前状态</dt><dd><span class="pill" :data-state="instructionTone">{{ instructionStates[instruction.status] || '状态待确认' }}</span></dd></div>
        <div><dt>指令金额</dt><dd class="code">{{ instructionAmount(instruction.amount_minor, instruction.currency) }}</dd></div>
        <div v-if="instruction.kind === 'refund' && instruction.original_payment_id">
          <dt>原收款指令</dt><dd><button type="button" class="text-button" @click="openOriginal(instruction.original_payment_id)">
            查看原收款 · <span class="code">{{ instruction.original_payment_id }}</span>
          </button></dd>
        </div>
        <div v-if="instruction.status === 'failed' && instruction.failure_code">
          <dt>失败原因</dt><dd>{{ failureLabels[instruction.failure_code] || '指令未能完成，请联系财务核实。' }}</dd>
        </div>
        <template v-if="instruction.merchant_id && instruction.channel">
          <div><dt>渠道核实</dt><dd>{{ instruction.channel.coverage === 'complete'
            ? instruction.channel.simulated ? '模拟回执，仅供联调' : '已读取渠道记录'
            : channelLimits[instruction.channel.missing || ''] || '渠道结果待核实。' }}</dd></div>
          <template v-if="instruction.kind === 'collection' || instruction.kind === 'refund'">
            <template v-if="instruction.channel.coverage === 'complete' && instruction.channel.refund_balance">
              <div><dt>累计已退</dt><dd class="code">{{ instructionAmount(instruction.channel.refund_balance.refunded_minor, instruction.channel.refund_balance.currency) }}</dd></div>
              <div><dt>当前可退</dt><dd class="code">{{ instructionAmount(instruction.channel.refund_balance.refundable_minor, instruction.channel.refund_balance.currency) }}</dd></div>
            </template>
            <div v-else>
              <dt>退款余额</dt><dd>{{ instruction.channel.coverage === 'complete' || instruction.channel.missing === 'restricted'
                ? '当前权限下不可查看。' : '待读取渠道记录。' }}</dd>
            </div>
          </template>
        </template>
      </dl>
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
      <dl v-if="data" class="detail-grid">
        <div><dt>当前岗位</dt><dd>{{ data.roles.map(role => roles[role] || role).join('、') || '无' }}</dd></div>
        <div><dt>当前权限</dt><dd>
          <div v-if="labeledCapabilities.length" class="capability-list">
            <span v-for="cap in labeledCapabilities" :key="cap" class="capability-chip">{{ capabilityLabels[cap] }}</span>
          </div>
          <span v-else>{{ capabilities.length ? '已授权' : '无' }}</span>
        </dd></div>
      </dl>
      <section v-if="agentEnabled || instructionId || canReadInstructions" class="operation-panel">
        <h2>资金指令</h2>
        <form class="filters" @submit.prevent="loadInstruction">
          <label>指令 ID <input v-model="instructionId" class="code" size="38" placeholder="输入 36 位资金指令 UUID" autocomplete="off"
            :disabled="!canReadInstructions" :aria-describedby="!canReadInstructions ? 'finance-instruction-access' : undefined" required></label>
          <button type="submit" :disabled="loading || !canReadInstructions || readingInstruction">读取当前原单</button>
        </form>
        <p v-if="!canReadInstructions" id="finance-instruction-access" class="subline">当前岗位没有查看资金指令的权限。</p>
        <p v-if="instructionError" role="alert" class="notice notice-danger">{{ instructionError }}</p>
        <div v-if="instructionRequestId" class="instruction-request-reference">
          <span>报障编号 <code>{{ instructionRequestId }}</code></span>
          <button type="button" class="quiet" @click="copyRequestId">复制报障编号</button>
          <span v-if="copyStatus" role="status">{{ copyStatus }}</span>
        </div>
      </section>
      <FinanceRequestAudit v-if="data?.roles.includes('admin')" :read="read" />
    </template>
  </section>
</template>

<style scoped>
.instruction-request-reference { display: flex; flex-wrap: wrap; align-items: center; gap: 4px 12px; margin-top: 8px; font-size: 13px; }
.instruction-request-reference code { margin-inline-start: 4px; overflow-wrap: anywhere; }
</style>
