<script setup lang="ts">
import type { ScopedRead, Write } from './api'
import type { Access } from './types'
import { computed, onUnmounted, ref, shallowRef, watch } from 'vue'
import { allPages, ApiError, message } from './api'
import { yuan } from './format'
import { newIdempotencyKey } from './idempotency'

const props = defineProps<{ orderId: string, read: ScopedRead, readOrder?: ScopedRead, write: Write }>()

interface Order {
  id: string
  kind: string
  doc_no: string
  partner_id: string
  partner_name: string
  business_date: string
  currency: string
  status: string
  coverage: string
  version: number
}
interface BankAccount {
  bank_account_id: string
  account_name: string
  bank_name?: string
  kind: string
  currency: string
  closed_on?: string
}
interface Receipt { settlement_id: string, status: string }

const uuid = /^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$/i
const order = shallowRef<Order>()
const accounts = shallowRef<BankAccount[]>([])
const draft = ref({ account: '', reference: '', date: '', amount: '', counterparty: '', suffix: '', evidence: '' })
const receipt = shallowRef<Receipt>()
const pending = shallowRef<{ key: string, body: string }>()
const loading = ref(false)
const saving = ref(false)
const error = ref('')
let request = new AbortController()

const amountMinor = computed(() => {
  const value = draft.value.amount.trim()
  if (!/^[0-9]{1,17}(\.[0-9]{1,2})?$/.test(value)) return undefined
  const [whole, fraction = ''] = value.split('.')
  const minor = BigInt(whole) * 100n + BigInt(fraction.padEnd(2, '0'))
  if (minor > 0n && minor <= 9223372036854775807n) return minor.toString()
})

async function currentOrder(signal: AbortSignal): Promise<Order> {
  if (!props.readOrder) throw new Error('请先授权进销存，再核对采购单。')
  if (!uuid.test(props.orderId)) throw new Error('采购单引用无效，请从原单重新进入。')
  const access = await props.read<Access>('me/access', signal)
  signal.throwIfAborted()
  if (!access.capabilities.includes('settlement.create')) throw new Error('当前岗位无权登记付款凭证。')
  const item = await props.readOrder<Order>(`purchase-orders/${props.orderId}`, signal)
  signal.throwIfAborted()
  if (item.id !== props.orderId || item.kind !== 'purchase_order' || item.currency !== 'CNY'
    || !uuid.test(item.partner_id) || item.coverage !== 'full' || !['confirmed', 'closed'].includes(item.status)) {
    throw new Error('需要核对整张已确认或已关闭的采购单。请从可见原单重新进入。')
  }
  return item
}

function paymentError(cause: unknown): string {
  if (cause instanceof ApiError) {
    if (cause.code === 'BANK_FLOW_CONFLICT') return '该银行账户的流水号已有登记，请核对原凭证。'
    if (cause.code === 'BANK_ACCOUNT_CLOSED') return '该银行账户已关闭，请刷新并核对原凭证。'
    if (cause.code === 'INVALID_BANK_BUSINESS_DATE') return '请核对银行流水日期和账户启用日期。'
    return message(cause)
  }
  return cause instanceof Error ? cause.message : message(cause)
}

async function load(): Promise<void> {
  request.abort()
  request = new AbortController()
  const signal = request.signal
  loading.value = true
  error.value = ''
  order.value = undefined
  accounts.value = []
  try {
    const item = await currentOrder(signal)
    const banks = await allPages<BankAccount>((path, query) => props.read(path, signal, query), 'bank-accounts', { kind: 'bank' })
    signal.throwIfAborted()
    accounts.value = banks.filter(bank => bank.kind === 'bank' && bank.currency === 'CNY' && !bank.closed_on && uuid.test(bank.bank_account_id))
    if (!accounts.value.some(bank => bank.bank_account_id === draft.value.account)) draft.value.account = ''
    order.value = item
  }
  catch (cause) { if (!signal.aborted) error.value = paymentError(cause) }
  finally { if (!signal.aborted) loading.value = false }
}

