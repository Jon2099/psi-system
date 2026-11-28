<script setup lang="ts">
import type { OrderLine, Product, ReceiptInput, Warehouse } from './receiving'
import { computed, nextTick, ref } from 'vue'
import { quantity } from './format'
import { converted, localDay, remaining, scaled, unscaled } from './receiving'

interface DraftRow {
  key: number
  source: string
  count: string
  net: string
  usePackage: boolean
  prior: boolean
  lot: string
  supplierLot: string
  produced: string
  expires: string
  serial: string
}

const props = defineProps<{
  lines: OrderLine[]
  products: Map<string, Product>
  warehouses: Map<string, Warehouse>
  first: string
  locked: boolean
}>()
const emit = defineEmits<{ save: [body: ReceiptInput], close: [] }>()
const businessDay = ref('')
const error = ref('')
let rowKey = 0
const sources = computed(() => props.lines.filter(item => remaining(item) > 0n
  && props.warehouses.get(item.warehouse_id)?.enabled && props.products.has(item.sku_id)))
const sourceMap = computed(() => new Map(sources.value.map(line => [line.line_id, line])))

function makeRow(source: string): DraftRow {
  return { key: ++rowKey, source, count: '', net: '', usePackage: false,
    prior: false, lot: '', supplierLot: '', produced: '', expires: '', serial: '' }
}
const rows = ref([makeRow(props.first)])
const firstWarehouse = sourceMap.value.get(props.first)?.warehouse_id
businessDay.value = firstWarehouse ? localDay(props.warehouses.get(firstWarehouse)!.timezone) : localDay('Asia/Shanghai')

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
  Object.assign(row, makeRow(selected), { key: row.key })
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

function submit(): void {
  error.value = ''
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
    const base = baseAmount(row)
    const value = scaled(base, product?.qty_scale)
    const fail = (message: string): void => { error.value = `第 ${index + 1} 行 · ${message}` }
    if (!source || !product || value === undefined || value <= 0n) {
      fail('请核对采购来源、数量和商品精度。')
      return
    }
    const total = (totals.get(row.source) ?? 0n) + value
    if (total > remaining(source)) {
      fail('实收合计超过该采购行的剩余数量。')
      return
    }
    totals.set(row.source, total)
    const line: ReceiptInput['lines'][number] = {
      purchase_line_id: row.source, warehouse_id: source.warehouse_id,
      sku_id: source.sku_id, base_qty: base,
    }
    if (row.usePackage) {
      const count = scaled(row.count.trim())
      if (!count || count <= 0n) { fail('请输入有效的包装数量。'); return }
      line.unit_code = source.unit_code
      line.unit_qty = row.count.trim()
    }
    if (product.tracking_mode === 'lot') {
      const batch = row.lot.trim()
      if (!batch) { fail('请输入内部批号或已有批次 ID。'); return }
      if (row.prior) {
        if (!/^[\da-f]{8}(?:-[\da-f]{4}){3}-[\da-f]{12}$/i.test(batch)) { fail('已有批次需填写完整 ID。'); return }
        line.lot_id = batch
      }
      else {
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
      <label class="form-label business-day">业务日期<input v-model="businessDay" type="date" required></label>
      <div v-for="(row, index) in rows" :key="row.key" class="receipt-row">
        <div class="title-row">
          <strong>收货行 {{ index + 1 }}</strong>
          <button v-if="rows.length > 1" type="button" class="text-button" @click="rows.splice(index, 1)">移除此行</button>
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
              <input v-model="row.usePackage" type="checkbox">按采购包装录入
            </label>
            <label v-if="row.usePackage" class="form-label">实收包装数（{{ sourceMap.get(row.source)?.unit_code }}）
              <input v-model="row.count" inputmode="decimal" required>
            </label>
            <label v-if="!row.usePackage || !sourceMap.get(row.source)?.base_per_unit" class="form-label">实收基本量（{{ sku(row)?.base_unit }}）
              <input v-model="row.net" inputmode="decimal" required>
            </label>
            <p v-else class="subline">换算率 {{ sourceMap.get(row.source)?.base_per_unit }} · 实收 {{ baseAmount(row) || '–' }} {{ sku(row)?.base_unit }}</p>
          </template>
          <template v-if="sku(row)?.tracking_mode === 'lot'">
            <label class="form-toggle"><input v-model="row.prior" type="checkbox" @change="row.lot = ''">沿用已有批次</label>
            <label class="form-label">{{ row.prior ? '已有批次 ID' : '内部批号' }}
              <input v-model="row.lot" autocomplete="off" required>
            </label>
            <template v-if="!row.prior">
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
