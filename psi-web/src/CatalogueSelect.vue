<script setup lang="ts">
import type { ScopedRead } from './api'
import type { Item, Page } from './types'
import { computed, onMounted, onUnmounted, ref, shallowRef, useId } from 'vue'
import { message } from './api'

const props = defineProps<{
  label: string
  resource: 'skus' | 'partners' | 'lots'
  partnerKind?: 'supplier' | 'customer'
  skuId?: string
  read: ScopedRead
  locked: boolean
  optional?: boolean
  emptyOption?: string
}>()
const selection = defineModel<Item>()
const inputId = useId()
const choiceId = useId()
const keyword = ref('')
const currentQuery = ref('')
const rows = shallowRef<Item[]>([])
const next = ref<string | null>(null)
const error = ref('')
const loading = ref(false)
let request = new AbortController()
const choices = computed(() => selection.value && !rows.value.some(row => row.id === selection.value?.id)
  ? [selection.value, ...rows.value]
  : rows.value)

async function search(append = false): Promise<void> {
  request.abort()
  request = new AbortController()
  const signal = request.signal
  const cursor = append ? next.value || undefined : undefined
  if (!append) {
    currentQuery.value = keyword.value.trim()
    next.value = null
    rows.value = []
  }
  error.value = ''
  loading.value = true
  try {
    const page = await props.read<Page<Item>>(props.resource, signal, {
      q: currentQuery.value || undefined,
      kind: props.resource === 'partners' ? props.partnerKind ?? 'supplier' : undefined,
      enabled: props.resource === 'lots' ? undefined : 'true',
      sku_id: props.resource === 'lots' ? props.skuId : undefined,
      limit: '25',
      cursor,
    })
    signal.throwIfAborted()
    rows.value = append ? [...rows.value, ...page.items] : page.items
    next.value = page.next_cursor === cursor ? null : page.next_cursor
    if (!rows.value.length) error.value = props.resource === 'lots' ? '没有找到可用的批次。' : '没有符合条件的档案。'
  }
  catch (cause) {
    if (!signal.aborted) error.value = message(cause)
  }
  finally {
    if (!signal.aborted) loading.value = false
  }
}

function choose(value: string): void {
  selection.value = choices.value.find(row => row.id === value)
}

onMounted(() => { void search() })
onUnmounted(() => request.abort())
</script>

<template>
  <div class="catalogue-select">
    <div class="catalogue-field">
      <label class="form-label" :for="inputId">{{ label }}搜索</label>
      <div class="search">
        <input :id="inputId" v-model="keyword" type="search" :disabled="locked"
          :maxlength="resource === 'lots' ? 128 : undefined" :placeholder="resource === 'lots' ? '输入内部批号' : '名称或编码'" @keydown.enter.prevent="search()">
        <button type="button" :disabled="locked || loading" @click="search()">查找</button>
      </div>
    </div>
    <div class="catalogue-field">
      <label class="form-label" :for="choiceId">{{ label }}</label>
      <div class="search">
        <select :id="choiceId" :value="selection?.id || ''" :required="!optional" :disabled="locked" @change="choose(($event.target as HTMLSelectElement).value)">
          <option value="">{{ emptyOption ?? '请选择' + label }}</option>
          <option v-for="item in choices" :key="item.id" :value="item.id">{{ resource === 'lots' || item.name === item.code ? item.code : item.name + ' · ' + item.code }}</option>
        </select>
        <button v-if="next" type="button" :disabled="locked || loading" @click="search(true)">更多</button>
      </div>
    </div>
    <p v-if="loading || error" role="status" class="subline catalogue-status">{{ loading ? (resource === 'lots' ? '正在读取批次…' : '正在读取档案…') : error }}</p>
  </div>
</template>

<style scoped>
.catalogue-select {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(min(100%, 220px), 1fr));
  gap: 10px 14px;
  align-items: end;
}
.catalogue-field { display: grid; gap: 6px; min-width: 0; }
.catalogue-field .search { min-width: 0; }
.catalogue-field input, .catalogue-field select { flex: 1; min-width: 0; width: 100%; }
.catalogue-status { grid-column: 1 / -1; margin-top: 0; }
</style>
