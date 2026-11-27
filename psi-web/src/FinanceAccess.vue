<script setup lang="ts">
import type { Access } from './types'
import { onMounted, onUnmounted, ref, shallowRef } from 'vue'
import { message } from './api'

const props = defineProps<{ read: <T>(path: string, signal: AbortSignal) => Promise<T> }>()
const read = props.read
const data = shallowRef<Access>()
const loading = ref(true)
const error = ref('')
let request = new AbortController()
const roles: Record<string, string> = {
  cashier: '出纳', approver: '审批', allocator: '核销', viewer: '只读', reconciler: '对账', admin: '财务管理员',
}

async function load(): Promise<void> {
  request.abort()
  request = new AbortController()
  const signal = request.signal
  data.value = undefined
  error.value = ''
  loading.value = true
  try {
    data.value = await read<Access>('me/access', signal)
  }
  catch (cause) {
    if (!signal.aborted) error.value = message(cause)
  }
  finally {
    if (!signal.aborted) loading.value = false
  }
}

function foreground(): void {
  if (!document.hidden) void load()
}

onMounted(() => {
  void load()
  document.addEventListener('visibilitychange', foreground)
})
onUnmounted(() => {
  request.abort()
  document.removeEventListener('visibilitychange', foreground)
})
</script>

<template>
  <section class="inventory">
    <div class="title-row"><h1>财务权限</h1><button type="button" :disabled="loading" @click="load">刷新权限</button></div>
    <p v-if="loading || error" role="status" class="subline">{{ loading ? '正在读取财务岗位…' : error }}</p>
    <dl v-if="data" class="permissions">
      <dt>当前岗位</dt><dd>{{ data.roles.map(role => roles[role] || role).join('、') || '无' }}</dd>
      <dt>当前权限</dt><dd>{{ data.capabilities.length ? data.capabilities.join('、') : '无' }}</dd>
    </dl>
  </section>
</template>
