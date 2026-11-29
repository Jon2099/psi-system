<script setup lang="ts">
import type { ScopedRead } from './api'
import type { OrderLine, Product, ReceiptInput, Warehouse } from './receiving'
import type { Item } from './types'
import { computed, nextTick, ref, useId, watch } from 'vue'
import CatalogueSelect from './CatalogueSelect.vue'
import { quantity } from './format'
import { converted, localDay, positiveQuantityError, remaining, scaled, unscaled } from './receiving'

interface DraftRow {
  key: number
  source: string
  count: string
  net: string
  usePackage: boolean
  prior: boolean
  lot: string
  existingLot?: Item
  supplierLot: string
  produced: string
  expires: string
  serial: string
}

const props = defineProps<{
  read: ScopedRead
  lines: OrderLine[]
  products: Map<string, Product>
  warehouses: Map<string, Warehouse>
  first: string
  locked: boolean
}>()
const emit = defineEmits<{ save: [body: ReceiptInput], close: [] }>()
const businessDay = ref('')
const manualBusinessDay = ref(false)
const warehouseDay = ref('')
const error = ref('')
type QuantityField = 'count' | 'net'
const quantityIssue = ref<{ row: number, field: QuantityField, message: string }>()
const quantityInputPrefix = useId()
const sourceNotice = ref('')
const sourceDrafts = new Map<number, Map<string, DraftRow>>()
let rowKey = 0
const sources = computed(() => props.lines.filter(item => remaining(item) > 0n
  && props.warehouses.get(item.warehouse_id)?.enabled && props.products.has(item.sku_id)))
const sourceMap = computed(() => new Map(sources.value.map(line => [line.line_id, line])))

function makeRow(source: string): DraftRow {
  return { key: ++rowKey, source, count: '', net: '', usePackage: false,
    prior: false, lot: '', existingLot: undefined, supplierLot: '', produced: '', expires: '', serial: '' }
}
const rows = ref([makeRow(props.first)])
const firstWarehouse = computed(() => {
  const id = sourceMap.value.get(rows.value[0].source)?.warehouse_id
  return id ? props.warehouses.get(id) : undefined
})
watch(firstWarehouse, (warehouse) => {
  try { warehouseDay.value = warehouse?.timezone ? localDay(warehouse.timezone) : '' }
  catch { warehouseDay.value = '' }
  if (!manualBusinessDay.value) businessDay.value = warehouseDay.value
}, { immediate: true })

function sku(row: DraftRow): Product | undefined {
  const detail = sourceMap.value.get(row.source)
  return detail && props.products.get(detail.sku_id)
}

function allowsPackaging(row: DraftRow): boolean {
  const source = sourceMap.value.get(row.source)
  const product = sku(row)
  return !!source && !!product && product.tracking_mode !== 'serial' && source.unit_code !== product.base_unit
}

function baseAmount(row: DraftRow): string {
  const product = sku(row)
  const details = sourceMap.value.get(row.source)
  if (product?.tracking_mode === 'serial') return '1'
  if (row.usePackage && details?.base_per_unit && product) {
    return converted(row.count.trim(), details.base_per_unit, product.qty_scale)
  }
  return row.net.trim()
}

function changeSource(row: DraftRow, selected: string): void {
  clearQuantityIssue(row)
  const history = sourceDrafts.get(row.key) ?? new Map<string, DraftRow>()
  const previous = sourceMap.value.get(row.source)
  const target = sourceMap.value.get(selected)
  const hadInput = row.count || row.net || row.lot || row.supplierLot || row.produced || row.expires || row.serial
    || row.usePackage || row.prior
  if (hadInput) history.set(row.source, { ...row })
  else history.delete(row.source)
  sourceDrafts.set(row.key, history)
  const saved = history.get(selected)
  if (saved) {
    Object.assign(row, saved)
    sourceNotice.value = '已恢复此采购行上次录入的内容。'
    return
  }
  const compatible = !!previous && !!target && previous.sku_id === target.sku_id
    && (!row.usePackage || (previous.unit_code === target.unit_code && previous.base_per_unit === target.base_per_unit))
  const retained = compatible ? { count: row.count, net: row.net, usePackage: row.usePackage } : {}
  Object.assign(row, makeRow(selected), retained, { key: row.key })
  sourceNotice.value = hadInput
    ? compatible && (row.count || row.net)
      ? '已保留相容的实收数量。请核对新来源的可收数量和批次。'
      : '新来源需重新录入，切回原采购行可恢复之前的内容。'
    : ''
}

