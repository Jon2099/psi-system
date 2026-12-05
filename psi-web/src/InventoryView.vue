<script setup lang="ts">
import type { Context } from './agent-api'
import type { Query } from './api'
import type { Access, Bucket, Item, Page, Trace } from './types'
import { computed, nextTick, onMounted, onUnmounted, ref, shallowRef, watch } from 'vue'
import { allPages, ApiError, message } from './api'
import { displayLocalTimestamp, displayTimestamp, quantity, stockDocuments, traceKinds, yuan } from './format'
import { navigate } from './navigation'
import TransitTransfers from './TransitTransfers.vue'

const props = defineProps<{ initialAccess?: Promise<Access>, read: <T>(path: string, signal: AbortSignal, query?: Query) => Promise<T>, agentEnabled?: boolean }>()
const emit = defineEmits<{
  ask: [value: { context: Context, label: string }, trigger: HTMLButtonElement]
  openSource: [href: string | undefined]
}>()
const read = props.read
const params = new URLSearchParams(location.search)
const warehouse = ref(params.get('warehouse') || '')
const quality = ref(params.get('quality') || '')
const sku = ref(params.get('sku') || '')
const keyword = ref('')
const catalogue = shallowRef<Item[]>([])
const selectedProduct = shallowRef<Item>()
const warehouses = shallowRef<Item[]>()
const access = shallowRef<Access>()
const result = shallowRef<Page<Bucket>>()
const cursorStack = ref<(string | undefined)[]>([undefined])
const pagePosition = ref<HTMLElement>()
const retryRead = ref<HTMLButtonElement>()
const viewMode = ref<'rows' | 'cards'>('rows')
const expandedBuckets = ref<Set<string>>(new Set())
function toggleBucket(id: string): void {
  const next = new Set(expandedBuckets.value)
  if (next.has(id)) next.delete(id)
  else next.add(id)
  expandedBuckets.value = next
}
const selected = shallowRef<Bucket>()
const evidence = shallowRef<Trace>()
const traceHeading = ref<HTMLElement>()
const traceCursors = ref<(string | undefined)[]>([undefined])
const tracePagePosition = ref<HTMLElement>()
const lookupError = ref('')
const error = ref('')
const traceError = ref('')
const loading = ref(false)
const checkingWarehouses = ref(false)
const tracing = ref(false)
let pending = new AbortController()
let lookup = new AbortController()
let detail = new AbortController()
let base = new AbortController()
let traceTrigger: HTMLButtonElement | undefined

const labels: Record<string, string> = { qualified: '合格', pending: '待检', quarantined: '隔离' }
function traceLabel(entry: Record<string, string>): string {
  if (entry.kind === 'movement' && entry.doc_kind === 'shipment') return '发货库存减量'
  if (entry.kind === 'movement' && entry.doc_kind === 'transfer_receive') return '调拨签收'
  return (entry.kind === 'movement' && Object.hasOwn(stockDocuments, entry.doc_kind)
    ? stockDocuments[entry.doc_kind] : traceKinds[entry.kind]) || entry.kind
}

function orderSourceLink(entry: Record<string, string>): string | undefined {
  if (!access.value?.capabilities.includes('purchase.read') || !entry.doc_id) return
  const url = new URL('/purchasing/receipts', location.origin)
  const org = new URLSearchParams(location.search).get('org')
  if (org) url.searchParams.set('org', org)
  if (entry.doc_kind === 'receipt') {
    url.searchParams.set('receipt', entry.doc_id)
    if (entry.purchase_order_id) url.searchParams.set('order', entry.purchase_order_id)
  } else if (entry.doc_kind === 'purchase_return') {
    url.searchParams.set('purchase_return', entry.doc_id)
  } else return
  return url.pathname + url.search
}
const emptyBucket = (row: Bucket): boolean => Number(row.on_hand) === 0 && Number(row.reserved) === 0
const clearedRows = computed(() => result.value?.items.filter(emptyBucket).length || 0)
const reservationLabels: Record<string, string> = { active: '预留中', pending_realloc: '待改配' }

