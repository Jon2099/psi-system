<script setup lang="ts">
import type { ScopedRead, Write } from './api'
import type { Order, OrderInput, Warehouse } from './receiving'
import type { Access, Page } from './types'
import { computed, nextTick, onMounted, onUnmounted, ref, shallowRef, watch } from 'vue'
import { allPages, ApiError, message } from './api'
import { quantity, quantityWithUnit } from './format'
import { newIdempotencyKey } from './idempotency'
import { navigate } from './navigation'
import OrderActions from './OrderActions.vue'
import ReturnDraft from './ReturnDraft.vue'
import ReservationActions from './ReservationActions.vue'
import OrderDraft from './OrderDraft.vue'
import { localDay, scaled, unscaled } from './receiving'

type Tracking = 'quantity' | 'lot' | 'serial'
interface Reservation {
  reservation_id: string
  version: number
  bucket_id: string
  state: 'active' | 'pending_realloc'
  remaining: string
  expires_at: string
  tracking_mode: Tracking
  lot_id?: string
  internal_no?: string
  serial_no?: string
}
interface SalesLine {
  line_id: string
  sku_id: string
  sku_description: string
  warehouse_id: string
  unit_code: string
  ordered: string
  reserved: string
  shipped: string
  closed: string
  reservations: Reservation[]
}
interface SalesOrder extends Order {
  partner_name: string
  due_on: string
  lines: SalesLine[]
}
interface Shipment {
  id: string
  doc_no: string
  status: string
  version: number
  posting_id?: string
  finance_status?: string
  business_date: string
  allowed_actions: string[]
  lines: {
    line_id: string
    sku_id: string
    reservation_id: string
    warehouse_id: string
    sku_description: string
    tracking_mode: Tracking
    base_qty: string
    base_unit: string
    lot_id?: string
    internal_no?: string
    serial_no?: string
  }[]
}
type CommandKind = 'create' | 'confirm' | 'reserve' | 'register' | 'post' | 'cancel' | 'close-remainder' | 'reopen' | 'release' | 'reallocate' | 'return-draft' | 'return-post'
interface Command { kind: CommandKind, path: string, key: string, payload: string, uncertain?: boolean }

const props = defineProps<{ initialAccess?: Promise<Access>, read: ScopedRead, write: Write }>()
const life = new AbortController()
let listing = new AbortController()
let detail = new AbortController()
let trigger: HTMLElement | undefined
const access = shallowRef<Access>()
const warehouses = shallowRef<Warehouse[]>([])
const enabledWarehouses = computed(() => warehouses.value.filter(item => item.enabled))
const list = shallowRef<Page<Order>>()
const order = shallowRef<SalesOrder>()
const shipments = shallowRef<Shipment[]>([])
const shipment = shallowRef<Shipment>()
const salesReturns = shallowRef<Shipment[]>([])
const salesReturn = shallowRef<Shipment>()
const returnId = ref('')
const returning = ref(false)
const dialog = ref<HTMLDialogElement>()
const title = ref<HTMLElement>()
const creating = ref(false)
const registering = ref(false)
const orderId = ref('')
const orderNo = ref('')
const shipmentId = ref('')
const reserveLine = ref<SalesLine>()
const reserveInput = ref<HTMLInputElement>()
const reserveQuantity = ref('')
const dispatchDate = ref('')
const dispatchDateInput = ref<HTMLInputElement>()
const shipmentTitle = ref<HTMLElement>()
const dispatchQuantities = ref<Record<string, string>>({})
const confirmations = ref<Record<string, string>>({})
const documentNo = ref('')
const status = ref('')
const filters = shallowRef({ documentNo: '', status: '' })
const cursors = ref<(string | undefined)[]>([undefined])
const loading = ref(true)
const reading = ref(false)
const sending = ref(false)
const pending = shallowRef<Command>()
const listError = ref('')
const detailError = ref('')
const feedback = ref('')
const submitError = ref('')
const docId = /^[\da-f]{8}(?:-[\da-f]{4}){3}-[\da-f]{12}$/i
const statusNames: Record<string, string> = { draft: '草稿', confirmed: '已确认', closed: '已关闭', cancelled: '已取消', posted: '已过账' }
const financeNames: Record<string, string> = { pending: '待入账', booked: '已入账', needs_review: '需财务复核', reversed: '已冲销' }
const success: Record<CommandKind, string> = { create: '销售草稿已保存。', confirm: '销售单已确认。', reserve: '库存已预留。', register: '发货草稿已保存。', post: '发货已过账。', cancel: '销售单已取消。', 'close-remainder': '已关闭销售余量。', reopen: '已重开销售余量。', release: '预留已释放。', reallocate: '库存已改配。', 'return-draft': '已保存退货草稿。', 'return-post': '退货已过账。' }
const actions: Record<CommandKind, string> = { create: 'sales.create', confirm: 'sales.confirm', reserve: 'reservation.allocate', register: 'shipment.create', post: 'shipment.post', cancel: 'order.cancel', 'close-remainder': 'order.close_remainder', reopen: 'order.reopen', release: 'reservation.release', reallocate: 'reservation.reallocate', 'return-draft': 'sales_return.create', 'return-post': 'sales_return.post' }
const locked = computed(() => sending.value || !!pending.value)
const editing = computed(() => creating.value || registering.value || returning.value || !!reserveLine.value || Object.values(confirmations.value).some(Boolean))
const busyDetail = computed(() => reading.value || locked.value)
const can = (capability: string): boolean => !!access.value?.capabilities.includes(capability)
const canOrder = (action: string): boolean => can(action) && !!order.value?.allowed_actions.includes(action)
const warehouseDirectory = computed(() => new Map(warehouses.value.map(item => [item.id, item])))
const warehouseNames = computed(() => new Map(warehouses.value.map(item => [item.id, item.name])))
const picks = computed(() => (order.value?.lines ?? []).flatMap(line => line.reservations
  .filter(item => item.state === 'active' && Date.parse(item.expires_at) > Date.now() && !!scaled(item.remaining))
  .map(reservation => ({ line, reservation }))))