function removeRow(index: number): void {
  clearQuantityIssue(rows.value[index])
  sourceDrafts.delete(rows.value[index].key)
  rows.value.splice(index, 1)
  sourceNotice.value = ''
}

function switchBatchMode(row: DraftRow): void {
  row.lot = ''
  row.existingLot = undefined
}

function chooseBatch(row: DraftRow, selected: Item | undefined): void {
  row.existingLot = selected
  if (selected) row.lot = ''
}

async function scanNext(row: DraftRow): Promise<void> {
  const serial = row.serial.trim()
  if (!serial || props.locked) return
  if (rows.value.some(other => other.key !== row.key && sku(other)?.id === sku(row)?.id && other.serial.trim() === serial)) {
    error.value = '此商品的序列号已录入。'
    return
  }
  error.value = ''
  const next = rows.value.find(item => item.source === row.source && !item.serial.trim())
  if (next) {
    document.getElementById(`receipt-serial-${next.key}`)?.focus()
    return
  }
  const added = makeRow(row.source)
  rows.value.push(added)
  await nextTick()
  document.getElementById(`receipt-serial-${added.key}`)?.focus()
}

function quantityInputId(row: DraftRow, field: QuantityField): string {
  return `${quantityInputPrefix}-receipt-${field}-${row.key}`
}

function quantityMessage(row: DraftRow, field: QuantityField): string {
  const issue = quantityIssue.value
  return issue?.row === row.key && issue.field === field ? issue.message : ''
}

function clearQuantityIssue(row: DraftRow, field?: QuantityField): void {
  if (quantityIssue.value?.row === row.key && (!field || quantityIssue.value.field === field)) quantityIssue.value = undefined
}

function setQuantityIssue(row: DraftRow, field: QuantityField, message: string): void {
  const issue = { row: row.key, field, message }
  quantityIssue.value = issue
  void nextTick(() => {
    if (quantityIssue.value?.row === issue.row && quantityIssue.value.field === issue.field) document.getElementById(quantityInputId(row, field))?.focus()
  })
}

