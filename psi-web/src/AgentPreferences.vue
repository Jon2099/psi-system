<script setup lang="ts">
import type { AgentApi, Memory } from './agent-api'
import type { ScopedRead } from './api'
import type { Item } from './types'
import { computed, ref, shallowRef, useId, watch } from 'vue'
import { agentError } from './agent-api'
import { allPages, ApiError, message } from './api'

const props = defineProps<{ api: AgentApi, catalogue?: ScopedRead }>()
const field = useId()
const description = useId()
const key = 'default_warehouse'
const memory = shallowRef<Memory>()
const warehouses = shallowRef<Item[]>([])
const selected = ref('')
const loading = ref(false)
const saving = ref(false)
const loadError = ref('')
const warehouseError = ref('')
const saveError = ref('')
const confirmation = ref('')
const busy = computed(() => loading.value || saving.value)
const canSave = computed(() => !busy.value && !loadError.value && !warehouseError.value
  && selected.value !== memory.value?.value && warehouses.value.some(item => item.id === selected.value))
const canRemove = computed(() => !busy.value && !loadError.value && !!memory.value?.value)
let scope = new AbortController()

function listWarehouses(catalogue: ScopedRead, signal: AbortSignal): Promise<Item[]> {
  return allPages<Item>((path, query) => catalogue(path, signal, query), 'warehouses')
}

async function load(): Promise<void> {
  const { api, catalogue } = props
  const signal = scope.signal
  loading.value = true
  loadError.value = ''
  warehouseError.value = ''
  const [preferences, options] = await Promise.allSettled([
    api.read<{ items: Memory[] }>('me/memories', signal),
    catalogue ? listWarehouses(catalogue, signal) : Promise.resolve([]),
  ])
  if (signal.aborted) return
  memory.value = preferences.status === 'fulfilled' ? preferences.value.items.find(item => item.key === key) : undefined
  selected.value = memory.value?.value ?? ''
  warehouses.value = options.status === 'fulfilled' ? options.value : []
  if (preferences.status === 'rejected') loadError.value = agentError(preferences.reason)
  if (options.status === 'rejected') warehouseError.value = message(options.reason)
  loading.value = false
}

async function change(remove = false): Promise<void> {
  if (remove ? !canRemove.value : !canSave.value) return
  const { api, catalogue } = props
  const signal = scope.signal
  const value = selected.value
  const expectedVersion = memory.value?.version ?? 0
  saving.value = true
  confirmation.value = ''
  saveError.value = ''
  try {
    if (!remove && catalogue) {
      const visible = await listWarehouses(catalogue, signal)
      signal.throwIfAborted()
      warehouses.value = visible
      if (!visible.some(item => item.id === value)) {
        selected.value = memory.value?.value ?? ''
        saveError.value = '所选仓库当前不可见，请重新选择。'
        return
      }
    }
    const result = await api.read<Memory>(`me/memories/${key}`, signal, {
      method: remove ? 'DELETE' : 'PUT',
      body: JSON.stringify({ expected_version: expectedVersion, ...(remove ? {} : { value }) }),
    })
    signal.throwIfAborted()
    memory.value = result
    selected.value = result.value ?? ''
    confirmation.value = remove ? '已移除默认仓库。' : '已保存默认仓库。'
  }
  catch (error) {
    if (signal.aborted) return
    if (error instanceof ApiError && error.status === 409) await load()
    if (!signal.aborted) saveError.value = agentError(error)
  }
  finally { if (!signal.aborted) saving.value = false }
}

watch([() => props.api, () => props.catalogue], (_, __, onCleanup) => {
  const controller = new AbortController()
  scope = controller
  onCleanup(() => controller.abort())
  memory.value = undefined
  warehouses.value = []
  selected.value = ''
  saving.value = false
  saveError.value = ''
  confirmation.value = ''
  void load()
}, { immediate: true })
</script>

<template>
  <section class="preferences">
    <h2>默认仓库</h2>
    <p :id="description">本轮未指定仓库且没有会话筛选时使用。</p>
    <p v-if="loading" role="status" class="loading-bar"><span class="spinner" aria-hidden="true" />正在读取个人偏好…</p>
    <p v-if="!catalogue" class="subline">当前企业的业务授权无法读取仓库。</p>
    <p v-else-if="!loading && !warehouseError && !warehouses.length" class="subline">当前没有可选仓库。</p>
    <form class="preference-form" @submit.prevent="change()">
      <label :for="field">仓库</label>
      <select :id="field" v-model="selected" :aria-describedby="description" :disabled="busy || !warehouses.length || !!loadError">
        <option value="">请选择仓库</option>
        <option v-if="memory?.value && !warehouses.some(item => item.id === memory?.value)" :value="memory.value" disabled>原仓库当前不可见</option>
        <option v-for="item in warehouses" :key="item.id" :value="item.id">{{ item.name }}</option>
      </select>
      <button type="submit" class="primary" :disabled="!canSave">保存</button>
      <button v-if="memory?.value" type="button" :disabled="!canRemove" @click="change(true)">移除</button>
    </form>
    <p v-if="loadError || warehouseError" role="alert" class="notice notice-danger">
      {{ loadError || warehouseError }}
      <button type="button" :disabled="busy" @click="load">重新读取</button>
    </p>
    <p v-if="saveError" role="alert" class="notice notice-danger">{{ saveError }}</p>
    <p v-if="confirmation" role="status" class="notice notice-success">{{ confirmation }}</p>
  </section>
</template>

<style scoped>
.preferences { max-width: 640px; padding: 20px; border: 1px solid var(--rule); border-radius: 12px; background: var(--surface); }
.preferences > p { margin-top: 8px; }
.preferences .notice { margin-top: 14px; margin-bottom: 0; }
.preference-form { display: flex; align-items: center; flex-wrap: wrap; gap: 10px; margin-top: 16px; }
.preference-form label { color: var(--quiet); font-size: 13px; font-weight: 500; }
.preference-form select { flex: 1 1 11rem; padding-inline: 12px; }
</style>