function stockLabel(row: { internal_no?: string, serial_no?: string }): string {
  return row.serial_no || row.internal_no || '按数量'
}

function allocatable(line: SalesLine): bigint {
  return (scaled(line.ordered) ?? 0n) - (scaled(line.shipped) ?? 0n)
    - (scaled(line.closed) ?? 0n) - (scaled(line.reserved) ?? 0n)
}

function canLeave(): boolean {
  if (sending.value) return false
  if (pending.value) return window.confirm('提交结果待确认。确认离开？')
  return !editing.value || window.confirm('本次录入尚未保存。确认离开？')
}

function draftStatus(rejected = false): 'pending' | 'editing' | 'rejected' | undefined {
  return pending.value ? rejected && !pending.value.uncertain ? 'rejected' : 'pending' : editing.value ? 'editing' : undefined
}

defineExpose({ canLeave, draftStatus })

function beforeUnload(event: BeforeUnloadEvent): void {
  event.preventDefault()
}

watch(() => editing.value || !!pending.value, active => {
  if (active) window.addEventListener('beforeunload', beforeUnload)
  else window.removeEventListener('beforeunload', beforeUnload)
})

function keepRoute(): void {
  const url = new URL(location.href)
  for (const [name, value] of [['order', orderId.value], ['shipment', shipmentId.value], ['sales_return', returnId.value]]) {
    if (value) url.searchParams.set(name, value)
    else url.searchParams.delete(name)
  }
  navigate(url)
}

function clearAccess(): void {
  access.value = undefined
  listing.abort()
  detail.abort()
  loading.value = false
  reading.value = false
  list.value = undefined
  order.value = undefined
  orderNo.value = ''
  shipments.value = []
  shipment.value = undefined
  salesReturns.value = []
  salesReturn.value = undefined
  returning.value = false
  creating.value = false
  registering.value = false
  reserveLine.value = undefined
  confirmations.value = {}
  pending.value = undefined
}

async function loadList(stack = cursors.value, query = filters.value): Promise<void> {
  listing.abort()
  listing = new AbortController()
  const signal = AbortSignal.any([life.signal, listing.signal])
  loading.value = true
  listError.value = ''
  try {
    const page = await props.read<Page<Order>>('sales-orders', signal, {
      doc_no: query.documentNo, status: query.status, cursor: stack.at(-1), limit: '20',
    })
    signal.throwIfAborted()
    list.value = page
    cursors.value = stack
    filters.value = query
  }
  catch (error) {
    if (signal.aborted) return
    if (error instanceof ApiError && error.status === 410 && stack.length > 1) return loadList([undefined], query)
    list.value = undefined
    listError.value = message(error)
  }
  finally {
    if (!signal.aborted) loading.value = false
  }
}

async function initialize(): Promise<void> {
  loading.value = true
  listError.value = ''
  try {
    access.value = await (props.initialAccess ?? props.read<Access>('me/access', life.signal))
    life.signal.throwIfAborted()
    if (!can('sales.read')) {
      list.value = undefined
      return
    }
    warehouses.value = await allPages<Warehouse>((path, query) => props.read(path, life.signal, query), 'warehouses')
    life.signal.throwIfAborted()
    await loadList()
  }
  catch (error) {
    if (life.signal.aborted) return
    if (error instanceof ApiError && [401, 403].includes(error.status)) clearAccess()
    listError.value = message(error)
  }
  finally {
    if (!life.signal.aborted) loading.value = false
  }
}

