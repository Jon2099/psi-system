<script setup lang="ts">
import type { Context } from './agent-api'
import type { ScopedRead, Write } from './api'
import type { Order, OrderDetail, Product, Receipt, ReceiptHead, Warehouse } from './receiving'
import type { Access, Page } from './types'
import { computed, nextTick, onMounted, onUnmounted, ref, shallowRef, watch } from 'vue'
import { allPages, ApiError, message } from './api'
import { quantityWithUnit } from './format'
import { newIdempotencyKey } from './idempotency'
import DocumentProcessingHistory from './DocumentProcessingHistory.vue'
import OrderActions from './OrderActions.vue'
import OrderDraft from './OrderDraft.vue'
import ReturnDraft from './ReturnDraft.vue'
import ReceiptDraft from './ReceiptDraft.vue'
import { remaining, scaled, unscaled } from './receiving'
import { navigate } from './navigation'

interface Command {
  kind: 'purchase' | 'draft' | 'post' | 'confirm' | 'change' | 'return-draft' | 'return-post'
  path: string
  key: string
  payload: string
  uncertain?: boolean
}

const props = defineProps<{ initialAccess?: Promise<Access>, read: ScopedRead, write: Write, organizationName?: string, agentEnabled?: boolean, assistantOpen?: boolean }>()
const emit = defineEmits<{ ask: [value: { context: Context, label: string }, trigger: HTMLButtonElement], closeAssistant: [] }>()
const read = props.read
const write = props.write
const access = shallowRef<Access>()
const warehouses = shallowRef(new Map<string, Warehouse>())
const products = shallowRef(new Map<string, Product>())
const list = shallowRef<Page<Order>>()
const order = shallowRef<OrderDetail>()
const receipt = shallowRef<Receipt>()
const detailOpen = ref(false)
const returning = ref(false)
const creatingPurchase = ref(false)
const createdPurchase = shallowRef<Pick<Order, 'id' | 'doc_no'>>()
const detailDialog = ref<HTMLDialogElement>()
const detailScroll = ref<HTMLElement>()
const detailHeading = ref<HTMLElement>()
const draftSection = ref<HTMLElement>()
const searchField = ref<HTMLInputElement>()
const receiptHeading = ref<HTMLElement>()
const sourceWarehouse = ref('')
const sourceDate = ref('')
const firstLine = ref('')
const operation = shallowRef<Command>()
const status = ref('')
const documentNo = ref('')
const receiptNumber = ref('')
const receiptLookupPending = ref(false)
const receiptLookupError = ref('')
const appliedFilters = shallowRef({ status: '', document: '' })
const cursor = ref<(string | undefined)[]>([undefined])
const loading = ref(true)
const loadingDetail = ref(false)
const sending = ref(false)
const offline = ref(navigator.onLine === false)
const listError = ref('')
const detailError = ref('')
const receiptError = ref('')
const submissionError = ref('')
const frozenLineIds = shallowRef<readonly string[]>([])
const information = ref('')
const life = new AbortController()
let directory = new AbortController()
let detail = new AbortController()
let detailRevision = 0
let detailTrigger: HTMLElement | undefined

const statusText: Record<string, string> = { draft: '草稿', confirmed: '已确认', closed: '已关闭', cancelled: '已取消', posted: '已过账' }
const documentId = /^[\da-f]{8}(?:-[\da-f]{4}){3}-[\da-f]{12}$/i
const financeText: Record<string, string> = { pending: '待入账', booked: '已入账', needs_review: '需财务复核', reversed: '已冲销' }
const qualityText: Record<string, string> = { qualified: '合格', pending: '待检', quarantined: '隔离' }
const reasons: Record<string, string> = {
  quarantine_warehouse: '收货仓为隔离仓', lot_recalled: '批次已召回', inspection_required: '商品要求质检',
  dates_unverified: '标签日期待核验', insufficient_shelf_life: '剩余效期不足',
}
const canRead = computed(() => access.value?.capabilities.includes('purchase.read'))
const canCreatePurchase = computed(() => access.value?.capabilities.includes('purchase.create'))
const enabledWarehouses = computed(() => [...warehouses.value.values()].filter(item => item.enabled))
const canLookupReceipt = computed(() => access.value?.capabilities.includes('receipt.read'))
const canCreate = computed(() => access.value?.capabilities.includes('receipt.create') && order.value?.status === 'confirmed')
const locked = computed(() => sending.value || operation.value !== undefined)
const isReturn = computed(() => receipt.value?.kind === 'purchase_return')
const hasSourceOrders = computed(() => receipt.value?.lines.some(line => line.purchase_order_id && line.purchase_order_no))
const sourceDocuments = computed(() => (order.value?.source_refs || [])
  .filter(item => item.kind === 'receipt' || item.kind === 'purchase_return')
  .sort((a, b) => (b.business_date || '').localeCompare(a.business_date || '')
    || (a.doc_no || a.id).localeCompare(b.doc_no || b.id)))
const sourceWarehouses = computed(() => [...new Set(sourceDocuments.value.flatMap(item =>
  item.quantities?.map(line => line.warehouse_id) || []))])
const filteredSources = computed(() => sourceDocuments.value.filter(item =>
  (!sourceDate.value || sourceDate.value === item.business_date)
  && (!sourceWarehouse.value || item.quantities?.some(line => line.warehouse_id === sourceWarehouse.value))))

