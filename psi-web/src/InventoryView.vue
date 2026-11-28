<script setup lang="ts">
import type { Context } from './agent-api'
import type { Query } from './api'
import type { Access, Bucket, Item, Page, Trace } from './types'
import { computed, onMounted, onUnmounted, ref, shallowRef } from 'vue'
import { allPages, ApiError, message } from './api'
import { displayTimestamp, quantity, yuan } from './format'
import { navigate } from './navigation'

const props = defineProps<{ read: <T>(path: string, signal: AbortSignal, query?: Query) => Promise<T>, agentEnabled?: boolean }>()
const emit = defineEmits<{ ask: [value: { context: Context, label: string }, trigger: HTMLButtonElement] }>()
const read = props.read
const params = new URLSearchParams(location.search)
const warehouse = ref(params.get('warehouse') || '')
const quality = ref(params.get('quality') || '')
const sku = ref(params.get('sku') || '')
const keyword = ref('')
const catalogue = shallowRef<Item[]>([])
const warehouses = shallowRef<Item[]>([])
const access = shallowRef<Access>()
const result = shallowRef<Page<Bucket>>()
const cursorStack = ref<(string | undefined)[]>([undefined])
const selected = shallowRef<Bucket>()
const evidence = shallowRef<Trace>()
const lookupError = ref('')
const error = ref('')
const traceError = ref('')
const loading = ref(false)
const tracing = ref(false)
let pending = new AbortController()
let lookup = new AbortController()
let detail = new AbortController()
let base = new AbortController()

const labels: Record<string, string> = { qualified: '合格', pending: '待检', quarantined: '隔离' }
const traceLabels: Record<string, string> = {
  balance: '库存余额', reservation: '订单预留', movement: '库存流水', shipment: '销售发货',
  disposition: '召回处置', in_transit: '调拨在途', transit_loss: '在途报损', recall: '批次召回', notice: '通知记录',
}
const movable = (row: Bucket): string => row.frozen ? '盘点冻结' : row.recall_status === 'blocked' ? '召回冻结' : labels[row.quality]
const names = computed(() => new Map(warehouses.value.map(w => [w.id, w.name])))
const restrictedRows = computed(() => result.value?.items.filter(row => row.frozen || row.recall_status === 'blocked').length || 0)

const hasActiveFilter = computed(() => !!(warehouse.value || quality.value || sku.value || keyword.value.trim()))

function resetFilters(): void {
  lookup.abort()
  warehouse.value = ''
  quality.value = ''
  sku.value = ''
  keyword.value = ''
  catalogue.value = []
  lookupError.value = ''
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
  await loadPage()
}

