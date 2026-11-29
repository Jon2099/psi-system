<script setup lang="ts">
import { computed, nextTick, ref, watch } from 'vue'
import { quantity } from './format'
import { scaled } from './receiving'

interface Line {
  line_id: string
  sku_description: string
  ordered: string
  closed: string
  received?: string
  shipped?: string
}
interface Change {
  expected_version: number
  reason: string
  line_ids?: string[]
  quantity?: string
}
const actions = [
  { capability: 'order.cancel', endpoint: 'cancel', label: '取消订单' },
  { capability: 'order.close_remainder', endpoint: 'close-remainder', label: '关闭余量' },
  { capability: 'order.reopen', endpoint: 'reopen', label: '重开余量' },
] as const

const props = defineProps<{
  order: { id: string, version: number, allowed_actions: string[], lines: Line[] }
  disabled: boolean
}>()
const emit = defineEmits<{ apply: [endpoint: string, body: Change] }>()
const selected = ref<typeof actions[number]>()
const lineIds = ref<string[]>([])
const reason = ref('')
const reopenQuantity = ref('')
const comment = ref<HTMLTextAreaElement>()
const error = ref('')
const allowed = computed(() => actions.filter(action => props.order.allowed_actions.includes(action.capability)))
const availableLines = computed(() => props.order.lines.filter(line => {
  const closed = scaled(line.closed) ?? 0n
  if (selected.value?.endpoint === 'reopen') return closed > 0n
  return (scaled(line.ordered) ?? 0n) > closed + (scaled(line.received ?? line.shipped ?? '') ?? 0n)
}))
watch(() => [props.order.id, props.order.version], () => { selected.value = undefined })

function start(action: typeof actions[number]): void {
  selected.value = action
  lineIds.value = availableLines.value.map(line => line.line_id)
  reason.value = ''
  reopenQuantity.value = ''
  error.value = ''
  void nextTick(() => comment.value?.focus())
}
function submit(): void {
  const action = selected.value
  if (props.disabled || !action || !allowed.value.some(current => current.endpoint === action.endpoint)) return
  if (!reason.value.trim() || (action.endpoint !== 'cancel' && !lineIds.value.length)) {
    error.value = '请选择办理的明细并填写原因。'
    return
  }
  const body: Change = { expected_version: props.order.version, reason: reason.value.trim() }
  if (action.endpoint !== 'cancel') body.line_ids = lineIds.value
  if (action.endpoint === 'reopen' && lineIds.value.length === 1 && reopenQuantity.value.trim()) {
    const line = availableLines.value.find(line => line.line_id === lineIds.value[0])
    const amount = scaled(reopenQuantity.value.trim())
    if (!line || !amount || amount > (scaled(line.closed) ?? 0n)) {
      error.value = '重开数量须大于零，且不得超过已关闭的基本量。'
      return
    }
    body.quantity = reopenQuantity.value.trim()
  }
  error.value = ''
  emit('apply', action.endpoint, body)
}
</script>

<template>
  <div v-if="allowed.length" class="order-changes">
    <div class="actions">
      <button v-for="action in allowed" :key="action.endpoint" type="button" :disabled="disabled" @click="start(action)">
        {{ action.label }}
      </button>
    </div>
    <form v-if="selected" class="change-form" @submit.stop.prevent="submit">
      <fieldset class="receipt-fields" :disabled="disabled">
        <legend>{{ selected.label }}</legend>
        <template v-if="selected.endpoint !== 'cancel'">
          <label v-for="line in availableLines" :key="line.line_id" class="line-choice">
            <input v-model="lineIds" type="checkbox" :value="line.line_id">
            {{ line.sku_description }}
            <span v-if="selected.endpoint === 'reopen'">已关闭 {{ quantity(line.closed) }}</span>
          </label>
          <label v-if="selected.endpoint === 'reopen' && lineIds.length === 1" class="form-label">
            重开基本量<input v-model="reopenQuantity" inputmode="decimal" placeholder="留空时重开全部余量">
          </label>
        </template>
        <label class="form-label">办理原因<textarea ref="comment" v-model="reason" required rows="2" maxlength="500" /></label>
        <p v-if="error" class="notice notice-danger" role="alert">{{ error }}</p>
        <div class="operation-actions">
          <button type="button" @click="selected = undefined">返回</button>
          <button type="submit" class="primary">确认{{ selected.label }}</button>
        </div>
      </fieldset>
    </form>
  </div>
</template>

<style scoped>
.order-changes { margin-block: 14px; }
.order-changes .actions { flex-wrap: wrap; }
.change-form { max-inline-size: 42rem; }
.change-form label { margin-block: 8px; }
.line-choice { display: flex; gap: 8px; align-items: baseline; }
</style>