function recallLabel(entry: Record<string, string>): string {
  if (entry.released_at) return '已解禁'
  return entry.status === 'closed' ? '已结案 · 待解禁' : '召回生效 · 冻结中'
}
const names = computed(() => new Map(warehouses.value?.map(w => [w.id, w.name])))
const noWarehouses = computed(() => warehouses.value?.length === 0)
const warehouseUnavailable = computed(() => !!(warehouse.value && warehouses.value && !names.value.has(warehouse.value)))
const restrictedRows = computed(() => result.value?.items.filter(row => row.frozen || row.recall_status === 'blocked').length || 0)

const hasActiveFilter = computed(() => !!(warehouse.value || quality.value || sku.value || keyword.value.trim()))

function resetFilters(): void {
  lookup.abort()
  warehouse.value = ''
  quality.value = ''
  sku.value = ''
  selectedProduct.value = undefined
  keyword.value = ''
  catalogue.value = []
  lookupError.value = ''
  void filter()
}

watch(keyword, () => {
  lookup.abort()
  catalogue.value = []
  lookupError.value = ''
}, { flush: 'sync' })

function chooseProduct(): void {
  const id = sku.value
  selectedProduct.value = catalogue.value.find(item => item.id === id)
    ?? (selectedProduct.value?.id === id ? selectedProduct.value : undefined)
  void filter()
}

function syncFilters(): void {
  const url = new URL(location.href)
  for (const [key, value] of Object.entries({ warehouse: warehouse.value, quality: quality.value, sku: sku.value })) {
    if (value) url.searchParams.set(key, value)
    else url.searchParams.delete(key)
  }
  navigate(url)
}

async function filter(): Promise<void> {
  syncFilters()
  cursorStack.value = [undefined]
  closeTrace()
  if (checkingWarehouses.value || warehouseUnavailable.value) return
  if (!warehouses.value) {
    await refreshScope()
    return
  }
  await loadPage()
}

async function loadPage(initialAccess?: Promise<Access>): Promise<void> {
  pending.abort()
  pending = new AbortController()
  const signal = pending.signal
  const productId = sku.value
  loading.value = true
  error.value = ''
  result.value = undefined
  try {
    const granted = await (initialAccess ?? read<Access>('me/access', signal))
    signal.throwIfAborted()
    access.value = granted
    const cursor = cursorStack.value.at(-1)
    const page = await read<Page<Bucket>>('inventory/balances', signal, {
      warehouse_id: warehouse.value, quality: quality.value, sku_id: productId, cursor, limit: '25',
    })
    signal.throwIfAborted()
    // Cost remains hidden when the independently read capability is absent.
    if (!granted.field_access?.cost) {
      for (const row of page.items) delete row.value_minor
    }
    result.value = page
    if (productId) {
      const row = page.items.find(item => item.sku_id === productId && item.sku_code)
      if (row?.sku_code) selectedProduct.value = { id: productId, code: row.sku_code, name: row.sku_name }
      else if (selectedProduct.value?.id !== productId) void resolveProduct(productId, signal)
    }
  }
  catch (cause) {
    if (!signal.aborted) {
      access.value = undefined
      closeTrace()
      if (cause instanceof ApiError && cause.status === 410 && cursorStack.value.length > 1) {
        cursorStack.value = [undefined]
      }
      error.value = message(cause)
    }
  }
  finally {
    if (!signal.aborted) loading.value = false
  }
}

async function resolveProduct(id: string, signal: AbortSignal): Promise<void> {
  try {
    const product = await read<Item>(`skus/${id}`, signal)
    if (!signal.aborted && sku.value === product.id) selectedProduct.value = product
  }
  catch { /* The inventory result stays usable when the product catalogue is unavailable. */ }
}

