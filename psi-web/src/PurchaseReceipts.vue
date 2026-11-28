<script setup lang="ts">
import type { Context } from './agent-api'
import type { ScopedRead, Write } from './api'
import type { Order, OrderDetail, Product, Receipt, ReceiptHead, ReceiptInput, Warehouse } from './receiving'
import type { Access, Page } from './types'
import { computed, onMounted, onUnmounted, ref, shallowRef, watch } from 'vue'
import { allPages, ApiError, message } from './api'
import { quantity } from './format'
import { newIdempotencyKey } from './idempotency'
import ReceiptDraft from './ReceiptDraft.vue'
import { remaining, unscaled } from './receiving'
import { navigate } from './navigation'

interface Command {
  kind: 'draft' | 'post' | 'confirm'
  path: string
  key: string
  payload: string
}

const props = defineProps<{ read: ScopedRead, write: Write, agentEnabled?: boolean }>()
const emit = defineEmits<{ ask: [value: { context: Context, label: string }, trigger: HTMLButtonElement] }>()
const read = props.read
const write = props.write
const access = shallowRef<Access>()
const warehouses = shallowRef(new Map<string, Warehouse>())
const products = shallowRef(new Map<string, Product>())
const list = shallowRef<Page<Order>>()
const order = shallowRef<OrderDetail>()
const receipt = shallowRef<Receipt>()
const firstLine = ref('')
const operation = shallowRef<Command>()
const status = ref('')
const documentNo = ref('')
const cursor = ref<(string | undefined)[]>([undefined])
const loading = ref(true)
const loadingDetail = ref(false)
const sending = ref(false)
const listError = ref('')
const detailError = ref('')
const submissionError = ref('')
const information = ref('')
const life = new AbortController()
let directory = new AbortController()
let detail = new AbortController()
let detailRevision = 0

const statusText: Record<string, string> = { draft: '草稿', confirmed: '已确认', closed: '已关闭', cancelled: '已取消', posted: '已过账' }
const financeText: Record<string, string> = { pending: '待入账', booked: '已入账', needs_review: '需财务复核', reversed: '已冲销' }
const qualityText: Record<string, string> = { qualified: '合格', pending: '待检', quarantined: '隔离' }
const reasons: Record<string, string> = {
  quarantine_warehouse: '收货仓为隔离仓', lot_recalled: '批次已召回', inspection_required: '商品要求质检',
  dates_unverified: '标签日期待核验', insufficient_shelf_life: '剩余效期不足',
}
const canRead = computed(() => access.value?.capabilities.includes('purchase.read'))
const canCreate = computed(() => access.value?.capabilities.includes('receipt.create') && order.value?.status === 'confirmed')
const locked = computed(() => sending.value || operation.value !== undefined)

function keepRoute(): void {
  const url = new URL(location.href)
  for (const [key, value] of [['order', order.value?.id], ['receipt', receipt.value?.id]] as const) {
    if (value) url.searchParams.set(key, value)
    else url.searchParams.delete(key)
  }
  navigate(url)
}

function canLeave(): boolean {
  if (sending.value) return false
  if (operation.value) return window.confirm('提交结果待确认。离开后请从原采购单核对已生成的收货单。确认离开？')
  return !firstLine.value || window.confirm('本次收货录入尚未保存。确认离开？')
}
function draftStatus(): 'pending' | 'editing' | undefined {
  if (operation.value) return 'pending'
  if (firstLine.value) return 'editing'
}
defineExpose({ canLeave, draftStatus })

function beforeUnload(event: BeforeUnloadEvent): void {
  event.preventDefault()
  event.returnValue = true
}

watch(() => !!firstLine.value || !!operation.value, active => {
  if (active) window.addEventListener('beforeunload', beforeUnload)
  else window.removeEventListener('beforeunload', beforeUnload)
})

async function loadList(reset = false): Promise<void> {
  if (reset) cursor.value = [undefined]
  if (!canRead.value) return
  directory.abort()
  directory = new AbortController()
  const signal = AbortSignal.any([life.signal, directory.signal])
  loading.value = true
  list.value = undefined
  listError.value = ''
  try {
    list.value = await read<Page<Order>>('purchase-orders', signal, {
      status: status.value || undefined, doc_no: documentNo.value.trim() || undefined,
      cursor: cursor.value.at(-1), limit: '20',
    })
  }
  catch (error) {
    if (!signal.aborted) {
      listError.value = message(error)
      if (error instanceof ApiError && error.status === 410) cursor.value = [undefined]
    }
  }
  finally {
    if (!signal.aborted) loading.value = false
  }
}