function search(): void {
  void loadList([undefined], { documentNo: documentNo.value.trim(), status: status.value })
}

async function refreshDetail(): Promise<void> {
  const id = orderId.value
  if (!id) return
  detail.abort()
  detail = new AbortController()
  const signal = AbortSignal.any([life.signal, detail.signal])
  reading.value = true
  detailError.value = ''
  try {
    const current = await props.read<SalesOrder>(`sales-orders/${id}`, signal)
    signal.throwIfAborted()
    order.value = current
    orderNo.value = current.doc_no
    if (can('shipment.read')) {
      shipments.value = await allPages<Shipment>((path, query) => props.read(path, signal, query), 'shipments', { source_id: id })
    }
    if (shipmentId.value && shipments.value.some(item => item.id === shipmentId.value)) {
      shipment.value = await props.read<Shipment>(`shipments/${shipmentId.value}`, signal)
    } else {
      shipment.value = undefined
    }
    if (shipment.value && can('sales_return.read')) {
      salesReturns.value = await allPages<Shipment>((path, query) => props.read(path, signal, query), 'sales-returns', { source_id: shipment.value.id })
      salesReturn.value = returnId.value && salesReturns.value.some(item => item.id === returnId.value)
        ? await props.read<Shipment>(`sales-returns/${returnId.value}`, signal) : undefined
    }
  }
  catch (error) {
    if (signal.aborted) return
    detailError.value = message(error)
    if (error instanceof ApiError && [401, 403, 404].includes(error.status)) orderNo.value = ''
    order.value = undefined
    shipments.value = []
    shipment.value = undefined
  }
  finally {
    if (!signal.aborted) reading.value = false
  }
}

async function showDialog(event?: MouseEvent): Promise<void> {
  trigger = event?.currentTarget as HTMLElement | undefined
  await nextTick()
  if (life.signal.aborted || !dialog.value) return
  if (!dialog.value.open) dialog.value.showModal()
  title.value?.focus({ preventScroll: true })
}

function showNew(event: MouseEvent): void {
  if (!can('sales.create') || locked.value) return
  creating.value = true
  void showDialog(event)
}

function showOrder(row: Pick<Order, 'id' | 'doc_no'>, event?: MouseEvent): void {
  orderId.value = row.id
  orderNo.value = row.doc_no
  keepRoute()
  void showDialog(event)
  void refreshDetail()
}

function closeDialog(): void {
  if (!canLeave()) return
  detail.abort()
  reading.value = false
  dialog.value?.close()
  trigger?.focus({ preventScroll: true })
  creating.value = false
  registering.value = false
  reserveLine.value = undefined
  confirmations.value = {}
  pending.value = undefined
  order.value = undefined
  orderId.value = ''
  orderNo.value = ''
  shipment.value = undefined
  shipmentId.value = ''
  resetReturn()
  shipments.value = []
  detailError.value = ''
  submitError.value = ''
  feedback.value = ''
  keepRoute()
}

function resetReturn(): void {
  salesReturns.value = []
  salesReturn.value = undefined
  returnId.value = ''
  returning.value = false
}

async function openReturn(id: string): Promise<void> {
  if (busyDetail.value || returning.value) return
  returnId.value = id
  keepRoute()
  await refreshDetail()
}

async function openShipment(id: string): Promise<void> {
  if (busyDetail.value || registering.value || reserveLine.value || returning.value) return
  resetReturn()
  if (Object.values(confirmations.value).some(Boolean) && !canLeave()) return
  confirmations.value = {}
  shipmentId.value = id
  shipment.value = undefined
  keepRoute()
  await refreshDetail()
  shipmentTitle.value?.focus()
}

function submit(kind: CommandKind, path: string, body: object): void {
  if (busyDetail.value) return
  pending.value = { kind, path, payload: JSON.stringify(body), key: newIdempotencyKey() }
  void send()
}

