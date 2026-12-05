<script setup lang="ts">
import type { ScopedRead } from './api'
import type { Page } from './types'
import { computed, onUnmounted, ref, shallowRef } from 'vue'
import { message } from './api'
import { quantityWithUnit, yuan } from './format'

interface Transfer {
  id: string
  doc_no: string
  business_date: string
}
interface TransferDetail extends Transfer {
  lines: {
    line_id: string
    sku_description: string
    base_unit: string
    internal_no?: string
    serial_no?: string
    source_warehouse_id?: string
    destination_warehouse_id?: string
    dispatched_qty: string
    received_qty: string
    remaining_qty: string
    in_transit_value_minor?: string
  }[]
}

const props = defineProps<{ read: ScopedRead, warehouses: ReadonlyMap<string, string> }>()
const page = shallowRef<Page<Transfer>>()
const selected = shallowRef<TransferDetail>()
const selectedId = ref('')
const cursors = ref<(string | undefined)[]>([undefined])
const loading = ref(false)
const reading = ref(false)
const error = ref('')
const detailError = ref('')
const visibleLines = computed(() => selected.value?.lines.filter(line => Number(line.remaining_qty) > 0) || [])
let listing = new AbortController()
let details = new AbortController()

async function load(next: (string | undefined)[]): Promise<void> {
  listing.abort()
  details.abort()
  listing = new AbortController()
  const signal = listing.signal
  loading.value = true
  reading.value = false
  error.value = ''
  detailError.value = ''
  selectedId.value = ''
  selected.value = undefined
  try {
    const result = await props.read<Page<Transfer>>('transfers', signal, {
      status: 'in_transit', limit: '20', cursor: next.at(-1),
    })
    signal.throwIfAborted()
    page.value = result
    cursors.value = next
  }
  catch (cause) {
    if (!signal.aborted) {
      page.value = undefined
      error.value = message(cause)
    }
  }
  finally {
    if (!signal.aborted) loading.value = false
  }
}

function toggle(event: Event): void {
  if ((event.currentTarget as HTMLDetailsElement).open) void load([undefined])
  else {
    listing.abort()
    details.abort()
    page.value = undefined
    selected.value = undefined
  }
}

async function inspect(id: string): Promise<void> {
  details.abort()
  details = new AbortController()
  const signal = details.signal
  selectedId.value = id
  selected.value = undefined
  detailError.value = ''
  reading.value = true
  try {
    const result = await props.read<TransferDetail>('transfers/' + id, signal)
    signal.throwIfAborted()
    selected.value = result
  }
  catch (cause) {
    if (!signal.aborted) detailError.value = message(cause)
  }
  finally {
    if (!signal.aborted) reading.value = false
  }
}

onUnmounted(() => {
  listing.abort()
  details.abort()
})
</script>

<template>
  <details class="transit-browser" @toggle="toggle">
    <summary>查看在途调拨</summary>
    <p v-if="loading" role="status" class="subline">正在查找在途调拨…</p>
    <p v-else-if="error" role="alert" class="notice notice-danger">{{ error }}</p>
    <p v-else-if="!page?.items.length" role="status" class="subline">没有可查看的在途调拨。</p>
    <template v-else>
      <ul class="transit-orders">
        <li v-for="item in page.items" :key="item.id">
          <button type="button" class="text-button code" :aria-expanded="selectedId === item.id"
            @click="inspect(item.id)">调拨单 {{ item.doc_no }}</button>
          <time :datetime="item.business_date" class="subline">{{ item.business_date }}</time>
          <template v-if="selectedId === item.id">
            <p v-if="reading" role="status" class="subline">正在读取调拨明细…</p>
            <p v-else-if="detailError" role="alert" class="notice notice-danger">{{ detailError }}</p>
            <p v-else-if="!visibleLines.length" role="status" class="subline">当前权限范围没有未到货的调拨行。</p>
            <div v-else class="card-grid transit-lines" role="region" aria-label="在途调拨明细">
              <article v-for="line in visibleLines" :key="line.line_id" class="data-card">
                <header class="card-head">
                  <div>
                    <strong>{{ line.sku_description }}</strong>
                    <p v-if="line.internal_no || line.serial_no" class="card-meta code">{{ line.internal_no || line.serial_no }}</p>
                  </div>
                </header>
                <p class="card-meta">
                  <span v-if="line.source_warehouse_id">发出仓 {{ warehouses.get(line.source_warehouse_id) || '仓库' }}</span>
                  <span v-if="line.destination_warehouse_id">{{ line.source_warehouse_id ? ' → ' : '' }}签收仓 {{ warehouses.get(line.destination_warehouse_id) || '仓库' }}</span>
                </p>
                <dl class="card-metrics">
                  <div><dt>已发</dt><dd class="number">{{ quantityWithUnit(line.dispatched_qty, line.base_unit) }}</dd></div>
                  <div><dt>已签收</dt><dd class="number">{{ quantityWithUnit(line.received_qty, line.base_unit) }}</dd></div>
                  <div><dt>剩余在途</dt><dd class="number">{{ quantityWithUnit(line.remaining_qty, line.base_unit) }}</dd></div>
                  <div v-if="line.in_transit_value_minor !== undefined"><dt>在途货值</dt><dd class="number">{{ yuan(line.in_transit_value_minor) }}</dd></div>
                </dl>
              </article>
            </div>
          </template>
        </li>
      </ul>
      <div v-if="page.next_cursor || cursors.length > 1" class="actions">
        <button type="button" :disabled="cursors.length === 1" @click="load(cursors.slice(0, -1))">上一页在途调拨</button>
        <button type="button" :disabled="!page.next_cursor" @click="load([...cursors, page.next_cursor || undefined])">下一页在途调拨</button>
      </div>
    </template>
  </details>
</template>

<style scoped>
.transit-browser { margin-bottom: 14px; }
.transit-browser > summary { width: fit-content; color: var(--accent); }
.transit-orders { list-style: none; padding: 0; margin: 0; }
.transit-orders > li { border-top: 1px solid var(--rule); padding: 10px 0; }
.transit-orders time { margin-inline-start: 10px; }
.transit-lines { margin-top: 10px; }
</style>