async function loadPage(): Promise<void> {
  pending.abort()
  pending = new AbortController()
  const signal = pending.signal
  loading.value = true
  error.value = ''
  result.value = undefined
  try {
    const granted = await read<Access>('me/access', signal)
    signal.throwIfAborted()
    access.value = granted
    const cursor = cursorStack.value.at(-1)
    const page = await read<Page<Bucket>>('inventory/balances', signal, {
      warehouse_id: warehouse.value, quality: quality.value, sku_id: sku.value, cursor, limit: '25',
    })
    signal.throwIfAborted()
    // Cost remains hidden when the independently read capability is absent.
    if (!granted.field_access.cost) {
      for (const row of page.items) delete row.value_minor
    }
    result.value = page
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

async function refreshScope(): Promise<void> {
  base.abort()
  base = new AbortController()
  const signal = base.signal
  pending.abort()
  closeTrace()
  loading.value = true
  error.value = ''
  result.value = undefined
  access.value = undefined
  try {
    const entries = await allPages<Item>((path, query) => read(path, signal, query), 'warehouses')
    signal.throwIfAborted()
    warehouses.value = entries
    if (warehouse.value && !entries.some(item => item.id === warehouse.value)) {
      error.value = '此仓库不可见或不存在。'
      result.value = undefined
      return
    }
    await loadPage()
  }
  catch (cause) {
    if (!signal.aborted) {
      warehouses.value = []
      result.value = undefined
      access.value = undefined
      closeTrace()
      error.value = message(cause)
    }
  }
  finally {
    if (!signal.aborted) loading.value = false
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

function forward(): void {
  if (!result.value?.next_cursor) return
  cursorStack.value.push(result.value.next_cursor)
  closeTrace()
  void loadPage()
}

function back(): void {
  if (cursorStack.value.length < 2) return
  cursorStack.value.pop()
  closeTrace()
  void loadPage()
}

function closeTrace(): void {
  detail.abort()
  selected.value = undefined
  evidence.value = undefined
  traceError.value = ''
  tracing.value = false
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
  void refreshScope()
  document.addEventListener('visibilitychange', returnToPage)
})
onUnmounted(() => {
  for (const controller of [base, pending, lookup, detail]) controller.abort()
  document.removeEventListener('visibilitychange', returnToPage)
})
</script>

<template>
  <section class="inventory">
    <div class="title-row">
      <div>
        <h1>库存余额</h1>
        <p v-if="result" class="subline">
          本页 {{ result.items.length }} 个库存桶<span v-if="restrictedRows"> · {{ restrictedRows }} 个冻结</span>
        </p>
      </div>
      <button type="button" :disabled="loading" @click="refreshScope">
        <svg class="icon" viewBox="0 0 24 24" aria-hidden="true"><path d="M21 12a9 9 0 1 1-2.64-6.36" /><path d="M21 3v6h-6" /></svg>
        <span>刷新库存</span>
      </button>
    </div>

    <div class="filters">
      <label>仓库
        <select v-model="warehouse" @change="filter">
          <option value="">全部授权仓库</option>
          <option v-for="item in warehouses" :key="item.id" :value="item.id">{{ item.name }}</option>
        </select>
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
        <select v-model="sku" @change="filter">
          <option value="">全部商品</option>
          <option v-if="sku && !catalogue.some(item => item.id === sku)" :value="sku">链接指定商品</option>
          <option v-for="item in catalogue" :key="item.id" :value="item.id">{{ item.name }} · {{ item.code }}</option>
        </select>
      </label>
      <button v-if="hasActiveFilter" type="button" class="quiet" @click="resetFilters">清空筛选</button>
    </div>
    <p v-if="lookupError" class="subline" role="status">{{ lookupError }}</p>

    <div class="grid-frame">
      <div class="table-scroll" role="region" tabindex="0" aria-label="库存余额表，可横向滚动">
        <table>
          <thead><tr>
            <th scope="col">商品</th><th scope="col">仓库</th><th scope="col">批次／序列号</th><th scope="col">状态</th>
            <th scope="col" class="number">在库</th><th scope="col" class="number">预留</th><th scope="col" class="number">可配</th>
            <th scope="col">到期日</th><th v-if="access?.field_access.cost" scope="col" class="number">货值</th>
            <th scope="col" class="number"><span class="visually-hidden">操作</span></th>
          </tr></thead>
          <tbody>
            <tr v-for="row in result?.items" :key="row.bucket_id" :class="{ 'selected-row': selected?.bucket_id === row.bucket_id }">
              <th scope="row">{{ row.sku_name }} <small>{{ row.base_unit }}</small></th>
              <td>{{ names.get(row.warehouse_id) || '仓库' }}</td>
              <td class="code">{{ row.internal_no || row.serial_no || '—' }}</td>
              <td><span class="pill" :data-state="row.frozen || row.recall_status === 'blocked' ? 'blocked' : row.quality">{{ movable(row) }}</span></td>
              <td class="number">{{ quantity(row.on_hand) }}</td>
              <td class="number">{{ quantity(row.reserved) }}</td>
              <td class="number available">{{ quantity(row.available_qty) }}</td>
              <td>{{ row.expires_on || '—' }}</td>
              <td v-if="access?.field_access.cost" class="number">{{ yuan(row.value_minor) }}</td>
              <td class="row-actions"><button v-if="row.lot_id || row.serial_id" type="button" class="text-button" @click="openTrace(row)">追溯</button>
                <button v-if="agentEnabled" type="button" class="text-button" @click="emit('ask', {
                  context: { sku_ids: [row.sku_id], warehouse_ids: [row.warehouse_id],
                    ...(row.lot_id ? { reference: { kind: 'lot', id: row.lot_id } } : {}) }, label: row.sku_name
                }, $event.currentTarget as HTMLButtonElement)">提问</button>
              </td>
            </tr>
          </tbody>
        </table>
      </div>
      <div v-if="loading || error || !result?.items.length" class="empty" role="status">
        {{ loading ? '正在读取库存…' : error || '当前筛选范围没有库存记录。' }}
        <button v-if="error" type="button" @click="refreshScope">重新读取</button>
      </div>
      <footer v-if="result" class="table-footer">
        <span>读取于 <time :datetime="result.read_at">{{ displayTimestamp(result.read_at) }}</time></span>
        <div class="actions">
          <button type="button" :disabled="cursorStack.length < 2" @click="back">上一页</button>
          <button type="button" :disabled="!result.next_cursor" @click="forward">下一页</button>
        </div>
      </footer>
    </div>

    <section v-if="selected" class="trace" aria-label="追溯明细">
      <div class="title-row">
        <div><h2>追溯明细</h2><p class="subline">{{ selected.sku_name }} · {{ selected.internal_no || selected.serial_no }}</p></div>
        <button type="button" @click="closeTrace">关闭追溯</button>
      </div>
      <p v-if="tracing" role="status" class="loading-bar"><span class="spinner" aria-hidden="true" />正在读取追溯明细…</p>
      <p v-else-if="traceError" role="alert" class="notice notice-danger">{{ traceError }}</p>
      <ul v-else-if="evidence?.items.length" class="trace-list">
        <li v-for="entry in evidence.items" :key="`${entry.kind}:${entry.id}`">
          <strong>{{ traceLabels[entry.kind] || entry.kind }}</strong>
          <span>{{ entry.doc_no || entry.case_no || entry.customer_name || names.get(entry.warehouse_id) || '—' }}</span>
          <span v-if="entry.delta_qty || entry.shipped_qty || entry.on_hand" class="number">
            {{ quantity(entry.delta_qty || entry.shipped_qty || entry.on_hand) }} {{ selected.base_unit }}
          </span>
        </li>
      </ul>
      <p v-else role="status">此仓库没有对应的追溯记录。</p>
      <button v-if="evidence?.next_cursor" type="button" @click="openTrace(selected, evidence.next_cursor)">下一页追溯记录</button>
    </section>
  </section>
</template>