async function send(): Promise<void> {
  const command = pending.value
  if (!command || sending.value || !can(actions[command.kind])) return
  if (navigator.onLine === false) {
    if (!command.uncertain) pending.value = undefined
    submitError.value = command.uncertain ? '当前网络已断开，联网后可重试原提交。' : '当前网络已断开，本次未提交。'
    return
  }
  sending.value = true
  feedback.value = ''
  submitError.value = ''
  try {
    const result = await props.write<Pick<Order, 'id' | 'doc_no'>>(command.path, command.key, command.payload, life.signal)
    life.signal.throwIfAborted()
    pending.value = undefined
    feedback.value = success[command.kind]
    if (command.kind === 'create') {
      creating.value = false
      orderId.value = result.id
      orderNo.value = result.doc_no
    }
    if (command.kind === 'return-draft') {
      returning.value = false
      returnId.value = result.id
    }
    if (command.kind === 'register') {
      registering.value = false
      shipmentId.value = result.id
      resetReturn()
    }
    reserveLine.value = undefined
    confirmations.value = {}
    keepRoute()
    await refreshDetail()
    if (command.kind === 'register' || command.kind === 'post') shipmentTitle.value?.focus()
    if (['create', 'confirm', 'cancel', 'close-remainder', 'reopen'].includes(command.kind)) void loadList()
  }
  catch (error) {
    if (life.signal.aborted) return
    if (error instanceof ApiError && error.status >= 400 && error.status < 500 && error.status !== 429) {
      pending.value = undefined
      submitError.value = error.code === 'INSUFFICIENT_STOCK' ? '库存可配量或订单剩余量不足。' : message(error)
      if ([401, 403].includes(error.status)) clearAccess()
      else if ([404, 409].includes(error.status)) await refreshDetail()
    } else {
      pending.value = { ...command, uncertain: true }
      submitError.value = '提交结果待确认，可重试原提交。'
    }
  }
  finally {
    sending.value = false
  }
}

function createOrder(body: OrderInput): void {
  if (can('sales.create')) submit('create', 'sales-orders', body)
}

function confirmOrder(): void {
  if (order.value && canOrder('sales.confirm')) {
    submit('confirm', `sales-orders/${order.value.id}/confirm`, { expected_version: order.value.version })
  }
}

function changeOrder(endpoint: string, body: object): void {
  if (!order.value || (endpoint !== 'cancel' && endpoint !== 'close-remainder' && endpoint !== 'reopen')) return
  if (canOrder(actions[endpoint])) submit(endpoint, `sales-orders/${order.value.id}/${endpoint}`, body)
}

function changeReservation(kind: 'release' | 'reallocate', id: string, body: object): void {
  if (can(actions[kind])) submit(kind, `reservations/${id}/${kind}`, body)
}

function openReservation(line: SalesLine): void {
  reserveLine.value = line
  reserveQuantity.value = unscaled(allocatable(line))
  submitError.value = ''
  feedback.value = ''
  void nextTick(() => reserveInput.value?.focus())
}

function reserve(): void {
  if (!order.value || !reserveLine.value || !canOrder('reservation.allocate')) return
  const line = order.value.lines.find(item => item.line_id === reserveLine.value?.line_id)
  const amount = scaled(reserveQuantity.value.trim())
  if (!line || !amount || amount > allocatable(line)) {
    submitError.value = '请输入大于零且不超过待预留量的数量。'
    return
  }
  submit('reserve', `sales-orders/${order.value.id}/reserve`, {
    sales_line_id: line.line_id, expected_version: order.value.version, quantity: reserveQuantity.value.trim(),
  })
}

function openRegistration(): void {
  if (!can('shipment.create') || order.value?.status !== 'confirmed' || !picks.value.length) return
  const warehouse = warehouses.value.find(item => item.id === picks.value[0].line.warehouse_id)
  dispatchDate.value = localDay(warehouse?.timezone ?? Intl.DateTimeFormat().resolvedOptions().timeZone)
  dispatchQuantities.value = {}
  registering.value = true
  submitError.value = ''
  feedback.value = ''
  void nextTick(() => dispatchDateInput.value?.focus())
}

function register(): void {
  if (!can('shipment.create') || order.value?.status !== 'confirmed') return
  const lines = []
  for (const { line, reservation } of picks.value) {
    const requested = dispatchQuantities.value[reservation.reservation_id]?.trim()
    if (!requested) continue
    const amount = scaled(requested)
    if (!amount || amount > (scaled(reservation.remaining) ?? 0n)) {
      submitError.value = `请核对${line.sku_description}的发货数量，数量须为正数且不超过可发预留量。`
      return
    }
    lines.push({
      reservation_id: reservation.reservation_id, warehouse_id: line.warehouse_id, sku_id: line.sku_id,
      sales_line_id: line.line_id, base_qty: unscaled(amount), lot_id: reservation.lot_id, serial_no: reservation.serial_no,
    })
  }
  if (!dispatchDate.value || !lines.length) {
    submitError.value = '请填写发货日期，并至少录入一行发货数量。'
    return
  }
  submit('register', 'shipments', { business_date: dispatchDate.value, lines })
}