function fulfillment(row: Order): string {
  if (row.coverage === 'partial') return '部分采购行可见'
  const received = row.source_refs.filter(item => item.kind === 'receipt' && item.posting_id).length
  const returned = row.source_refs.filter(item => item.kind === 'purchase_return' && item.posting_id).length
  return `${received} 张已过账收货单${returned ? ` · ${returned} 张已过账退供单` : ''}`
}

function keepRoute(): void {
  const url = new URL(location.href)
  for (const [key, value] of [
    ['order', order.value?.id ?? createdPurchase.value?.id], ['receipt', isReturn.value ? undefined : receipt.value?.id],
    ['purchase_return', isReturn.value ? receipt.value?.id : undefined],
  ] as const) {
    if (value) url.searchParams.set(key, value)
    else url.searchParams.delete(key)
  }
  navigate(url)
}

function canLeave(): boolean {
  if (sending.value) return false
  if (operation.value) return window.confirm('提交结果待确认。确认离开？')
  if (returning.value) return window.confirm('退供草稿尚未保存。确认离开？')
  if (creatingPurchase.value) return window.confirm('采购草稿尚未保存。确认离开？')
  return !firstLine.value || window.confirm('本次收货录入尚未保存。确认离开？')
}
function draftStatus(rejectedMutation = false): 'pending' | 'editing' | 'rejected' | undefined {
  if (operation.value) return rejectedMutation && !operation.value.uncertain ? 'rejected' : 'pending'
  if (firstLine.value || creatingPurchase.value || returning.value) return 'editing'
}
function openSource(orderId: string | null, receiptId: string | null): boolean {
  if (!detailOpen.value) return false
  if (orderId && order.value?.id === orderId) {
    detailScroll.value?.scrollTo({ top: 0 })
    detailHeading.value?.focus()
    return true
  }
  if (receiptId && receipt.value?.id === receiptId && receipt.value.kind === 'receipt') {
    receiptHeading.value?.focus()
    return true
  }
  if (receiptId && sourceDocuments.value.some(item => item.kind === 'receipt' && item.id === receiptId)) {
    void showReceipt(receiptId)
    return true
  }
  return false
}
defineExpose({ canLeave, draftStatus, openSource })

function beforeUnload(event: BeforeUnloadEvent): void {
  event.preventDefault()
  event.returnValue = true
}

watch(() => !!firstLine.value || !!operation.value || creatingPurchase.value || returning.value, active => {
  if (active) window.addEventListener('beforeunload', beforeUnload)
  else window.removeEventListener('beforeunload', beforeUnload)
})

function searchOrders(): void {
  void loadList([undefined], { status: status.value, document: documentNo.value.trim() })
}

function changeStatus(): void {
  void loadList([undefined], { ...appliedFilters.value, status: status.value })
}

