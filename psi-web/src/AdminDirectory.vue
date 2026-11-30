<script setup lang="ts">
import { nextTick, ref, watch } from 'vue'
import { displayLocalTime } from './format'

const props = defineProps<{
  title: string
  scope: string
  listTitle: string
  detailOpen: boolean
  canRead: boolean
  loading: boolean
  error: string
  pageNumber: number
  count?: number
  hasNext: boolean
  readAt?: string
  filtered?: boolean
  locked?: boolean
}>()
const emit = defineEmits<{ previous: [], next: [], refresh: [] }>()
const detail = ref<HTMLElement>()
let trigger: HTMLElement | undefined

watch(() => props.detailOpen, async (open) => {
  if (open) {
    trigger = document.activeElement instanceof HTMLElement ? document.activeElement : undefined
    await nextTick()
    detail.value?.focus()
  }
  else if (trigger?.isConnected) {
    await nextTick()
    trigger?.focus()
  }
})
</script>

<template>
  <section class="admin-directory" :class="{ 'admin-detail-open': detailOpen }">
    <header class="admin-heading">
      <div><h1>{{ title }}</h1><p class="subline">{{ scope }}</p></div>
      <slot name="action" />
    </header>
    <div class="admin-body">
      <section v-if="canRead" class="admin-list" aria-labelledby="admin-list-title">
        <div class="admin-list-heading">
          <h2 id="admin-list-title">{{ listTitle }}</h2>
          <button type="button" :disabled="locked || loading" @click="emit('refresh')">刷新列表</button>
        </div>
        <slot name="filters" />
        <p v-if="loading" class="admin-state" role="status">正在读取{{ listTitle }}…</p>
        <p v-else-if="error" class="admin-state notice-danger" role="alert">{{ error }}</p>
        <p v-else-if="count === 0" class="admin-state" role="status">{{ filtered ? '没有符合筛选条件的记录。' : `${listTitle}暂无记录。` }}</p>
        <slot v-else-if="count" />
        <footer v-if="count !== undefined" class="admin-page">
          <span>第 {{ pageNumber }} 页 · 本页 {{ count }} 条</span>
          <div v-if="pageNumber > 1 || hasNext" class="actions">
            <button type="button" :disabled="locked || pageNumber <= 1" @click="emit('previous')">上一页</button>
            <button type="button" :disabled="locked || !hasNext" @click="emit('next')">下一页</button>
          </div>
          <time v-else-if="readAt" :datetime="readAt">读取于 {{ displayLocalTime(readAt) }}</time>
        </footer>
      </section>
      <div v-else class="admin-list"><slot name="unavailable" /></div>
      <section v-if="detailOpen" ref="detail" class="admin-detail" tabindex="-1" aria-label="记录详情">
        <slot name="detail" />
      </section>
    </div>
  </section>
</template>