function resetDetail(): AbortSignal {
  detail.abort()
  detail = new AbortController()
  detailRevision++
  return AbortSignal.any([life.signal, detail.signal])
}

async function selectOrder(id: string): Promise<void> {
  if (!canLeave()) return
  const signal = resetDetail()
  firstLine.value = ''
  operation.value = undefined
  receipt.value = undefined
  order.value = undefined
  products.value = new Map()
  detailError.value = ''
  submissionError.value = ''
  information.value = ''
  loadingDetail.value = true
  try {
    const current = await read<OrderDetail>(`purchase-orders/${id}`, signal)
    signal.throwIfAborted()
    order.value = current
    keepRoute()
  }
  catch (error) {
    if (!signal.aborted) detailError.value = message(error)
  }
  finally {
    if (!signal.aborted) loadingDetail.value = false
  }
}

async function startDraft(lineId: string): Promise<void> {
  if (!canCreate.value || locked.value || firstLine.value || !order.value) return
  const id = order.value.id
  const signal = resetDetail()
  loadingDetail.value = true
  detailError.value = ''
  receipt.value = undefined
  try {
    const current = await read<OrderDetail>(`purchase-orders/${id}`, signal)
    const ids = [...new Set(current.lines.filter(line => remaining(line) > 0n
      && warehouses.value.get(line.warehouse_id)?.enabled).map(line => line.sku_id))]
    const entries = await Promise.all(ids.map(sku => read<Product>(`skus/${sku}`, signal)))
    signal.throwIfAborted()
    order.value = current
    products.value = new Map(entries.map(item => [item.id, item]))
    const chosen = current.lines.find(line => line.line_id === lineId)
    if (!chosen || current.status !== 'confirmed' || remaining(chosen) <= 0n || !products.value.has(chosen.sku_id)
      || !warehouses.value.get(chosen.warehouse_id)?.enabled) {
      detailError.value = '该采购行已无可办理的收货余量。'
      return
    }
    firstLine.value = lineId
    keepRoute()
  }
  catch (error) {
    if (!signal.aborted) detailError.value = message(error)
  }
  finally {
    if (!signal.aborted) loadingDetail.value = false
  }
}

async function showReceipt(id: string): Promise<void> {
  if (!canLeave()) return
  const signal = resetDetail()
  firstLine.value = ''
  operation.value = undefined
  receipt.value = undefined
  submissionError.value = ''
  information.value = ''
  detailError.value = ''
  loadingDetail.value = true
  try {
    receipt.value = await read<Receipt>(`receipts/${id}`, signal)
    keepRoute()
  }
  catch (error) {
    if (!signal.aborted) detailError.value = message(error)
  }
  finally {
    if (!signal.aborted) loadingDetail.value = false
  }
}

function makeCommand(kind: Command['kind'], path: string, body: ReceiptInput | { expected_version: number }): void {
  if (locked.value) return
  operation.value = { kind, path, key: newIdempotencyKey(), payload: JSON.stringify(body) }
  void send(false)
}

async function send(isRetry: boolean): Promise<void> {
  const command = operation.value
  if (!command || sending.value) return
  sending.value = true
  information.value = ''
  submissionError.value = ''
  const revision = detailRevision
  const selectedOrder = order.value?.id
  const draftId = receipt.value?.id
  try {
    if (isRetry && command.kind === 'post' && draftId) {
      const current = await read<Receipt>(`receipts/${draftId}`, life.signal)
      receipt.value = current
      if (current.status === 'posted') {
        operation.value = undefined
        information.value = '已查到原过账结果。'
        await refreshOrder(selectedOrder, revision)
        return
      }
    }
    const reply = await write<ReceiptHead>(command.path, command.key, command.payload, life.signal)
    operation.value = undefined
    if (command.kind === 'confirm') {
      information.value = '采购单已确认。'
      await refreshOrder(selectedOrder, revision)
      return
    }
    firstLine.value = ''
    // The response identifies a durable document even if the following detail read fails.
    receipt.value = { ...reply, coverage: 'full', allowed_actions: [], lines: [] }
    keepRoute()
    information.value = command.kind === 'post' ? '收货已过账。' : '已保存收货草稿。'
    await refreshReceipt()
    await refreshOrder(selectedOrder, revision)
  }
  catch (error) {
    if (life.signal.aborted) return
    const definitive = error instanceof ApiError && error.status >= 400 && error.status < 500
    if (definitive) {
      operation.value = undefined
      submissionError.value = message(error)
      if (error.status === 403 || error.status === 404) {
        firstLine.value = ''
        receipt.value = undefined
        order.value = undefined
        list.value = undefined
        access.value = undefined
      }
      else if (error.status === 409) {
        if (command.kind === 'post') await refreshReceipt()
        await refreshOrder(selectedOrder, revision)
      }
    }
    else submissionError.value = '提交结果待确认。可以用原参数和同一个提交键重试。'
  }
  finally {
    sending.value = false
  }
}