async function refreshScope(initialAccess?: Promise<Access>): Promise<void> {
  base.abort()
  base = new AbortController()
  const signal = base.signal
  pending.abort()
  closeTrace()
  checkingWarehouses.value = true
  warehouses.value = undefined
  loading.value = true
  error.value = ''
  result.value = undefined
  access.value = undefined
  try {
    const entries = await allPages<Item>((path, query) => read(path, signal, query), 'warehouses')
    signal.throwIfAborted()
    warehouses.value = entries
    checkingWarehouses.value = false
    if (noWarehouses.value) {
      loading.value = false
      return
    }
    if (warehouseUnavailable.value) {
      error.value = '此仓库不可见或不存在。'
      loading.value = false
      return
    }
    await loadPage(initialAccess)
  }
  catch (cause) {
    if (!signal.aborted) {
      warehouses.value = undefined
      result.value = undefined
      access.value = undefined
      closeTrace()
      error.value = message(cause)
    }
  }
  finally {
    if (!signal.aborted && checkingWarehouses.value) {
      checkingWarehouses.value = false
      loading.value = false
    }
  }
}

async function searchProducts(): Promise<void> {
  lookup.abort()
  lookup = new AbortController()
  const signal = lookup.signal
  catalogue.value = []
  lookupError.value = ''
  if (!keyword.value.trim()) return
  try {
    const page = await read<Page<Item>>('skus', signal, { q: keyword.value.trim(), limit: '12' })
    signal.throwIfAborted()
    catalogue.value = page.items
    if (!page.items.length) lookupError.value = '没有匹配的商品。'
  }
  catch (cause) {
    if (!signal.aborted) lookupError.value = message(cause)
  }
}

async function changePage(step: -1 | 1, event: MouseEvent): Promise<void> {
  if (loading.value || !result.value) return
  if (step === 1) {
    if (!result.value.next_cursor) return
    cursorStack.value.push(result.value.next_cursor)
  }
  else {
    if (cursorStack.value.length < 2) return
    cursorStack.value.pop()
  }
  const trigger = event.currentTarget as HTMLButtonElement
  const hadFocus = document.activeElement === trigger
  closeTrace()
  const readPage = loadPage()
  const signal = pending.signal
  await readPage
  await nextTick()
  if (signal.aborted || !hadFocus || (document.activeElement !== trigger && document.activeElement !== document.body)) return
  if (!trigger.isConnected) retryRead.value?.focus()
  else if (trigger.disabled) pagePosition.value?.focus()
}

function closeTrace(): void {
  detail.abort()
  traceTrigger = undefined
  selected.value = undefined
  evidence.value = undefined
  traceCursors.value = [undefined]
  traceError.value = ''
  tracing.value = false
}

async function showTrace(row: Bucket, event: MouseEvent): Promise<void> {
  traceTrigger = event.currentTarget as HTMLButtonElement
  traceCursors.value = [undefined]
  const reading = openTrace(row)
  const signal = detail.signal
  await nextTick()
  if (!signal.aborted) traceHeading.value?.focus({ preventScroll: true })
  await reading
}

function dismissTrace(): void {
  const trigger = traceTrigger
  closeTrace()
  void nextTick(() => {
    if (trigger?.isConnected) trigger.focus({ preventScroll: true })
  })
}

async function changeTracePage(step: -1 | 1, event: MouseEvent): Promise<void> {
  if (!selected.value || tracing.value) return
  if (step === 1) {
    if (!evidence.value?.next_cursor) return
    traceCursors.value.push(evidence.value.next_cursor)
  } else {
    if (traceCursors.value.length === 1) return
    traceCursors.value.pop()
  }
  const trigger = event.currentTarget as HTMLButtonElement
  const hadFocus = document.activeElement === trigger
  const reading = openTrace(selected.value, traceCursors.value.at(-1))
  const signal = detail.signal
  await reading
  await nextTick()
  if (!signal.aborted && hadFocus && trigger.disabled
    && (document.activeElement === trigger || document.activeElement === document.body)) tracePagePosition.value?.focus()
}

async function openTrace(row: Bucket, cursor?: string): Promise<void> {
  const id = row.lot_id || row.serial_id
  if (!id) return
  detail.abort()
  detail = new AbortController()
  const signal = detail.signal
  selected.value = row
  evidence.value = undefined
  traceError.value = ''
  tracing.value = true
  try {
    const path = row.lot_id ? 'lots' : 'serials'
    const received = await read<Trace>(`${path}/${id}/trace`, signal, {
      warehouse_id: row.warehouse_id,
      limit: '20',
      cursor,
    })
    signal.throwIfAborted()
    evidence.value = received
  }
  catch (cause) {
    if (!signal.aborted) traceError.value = message(cause)
  }
  finally {
    if (!signal.aborted) tracing.value = false
  }
}

