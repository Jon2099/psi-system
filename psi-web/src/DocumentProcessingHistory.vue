<script setup lang="ts">
import type { ProcessingEvent } from './receiving'
import { displayLocalTime } from './format'

defineProps<{ events: ProcessingEvent[] }>()

const actions = {
  'purchase.confirm': { title: '确认采购单', role: '采购员' },
  'receipt.create': { title: '保存收货草稿', role: '仓管员' },
  'receipt.post': { title: '收货过账', role: '仓管员' },
} as const

</script>

<template>
  <details class="processing-history">
    <summary>处理记录 <span class="subline">{{ events.length }} 条</span></summary>
    <ol>
      <li v-for="event in events" :key="event.id">
        <div class="processing-action">
          <strong>{{ actions[event.action].title }}</strong>
          <time :datetime="event.occurred_at">{{ displayLocalTime(event.occurred_at, true) }}</time>
        </div>
        <dl>
          <dt>处理人</dt>
          <dd>
            {{ actions[event.action].role }}<template v-if="event.actor_is_self">（我）</template>
          </dd>
        </dl>
      </li>
    </ol>
  </details>
</template>

<style scoped>
.processing-history { margin-top: 16px; border-top: 1px solid var(--rule); padding-top: 8px; }
.processing-history summary .subline { margin-inline-start: 6px; }
ol { list-style: none; padding: 0; margin: 0; }
li { border-top: 1px solid var(--rule); padding: 12px 0; }
.processing-action { display: flex; flex-wrap: wrap; gap: 4px 14px; align-items: baseline; }
time, dt { color: var(--quiet); font-size: 13px; }
dl { margin: 8px 0 0; display: grid; grid-template-columns: max-content minmax(0, 1fr); gap: 6px 12px; }
dt { align-self: baseline; }
dd { margin: 0; align-self: baseline; overflow-wrap: anywhere; }
</style>