async function loadList(requestedPage = cursor.value, filters = appliedFilters.value): Promise<void> {
  if (!canRead.value) return
  directory.abort()
  directory = new AbortController()
  const signal = AbortSignal.any([life.signal, directory.signal])
  loading.value = true
  listError.value = ''
  try {
    const next = await read<Page<Order>>('purchase-orders', signal, {
      status: filters.status || undefined, doc_no: filters.document || undefined,
      cursor: requestedPage.at(-1), limit: '20',
    })
    signal.throwIfAborted()
    list.value = next
    cursor.value = requestedPage
    appliedFilters.value = filters
  }
  catch (error) {
    if (!signal.aborted) {
      listError.value = error instanceof ApiError && [400, 410].includes(error.status)
        ? '无法读取这页采购单。请检查筛选条件，再点击「查找采购单」从第一页查询。'
        : message(error)
      if (error instanceof ApiError && [401, 403, 404].includes(error.status)) list.value = undefined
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
  receiptLookupPending.value = false
  frozenLineIds.value = []
  return AbortSignal.any([life.signal, detail.signal])
}

watch(detailOpen, (open) => {
  const dialog = detailDialog.value
  if (!dialog) return
  if (open) {
    if (typeof dialog.showModal === 'function') dialog.showModal()
    else dialog.setAttribute('open', '')
    detailHeading.value?.focus({ preventScroll: true })
  }
  else {
    if (typeof dialog.close === 'function') dialog.close()
    else dialog.removeAttribute('open')
    const trigger = detailTrigger?.isConnected ? detailTrigger : searchField.value
    detailTrigger = undefined
    trigger?.focus({ preventScroll: true })
  }
}, { flush: 'post' })

function closeDetail(): void {
  if (!canLeave()) return
  if (props.assistantOpen) emit('closeAssistant')
  resetDetail()
  detailOpen.value = false
  returning.value = false
  creatingPurchase.value = false
  createdPurchase.value = undefined
  order.value = undefined
  receipt.value = undefined
  firstLine.value = ''
  operation.value = undefined
  loadingDetail.value = false
  keepRoute()
}

function cancelDetail(): void {
  if (props.assistantOpen) emit('closeAssistant')
  else closeDetail()
}

function startPurchase(event: MouseEvent): void {
  if (!canCreatePurchase.value || !enabledWarehouses.value.length || locked.value) return
  resetDetail()
  detailTrigger = event.currentTarget as HTMLButtonElement
  creatingPurchase.value = true
  detailOpen.value = true
  information.value = ''
  submissionError.value = ''
  detailError.value = ''
  receiptError.value = ''
}

async function selectOrder(id: string, trigger?: HTMLButtonElement): Promise<void> {
  if (!canLeave()) return
  if (!detailOpen.value) detailTrigger = trigger
  detailOpen.value = true
  const signal = resetDetail()
  returning.value = false
  creatingPurchase.value = false
  createdPurchase.value = undefined
  firstLine.value = ''
  operation.value = undefined
  receipt.value = undefined
  order.value = undefined
  sourceWarehouse.value = ''
  sourceDate.value = ''
  products.value = new Map()
  detailError.value = ''
  receiptError.value = ''
  submissionError.value = ''
  information.value = ''
  loadingDetail.value = true
  try {
    const current = await read<OrderDetail>(`purchase-orders/${id}`, signal)
    signal.throwIfAborted()
    order.value = current
    keepRoute()
    if (trigger) {
      await nextTick()
      if (!signal.aborted) {
        if (detailScroll.value) detailScroll.value.scrollTop = 0
        detailHeading.value?.focus({ preventScroll: true })
      }
    }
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
  receiptError.value = ''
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
    await nextTick()
    if (!signal.aborted) draftSection.value?.focus()
  }
  catch (error) {
    if (!signal.aborted) detailError.value = message(error)
  }
  finally {
    if (!signal.aborted) loadingDetail.value = false
  }
}

function documentPath(id: string, kind: string): string {
  return `${kind === 'purchase_return' ? 'purchase-returns' : 'receipts'}/${id}`
}

function changeReceiptNumber(): void {
  receiptLookupError.value = ''
  if (receiptLookupPending.value) resetDetail()
}

async function lookupReceipt(event: SubmitEvent): Promise<void> {
  if (!canLookupReceipt.value || !canLeave()) return
  const number = receiptNumber.value.trim()
  receiptLookupError.value = ''
  const signal = resetDetail()
  if (!number) {
    receiptLookupError.value = '请输入完整收货单号或过账号。'
    return
  }
  const trigger = event.submitter ?? undefined
  const uuid = number.replace(/^RC-/i, '')
  const query = documentId.test(number)
    ? { posting_id: number, limit: '1' }
    : { doc_no: /^RC-/i.test(number) && documentId.test(uuid) ? 'RC-' + uuid.toLowerCase() : number, limit: '1' }
  receiptLookupPending.value = true
  try {
    const page = await read<Page<ReceiptHead>>('receipts', signal, query)
    signal.throwIfAborted()
    if (!page.items.length) {
      receiptLookupError.value = '没有找到可查看的收货单。请核对完整收货单号或过账号。'
      return
    }
    await showReceipt(page.items[0].id, 'receipt', trigger)
  }
  catch (error) {
    if (!signal.aborted) receiptLookupError.value = message(error)
  }
  finally {
    if (!signal.aborted) receiptLookupPending.value = false
  }
}

async function showReceipt(id: string, kind = 'receipt', trigger?: HTMLElement): Promise<void> {
  if (!canLeave()) return
  returning.value = false
  if (!detailOpen.value) detailTrigger = trigger
  detailOpen.value = true
  const signal = resetDetail()
  firstLine.value = ''
  operation.value = undefined
  receipt.value = undefined
  submissionError.value = ''
  information.value = ''
  receiptError.value = ''
  if (order.value && !order.value.source_refs.some(item => item.kind === kind && item.id === id)) {
    receiptError.value = '此单据不属于当前采购单。请从关联单据列表打开对应原单。'
    keepRoute()
    loadingDetail.value = false
    return
  }
  loadingDetail.value = true
  try {
    const item = await read<Receipt>(documentPath(id, kind), signal)
    signal.throwIfAborted()
    receipt.value = item
    keepRoute()
    await nextTick()
    if (!signal.aborted) receiptHeading.value?.focus()
  }
  catch (error) {
    if (!signal.aborted) receiptError.value = message(error)
  }
  finally {
    if (!signal.aborted) loadingDetail.value = false
  }
}

function makeCommand(kind: Command['kind'], path: string, body: object): void {
  if (locked.value) return
  if (kind === 'purchase' && !canCreatePurchase.value) return
  operation.value = { kind, path, key: newIdempotencyKey(), payload: JSON.stringify(body) }
  void send(false)
}

async function send(isRetry: boolean): Promise<void> {
  const command = operation.value
  if (!command || sending.value) return
  information.value = ''
  submissionError.value = ''
  receiptError.value = ''
  frozenLineIds.value = []
  if (offline.value) {
    if (command.uncertain) submissionError.value = '网络已断开，本次重试未发送。恢复网络后可继续核对原提交。'
    else {
      operation.value = undefined
      submissionError.value = command.kind === 'draft'
        ? '网络已断开，收货草稿未提交。当前页已保留录入，请在联网后保存。'
        : '网络已断开，本次操作未提交。请在联网后重新办理。'
    }
    return
  }
  sending.value = true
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
    life.signal.throwIfAborted()
    operation.value = undefined
    if (command.kind === 'purchase') {
      creatingPurchase.value = false
      createdPurchase.value = reply
      keepRoute()
      information.value = '已保存采购草稿。'
      await refreshOrder(reply.id, revision)
      if (!life.signal.aborted) void loadList()
      return
    }
    if (command.kind === 'confirm' || command.kind === 'change') {
      information.value = command.kind === 'confirm' ? '采购单已确认。' : '已更新采购单履约状态。'
      await refreshOrder(selectedOrder, revision)
      return
    }
    firstLine.value = ''
    // The response identifies a durable document even if the following detail read fails.
    const returnCommand = command.kind === 'return-draft' || command.kind === 'return-post'
    const businessDate = reply.business_date ?? (command.kind === 'post' || command.kind === 'return-post' ? receipt.value?.business_date : undefined)
    returning.value = false
    receipt.value = { ...reply, ...(returnCommand ? { kind: 'purchase_return' } : {}), business_date: businessDate, coverage: 'full', allowed_actions: [], lines: [] }
    keepRoute()
    information.value = returnCommand ? command.kind === 'return-post' ? '退供已过账。' : '已保存退供草稿。'
      : command.kind === 'post' ? '收货已过账。' : '已保存收货草稿。'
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
        creatingPurchase.value = false
        firstLine.value = ''
        receipt.value = undefined
        order.value = undefined
        list.value = undefined
        access.value = undefined
      }
      else if (error.status === 409) {
        if (command.kind === 'post' && error.code === 'COUNT_FROZEN') {
          const details = error.details as { affected_line_ids?: unknown } | undefined
          const affected = details?.affected_line_ids
          if (Array.isArray(affected)) {
            frozenLineIds.value = receipt.value?.lines
              .filter(line => affected.includes(line.line_id))
              .map(line => line.line_id) ?? []
          }
          submissionError.value = '部分收货明细正在盘点。整张收货单未过账，草稿已保留。'
        }
        if (command.kind === 'post' || command.kind === 'return-post') await refreshReceipt()
        await refreshOrder(selectedOrder, revision)
      }
    }
    else {
      operation.value = { ...command, uncertain: true }
      submissionError.value = navigator.onLine === false
        ? '网络已断开，无法确认刚才的提交结果。恢复网络后可重试原提交。'
        : '提交结果待确认。可以重试原提交，系统会沿用本次录入。'
    }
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
    const current = await read<Receipt>(documentPath(id, receipt.value?.kind || 'receipt'), signal)
    if (!signal.aborted && receipt.value?.id === id) {
      receipt.value = current
      receiptError.value = ''
    }
  }
  catch (error) {
    if (!signal.aborted && receipt.value?.id === id) {
      if (error instanceof ApiError && [403, 404].includes(error.status)) receipt.value = undefined
      receiptError.value = message(error)
    }
  }
}