function returnToPage(): void {
  if (!document.hidden) {
    closeTrace()
    result.value = undefined
    access.value = undefined
    void refreshScope()
  }
}

onMounted(() => {
  void refreshScope(props.initialAccess)
  document.addEventListener('visibilitychange', returnToPage)
})
onUnmounted(() => {
  for (const controller of [base, pending, lookup, detail]) controller.abort()
  document.removeEventListener('visibilitychange', returnToPage)
})
</script>

<template>
  <section class="inventory">
    <template v-if="selected">
      <div class="subpage-bar">
        <div class="subpage-leading">
          <button type="button" class="subpage-back" @click="dismissTrace">← 返回库存余额</button>
          <div class="subpage-title">
            <h1 id="inventory-trace-heading" ref="traceHeading" tabindex="-1">追溯明细</h1>
            <p class="subline">{{ selected.sku_name }} · {{ names.get(selected.warehouse_id) || '仓库' }} · <span class="code">{{ selected.internal_no || selected.serial_no }}</span></p>
          </div>
        </div>
        <button type="button" :disabled="tracing" @click="openTrace(selected, traceCursors.at(-1))">刷新追溯</button>
      </div>
      <div v-if="evidence?.lot?.supplier_lot_no || evidence?.lot?.produced_on || evidence?.lot?.expires_on" class="detail-grid trace-lot-summary">
        <div v-if="evidence.lot.supplier_lot_no"><dt>供应商批号</dt><dd class="code">{{ evidence.lot.supplier_lot_no }}</dd></div>
        <div v-if="evidence.lot.produced_on"><dt>生产日</dt><dd>{{ evidence.lot.produced_on }}</dd></div>
        <div v-if="evidence.lot.expires_on"><dt>到期日</dt><dd>{{ evidence.lot.expires_on }}</dd></div>
        <div v-if="evidence.lot.produced_on || evidence.lot.expires_on"><dt>核验状态</dt><dd>{{ evidence.lot.date_verified_at ? '日期已核验' : '日期待核验' }}</dd></div>
      </div>
      <p v-if="tracing" role="status" class="loading-bar"><span class="spinner" aria-hidden="true" />正在读取追溯明细…</p>
      <div v-else-if="traceError" role="alert" class="notice notice-danger">
        <p>{{ traceError }}</p>
        <button type="button" @click="openTrace(selected, traceCursors.at(-1))">重读本页追溯</button>
      </div>
      <div v-else class="grid-frame trace-frame">
        <ul v-if="evidence?.items.length" class="trace-list">
          <li v-for="entry in evidence.items" :key="`${entry.kind}:${entry.id}`">
            <strong>{{ traceLabel(entry) }}</strong>
            <div class="trace-source">
              <a v-if="orderSourceLink(entry)" :href="orderSourceLink(entry)"
                @click.left.exact.prevent="emit('openSource', orderSourceLink(entry))"
                :aria-label="`打开${traceLabel(entry)} ${entry.doc_no}`">{{ entry.doc_no }}</a>
              <span v-else>{{ entry.doc_no || entry.order_no || entry.case_no || entry.customer_name || names.get(entry.warehouse_id) || '—' }}</span>
              <small v-if="entry.kind === 'movement' && entry.posted_at">
                {{ names.get(entry.warehouse_id) || '仓库' }} · <time :datetime="entry.posted_at">{{ displayLocalTimestamp(entry.posted_at) }}</time>
              </small>
              <small v-if="entry.doc_kind === 'quality_change' && labels[entry.quality]">
                {{ entry.delta_qty?.startsWith('-') ? '转出' : '转入' }} · {{ labels[entry.quality] }}
              </small>
              <small v-if="entry.dispatch_doc_no && entry.dispatch_doc_no !== entry.doc_no">原调拨单 <span class="code">{{ entry.dispatch_doc_no }}</span></small>
              <small v-if="entry.source_warehouse_id || entry.destination_warehouse_id">
                <span v-if="entry.source_warehouse_id">发出仓 {{ names.get(entry.source_warehouse_id) || '仓库' }}</span>
                <span v-if="entry.destination_warehouse_id">{{ entry.source_warehouse_id ? ' · ' : '' }}签收仓 {{ names.get(entry.destination_warehouse_id) || '仓库' }}</span>
              </small>
              <small v-if="entry.kind === 'in_transit'">
                已发 {{ quantity(entry.dispatched_qty) }} {{ selected.base_unit }} · 已签收 {{ quantity(entry.received_qty) }} {{ selected.base_unit }}
                <template v-if="Number(entry.sent_back_qty) > 0"> · 已退回 {{ quantity(entry.sent_back_qty) }} {{ selected.base_unit }}</template>
                <template v-if="Number(entry.lost_qty) > 0"> · 已报损 {{ quantity(entry.lost_qty) }} {{ selected.base_unit }}</template>
              </small>
              <small v-if="entry.kind === 'transit_loss' && entry.cost_minor !== undefined">途损货值 {{ yuan(entry.cost_minor) }}</small>
              <template v-if="entry.kind === 'shipment'">
                <small>原销售单 <span class="code">{{ entry.sales_order_no || '—' }}</span> · 客户 {{ entry.customer_name }}</small>
                <small>同次出库库存减少 {{ quantity(entry.shipped_qty) }} {{ selected.base_unit }} · 累计已退 {{ quantity(entry.returned_qty) }} {{ selected.base_unit }}</small>
              </template>
              <template v-if="entry.doc_kind === 'sales_return'">
                <small v-if="entry.original_shipment_no">原发货单 <span class="code">{{ entry.original_shipment_no }}</span></small>
                <small v-if="labels[entry.quality]">入库质态 {{ labels[entry.quality] }}</small>
              </template>
              <small v-if="entry.kind === 'reservation'">{{ names.get(entry.warehouse_id) || '仓库' }} · {{ reservationLabels[entry.state] || '预留待确认' }}</small>
              <template v-if="entry.kind === 'recall'">
                <small>{{ recallLabel(entry) }}</small>
                <small v-if="entry.activated_at">生效 <time :datetime="entry.activated_at">{{ displayLocalTimestamp(entry.activated_at) }}</time></small>
                <small v-if="entry.released_at">解禁 <time :datetime="entry.released_at">{{ displayLocalTimestamp(entry.released_at) }}</time></small>
              </template>
            </div>
            <span v-if="entry.delta_qty || entry.shipped_qty || entry.on_hand || entry.remaining_qty || entry.lost_qty" class="number">
              <template v-if="entry.kind === 'in_transit'">剩余在途 </template>
              <template v-else-if="entry.kind === 'shipment'">实发 </template>
              {{ quantity(entry.delta_qty || entry.shipped_qty || entry.on_hand || entry.remaining_qty || entry.lost_qty) }} {{ selected.base_unit }}
            </span>
          </li>
        </ul>
        <p v-else class="empty" role="status">此仓库没有对应的追溯记录。</p>
        <footer class="table-footer actions trace-pagination" role="group" aria-label="追溯分页">
          <span ref="tracePagePosition" role="status" tabindex="-1">
            {{ tracing ? `正在读取第 ${traceCursors.length} 页` : `追溯第 ${traceCursors.length} 页` }}
          </span>
          <div class="actions">
            <button type="button" :disabled="traceCursors.length === 1" :aria-disabled="tracing || undefined"
              @click="changeTracePage(-1, $event)">上一页追溯记录</button>
            <button type="button" :disabled="!tracing && !evidence?.next_cursor" :aria-disabled="tracing || undefined"
              @click="changeTracePage(1, $event)">下一页追溯记录</button>
          </div>
        </footer>
      </div>
    </template>
    <template v-else>
      <div class="title-row">
      <div>
        <h1>库存余额</h1>
        <p v-if="result" class="subline">
          本页 {{ result.items.length }} 个库存桶<span v-if="clearedRows"> · {{ clearedRows }} 个已清空</span><span v-if="restrictedRows"> · {{ restrictedRows }} 个冻结</span>
        </p>
        <p v-if="clearedRows && clearedRows === result?.items.length" class="subline">本页无实物，已清空的库存桶仍可追溯。</p>
      </div>
      <div class="actions">
        <div v-if="!noWarehouses" class="segmented" role="group" aria-label="视图切换">
          <button type="button" :aria-pressed="viewMode === 'rows'" @click="viewMode = 'rows'">列表</button>
          <button type="button" :aria-pressed="viewMode === 'cards'" @click="viewMode = 'cards'">卡片</button>
        </div>
        <button type="button" :disabled="loading" @click="refreshScope()">
          <svg class="icon" viewBox="0 0 24 24" aria-hidden="true"><path d="M21 12a9 9 0 1 1-2.64-6.36" /><path d="M21 3v6h-6" /></svg>
          <span>刷新库存</span>
        </button>
      </div>
    </div>

    <p v-if="noWarehouses" class="notice" role="status">当前账号没有可查看的仓库。请联系企业管理员分配仓库后，点击「刷新库存」。</p>
    <div v-else class="filters">
      <label><span id="inventory-warehouse-label">仓库</span>
        <select v-model="warehouse" :disabled="checkingWarehouses"
          aria-labelledby="inventory-warehouse-label"
          :aria-describedby="warehouseUnavailable ? 'inventory-warehouse-unavailable' : undefined" @change="filter">
          <option v-if="checkingWarehouses || (warehouse && !names.has(warehouse))" :value="warehouse" disabled>
            {{ checkingWarehouses ? '正在核对仓库权限…' : warehouseUnavailable ? '原筛选仓库不可用' : '仓库权限待确认' }}
          </option>
          <option v-if="!checkingWarehouses" value="">全部授权仓库</option>
          <option v-for="item in warehouses" :key="item.id" :value="item.id">{{ item.name }}</option>
        </select>
        <small v-if="warehouseUnavailable" id="inventory-warehouse-unavailable">请改选有权限的仓库，其他筛选条件会保留。</small>
      </label>
      <label>质态
        <select v-model="quality" @change="filter">
          <option value="">全部质态</option>
          <option value="qualified">合格</option>
          <option value="pending">待检</option>
          <option value="quarantined">隔离</option>
        </select>
      </label>
      <div class="product-filter">
        <label for="product-keyword">商品</label>
        <div class="search">
          <input id="product-keyword" v-model="keyword" type="search" placeholder="搜索名称或 SKU 编码" @keydown.enter.prevent="searchProducts">
          <button type="button" @click="searchProducts">搜索</button>
        </div>
      </div>
      <label v-if="catalogue.length || sku">匹配商品
        <select v-model="sku" @change="chooseProduct">
          <option value="">全部商品</option>
          <option v-if="sku && !catalogue.some(item => item.id === sku)" :value="sku">
            {{ selectedProduct ? `${selectedProduct.name} · ${selectedProduct.code}` : '链接指定商品' }}
          </option>
          <option v-for="item in catalogue" :key="item.id" :value="item.id">{{ item.name }} · {{ item.code }}</option>
        </select>
      </label>
      <button v-if="hasActiveFilter" type="button" class="quiet" @click="resetFilters">清空筛选</button>
      <p v-if="selectedProduct" class="inventory-selection">
        <span>已选商品</span> {{ selectedProduct.name }} <strong class="code">{{ selectedProduct.code }}</strong>
      </p>
    </div>
    <p v-if="lookupError" class="subline" role="status">{{ lookupError }}</p>
    <TransitTransfers v-if="access?.capabilities.includes('transfer.read') && !noWarehouses" :read="read" :warehouses="names" />

    <div v-if="!noWarehouses" class="cards-frame">
      <div v-if="viewMode === 'cards' && result?.items.length" class="card-grid" role="region" aria-label="库存余额卡片列表">
        <article v-for="row in result.items" :key="row.bucket_id" class="data-card">
          <div class="card-head">
            <div class="card-title-group">
              <h2 class="card-title">{{ row.sku_name }} <small class="card-unit">{{ row.base_unit }}</small></h2>
              <p v-if="row.sku_code" class="card-subtitle code">{{ row.sku_code }}</p>
            </div>
            <div class="card-head-trailing">
              <div class="inventory-states">
                <span class="pill" :data-state="row.quality">{{ labels[row.quality] }}</span>
                <span v-if="row.frozen" class="pill" data-state="blocked">盘点冻结</span>
                <span v-if="row.recall_status === 'blocked'" class="pill" data-state="blocked">召回冻结</span>
                <span v-if="emptyBucket(row)" class="pill">已清空</span>
              </div>
              <button v-if="row.lot_id || row.serial_id" type="button" class="text-button" @click="showTrace(row, $event)">追溯明细</button>
              <button v-if="agentEnabled" type="button" class="text-button" @click="emit('ask', {
                context: { sku_ids: [row.sku_id], warehouse_ids: [row.warehouse_id],
                  ...(row.lot_id ? { reference: { kind: 'lot', id: row.lot_id } } : {}) }, label: row.sku_name
              }, $event.currentTarget as HTMLButtonElement)">提问</button>
            </div>
          </div>
          <div class="card-meta">
            <span>仓库：{{ names.get(row.warehouse_id) || '仓库' }}</span>
            <span v-if="row.internal_no || row.serial_no">批次/序列：<strong class="code">{{ row.internal_no || row.serial_no }}</strong></span>
            <span v-if="row.expires_on">到期：{{ row.expires_on }}（{{ row.date_verified_at ? '已核验' : '待核验' }}）</span>
          </div>
          <dl class="card-metrics">
            <div class="card-metric"><dt>在库</dt><dd>{{ quantity(row.on_hand) }}</dd></div>
            <div class="card-metric"><dt>预留</dt><dd>{{ quantity(row.reserved) }}</dd></div>
            <div class="card-metric"><dt>可配</dt><dd class="available">{{ quantity(row.available_qty) }}</dd></div>
            <div v-if="access?.field_access?.cost" class="card-metric"><dt>货值</dt><dd>{{ yuan(row.value_minor) }}</dd></div>
          </dl>
        </article>
      </div>
      <ul v-else-if="viewMode === 'rows' && result?.items.length" class="compact-list" role="region" aria-label="库存余额列表">
        <li v-for="row in result.items" :key="row.bucket_id" class="compact-row">
          <div class="row-line">
            <div class="row-primary">
              <span class="row-title">{{ row.sku_name }} <small class="card-unit">{{ row.base_unit }}</small></span>
              <span class="row-inline-meta">{{ names.get(row.warehouse_id) || '仓库' }}</span>
              <span class="pill" :data-state="row.quality">{{ labels[row.quality] }}</span>
              <span v-if="row.frozen" class="pill" data-state="blocked">盘点冻结</span>
              <span v-if="row.recall_status === 'blocked'" class="pill" data-state="blocked">召回冻结</span>
              <span v-if="emptyBucket(row)" class="pill">已清空</span>
            </div>
            <div class="row-trailing">
              <span class="row-kpi available">可配 {{ quantity(row.available_qty) }}</span>
              <span class="row-inline-meta">在库 {{ quantity(row.on_hand) }}</span>
              <button v-if="row.sku_code || row.internal_no || row.serial_no || row.expires_on || Number(row.reserved) > 0 || access?.field_access?.cost"
                type="button" class="text-button row-expand-toggle" :aria-expanded="expandedBuckets.has(row.bucket_id)"
                @click="toggleBucket(row.bucket_id)">{{ expandedBuckets.has(row.bucket_id) ? '收起' : '展开' }}</button>
              <button v-if="row.lot_id || row.serial_id" type="button" class="text-button" @click="showTrace(row, $event)">追溯明细</button>
              <button v-if="agentEnabled" type="button" class="text-button" @click="emit('ask', {
                context: { sku_ids: [row.sku_id], warehouse_ids: [row.warehouse_id],
                  ...(row.lot_id ? { reference: { kind: 'lot', id: row.lot_id } } : {}) }, label: row.sku_name
              }, $event.currentTarget as HTMLButtonElement)">提问</button>
            </div>
          </div>
          <div v-if="expandedBuckets.has(row.bucket_id)" class="row-drawer">
            <dl class="detail-grid">
              <div v-if="row.sku_code"><dt>SKU 编码</dt><dd class="code">{{ row.sku_code }}</dd></div>
              <div v-if="row.internal_no || row.serial_no"><dt>批次／序列号</dt><dd class="code">{{ row.internal_no || row.serial_no }}</dd></div>
              <div><dt>已预留</dt><dd>{{ quantity(row.reserved) }}</dd></div>
              <div v-if="row.expires_on"><dt>到期日</dt><dd>{{ row.expires_on }}（{{ row.date_verified_at ? '已核验' : '待核验' }}）</dd></div>
              <div v-if="access?.field_access?.cost"><dt>货值</dt><dd>{{ yuan(row.value_minor) }}</dd></div>
            </dl>
          </div>
        </li>
      </ul>
      <div v-if="loading || error || !result?.items.length" class="empty" role="status">
        {{ loading ? '正在读取库存…' : error || '当前筛选范围没有库存记录。' }}
        <button v-if="error && !warehouseUnavailable" ref="retryRead" type="button" @click="refreshScope()">重新读取</button>
      </div>
      <footer v-if="result || loading" class="table-footer">
        <span v-if="result">读取于 <time :datetime="result.read_at">{{ displayTimestamp(result.read_at) }}</time></span>
        <div class="actions" role="group" aria-label="库存分页">
          <span ref="pagePosition" role="status" tabindex="-1">
            {{ loading ? `正在读取第 ${cursorStack.length} 页` : `当前第 ${cursorStack.length} 页` }}
          </span>
          <button type="button" :disabled="!loading && cursorStack.length < 2" :aria-disabled="loading || undefined"
            @click="changePage(-1, $event)">上一页</button>
          <button type="button" :disabled="!loading && !result?.next_cursor" :aria-disabled="loading || undefined"
            @click="changePage(1, $event)">下一页</button>
        </div>
      </footer>
    </div>
    </template>
  </section>