async function submit(): Promise<void> {
  const shown = order.value
  const amount = amountMinor.value
  const { account, reference, date, counterparty, suffix, evidence } = draft.value
  if (saving.value || !shown || !amount || !accounts.value.some(bank => bank.bank_account_id === account)
    || !reference.trim() || !date || !counterparty.trim() || !/^[A-Za-z0-9]{4}$/.test(suffix.trim()) || !evidence.trim()) return
  if (!window.confirm(`为采购单 ${shown.doc_no} 登记 ${yuan(amount)} 的已发生付款凭证草稿？`)) return
  const signal = request.signal
  saving.value = true
  error.value = ''
  try {
    const latest = await currentOrder(signal)
    if (latest.version !== shown.version || latest.partner_id !== shown.partner_id || latest.doc_no !== shown.doc_no) {
      order.value = undefined
      throw new Error('采购单已有更新，请重新读取并核对付款凭证。')
    }
    const body = JSON.stringify({ source: 'bank', bank_account_id: account, bank_reference: reference.trim(), bank_business_date: date,
      partner_id: latest.partner_id, book: 'supplier', direction: 'out', currency: 'CNY', amount_minor: amount,
      counterparty_name: counterparty.trim(), counterparty_last_four: suffix.trim(), evidence_ref: evidence.trim() })
    const submission = pending.value?.body === body ? pending.value : { key: newIdempotencyKey(), body }
    pending.value = submission
    const result = await props.write<Receipt>('settlements', submission.key, submission.body, signal)
    signal.throwIfAborted()
    receipt.value = result
    pending.value = undefined
  }
  catch (cause) {
    if (!signal.aborted) error.value = cause instanceof TypeError && pending.value
      ? '未收到财务回执，请保留原凭证信息后重试。'
      : paymentError(cause)
  }
  finally { if (!signal.aborted) saving.value = false }
}

watch(() => props.readOrder, () => void load(), { immediate: true })
onUnmounted(() => request.abort())
</script>

<template>
  <section class="operation-panel purchase-payment" data-ui aria-label="采购付款凭证">
    <div class="title-row">
      <h2>核对采购单</h2>
      <button v-if="!receipt" type="button" class="quiet" :disabled="loading || saving" @click="load">重新核对原单</button>
    </div>
    <p v-if="loading" class="subline" role="status">正在读取采购单和企业银行账户…</p>
    <p v-if="error" class="notice" role="alert">{{ error }}</p>
    <p v-if="receipt" class="notice" role="status">已登记凭证草稿 <span class="code">{{ receipt.settlement_id }}</span>。请由另一位有权成员复核。</p>
    <template v-else-if="order">
      <dl class="permissions">
        <dt>采购单</dt><dd>{{ order.doc_no }}</dd>
        <dt>供应商</dt><dd>{{ order.partner_name }}</dd>
        <dt>业务日期</dt><dd>{{ order.business_date }}</dd>
      </dl>
      <p class="subline">根据已核实的银行流水填写实付信息。凭证由另一位审批或对账成员复核，过账后可核销应付。</p>
      <p v-if="!accounts.length" class="subline" role="status">当前企业没有可登记人民币付款的银行账户。</p>
      <form v-else @submit.prevent="submit">
        <fieldset class="payment-fields" :disabled="saving">
          <legend class="visually-hidden">银行流水信息</legend>
          <label>企业银行账户
            <select v-model="draft.account" required>
              <option value="" disabled>选择账户</option>
              <option v-for="bank in accounts" :key="bank.bank_account_id" :value="bank.bank_account_id">
                {{ bank.account_name }}{{ bank.bank_name ? ` · ${bank.bank_name}` : '' }}
              </option>
            </select>
          </label>
          <label>银行流水号 <input v-model="draft.reference" maxlength="128" autocomplete="off" required></label>
          <label>流水日期 <input v-model="draft.date" type="date" required></label>
          <label>实付金额（元） <input v-model="draft.amount" inputmode="decimal" pattern="[0-9]+([.][0-9]{1,2})?" maxlength="20" autocomplete="off" required></label>
          <label>收款户名 <input v-model="draft.counterparty" maxlength="200" autocomplete="off" required></label>
          <label>收款账号后四位 <input v-model="draft.suffix" pattern="[A-Za-z0-9]{4}" maxlength="4" autocomplete="off" required></label>
          <label class="payment-wide">凭证附件引用 <input v-model="draft.evidence" maxlength="500" autocomplete="off" required></label>
        </fieldset>
        <button type="submit" class="primary" :disabled="saving || !amountMinor">{{ saving ? '正在登记…' : '登记付款凭证草稿' }}</button>
      </form>
    </template>
  </section>
</template>

<style scoped>
.payment-fields {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 14px 16px;
  min-inline-size: 0;
  margin: 18px 0 14px;
  padding: 0;
  border: 0;
}
.payment-fields label { display: grid; gap: 6px; min-width: 0; }
.payment-fields input, .payment-fields select { width: 100%; min-width: 0; }
.payment-wide { grid-column: 1 / -1; }
@media (max-width: 900px) {
  .payment-fields { grid-template-columns: repeat(2, minmax(0, 1fr)); }
}
@media (max-width: 640px) {
  .payment-fields { grid-template-columns: minmax(0, 1fr); }
  .payment-fields input, .payment-fields select { min-height: 44px; }
}
</style>