function movePage(next: boolean): void {
  if (loading.value) return
  if (next && list.value?.next_cursor) void loadList([...cursor.value, list.value.next_cursor])
  else if (!next && cursor.value.length > 1) void loadList(cursor.value.slice(0, -1))
}

async function initialize(): Promise<void> {
  loading.value = true
  listError.value = ''
  try {
    access.value = await (props.initialAccess ?? read<Access>('me/access', life.signal))
    if (!canRead.value) return
    const list = await allPages<Warehouse>((path, query) => read(path, life.signal, query), 'warehouses')
    warehouses.value = new Map(list.map(item => [item.id, item]))
    await loadList()
    const params = new URLSearchParams(location.search)
    const orderId = params.get('order') || ''
    const receiptId = params.get('receipt') || ''
    const returnId = params.get('purchase_return') || ''
    if (documentId.test(orderId)) await selectOrder(orderId)
    if (documentId.test(returnId)) await showReceipt(returnId, 'purchase_return')
    else if (documentId.test(receiptId)) await showReceipt(receiptId)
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
    if (receiptLookupPending.value && (!canRead.value || !canLookupReceipt.value)) resetDetail()
    if (!canRead.value) {
      creatingPurchase.value = false
      createdPurchase.value = undefined
      order.value = undefined
      receipt.value = undefined
      list.value = undefined
      firstLine.value = ''
      operation.value = undefined
      return
    }
    if (!access.value.capabilities.includes('purchase_return.create')) returning.value = false
    if (!canCreatePurchase.value && creatingPurchase.value) {
      creatingPurchase.value = false
      operation.value = undefined
      submissionError.value = '当前岗位已无权新建采购单。'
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
      if (receiptLookupPending.value) resetDetail()
      access.value = undefined
      creatingPurchase.value = false
      createdPurchase.value = undefined
      list.value = undefined
      order.value = undefined
      receipt.value = undefined
      firstLine.value = ''
      operation.value = undefined
    }
    listError.value = message(error)
  }
}

function updateNetworkStatus(): void {
  offline.value = navigator.onLine === false
}