</template>

<style scoped>
.inventory-selection {
  flex: 1 0 100%;
  margin: 0;
  min-width: 0;
  font-size: 13px;
  overflow-wrap: anywhere;
}
.inventory-selection span, .inventory-sku { color: var(--quiet); }
.inventory-selection strong { margin-inline-start: 6px; }
.inventory-sku { display: block; line-height: 1.5; }
.table-footer [role="group"] { margin-inline-start: auto; }
.table-footer button[aria-disabled="true"] { opacity: 0.65; cursor: wait; }
.cards-frame .table-footer { margin-top: 16px; border: 1px solid var(--rule); border-radius: var(--radius-control); }
.card-unit { font-size: 12px; font-weight: 400; color: var(--quiet); margin-inline-start: 4px; }
.trace-lot-summary { margin-bottom: 16px; }
.trace-frame { padding: 0; }
.trace-list { margin: 0; padding: 0 18px; list-style: none; }
.trace-list li {
  display: grid;
  grid-template-columns: minmax(90px, 1fr) minmax(0, 3fr) minmax(5.5rem, auto);
  align-items: center;
  gap: 14px;
  padding: 14px 0;
  border-block-end: 1px solid var(--rule);
  overflow-wrap: anywhere;
}
.trace-list li:last-child { border-block-end: 0; }
.trace-source { min-width: 0; overflow-wrap: anywhere; }
.trace-source small { display: block; color: var(--quiet); margin-top: 2px; }
.inventory-states { display: flex; flex-wrap: wrap; gap: 4px 6px; justify-content: flex-end; }
.date-status { display: block; color: var(--quiet); }
.trace-pagination { justify-content: space-between; }
.trace-pagination button[aria-disabled="true"] { opacity: 0.65; cursor: wait; }
@media (max-width: 640px) {
  .trace-list li { grid-template-columns: minmax(0, 1fr); gap: 6px; }
  .trace-list li .number { text-align: left; font-weight: 600; color: var(--accent); }
  .inventory-states { justify-content: flex-start; }
}
</style>