function submit(): void {
  error.value = ''
  quantityIssue.value = undefined
  const totals = new Map<string, bigint>()
  const serials = new Set<string>()
  const lines: ReceiptInput['lines'] = []
  // A scanner leaves an empty next field ready. Ignore it when the preceding scans are submitted.
  const entered = rows.value.filter(row => sku(row)?.tracking_mode !== 'serial' || row.serial.trim())
  if (!entered.length || !businessDay.value) {
    error.value = '请填写业务日期和实际收到的商品。'
    return
  }
  for (const [index, row] of entered.entries()) {
    const source = sourceMap.value.get(row.source)
    const product = sku(row)
    const fail = (message: string): void => { error.value = `第 ${index + 1} 行 · ${message}` }
    if (!source || !product) {
      fail('此采购来源当前不可用，请重新选择。')
      return
    }
    const serial = product.tracking_mode === 'serial'
    const fixedPackage = row.usePackage && !!source.base_per_unit
    if (!serial && row.usePackage) {
      const invalid = positiveQuantityError(row.count)
      if (invalid) { setQuantityIssue(row, 'count', invalid); return }
    }
    if (!serial && !fixedPackage) {
      const invalid = positiveQuantityError(row.net, product.qty_scale)
      if (invalid) { setQuantityIssue(row, 'net', invalid); return }
    }
    const base = baseAmount(row)
    const value = scaled(base, product.qty_scale)
    const field = fixedPackage ? 'count' : 'net'
    if (value === undefined || value <= 0n) {
      const message = '换算后的实收数量无效，请核对包装数。'
      if (serial) fail('序列号商品须按件收货。')
      else setQuantityIssue(row, field, message)
      return
    }
    const total = (totals.get(row.source) ?? 0n) + value
    if (total > remaining(source)) {
      const message = '实收合计超过该采购行的剩余数量。'
      if (serial) fail(message)
      else setQuantityIssue(row, field, message)
      return
    }
    totals.set(row.source, total)
    const line: ReceiptInput['lines'][number] = {
      purchase_line_id: row.source, warehouse_id: source.warehouse_id,
      sku_id: source.sku_id, base_qty: base,
    }
    if (row.usePackage) {
      line.unit_code = source.unit_code
      line.unit_qty = row.count.trim()
    }
    if (product.tracking_mode === 'lot') {
      const batch = row.lot.trim()
      if (row.prior) {
        if (row.existingLot) line.lot_id = row.existingLot.id
        else if (/^[\da-f]{8}(?:-[\da-f]{4}){3}-[\da-f]{12}$/i.test(batch)) line.lot_id = batch
        else { fail('请选择已有批次，或输入完整批次 ID。'); return }
      }
      else {
        if (!batch) { fail('请输入内部批号。'); return }
        if (row.produced && row.expires && row.expires < row.produced) { fail('到期日不得早于生产日期。'); return }
        line.internal_no = batch
        line.supplier_lot_no = row.supplierLot.trim() || undefined
        line.produced_on = row.produced || undefined
        if (product.expiry_required) line.expires_on = row.expires || undefined
      }
    }
    if (product.tracking_mode === 'serial') {
      line.serial_no = row.serial.trim()
      const key = JSON.stringify([product.id, line.serial_no])
      if (serials.has(key)) { fail('此商品的序列号已录入。'); return }
      serials.add(key)
    }
    lines.push(line)
  }
  emit('save', { business_date: businessDay.value, lines })
}
</script>

