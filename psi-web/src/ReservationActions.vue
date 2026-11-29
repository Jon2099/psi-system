<script setup lang="ts">
import type { ScopedRead } from './api'
import type { Bucket } from './types'
import { onUnmounted, ref, shallowRef } from 'vue'
import { allPages, message } from './api'
import { quantityWithUnit } from './format'
import { scaled, unscaled } from './receiving'

const props = defineProps<{
  read: ScopedRead
  warehouseId: string
  skuId: string
  orderVersion: number
  source: { reservation_id: string, version: number, bucket_id: string, remaining: string }
  disabled: boolean
  canRelease: boolean
  canReallocate: boolean
}>()
const emit = defineEmits<{ change: [kind: 'release' | 'reallocate', id: string, body: object] }>()
const mode = ref<'release' | 'reallocate'>()
const amount = ref('')
const reason = ref('')
const targetId = ref('')
const buckets = shallowRef<Bucket[]>([])
const loading = ref(false)
const error = ref('')
let request = new AbortController()

function cancel(): void {
  request.abort()
  loading.value = false
  mode.value = undefined
}

async function open(kind: 'release' | 'reallocate'): Promise<void> {
  cancel()
  mode.value = kind
  amount.value = unscaled(scaled(props.source.remaining) ?? 0n)
  reason.value = ''
  targetId.value = ''
  buckets.value = []
  error.value = ''
  if (kind === 'release') return
  request = new AbortController()
  const signal = request.signal
  loading.value = true
  try {
    const rows = await allPages<Bucket>((path, query) => props.read(path, signal, query), 'inventory/balances', {
      warehouse_id: props.warehouseId, sku_id: props.skuId, quality: 'qualified',
    })
    signal.throwIfAborted()
    buckets.value = rows.filter(row => row.bucket_id !== props.source.bucket_id && !row.frozen
      && row.recall_status !== 'blocked' && (scaled(row.available_qty) ?? 0n) > 0n)
  }
  catch (cause) {
    if (!signal.aborted) error.value = message(cause)
  }
  finally {
    if (!signal.aborted) loading.value = false
  }
}

function submit(): void {
  if (props.disabled || !mode.value || !reason.value.trim()) return
  if (mode.value === 'release' ? !props.canRelease : !props.canReallocate) return
  const quantity = scaled(amount.value.trim())
  if (!quantity || quantity > (scaled(props.source.remaining) ?? 0n)) {
    error.value = '请填写大于零且不超过当前预留量的数量。'
    return
  }
  if (mode.value === 'reallocate') {
    const bucket = buckets.value.find(row => row.bucket_id === targetId.value)
    if (!bucket || quantity > (scaled(bucket.available_qty) ?? 0n)) {
      error.value = '请选择可配量足够的库存。'
      return
    }
  }
  error.value = ''
  emit('change', mode.value, props.source.reservation_id, {
    expected_version: props.source.version, expected_order_version: props.orderVersion,
    quantity: amount.value.trim(), reason: reason.value.trim(),
    ...(mode.value === 'reallocate' ? { target_bucket_id: targetId.value } : {}),
  })
}

onUnmounted(() => request.abort())
</script>

<template>
  <div v-if="canRelease || canReallocate" class="reservation-changes">
    <button v-if="canRelease" type="button" class="text-button" :disabled="disabled" @click="open('release')">释放预留</button>
    <button v-if="canReallocate" type="button" class="text-button" :disabled="disabled" @click="open('reallocate')">同仓改配</button>
    <form v-if="mode" class="change-form" @submit.prevent="submit">
      <label v-if="mode === 'reallocate'" class="form-label">改配到库存
        <select v-model="targetId" required :disabled="disabled || loading">
          <option value="">{{ loading ? '正在读取库存…' : buckets.length ? '请选择库存' : '没有可改配的库存' }}</option>
          <option v-for="row in buckets" :key="row.bucket_id" :value="row.bucket_id">
            {{ row.serial_no || row.internal_no || row.sku_name }} · 可配 {{ quantityWithUnit(row.available_qty, row.base_unit) }}
          </option>
        </select>
      </label>
      <label class="form-label">基本量<input v-model="amount" :disabled="disabled" required inputmode="decimal"></label>
      <label class="form-label">办理原因<input v-model="reason" :disabled="disabled" required maxlength="500"></label>
      <p v-if="error" role="alert" class="notice notice-danger">{{ error }}</p>
      <div class="actions">
        <button type="button" :disabled="disabled" @click="cancel">返回</button>
        <button type="submit" class="primary" :disabled="disabled || loading">{{ mode === 'release' ? '确认释放' : '确认改配' }}</button>
      </div>
    </form>
  </div>
</template>

<style scoped>
.change-form { display: grid; gap: 8px; min-inline-size: 16rem; }
</style>