function postShipment(): void {
  const current = shipment.value
  if (!current || !can('shipment.post') || !current.allowed_actions.includes('shipment.post')) return
  for (const line of current.lines) {
    if (line.tracking_mode === 'quantity') continue
    if (!line.internal_no && !line.serial_no || confirmations.value[line.line_id]?.trim() !== stockLabel(line)) {
      submitError.value = `请核对${line.sku_description}的实发批号或序列号。`
      return
    }
  }
  submit('post', `shipments/${current.id}/post`, {
    expected_version: current.version,
    lines: current.lines.map(line => ({
      reservation_id: line.reservation_id, line_id: line.line_id,
      actual_qty: unscaled(scaled(line.base_qty) ?? 0n), lot_id: line.lot_id, serial_no: line.serial_no,
    })),
  })
}

async function foreground(): Promise<void> {
  if (document.hidden || sending.value) return
  try {
    access.value = await props.read<Access>('me/access', life.signal)
    life.signal.throwIfAborted()
    if (!can('sales.read')) {
      clearAccess()
      return
    }
    if (!can('sales.create')) creating.value = false
    if (!can('shipment.create')) registering.value = false
    if (!can('reservation.allocate')) reserveLine.value = undefined
    if (!can('shipment.post')) confirmations.value = {}
    if (!can('sales_return.create')) returning.value = false
    if (pending.value && !can(actions[pending.value.kind])) {
      pending.value = undefined
      submitError.value = '当前权限已变化，请核对原提交结果。'
    }
    await refreshDetail()
  }
  catch (error) {
    if (life.signal.aborted) return
    if (error instanceof ApiError && [401, 403].includes(error.status)) clearAccess()
    listError.value = message(error)
  }
}

onMounted(async () => {
  document.addEventListener('visibilitychange', foreground)
  await initialize()
  if (!can('sales.read') || life.signal.aborted) return
  const params = new URLSearchParams(location.search)
  const id = params.get('order') || ''
  const shipmentParam = params.get('shipment') || ''
  if (docId.test(id)) {
    if (docId.test(shipmentParam)) shipmentId.value = shipmentParam
    const returnParam = params.get('sales_return') || ''
    if (docId.test(returnParam)) returnId.value = returnParam
    showOrder({ id, doc_no: '' })
  }
})
onUnmounted(() => {
  life.abort()
  document.removeEventListener('visibilitychange', foreground)
  window.removeEventListener('beforeunload', beforeUnload)
})
</script>