async function refreshOrder(id: string | undefined, revision: number): Promise<void> {
  if (!id) return
  const signal = AbortSignal.any([life.signal, detail.signal])
  try {
    const current = await read<OrderDetail>(`purchase-orders/${id}`, signal)
    if (revision === detailRevision) {
      order.value = current
      if (list.value) list.value = { ...list.value, items: list.value.items.map(item => item.id === id ? current : item) }
    }
  }
  catch (error) {
    if (!signal.aborted && revision === detailRevision) {
      if (error instanceof ApiError && [403, 404].includes(error.status)) {
        order.value = undefined
        firstLine.value = ''
      }
      detailError.value = message(error)
    }
  }
}

async function refreshReceipt(): Promise<void> {
  const id = receipt.value?.id
  if (!id) return
  const signal = AbortSignal.any([life.signal, detail.signal])
  try {
    const current = await read<Receipt>(`receipts/${id}`, signal)
    if (receipt.value?.id === id) receipt.value = current
  }
  catch (error) {
    if (!signal.aborted && receipt.value?.id === id) {
      if (error instanceof ApiError && [403, 404].includes(error.status)) receipt.value = undefined
      detailError.value = message(error)
    }
  }
}

function movePage(next: boolean): void {
  if (next && list.value?.next_cursor) cursor.value.push(list.value.next_cursor)
  else if (!next && cursor.value.length > 1) cursor.value.pop()
  void loadList()
}

async function initialize(): Promise<void> {
  loading.value = true
  listError.value = ''
  try {
    access.value = await read<Access>('me/access', life.signal)
    if (!canRead.value) return
    const list = await allPages<Warehouse>((path, query) => read(path, life.signal, query), 'warehouses')
    warehouses.value = new Map(list.map(item => [item.id, item]))
    await loadList()
    const params = new URLSearchParams(location.search)
    const uuid = /^[\da-f]{8}(?:-[\da-f]{4}){3}-[\da-f]{12}$/i
    const orderId = params.get('order') || ''
    const receiptId = params.get('receipt') || ''
    if (uuid.test(orderId)) await selectOrder(orderId)
    if (uuid.test(receiptId)) await showReceipt(receiptId)
  }
  catch (error) {
    if (!life.signal.aborted) listError.value = message(error)
  }
  finally {
    if (!life.signal.aborted) loading.value = false
  }
}

async function foreground(): Promise<void> {
  if (document.hidden || sending.value) return
  try {
    access.value = await read<Access>('me/access', life.signal)
    if (!canRead.value) {
      order.value = undefined
      receipt.value = undefined
      list.value = undefined
      firstLine.value = ''
      operation.value = undefined
      return
    }
    if (!access.value.capabilities.includes('receipt.create') && firstLine.value) {
      firstLine.value = ''
      operation.value = undefined
      submissionError.value = '当前岗位已无权登记收货。'
    }
    await refreshOrder(order.value?.id, detailRevision)
    await refreshReceipt()
  }
  catch (error) {
    if (life.signal.aborted) return
    if (error instanceof ApiError && [403, 404].includes(error.status)) {
      access.value = undefined
      list.value = undefined
      order.value = undefined
      receipt.value = undefined
      firstLine.value = ''
      operation.value = undefined
    }
    listError.value = message(error)
  }
}

onMounted(() => {
  void initialize()
  document.addEventListener('visibilitychange', foreground)
})
onUnmounted(() => {
  life.abort()
  directory.abort()
  detail.abort()
  window.removeEventListener('beforeunload', beforeUnload)
  document.removeEventListener('visibilitychange', foreground)
})
</script>

