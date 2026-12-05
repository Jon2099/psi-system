<script setup lang="ts">
import type { ScopedRead } from './api'
import type { Bucket } from './types'
import { computed, onUnmounted, ref, shallowRef, useId } from 'vue'
import { allPages, message } from './api'
import { quantityWithUnit } from './format'
import { localDay, scaled } from './receiving'

interface SourceLine {
  line_id: string
  sku_id: string
  warehouse_id: string
  sku_description: string
  remaining_return_qty?: string
  base_unit?: string
  lot_id?: string
  internal_no?: string
  serial_no?: string
}
const props = defineProps<{
  read: ScopedRead
  lines: SourceLine[]
  warehouses: ReadonlyMap<string, { name: string, timezone: string }>
  kind: 'purchase' | 'sales'
  disabled: boolean
}>()
const emit = defineEmits<{ save: [body: object], close: [] }>()
const amountId = useId()
const remainingId = useId()
const sourceId = ref('')
const source = computed(() => props.lines.find(line => line.line_id === sourceId.value))
const amount = ref('')
const businessDate = ref('')
const reason = ref('')
const buckets = shallowRef<Bucket[]>([])
const bucketId = ref('')
const loading = ref(false)
const error = ref('')
const label = computed(() => props.kind === 'purchase' ? '退供' : '退货')
let lookup = new AbortController()

async function choose(id: string): Promise<void> {
  lookup.abort()
  lookup = new AbortController()
  const signal = lookup.signal
  sourceId.value = id
  const line = source.value
  amount.value = line?.serial_no ? '1' : ''
  bucketId.value = ''
  buckets.value = []
  loading.value = false
  error.value = ''
  if (!line) return
  businessDate.value = localDay(props.warehouses.get(line.warehouse_id)?.timezone ?? Intl.DateTimeFormat().resolvedOptions().timeZone)
  if (props.kind === 'sales') return
  loading.value = true
  try {
    const available = await allPages<Bucket>((path, query) => props.read(path, signal, query), 'inventory/balances', {
      warehouse_id: line.warehouse_id, sku_id: line.sku_id,
    })
    signal.throwIfAborted()
    buckets.value = available.filter(row => !row.frozen && row.quality !== 'pending'
      && (scaled(row.on_hand) ?? 0n) > (scaled(row.reserved) ?? 0n)
      && (line.serial_no ? row.serial_no === line.serial_no
        : line.lot_id ? row.lot_id === line.lot_id : row.tracking_mode === 'quantity'))
    if (buckets.value.length === 1) bucketId.value = buckets.value[0].bucket_id
  }
  catch (cause) {
    if (!signal.aborted) error.value = message(cause)
  }
  finally {
    if (!signal.aborted) loading.value = false
  }
}

function save(): void {
  const line = source.value
  if (props.disabled || loading.value || !line || !businessDate.value || !reason.value.trim()) return
  const qty = scaled(amount.value.trim())
  if (qty === undefined || qty <= 0n) {
    error.value = '请输入大于零的基本量。'
    return
  }
  if (qty > (scaled(line.remaining_return_qty ?? '') ?? 0n)) {
    error.value = `数量超过剩余可退量（${quantityWithUnit(line.remaining_return_qty ?? '0', line.base_unit)}）。`
    return
  }
  const bucket = buckets.value.find(row => row.bucket_id === bucketId.value)
  if (props.kind === 'purchase' && (!bucket || qty > (scaled(bucket.on_hand) ?? 0n) - (scaled(bucket.reserved) ?? 0n))) {
    error.value = '请选择未预留数量足够的库存。'
    return
  }
  error.value = ''
  emit('save', { business_date: businessDate.value, reason: reason.value.trim(), lines: [{
    original_line_id: line.line_id, warehouse_id: line.warehouse_id, sku_id: line.sku_id,
    base_qty: amount.value.trim(), lot_id: line.lot_id, serial_no: line.serial_no, bucket_id: bucket?.bucket_id,
  }] })
}

onUnmounted(() => lookup.abort())
</script>

<template>
  <form class="return-form" @submit.prevent="save">
    <fieldset class="receipt-fields" :disabled="disabled">
      <legend>登记{{ label }}</legend>
      <div class="form-grid">
        <label class="form-label">原单明细
          <select :value="source?.line_id || ''" required @change="choose(($event.target as HTMLSelectElement).value)">
            <option value="">请选择原单商品</option>
            <option v-for="line in lines" :key="line.line_id" :value="line.line_id">
              {{ line.sku_description }} · {{ warehouses.get(line.warehouse_id)?.name || '仓库' }}
              <template v-if="line.serial_no || line.internal_no"> · {{ line.serial_no || line.internal_no }}</template>
              · 可退 {{ quantityWithUnit(line.remaining_return_qty ?? '0', line.base_unit) }}
            </option>
          </select>
        </label>
        <label v-if="kind === 'purchase' && source" class="form-label">退供库存
          <select v-model="bucketId" required :disabled="loading">
            <option value="">{{ loading ? '正在读取库存…' : buckets.length ? '请选择库存' : '没有可退供的库存' }}</option>
            <option v-for="row in buckets" :key="row.bucket_id" :value="row.bucket_id">
              {{ row.quality === 'qualified' ? '合格' : '隔离' }} · 在库 {{ quantityWithUnit(row.on_hand,row.base_unit) }}
            </option>
          </select>
        </label>
        <label class="form-label">业务日期<input v-model="businessDate" type="date" required></label>
        <div class="form-label">
          <label :for="amountId">{{ label }}基本量</label>
          <input :id="amountId" v-model="amount" inputmode="decimal" :readonly="!!source?.serial_no" required
            :aria-describedby="source ? remainingId : undefined" @input="error = ''">
          <small v-if="source" :id="remainingId">剩余可退 {{ quantityWithUnit(source.remaining_return_qty ?? '0', source.base_unit) }}</small>
        </div>
        <label class="form-label form-span">{{ label }}原因<input v-model="reason" maxlength="500" required></label>
      </div>
      <p v-if="error" role="alert" class="notice notice-danger">{{ error }}</p>
      <div class="operation-actions">
        <button type="button" @click="emit('close')">返回</button>
        <button type="submit" class="primary" :disabled="loading">保存{{ label }}草稿</button>
      </div>
    </fieldset>
  </form>
</template>

<style scoped>
.return-form { margin-block: 12px; }
</style>