<template>
  <section class="sales">
    <div class="title-row">
      <h1>销售发货</h1>
      <div class="actions">
        <button v-if="can('sales.create')" type="button" class="primary" aria-haspopup="dialog"
          :disabled="loading || !enabledWarehouses.length" @click="showNew">新建销售单</button>
        <button type="button" :disabled="loading" @click="initialize">刷新销售单</button>
      </div>
    </div>
    <p v-if="listError" role="alert" class="notice notice-danger">{{ listError }}</p>
    <form v-if="can('sales.read')" class="filters" @submit.prevent="search">
      <label>订单状态
        <select v-model="status">
          <option value="">全部状态</option>
          <option v-for="state in ['draft', 'confirmed', 'closed', 'cancelled']" :key="state" :value="state">{{ statusNames[state] }}</option>
        </select>
      </label>
      <label>销售单号<input v-model="documentNo" type="search" placeholder="输入完整销售单号"></label>
      <button type="submit">查找销售单</button>
    </form>
    <div v-if="can('sales.read')" class="grid-frame">
      <div class="table-scroll" role="region" aria-label="销售单列表" tabindex="0">
        <table>
          <thead><tr><th scope="col">销售单号</th><th scope="col">订单状态</th><th scope="col"><span class="visually-hidden">操作</span></th></tr></thead>
          <tbody><tr v-for="row in list?.items" :key="row.id">
            <th scope="row" class="code">{{ row.doc_no }}</th>
            <td><span class="pill" :data-state="row.status">{{ statusNames[row.status] }}</span></td>
            <td class="row-actions">
              <button class="text-button" type="button" aria-haspopup="dialog" :disabled="loading" @click="showOrder(row, $event)">查看销售单</button>
            </td>
          </tr></tbody>
        </table>
      </div>
      <p v-if="loading || !list?.items.length" role="status" class="empty">
        {{ loading ? '正在读取销售单…' : '没有符合条件的销售单。' }}
      </p>
      <footer v-if="list" class="table-footer actions">
        <span>当前第 {{ cursors.length }} 页</span>
        <button type="button" :disabled="loading || cursors.length === 1"
          @click="loadList(cursors.slice(0, -1))">上一页销售单</button>
        <button type="button" :disabled="loading || !list.next_cursor"
          @click="loadList([...cursors, list.next_cursor ?? undefined])">下一页销售单</button>
      </footer>
    </div>
    <p v-else role="status" class="subline">{{ loading ? '正在读取当前企业权限…' : '当前岗位没有销售单读取权限。' }}</p>

    <dialog ref="dialog" class="sales-dialog" aria-labelledby="sales-dialog-title" @cancel.prevent="closeDialog">
      <header class="sales-dialog-header">
        <h2 id="sales-dialog-title" ref="title" tabindex="-1">
          <template v-if="creating">新建销售单</template>
          <template v-else>销售单 <span v-if="orderNo" class="code">{{ orderNo }}</span></template>
        </h2>
        <button type="button" :disabled="sending" aria-label="关闭销售详情" @click="closeDialog">关闭</button>
      </header>
      <div class="sales-dialog-body">
        <OrderDraft v-if="creating && can('sales.create')" kind="sales" :read="read" :warehouses="enabledWarehouses"
          :locked="locked" @close="closeDialog" @save="createOrder" />

        <p v-if="reading" class="subline" role="status">正在读取销售单及关联发货单…</p>
        <div v-if="detailError" role="alert" class="notice notice-danger">
          <p>{{ detailError }}</p>
          <button v-if="orderId" type="button" :disabled="reading || sending" @click="refreshDetail">重读销售详情</button>
        </div>
        <section v-if="order" class="operation-panel">
          <div class="title-row">
            <div>
              <h3>{{ order.partner_name }} <span class="pill" :data-state="order.status">{{ statusNames[order.status] }}</span></h3>
              <p class="subline">交货日 {{ order.due_on }}<template v-if="order.coverage === 'partial'"> · 仅显示可见的订单行</template></p>
            </div>
            <div class="actions">
              <button v-if="canOrder('sales.confirm')" class="primary" type="button" :disabled="busyDetail"
                @click="confirmOrder">确认销售单</button>
              <button v-if="can('shipment.create') && order.status === 'confirmed' && picks.length && !returning" class="primary" type="button"
                :disabled="busyDetail || registering || !!reserveLine" @click="openRegistration">登记发货</button>
              <button type="button" :disabled="busyDetail" @click="refreshDetail">刷新销售详情</button>
            </div>
          </div>
          <OrderActions :order="order" :disabled="busyDetail || registering || !!reserveLine" @apply="changeOrder" />
          <div class="table-scroll grid-frame" tabindex="0" role="region" aria-label="销售订单明细">
            <table>
              <thead><tr>
                <th scope="col">商品</th><th scope="col">发货仓库</th>
                <th scope="col" class="number">订购基本量</th><th scope="col" class="number">已预留</th>
                <th scope="col" class="number">已发货</th><th scope="col" class="number">待预留</th>
                <th v-if="canOrder('reservation.allocate')" scope="col"><span class="visually-hidden">操作</span></th>
              </tr></thead>
              <tbody v-for="line in order.lines" :key="line.line_id">
                <tr>
                  <th scope="row">{{ line.sku_description }}</th>
                  <td>{{ warehouseNames.get(line.warehouse_id) || '仓库' }}</td>
                  <td class="number">{{ quantity(line.ordered) }}</td><td class="number">{{ quantity(line.reserved) }}</td>
                  <td class="number">{{ quantity(line.shipped) }}</td><td class="number">{{ quantity(unscaled(allocatable(line))) }}</td>
                  <td v-if="canOrder('reservation.allocate')">
                    <button v-if="allocatable(line) > 0n" class="text-button" type="button" :disabled="busyDetail || !!reserveLine || registering"
                      @click="openReservation(line)">预留库存</button>
                  </td>
                </tr>
                <tr v-if="line.reservations.length">
                  <td :colspan="canOrder('reservation.allocate') ? 7 : 6">
                    <ul class="reservation-list">
                      <li v-for="item in line.reservations" :key="item.reservation_id">
                        {{ stockLabel(item) }} · {{ quantity(item.remaining) }}
                        <span v-if="item.state === 'pending_realloc'"> · 待改配</span>
                        <ReservationActions :key="item.version" :read="read" :warehouse-id="line.warehouse_id"
                          :sku-id="line.sku_id" :source="item" :order-version="order.version"
                          :disabled="busyDetail || registering || !!reserveLine" :can-release="can('reservation.release')"
                          :can-reallocate="can('reservation.reallocate') && order.status === 'confirmed'" @change="changeReservation" />
                      </li>
                    </ul>
                  </td>
                </tr>
              </tbody>
            </table>
          </div>
          <form v-if="reserveLine && canOrder('reservation.allocate')" class="filters" @submit.prevent="reserve">
            <label>{{ reserveLine.sku_description }}的预留基本量
              <input ref="reserveInput" v-model="reserveQuantity" :disabled="busyDetail" inputmode="decimal" required>
            </label>
            <button type="button" :disabled="locked" @click="reserveLine = undefined; submitError = ''">取消预留</button>
            <button class="primary" type="submit" :disabled="busyDetail">确认预留</button>
          </form>
        </section>

        <form v-if="registering && order && can('shipment.create')" class="operation-panel" @submit.prevent="register">
          <h3>登记发货</h3>
          <fieldset class="receipt-fields" :disabled="busyDetail">
            <label class="form-label dispatch-date">发货业务日期<input ref="dispatchDateInput" v-model="dispatchDate" type="date" required></label>
            <div class="table-scroll grid-frame" tabindex="0" role="region" aria-label="可发出预留">
              <table>
                <thead><tr><th scope="col">商品</th><th scope="col">仓库</th><th scope="col">批次／序列号</th><th scope="col" class="number">可发预留量</th><th scope="col">发货基本量</th></tr></thead>
                <tbody><tr v-for="{ line, reservation } in picks" :key="reservation.reservation_id">
                  <th scope="row">{{ line.sku_description }}</th>
                  <td>{{ warehouseNames.get(line.warehouse_id) || '仓库' }}</td>
                  <td>{{ stockLabel(reservation) }}</td>
                  <td class="number">{{ quantity(reservation.remaining) }}</td>
                  <td><input v-model="dispatchQuantities[reservation.reservation_id]" inputmode="decimal"
                    :aria-label="`${line.sku_description} ${stockLabel(reservation)} 发货基本量`" placeholder="留空则不发"></td>
                </tr></tbody>
              </table>
            </div>
            <div class="operation-actions">
              <button type="button" @click="registering = false; submitError = ''">取消登记</button>
              <button type="submit" class="primary">保存发货草稿</button>
            </div>
          </fieldset>
        </form>

        <section v-if="order && can('shipment.read')" class="operation-panel">
          <h3>关联发货单</h3>
          <div v-if="shipments.length" class="table-scroll grid-frame" tabindex="0" role="region" aria-label="关联发货单">
            <table>
              <thead><tr><th scope="col">发货单号</th><th scope="col">业务日期</th><th scope="col">状态</th><th scope="col"><span class="visually-hidden">操作</span></th></tr></thead>
              <tbody><tr v-for="item in shipments" :key="item.id" :class="{ 'selected-row': shipmentId === item.id }">
                <th scope="row" class="code">{{ item.doc_no }}</th><td>{{ item.business_date }}</td>
                <td><span class="pill" :data-state="item.status">{{ statusNames[item.status] }}</span></td>
                <td><button type="button" class="text-button" :aria-current="shipmentId === item.id ? 'true' : undefined"
                  :disabled="busyDetail || registering || !!reserveLine" @click="openShipment(item.id)">查看发货单</button></td>
              </tr></tbody>
            </table>
          </div>
          <p v-else class="subline">暂无关联发货单。</p>
        </section>

        <form v-if="shipment" class="operation-panel" @submit.prevent="postShipment">
          <div class="title-row">
            <div>
              <h3 ref="shipmentTitle" tabindex="-1">发货单 <span class="code">{{ shipment.doc_no }}</span></h3>
              <p class="subline">{{ shipment.business_date }} · {{ statusNames[shipment.status] }}
                <template v-if="shipment.finance_status && financeNames[shipment.finance_status]"> · 财务{{ financeNames[shipment.finance_status] }}</template>
              </p>
            </div>
          </div>
          <fieldset class="receipt-fields" :disabled="busyDetail || registering || !!reserveLine">
            <div class="table-scroll grid-frame" tabindex="0" role="region" aria-label="发货单明细">
              <table>
                <thead><tr><th scope="col">商品</th><th scope="col">仓库</th><th scope="col">批次／序列号</th><th scope="col" class="number">发货量</th>
                  <th v-if="can('shipment.post') && shipment.allowed_actions.includes('shipment.post')" scope="col">实发核对</th></tr></thead>
                <tbody><tr v-for="line in shipment.lines" :key="line.line_id">
                  <th scope="row">{{ line.sku_description }}</th><td>{{ warehouseNames.get(line.warehouse_id) || '仓库' }}</td>
                  <td>{{ stockLabel(line) }}</td><td class="number">{{ quantityWithUnit(line.base_qty, line.base_unit) }}</td>
                  <td v-if="can('shipment.post') && shipment.allowed_actions.includes('shipment.post')">
                    <input v-if="line.tracking_mode !== 'quantity'" v-model="confirmations[line.line_id]" required
                      :aria-label="`实发${line.tracking_mode === 'serial' ? '序列号' : '批号'} ${line.sku_description}`"
                      :placeholder="line.tracking_mode === 'serial' ? '输入实发序列号' : '输入实发批号'">
                    <span v-else>—</span>
                  </td>
                </tr></tbody>
              </table>
            </div>
            <div v-if="can('shipment.post') && shipment.allowed_actions.includes('shipment.post')" class="operation-actions">
              <button class="primary" type="submit">发货过账</button>
            </div>
          </fieldset>
        </form>

        <section v-if="shipment?.status === 'posted' && can('sales_return.read')" class="operation-panel">
          <div class="title-row">
            <h3>关联退货单</h3>
            <button v-if="can('sales_return.create') && !returning" type="button" :disabled="busyDetail || registering || !!reserveLine"
              @click="returning = true">登记退货</button>
          </div>
          <ReturnDraft v-if="returning && can('sales_return.create')" kind="sales" :read="read" :lines="shipment.lines"
            :warehouses="warehouseDirectory" :disabled="busyDetail" @close="returning = false"
            @save="body => submit('return-draft', 'sales-returns', body)" />
          <ul v-if="salesReturns.length">
            <li v-for="item in salesReturns" :key="item.id">
              <button type="button" class="text-button" :disabled="busyDetail || returning"
                @click="openReturn(item.id)">{{ item.doc_no }}</button> · {{ statusNames[item.status] }}
            </li>
          </ul>
          <p v-else class="subline">暂无关联退货单。</p>
          <template v-if="salesReturn">
            <h3>退货单 <span class="code">{{ salesReturn.doc_no }}</span></h3>
            <p class="subline">{{ salesReturn.business_date }} · {{ statusNames[salesReturn.status] }}</p>
            <ul>
              <li v-for="line in salesReturn.lines" :key="line.line_id">
                {{ line.sku_description }} · {{ stockLabel(line) }} · {{ quantityWithUnit(line.base_qty, line.base_unit) }}
              </li>
            </ul>
            <button v-if="can('sales_return.post') && salesReturn.allowed_actions.includes('sales_return.post')" type="button"
              class="primary" :disabled="busyDetail || returning"
              @click="submit('return-post', 'sales-returns/' + salesReturn.id + '/post', { expected_version: salesReturn.version })">退货过账</button>
          </template>
        </section>

        <div v-if="sending || submitError || feedback"  class="outcome sales-outcome" :class="{ 'outcome-error': submitError, 'outcome-ok': feedback }" role="status">
          <p>{{ sending ? '正在提交单据…' : submitError || feedback }}</p>
          <button v-if="pending && !sending" type="button" @click="send">重试原提交</button>
        </div>
      </div>
    </dialog>
  </section>