<template>
  <section class="inventory purchasing">
    <div class="title-row">
      <h1>采购收货</h1>
      <button type="button" :disabled="loading || locked || !!firstLine" @click="initialize">
        <svg class="icon" viewBox="0 0 24 24" aria-hidden="true"><path d="M21 12a9 9 0 1 1-2.64-6.36" /><path d="M21 3v6h-6" /></svg>
        <span>刷新采购</span>
      </button>
    </div>
    <p v-if="firstLine && !operation" class="subline">录入暂存在当前页面。进销存授权到期后，未保存的内容需要重新录入。</p>
    <p v-if="listError" role="alert" class="notice notice-danger">{{ listError }}</p>
    <p v-else-if="loading && !access" role="status" class="loading-bar"><span class="spinner" aria-hidden="true" />正在读取当前企业权限…</p>
    <p v-else-if="!canRead" role="status" class="subline">当前岗位没有采购单读取权限。</p>
    <template v-else>
      <form class="filters" @submit.prevent="loadList(true)">
        <label>采购状态
          <select v-model="status" @change="loadList(true)">
            <option value="">全部状态</option>
            <option value="draft">草稿</option><option value="confirmed">已确认</option>
            <option value="closed">已关闭</option><option value="cancelled">已取消</option>
          </select>
        </label>
        <label>采购单号<input v-model="documentNo" type="search" placeholder="输入完整采购单号"></label>
        <button type="submit">查找采购单</button>
      </form>
      <div class="grid-frame">
        <div class="table-scroll action-grid" role="region" tabindex="0" aria-label="采购单列表，可横向滚动">
          <table>
            <thead><tr><th scope="col">采购单号</th><th scope="col">订单状态</th><th scope="col">履约进度</th><th scope="col" class="number"><span class="visually-hidden">操作</span></th></tr></thead>
            <tbody>
              <tr v-for="row in list?.items" :key="row.id" :class="{ 'selected-row': row.id === order?.id }">
                <th scope="row"><span class="code doc-key" :title="row.doc_no">{{ row.doc_no }}</span></th>
                <td><span class="pill" :data-state="row.status">{{ statusText[row.status] || row.status }}</span></td>
                <td>{{ row.coverage === 'partial' ? '部分采购行可见' : row.source_refs.filter(item => item.kind === 'receipt' && item.posting_id).length + ' 张已过账收货单' }}</td>
                <td class="row-actions"><button type="button" class="text-button" :disabled="sending" @click="selectOrder(row.id)">查看采购单</button></td>
              </tr>
            </tbody>
          </table>
        </div>
        <p v-if="loading || !list?.items.length" role="status" class="empty">{{ loading ? '正在读取采购单…' : '没有符合条件的采购单。' }}</p>
        <div v-if="list?.next_cursor || cursor.length > 1" class="table-footer">
          <span>当前页 {{ cursor.length }}</span><div class="actions">
            <button type="button" :disabled="cursor.length < 2" @click="movePage(false)">上一页采购单</button>
            <button type="button" :disabled="!list?.next_cursor" @click="movePage(true)">下一页采购单</button>
          </div>
        </div>
      </div>
    </template>

    <p v-if="loadingDetail" role="status" class="loading-bar"><span class="spinner" aria-hidden="true" />正在读取单据及商品规则…</p>
    <p v-if="detailError" role="alert" class="notice notice-danger">{{ detailError }}</p>
    <div v-if="order" class="operation-panel">
      <div class="title-row">
        <div>
          <h2>采购单 <span class="code">{{ order.doc_no }}</span></h2>
          <p class="subline">{{ order.partner_name }} · <span class="pill" :data-state="order.status">{{ statusText[order.status] }}</span> · 交货日 {{ order.due_on }}</p>
          <p v-if="order.coverage === 'partial'" class="subline">仅显示当前有权读取的采购行。</p>
        </div>
        <div class="actions">
          <button v-if="agentEnabled" type="button" @click="emit('ask', {
            context: { reference: { kind: 'purchase_order', id: order.id } }, label: '采购单 ' + order.doc_no,
          }, $event.currentTarget as HTMLButtonElement)">问这张单</button>
          <button v-if="order.allowed_actions.includes('purchase.confirm')" type="button" class="primary" :disabled="locked"
          @click="makeCommand('confirm', 'purchase-orders/' + order.id + '/confirm', { expected_version: order.version })">确认采购单</button>
        </div>
      </div>
      <div class="table-scroll action-grid" role="region" tabindex="0" aria-label="采购明细，可横向滚动">
        <table>
          <thead><tr><th scope="col">商品</th><th scope="col">收货仓库</th><th scope="col" class="number">订购</th><th scope="col" class="number">已收</th><th scope="col" class="number">待收</th><th scope="col" class="number"><span class="visually-hidden">操作</span></th></tr></thead>
          <tbody>
            <tr v-for="line in order.lines" :key="line.line_id">
              <th scope="row">{{ line.sku_description }}</th><td>{{ warehouses.get(line.warehouse_id)?.name || '仓库' }}</td>
              <td class="number">{{ quantity(line.ordered) }}</td><td class="number">{{ quantity(line.received) }}</td>
              <td class="number" :class="{ available: remaining(line) > 0n }">{{ quantity(unscaled(remaining(line))) }}</td>
              <td class="row-actions"><button v-if="canCreate && remaining(line) > 0n && warehouses.get(line.warehouse_id)?.enabled"
                type="button" class="text-button" :disabled="locked || loadingDetail || !!firstLine" @click="startDraft(line.line_id)">登记收货</button></td>
            </tr>
          </tbody>
        </table>
      </div>
      <div v-if="order.source_refs.some(item => item.kind === 'receipt')" class="source-list">
        <h3>关联收货单</h3>
        <button v-for="ref in order.source_refs.filter(item => item.kind === 'receipt')" :key="ref.id" type="button"
          :aria-current="receipt?.id === ref.id ? 'true' : undefined"
          :disabled="sending" @click="showReceipt(ref.id)">
          {{ ref.posting_id ? '查看已过账收货' : '打开收货草稿' }} · <span class="code">{{ ref.id.slice(-8) }}</span>
        </button>
      </div>
    </div>
    <ReceiptDraft v-if="firstLine && order" :first="firstLine" :lines="order.lines" :products="products" :warehouses="warehouses"
      :locked="locked" @close="canLeave() && (firstLine = '')" @save="body => makeCommand('draft', 'receipts', body)" />
    <div v-if="receipt" class="operation-panel">
      <div class="title-row">
        <div><h2>收货单 <span class="code">{{ receipt.doc_no }}</span></h2>
          <p class="subline">仓储 <span class="pill" :data-state="receipt.status">{{ statusText[receipt.status] }}</span><template v-if="receipt.finance_status"> · 财务 {{ financeText[receipt.finance_status] || receipt.finance_status }}</template></p>
        </div>
        <button type="button" :disabled="sending" @click="refreshReceipt">刷新收货状态</button>
      </div>
      <p v-if="receipt.posting_id" class="subline">过账号 <span class="code">{{ receipt.posting_id }}</span></p>
      <div v-if="receipt.lines.length" class="table-scroll" role="region" tabindex="0" aria-label="收货单明细，可横向滚动">
        <table>
          <thead><tr><th scope="col">商品</th><th scope="col">仓库</th><th scope="col">批次／序列号</th><th scope="col" class="number">实收基本量</th><th scope="col">入库质态</th></tr></thead>
          <tbody><tr v-for="line in receipt.lines" :key="line.line_id">
            <th scope="row">{{ line.sku_description }}</th><td>{{ warehouses.get(line.warehouse_id)?.name || '仓库' }}</td>
            <td class="code">{{ line.internal_no || line.serial_no || '–' }}</td><td class="number">{{ quantity(line.base_qty) }}</td>
            <td><span v-if="line.target_quality" class="pill" :data-state="line.target_quality">{{ qualityText[line.target_quality] }}</span><template v-else>–</template><template v-if="line.quality_reason && reasons[line.quality_reason]"> · {{ reasons[line.quality_reason] }}</template></td>
          </tr></tbody>
        </table>
      </div>
      <div v-if="receipt.allowed_actions.includes('receipt.post')" class="operation-actions">
        <button type="button" class="primary" :disabled="locked" @click="makeCommand('post', 'receipts/' + receipt.id + '/post', { expected_version: receipt.version })">收货过账</button>
      </div>
    </div>
    <div v-if="sending || information || submissionError" class="outcome" :class="{ 'outcome-error': !!submissionError, 'outcome-ok': !sending && !submissionError && !!information }" role="status">
      <p>{{ sending ? '正在提交单据…' : submissionError || information }}</p>
      <button v-if="operation && !sending" type="button" @click="send(true)">用原参数重试</button>
    </div>
  </section>
</template>