<template>
  <form class="operation-panel" @submit.prevent="submit">
    <div class="title-row">
      <div><h2>登记收货</h2><p class="subline">按实际到货拆行。单据保存为草稿后再过账。</p></div>
      <button type="button" :disabled="locked" @click="emit('close')">取消录入</button>
    </div>
    <fieldset :disabled="locked" class="receipt-fields">
      <div class="business-day">
        <label class="form-label">业务日期<input v-model="businessDay" type="date" aria-describedby="receipt-business-day" required @input="manualBusinessDay = true"></label>
        <p id="receipt-business-day" class="subline">同一张收货单使用一个业务日期。
          {{ warehouseDay ? `第一行来源 ${firstWarehouse?.name}（${firstWarehouse?.timezone}）当地日期为 ${warehouseDay}。`
            : '第一行仓库时区不可用，请核对并填写业务日期。' }}
        </p>
      </div>
      <p v-if="sourceNotice" role="status" class="subline">{{ sourceNotice }}</p>
      <div v-for="(row, index) in rows" :key="row.key" class="receipt-row">
        <div class="title-row">
          <strong>收货行 {{ index + 1 }}</strong>
          <button v-if="rows.length > 1" type="button" class="text-button" @click="removeRow(index)">移除此行</button>
        </div>
        <div class="form-grid">
          <label class="form-label form-span">来源采购行
            <select :value="row.source" @change="changeSource(row, ($event.target as HTMLSelectElement).value)">
              <option v-for="line in sources" :key="line.line_id" :value="line.line_id">
                {{ line.line_no }} · {{ line.sku_description }} · {{ warehouses.get(line.warehouse_id)?.name }}
                · 剩余 {{ quantity(unscaled(remaining(line))) }} {{ products.get(line.sku_id)?.base_unit }}
              </option>
            </select>
          </label>
          <template v-if="sku(row)?.tracking_mode === 'serial'">
            <label class="form-label form-span">序列号
              <input :id="`receipt-serial-${row.key}`" v-model="row.serial" autocomplete="off" placeholder="扫码或手工输入，回车录入下一件" @keydown.enter.prevent="scanNext(row)">
            </label>
          </template>
          <template v-else>
            <label v-if="allowsPackaging(row)" class="form-toggle">
              <input v-model="row.usePackage" type="checkbox" @change="clearQuantityIssue(row)">按采购包装录入
            </label>
            <div v-if="row.usePackage">
              <label class="form-label">实收包装数（{{ sourceMap.get(row.source)?.unit_code }}）
                <input :id="quantityInputId(row, 'count')" v-model="row.count" inputmode="decimal" required
                  :aria-invalid="quantityMessage(row, 'count') ? 'true' : undefined"
                  :aria-describedby="quantityMessage(row, 'count') ? quantityInputId(row, 'count') + '-error' : undefined"
                  @input="clearQuantityIssue(row, 'count')">
              </label>
              <p v-if="quantityMessage(row, 'count')" :id="quantityInputId(row, 'count') + '-error'" class="quantity-error" role="alert">{{ quantityMessage(row, 'count') }}</p>
            </div>
            <div v-if="!row.usePackage || !sourceMap.get(row.source)?.base_per_unit">
              <label class="form-label">实收基本量（{{ sku(row)?.base_unit }}）
                <input :id="quantityInputId(row, 'net')" v-model="row.net" inputmode="decimal" required
                  :aria-invalid="quantityMessage(row, 'net') ? 'true' : undefined"
                  :aria-describedby="quantityMessage(row, 'net') ? quantityInputId(row, 'net') + '-error' : undefined"
                  @input="clearQuantityIssue(row, 'net')">
              </label>
              <p v-if="quantityMessage(row, 'net')" :id="quantityInputId(row, 'net') + '-error'" class="quantity-error" role="alert">{{ quantityMessage(row, 'net') }}</p>
            </div>
            <p v-else class="subline">换算率 {{ sourceMap.get(row.source)?.base_per_unit }} · 实收 {{ baseAmount(row) || '–' }} {{ sku(row)?.base_unit }}</p>
          </template>
          <template v-if="sku(row)?.tracking_mode === 'lot'">
            <label class="form-toggle"><input v-model="row.prior" type="checkbox" @change="switchBatchMode(row)">沿用已有批次</label>
            <template v-if="row.prior">
              <CatalogueSelect :key="row.source" :model-value="row.existingLot" label="已有批次" resource="lots"
                :sku-id="sourceMap.get(row.source)?.sku_id" :read="read" :locked="locked" :optional="!!row.lot.trim()"
                class="form-span" @update:model-value="selected => chooseBatch(row, selected)" />
              <details class="form-span">
                <summary>使用批次 ID</summary>
                <label class="form-label">已有批次 ID<input v-model="row.lot" autocomplete="off" @input="row.existingLot = undefined"></label>
              </details>
            </template>
            <template v-else>
              <label class="form-label">内部批号<input v-model="row.lot" autocomplete="off" required></label>
              <label class="form-label">供应商批号<input v-model="row.supplierLot" autocomplete="off"></label>
              <label class="form-label">生产日期<input v-model="row.produced" type="date"></label>
              <label v-if="sku(row)?.expiry_required" class="form-label">到期日<input v-model="row.expires" type="date"></label>
              <p v-if="sku(row)?.expiry_required" class="subline form-span">所填日期会作为标签证据保存。效期未经核验的货物按系统规则进入待检。</p>
            </template>
          </template>
        </div>
      </div>
      <p v-if="error" role="alert" class="notice notice-danger">{{ error }}</p>
      <div class="operation-actions">
        <button type="button" @click="rows.push(makeRow(first))">加一行</button>
        <button type="submit" class="primary">保存收货草稿</button>
      </div>
    </fieldset>
  </form>
</template>

<style scoped>
.quantity-error { margin-top: 4px; color: var(--danger-ink); font-size: 13px; }
input[aria-invalid="true"] { border-color: var(--danger-ink); }
</style>