</template>

<style scoped>
.sales > .title-row { margin-bottom: 16px; }
.sales .actions { flex-wrap: wrap; }
.sales-dialog {
  position: fixed;
  inset: 0;
  inline-size: 100%;
  block-size: 100dvh;
  max-inline-size: none;
  max-block-size: none;
  margin: 0;
  padding: 0;
  border: 0;
  background: var(--surface);
  color: var(--ink);
  overflow: hidden;
}
.sales-dialog[open] { display: flex; flex-direction: column; }
.sales-dialog-header {
  display: flex;
  justify-content: space-between;
  align-items: center;
  gap: 12px;
  padding: 12px clamp(12px, 3vw, 40px);
  border-bottom: 1px solid var(--rule);
}
.sales-dialog-header h2 { overflow-wrap: anywhere; }
.sales-dialog-body {
  flex: 1;
  min-height: 0;
  overflow: auto;
  overscroll-behavior: contain;
  padding: 0 clamp(12px, 3vw, 40px) 24px;
}
.sales-dialog-body > * { max-width: 1440px; margin-inline: auto; }
.sales-dialog .grid-frame { margin-top: 12px; }
.sales-dialog .operation-panel h3 { overflow-wrap: anywhere; }
.reservation-list { display: flex; flex-wrap: wrap; gap: 4px 20px; margin: 0; padding-inline-start: 16px; color: var(--quiet); }
.dispatch-date { width: fit-content; }
.sales-dialog input[inputmode="decimal"] { max-inline-size: 12rem; }
.sales-outcome { position: sticky; bottom: 0; z-index: var(--z-sticky); }
</style>
