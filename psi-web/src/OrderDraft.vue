<script setup lang="ts">
import type { ScopedRead } from './api'
import type { Product, ProductUnit, OrderInput, Warehouse } from './receiving'
import type { Item } from './types'
import { computed, onUnmounted, ref, shallowRef } from 'vue'
import { message } from './api'
import CatalogueSelect from './CatalogueSelect.vue'
import { quantity, yuan } from './format'
import { converted, localDay, orderLineMinor, scaled } from './receiving'

interface DraftLine {
  key: number
  selection?: Item
  product?: Product
  warehouse: string
  unit: string
  count: string
  measured: string
  price: string
  loading: boolean
  error: string
}

const props = defineProps<{ read: ScopedRead, warehouses: Warehouse[], locked: boolean, kind: 'purchase' | 'sales' }>()
const emit = defineEmits<{ save: [body: OrderInput], close: [] }>()
const sales = computed(() => props.kind === 'sales')
const partnerLabel = computed(() => sales.value ? '客户' : '供应商')
const orderLabel = computed(() => sales.value ? '销售' : '采购')
const partner = shallowRef<Item>()
const businessDate = ref(localDay(props.warehouses[0]?.timezone || 'Asia/Shanghai'))
const dueOn = ref(businessDate.value)
const error = ref('')
const lookups = new Map<number, AbortController>()
let key = 0

function makeLine(): DraftLine {
  return { key: ++key, warehouse: props.warehouses.length === 1 ? props.warehouses[0].id : '',
    unit: '', count: '', measured: '', price: '', loading: false, error: '' }
}

const lines = ref([makeLine()])

function units(row: DraftLine): ProductUnit[] {
  return (row.product?.units || []).filter(unit => row.product?.tracking_mode !== 'serial' || unit.measure_mode === 'fixed')
}

function unitOf(row: DraftLine): ProductUnit | undefined {
  return units(row).find(option => option.unit_code === row.unit)
}

function ordered(row: DraftLine): string {
  const unit = unitOf(row)
  if (!unit || !row.product) return ''
  if (unit.measure_mode === 'weighed') return row.measured.trim()
  return unit.base_per_unit ? converted(row.count.trim(), unit.base_per_unit, row.product.qty_scale) : ''
}

function estimated(row: DraftLine): bigint | undefined {
  return row.product && orderLineMinor(ordered(row), row.price.trim(), row.product.qty_scale)
}

const total = computed(() => {
  let sum = 0n
  for (const row of lines.value) {
    const amount = estimated(row)
    if (amount === undefined) return undefined
    sum += amount
  }
  return sum.toString()
})

async function chooseProduct(row: DraftLine, selection: Item | undefined): Promise<void> {
  lookups.get(row.key)?.abort()
  row.selection = selection
  row.product = undefined
  row.unit = ''
  row.count = ''
  row.measured = ''
  row.price = ''
  row.error = ''
  row.loading = !!selection
  if (!selection) return
  const request = new AbortController()
  lookups.set(row.key, request)
  try {
    const product = await props.read<Product>(`skus/${selection.id}`, request.signal)
    request.signal.throwIfAborted()
    if (!product.enabled) {
      row.error = '商品已停用，请重新选择。'
      return
    }
    row.product = product
    row.unit = units(row).find(unit => unit.unit_code === product.base_unit)?.unit_code || units(row)[0]?.unit_code || ''
    if (!row.unit) row.error = '商品缺少可用订购单位。'
  }
  catch (cause) {
    if (!request.signal.aborted) row.error = message(cause)
  }
  finally {
    if (!request.signal.aborted) row.loading = false
    if (lookups.get(row.key) === request) lookups.delete(row.key)
  }
}

function remove(index: number): void {
  lookups.get(lines.value[index].key)?.abort()
  lines.value.splice(index, 1)
}