onMounted(() => {
  void initialize()
  document.addEventListener('visibilitychange', foreground)
  window.addEventListener('online', updateNetworkStatus)
  window.addEventListener('offline', updateNetworkStatus)
})
onUnmounted(() => {
  window.removeEventListener('online', updateNetworkStatus)
  window.removeEventListener('offline', updateNetworkStatus)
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
      <div class="actions">
      <button v-if="canCreatePurchase" type="button" class="primary" aria-haspopup="dialog"
        :disabled="loading || locked || !enabledWarehouses.length" @click="startPurchase">新建采购单</button>
      <button type="button" :disabled="loading || locked || !!firstLine" @click="initialize">
        <svg class="icon" viewBox="0 0 24 24" aria-hidden="true"><path d="M21 12a9 9 0 1 1-2.64-6.36" /><path d="M21 3v6h-6" /></svg>
        <span>刷新采购</span>
      </button>
      </div>
    </div>
    <p v-if="listError" role="alert" class="notice notice-danger">{{ listError }}</p>
    <p v-if="loading && !access" role="status" class="loading-bar"><span class="spinner" aria-hidden="true" />正在读取当前企业权限…</p>
    <p v-else-if="!canRead" role="status" class="subline">当前岗位没有采购单读取权限。</p>
    <template v-else>
      <form class="filters" @submit.prevent="searchOrders">
        <label>采购状态
          <select v-model="status" @change="changeStatus">
            <option value="">全部状态</option>
            <option value="draft">草稿</option><option value="confirmed">已确认</option>
            <option value="closed">已关闭</option><option value="cancelled">已取消</option>
          </select>
        </label>
        <label>采购单号<input ref="searchField" v-model="documentNo" type="search" placeholder="输入完整采购单号"></label>
        <button type="submit">查找采购单</button>
      </form>
      <details v-if="canLookupReceipt" class="receipt-lookup">
        <summary>按收货单号或过账号查找</summary>
        <form class="filters" @submit.prevent="lookupReceipt">
          <label>收货单号或过账号
            <input v-model="receiptNumber" type="search" maxlength="128" placeholder="粘贴完整编号" @input="changeReceiptNumber">
          </label>
          <button type="submit" aria-haspopup="dialog" :disabled="receiptLookupPending || locked">查找收货单</button>
        </form>
        <p v-if="receiptLookupPending" role="status" class="subline">正在查找收货单…</p>
        <p v-if="receiptLookupError" role="alert" class="notice notice-danger">{{ receiptLookupError }}</p>
      </details>
      <div class="grid-frame">
        <div class="table-scroll action-grid" role="region" tabindex="0" aria-label="采购单列表，可横向滚动">
          <table>
            <thead><tr><th scope="col">采购单号</th><th scope="col">订单状态</th><th scope="col">履约进度</th><th scope="col" class="number"><span class="visually-hidden">操作</span></th></tr></thead>
            <tbody>
              <tr v-for="row in list?.items" :key="row.id" :class="{ 'selected-row': row.id === order?.id }">
                <th scope="row"><span class="code doc-key" :title="row.doc_no">{{ row.doc_no }}</span></th>
                <td><span class="pill" :data-state="row.status">{{ statusText[row.status] || row.status }}</span></td>
                <td>{{ fulfillment(row) }}</td>
                <td class="row-actions"><button type="button" class="text-button" aria-haspopup="dialog" :disabled="sending"
                  @click="selectOrder(row.id, $event.currentTarget as HTMLButtonElement)">查看采购单</button></td>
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

    <dialog ref="detailDialog" class="purchase-dialog" aria-labelledby="purchase-detail-title" @cancel.prevent="cancelDetail">
    <header class="purchase-dialog-header">
      <h2 id="purchase-detail-title" ref="detailHeading" tabindex="-1">
        <template v-if="order">采购单 <span class="code">{{ order.doc_no }}</span></template>
        <template v-else-if="creatingPurchase">新建采购单</template>
        <template v-else-if="createdPurchase">采购单 <span class="code">{{ createdPurchase.doc_no }}</span></template>
        <template v-else-if="receipt">{{ isReturn ? '采购退供详情' : '收货详情' }}</template>
        <template v-else>采购收货详情</template>
      </h2>
      <button type="button" class="quiet" aria-label="关闭采购详情" :disabled="sending" @click="closeDetail">关闭</button>
    </header>
    <div class="purchase-detail-layout" :class="{ 'with-assistant': assistantOpen }">
    <div ref="detailScroll" class="purchase-detail-main">
    <OrderDraft v-if="creatingPurchase && canCreatePurchase" kind="purchase" :read="read" :warehouses="enabledWarehouses"
      :locked="locked" @close="closeDetail" @save="body => makeCommand('purchase', 'purchase-orders', body)" />
    <p v-if="firstLine && !operation" class="subline">录入暂存在当前页面。进销存授权到期后，未保存的内容需要重新录入。</p>
    <p v-if="loadingDetail" role="status" class="loading-bar"><span class="spinner" aria-hidden="true" />正在读取单据及商品规则…</p>
    <p v-if="detailError" role="alert" class="notice notice-danger">{{ detailError }}
      <button v-if="createdPurchase && !order && !sending" type="button" @click="selectOrder(createdPurchase.id)">重读采购单</button>
    </p>
    <p v-if="receiptError" role="alert" class="notice notice-danger">{{ receiptError }}</p>
    <div v-if="order" class="operation-panel purchase-order-sheet">
      <div class="title-row">
        <div>
          <p v-if="organizationName" class="print-only purchase-print-company">{{ organizationName }}</p>
          <h2 class="print-only">采购单 <span class="code">{{ order.doc_no }}</span></h2>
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
      <OrderActions :order="order" :disabled="locked || loadingDetail || !!firstLine"
        @apply="(endpoint, body) => makeCommand('change', 'purchase-orders/' + order!.id + '/' + endpoint, body)" />
      <div class="table-scroll action-grid" role="region" tabindex="0" aria-label="采购明细，可横向滚动">
        <table>
          <thead><tr><th scope="col">商品</th><th scope="col">收货仓库</th><th scope="col" class="number">订购</th><th scope="col" class="number">累计收货</th><th scope="col" class="number">已退供</th><th scope="col" class="number">净入库</th><th scope="col" class="number">待收</th><th scope="col" class="number"><span class="visually-hidden">操作</span></th></tr></thead>
          <tbody>
            <tr v-for="line in order.lines" :key="line.line_id">
              <th scope="row">{{ line.sku_description }}</th><td>{{ warehouses.get(line.warehouse_id)?.name || '仓库' }}</td>
              <td class="number">
                {{ quantityWithUnit(line.ordered, line.base_unit) }}
                <small v-if="line.unit_qty && line.base_unit && line.unit_code !== line.base_unit" class="package-quantity">包装 {{ quantityWithUnit(line.unit_qty, line.unit_code) }}</small>
              </td>
              <td class="number">{{ quantityWithUnit(line.received, line.base_unit) }}</td>
              <td class="number">{{ line.returned === undefined ? '—' : quantityWithUnit(line.returned, line.base_unit) }}</td>
              <td class="number">{{ line.returned === undefined ? '—'
                : quantityWithUnit(unscaled((scaled(line.received) ?? 0n) - (scaled(line.returned) ?? 0n)), line.base_unit) }}</td>
              <td class="number" :class="{ available: remaining(line) > 0n }">{{ quantityWithUnit(unscaled(remaining(line)), line.base_unit) }}</td>
              <td class="row-actions"><button v-if="canCreate && remaining(line) > 0n && warehouses.get(line.warehouse_id)?.enabled"
                type="button" class="text-button" :disabled="locked || loadingDetail || !!firstLine" @click="startDraft(line.line_id)">登记收货</button></td>
            </tr>
          </tbody>
        </table>
      </div>
      <DocumentProcessingHistory v-if="order.processing_history?.length"
        :key="order.id" :events="order.processing_history" />
      <section v-if="sourceDocuments.length" class="source-documents" aria-label="关联收货和退供">
        <div class="title-row">
          <h3>关联收货和退供</h3>
          <p class="subline" role="status">{{ filteredSources.length }} 张单据</p>
        </div>
        <div v-if="sourceDocuments.length > 1" class="filters">
          <label>关联单据仓库
            <select v-model="sourceWarehouse">
              <option value="">全部可见仓库</option>
              <option v-for="id in sourceWarehouses" :key="id" :value="id">{{ warehouses.get(id)?.name || '仓库' }}</option>
            </select>
          </label>
          <label>关联单据业务日<input v-model="sourceDate" type="date"></label>
          <button v-if="sourceWarehouse || sourceDate" type="button" class="quiet" @click="sourceWarehouse = ''; sourceDate = ''">清空关联筛选</button>
        </div>
        <div v-if="filteredSources.length" class="table-scroll linked-documents" role="region" tabindex="0" aria-label="可滚动的关联单据列表">
          <table>
            <thead><tr><th scope="col">单据</th><th scope="col">业务日</th><th scope="col">状态</th><th scope="col">本采购单的数量</th></tr></thead>
            <tbody>
              <tr v-for="item in filteredSources" :key="item.id" :class="{ 'selected-row': receipt?.id === item.id }">
                <th scope="row"><button type="button" class="text-button source-document" :aria-current="receipt?.id === item.id ? 'true' : undefined"
                  :disabled="sending" @click="showReceipt(item.id, item.kind)">
                  <span class="source-action-label">{{ item.kind === 'purchase_return' ? '查看退供单' : item.posting_id ? '查看已过账收货' : '打开收货单' }}</span>
                  <span class="print-only">{{ item.kind === 'purchase_return' ? '采购退供单' : '收货单' }}</span>
                  <span class="code">{{ item.doc_no || item.id }}</span>
                </button></th>
                <td><time v-if="item.business_date" :datetime="item.business_date">{{ item.business_date }}</time><span v-else>—</span></td>
                <td>{{ statusText[item.status || ''] || (item.posting_id ? '已过账' : '待确认') }}</td>
                <td>
                  <ul v-if="item.quantities?.length" class="source-quantities">
                    <li v-for="(line, index) in item.quantities" :key="index">{{ warehouses.get(line.warehouse_id)?.name || '仓库' }} ·
                      {{ line.sku_description }} {{ quantityWithUnit(line.quantity, line.base_unit) }}</li>
                  </ul>
                  <span v-else>—</span>
                </td>
              </tr>
            </tbody>
          </table>
        </div>
        <p v-else class="subline">没有符合筛选条件的关联单据。</p>
      </section>
    </div>
    <div v-if="firstLine && order" ref="draftSection" class="purchase-draft" role="group" aria-label="收货录入" tabindex="-1">
      <ReceiptDraft :first="firstLine" :lines="order.lines" :products="products" :warehouses="warehouses" :read="read"
        :locked="locked" @close="canLeave() && (firstLine = '')" @save="body => makeCommand('draft', 'receipts', body)" />
    </div>
    <div v-if="receipt" class="operation-panel">
      <div class="title-row">
        <div><h2 ref="receiptHeading" tabindex="-1">{{ isReturn ? '退供单' : '收货单' }} <span class="code">{{ receipt.doc_no }}</span></h2>
          <p class="subline">仓储 <span class="pill" :data-state="receipt.status">{{ statusText[receipt.status] }}</span><template v-if="receipt.finance_status"> · 财务 {{ financeText[receipt.finance_status] || receipt.finance_status }}</template></p>
          <p v-if="receipt.business_date" class="subline">业务日期 <time :datetime="receipt.business_date">{{ receipt.business_date }}</time> · 适用于本单全部行</p>
          <p v-if="receipt.coverage === 'partial'" class="subline">仅显示当前有权读取的单据行。</p>
        </div>
        <button type="button" :disabled="sending" @click="refreshReceipt">{{ isReturn ? '刷新退供状态' : '刷新收货状态' }}</button>
      </div>
      <p v-if="receipt.posting_id" class="subline">过账号 <span class="code">{{ receipt.posting_id }}</span></p>
      <div v-if="receipt.lines.length" class="table-scroll" role="region" tabindex="0" :aria-label="isReturn ? '退供单明细，可横向滚动' : '收货单明细，可横向滚动'">
        <table>
          <thead><tr><th scope="col">商品</th><th scope="col">仓库</th><th v-if="hasSourceOrders" scope="col">来源采购单</th><th scope="col">批次／序列号</th><th scope="col" class="number">{{ isReturn ? '退供数量' : '实收数量' }}</th><th scope="col">{{ isReturn ? '退供质态' : '入库质态' }}</th></tr></thead>
          <tbody><tr v-for="line in receipt.lines" :key="line.line_id">
            <th scope="row">{{ line.sku_description }}</th>
            <td>{{ warehouses.get(line.warehouse_id)?.name || '仓库' }}
              <small v-if="receipt.status === 'draft' && frozenLineIds.includes(line.line_id)" class="package-quantity">
                <span class="pill" data-state="draft">盘点冻结</span>
              </small>
            </td>
            <td v-if="hasSourceOrders">
              <button v-if="line.purchase_order_id && line.purchase_order_no" type="button" class="text-button source-document"
                :disabled="sending" @click="selectOrder(line.purchase_order_id, $event.currentTarget as HTMLButtonElement)">
                <span class="visually-hidden">查看来源采购单</span><span class="code">{{ line.purchase_order_no }}</span>
              </button>
              <span v-else>—</span>
            </td>
            <td>
              <span class="code">{{ line.internal_no || line.serial_no || '–' }}</span>
              <details v-if="line.supplier_lot_no || line.label_produced_on || line.label_expires_on" class="receipt-labels">
                <summary>原批次标签</summary>
                <dl>
                  <template v-if="line.supplier_lot_no"><dt>供应商批号</dt><dd>{{ line.supplier_lot_no }}</dd></template>
                  <template v-if="line.label_produced_on"><dt>标签生产日</dt><dd>{{ line.label_produced_on }}</dd></template>
                  <template v-if="line.label_expires_on"><dt>标签到期日</dt><dd>{{ line.label_expires_on }}</dd></template>
                  <template v-if="line.label_produced_on || line.label_expires_on"><dt>当前日期核验</dt><dd>{{ line.verified_at ? '已核验' : '待核验' }}</dd></template>
                </dl>
              </details>
            </td><td class="number">
              {{ quantityWithUnit(line.base_qty, line.base_unit) }}
              <small v-if="line.base_unit && line.unit_code !== line.base_unit" class="package-quantity">包装 {{ quantityWithUnit(line.unit_qty, line.unit_code) }}</small>
            </td>
            <td><span v-if="line.target_quality || line.quality" class="pill" :data-state="line.target_quality || line.quality">{{ qualityText[line.target_quality || line.quality || ''] }}</span><template v-else>–</template><template v-if="line.quality_reason && reasons[line.quality_reason]"> · {{ reasons[line.quality_reason] }}</template></td>
          </tr></tbody>
        </table>
      </div>
      <DocumentProcessingHistory v-if="receipt.processing_history?.length"
        :key="receipt.id" :events="receipt.processing_history" />
      <button v-if="!isReturn && receipt.status === 'posted' && receipt.lines.length && access?.capabilities.includes('purchase_return.create') && !returning"
        type="button" :disabled="locked" @click="returning = true">登记退供</button>
      <ReturnDraft v-if="returning && !isReturn && access?.capabilities.includes('purchase_return.create')"
        kind="purchase" :read="read" :warehouses="warehouses" :lines="receipt.lines" :disabled="locked"
        @close="returning = false" @save="body => makeCommand('return-draft', 'purchase-returns', body)" />
      <div v-if="isReturn && receipt.allowed_actions.includes('purchase_return.post')" class="operation-actions">
        <button type="button" class="primary" :disabled="locked"
          @click="makeCommand('return-post', 'purchase-returns/' + receipt.id + '/post', { expected_version: receipt.version })">退供过账</button>
      </div>
      <div v-if="receipt.allowed_actions.includes('receipt.post')" class="operation-actions">
        <button type="button" class="primary" :disabled="locked" @click="makeCommand('post', 'receipts/' + receipt.id + '/post', { expected_version: receipt.version })">收货过账</button>
      </div>
    </div>
    <div v-if="sending || information || submissionError" class="outcome" :class="{ 'outcome-error': !!submissionError, 'outcome-ok': !sending && !submissionError && !!information }" role="status">
      <p>{{ sending ? '正在提交单据…' : submissionError || information }}</p>
      <button v-if="operation && !sending" type="button" :disabled="offline" @click="send(true)">重试原提交</button>
    </div>
    </div>
    <div v-if="assistantOpen" class="purchase-conversation"><slot name="assistant" /></div>
    </div>
    </dialog>
  </section>
</template>

<style scoped>
.print-only { display: none; }
.purchase-dialog {
  position: fixed;
  inset: 0;
  width: 100%;
  height: 100dvh;
  max-width: none;
  max-height: none;
  margin: 0;
  padding: 0;
  border: 0;
  background: var(--surface);
  color: var(--ink);
  overflow: hidden;
  overflow: clip;
}
.purchase-dialog[open] { display: flex; flex-direction: column; }
.purchase-dialog-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 14px;
  padding: 12px clamp(12px, 3vw, 40px);
  border-bottom: 1px solid var(--rule);
  background: var(--surface);
}
.purchase-detail-layout {
  display: grid;
  flex: 1;
  min-height: 0;
  grid-template: minmax(0, 1fr) / minmax(0, 1fr);
}
.purchase-detail-layout.with-assistant { grid-template-columns: minmax(0, 1fr) clamp(340px, 34vw, 560px); }
.purchase-detail-main, .purchase-conversation { min-width: 0; overflow: auto; overscroll-behavior: contain; }
.purchase-detail-main { padding: 0 clamp(12px, 3vw, 40px) 24px; }
.purchase-detail-main > * { max-width: 1440px; margin-inline: auto; }
.purchase-conversation { border-inline-start: 1px solid var(--rule); scroll-padding-top: 90px; }
.purchase-conversation :deep(.agent-panel) {
  position: static;
  min-height: 100%;
  max-height: none;
  border: 0;
  border-radius: 0;
  box-shadow: none;
  overflow: visible;
}
.purchase-conversation :deep(.agent-header) {
  position: sticky;
  top: 0;
  z-index: var(--z-sticky);
  margin-inline: -20px;
  padding: 10px 20px;
  background: var(--surface);
}
.purchase-dialog-header h2 { margin: 0; font-size: clamp(16px, 2vw, 20px); overflow-wrap: anywhere; }
.purchase-dialog-header button { flex: none; }
.purchase-dialog .operation-panel { margin-top: 16px; }
.purchase-draft, .purchase-dialog h2 { scroll-margin-top: 16px; }
.purchase-dialog .outcome { position: sticky; bottom: 0; z-index: var(--z-sticky); }
@media (max-width: 640px) {
  .purchase-detail-layout.with-assistant { grid-template-columns: minmax(0, 1fr); }
  .with-assistant .purchase-detail-main, .purchase-conversation { grid-area: 1 / 1; }
  .purchase-conversation { justify-self: end; width: min(400px, 100%); z-index: 1; background: var(--surface); }
}
.source-documents { margin-top: 16px; padding-top: 14px; border-top: 1px solid var(--rule); }
.source-documents h3 { margin: 0; }
.linked-documents { max-block-size: 24rem; margin-top: 12px; }
.linked-documents thead { position: sticky; top: 0; z-index: 1; }
.source-document { display: grid; justify-items: start; text-align: left; white-space: normal; overflow-wrap: anywhere; }
.linked-documents .selected-row > th { box-shadow: inset 3px 0 var(--accent); }
.linked-documents .selected-row .source-document:hover:not(:disabled) { background: transparent; }
.source-quantities { margin: 0; padding-inline-start: 1.125em; }
.package-quantity { display: block; color: var(--quiet); font-size: 12px; }
.receipt-lookup { margin: 0 0 14px; }
.receipt-lookup > summary { width: fit-content; color: var(--accent); }
.receipt-lookup > .filters { margin-top: 10px; }
.receipt-lookup label { width: min(100%, 24rem); }
.receipt-lookup input { width: 100%; min-width: 0; }
.receipt-labels { margin-top: 4px; color: var(--quiet); }
.receipt-labels summary { cursor: pointer; }
@media print {
  .purchasing:has(.purchase-order-sheet) > :not(.purchase-dialog),
  .purchase-dialog:has(.purchase-order-sheet) > .purchase-dialog-header,
  .purchase-dialog:has(.purchase-order-sheet) .purchase-detail-main > :not(.purchase-order-sheet), .purchase-conversation,
  .purchase-order-sheet .actions, .purchase-order-sheet .filters,
  .purchase-order-sheet .action-grid tr > :last-child, .source-action-label { display: none; }
  .linked-documents .selected-row { background: transparent; }
  .linked-documents .selected-row > th { box-shadow: none; }
  .print-only { display: block; }
  .purchase-dialog[open]:has(.purchase-order-sheet) {
    display: block;
    position: static;
    width: auto;
    height: auto;
    max-height: none;
    margin: 0;
    padding: 0;
    border: 0;
    box-shadow: none;
    overflow: visible;
  }
  .purchase-dialog:has(.purchase-order-sheet) .purchase-detail-layout { display: block; }
  .purchase-dialog:has(.purchase-order-sheet) .purchase-detail-main { overflow: visible; padding: 0; }
  .purchase-dialog::backdrop { display: none; }
  .purchase-order-sheet { margin: 0; padding: 0; border: 0; color: #111; }
  .purchase-order-sheet > .title-row { display: block; break-after: avoid; }
  .purchase-print-company { margin: 0 0 6px; font-size: 11pt; font-weight: 600; }
  .purchase-order-sheet h2 { font-size: 15pt; }
  .purchase-order-sheet .subline { color: #333; font-size: 9pt; }
  .purchase-order-sheet .table-scroll { overflow: visible; max-height: none; }
  .purchase-order-sheet table { white-space: normal; overflow-wrap: anywhere; font-size: 9pt; }
  .purchase-order-sheet thead, .purchase-order-sheet th { position: static; }
  .purchase-order-sheet th, .purchase-order-sheet td { height: auto; padding: 5pt 4pt; color: #111; }
  .purchase-order-sheet tr { break-inside: avoid; }
  .purchase-order-sheet .pill, .purchase-order-sheet .source-document {
    padding: 0;
    border: 0;
    color: inherit;
    background: none;
  }
  .purchase-order-sheet .pill { display: inline; }
  .purchase-order-sheet .pill::before { display: none; }
  .purchase-order-sheet .source-document { display: block; min-height: 0; font-size: inherit; }
}
.receipt-labels dl { display: grid; grid-template-columns: auto 1fr; gap: 4px 10px; margin-block: 6px 0; }
.receipt-labels dd { margin: 0; overflow-wrap: anywhere; }
</style>
