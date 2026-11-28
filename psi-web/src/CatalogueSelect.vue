<script setup lang="ts">
import type { ScopedRead } from './api'
import type { Item, Page } from './types'
import { computed, onMounted, onUnmounted, ref, shallowRef, useId } from 'vue'
import { message } from './api'

const props = defineProps<{
  label: string
  resource: 'skus' | 'partners'
  read: ScopedRead
  locked: boolean
  optional?: boolean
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
      kind: props.resource === 'partners' ? 'supplier' : undefined,
      enabled: 'true',
      limit: '25',
      cursor,
    })
    signal.throwIfAborted()
    rows.value = append ? [...rows.value, ...page.items] : page.items
    next.value = page.next_cursor === cursor ? null : page.next_cursor
    if (!rows.value.length) error.value = '没有符合条件的档案。'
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
    <label class="form-label" :for="inputId">{{ label }}搜索</label>
    <div class="search">
      <input :id="inputId" v-model="keyword" type="search" :disabled="locked" placeholder="按名称或编码搜索" @keydown.enter.prevent="search()">
      <button type="button" :disabled="locked || loading" @click="search()">查找</button>
    </div>
    <label class="form-label" :for="choiceId">{{ label }}</label>
    <div class="search">
      <select :id="choiceId" :value="selection?.id || ''" :required="!optional" :disabled="locked" @change="choose(($event.target as HTMLSelectElement).value)">
        <option value="">请选择{{ label }}</option>
        <option v-for="item in choices" :key="item.id" :value="item.id">{{ item.name }} · {{ item.code }}</option>
      </select>
      <button v-if="next" type="button" :disabled="locked || loading" @click="search(true)">更多</button>
    </div>
    <p v-if="loading || error" role="status" class="subline">{{ loading ? '正在读取档案…' : error }}</p>
  </div>
</template>