function submit(): void {
  error.value = ''
  if (!partner.value || !businessDate.value || !dueOn.value) {
    error.value = `请选择${partnerLabel.value}并填写业务日期和交货日。`
    return
  }
  if (dueOn.value < businessDate.value) {
    error.value = '交货日不得早于业务日期。'
    return
  }
  const payload: OrderInput = {
    partner_id: partner.value.id,
    business_date: businessDate.value,
    due_on: dueOn.value,
    lines: [],
  }
  for (const [index, row] of lines.value.entries()) {
    const fail = (text: string): void => { error.value = `第 ${index + 1} 行 · ${text}` }
    const unit = unitOf(row)
    if (!row.product || !unit || !props.warehouses.some(warehouse => warehouse.id === row.warehouse && warehouse.enabled)) {
      fail('请选择可用商品、单位和仓库。')
      return
    }
    const count = row.count.trim()
    if (!scaled(count)) {
      fail('订购单位数量须为正数，最多六位小数。')
      return
    }
    const amount = ordered(row)
    if (!scaled(amount, row.product.qty_scale)) {
      fail('请核对基本量、商品数量精度和单位换算。')
      return
    }
    if (estimated(row) === undefined) {
      fail('请检查每基本单位净价和行价款上限。净价允许为零，最多八位小数。')
      return
    }
    payload.lines.push({
      warehouse_id: row.warehouse,
      sku_id: row.product.id,
      unit_code: unit.unit_code,
      unit_qty: count,
      ordered: amount,
      net_price_per_base: row.price.trim(),
    })
  }
  emit('save', payload)
}

onUnmounted(() => { for (const request of lookups.values()) request.abort() })
</script>

<template>
  <form class="operation-panel" @submit.prevent="submit">
    <fieldset :disabled="locked" class="receipt-fields">
      <div class="form-grid">
        <div class="form-span">
          <CatalogueSelect v-model="partner" :label="partnerLabel" resource="partners" :partner-kind="sales ? 'customer' : 'supplier'" :read="read" :locked="locked" />
        </div>
        <label class="form-label">业务日期<input v-model="businessDate" type="date" required></label>
        <label class="form-label">交货日<input v-model="dueOn" type="date" :min="businessDate" required></label>
      </div>
      <fieldset v-for="(row, index) in lines" :key="row.key" class="purchase-line">
        <legend>{{ orderLabel }}行 {{ index + 1 }}</legend>
        <div class="form-grid">
          <div class="form-span">
            <CatalogueSelect :model-value="row.selection" label="商品" resource="skus" :read="read" :locked="locked"
              @update:model-value="value => chooseProduct(row, value)" />
          </div>
          <p v-if="row.loading || row.error" role="status" class="subline form-span">
            {{ row.loading ? '正在读取商品单位…' : row.error }}
            <button v-if="row.error && row.selection" type="button" @click="chooseProduct(row, row.selection)">重新读取</button>
          </p>
          <label class="form-label">{{ sales ? '发货仓库' : '收货仓库' }}
            <select v-model="row.warehouse" required>
              <option value="">请选择仓库</option>
              <option v-for="warehouse in warehouses" :key="warehouse.id" :value="warehouse.id">{{ warehouse.name }} · {{ warehouse.code }}</option>
            </select>
          </label>
          <label class="form-label">订购单位
            <select v-model="row.unit" :disabled="!row.product" required @change="row.count = ''; row.measured = ''">
              <option value="">请选择单位</option>
              <option v-for="unit in units(row)" :key="unit.unit_code" :value="unit.unit_code">{{ unit.unit_code }}{{ unit.measure_mode === 'weighed' ? ' · 变重' : '' }}</option>
            </select>
          </label>
          <label class="form-label">订购数量
            <input v-model="row.count" :disabled="!row.unit" inputmode="decimal" required>
          </label>
          <label v-if="unitOf(row)?.measure_mode === 'weighed'" class="form-label">订购基本量（{{ row.product?.base_unit }}）
            <input v-model="row.measured" inputmode="decimal" required>
          </label>
          <p v-else-if="row.product && row.unit" class="subline">
            基本量 {{ ordered(row) ? quantity(ordered(row)) : '待计算' }} {{ row.product.base_unit }}
            <template v-if="unitOf(row)?.base_per_unit"> · 换算率 {{ quantity(unitOf(row)?.base_per_unit || '') }}</template>
          </p>
          <label class="form-label">净价（元／{{ row.product?.base_unit || '基本单位' }}）
            <input v-model="row.price" :disabled="!row.product" inputmode="decimal" required>
          </label>
          <p v-if="estimated(row) !== undefined" class="subline">行价款 {{ yuan(estimated(row)?.toString()) }}</p>
        </div>
        <button v-if="lines.length > 1" type="button" class="text-button" @click="remove(index)">移除此行</button>
      </fieldset>
      <p v-if="error" role="alert" class="notice notice-danger">{{ error }}</p>
      <div class="operation-actions purchase-actions">
        <span v-if="total !== undefined">预计价款 <strong>{{ yuan(total) }}</strong></span>
        <button type="button" @click="lines.push(makeLine())">添加{{ orderLabel }}行</button>
        <button type="button" @click="emit('close')">取消新建</button>
        <button type="submit" class="primary">保存{{ orderLabel }}草稿</button>
      </div>
    </fieldset>
  </form>
</template>
