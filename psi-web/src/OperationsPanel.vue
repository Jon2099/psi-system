<script setup lang="ts">
import type { ScopedRead, Write } from './api'
import type { Item, Page, Access } from './types'
import type { Choice, Column, Field, Operation, RecordRow, Resource, Values } from './operations'
import { computed, nextTick, onUnmounted, ref, shallowRef, watch } from 'vue'
import { ApiError, message } from './api'
import { newIdempotencyKey } from './idempotency'
import { rows, text } from './operations'
import CatalogueSelect from './CatalogueSelect.vue'

interface PendingCommand { operation: Operation, path: string, key: string, body: string }
const props = defineProps<{
  resources: Resource[]
  access: Access & { member_id?: string }
  read: ScopedRead
  write: Write
  title: string
}>()
const resources = computed(() => props.resources.filter(item => has(item.capability)))
const resource = shallowRef<Resource>()
const entries = shallowRef<Page<RecordRow>>()
const document = shallowRef<RecordRow>()
const currentId = ref('')
const cursors = ref<(string | undefined)[]>([undefined])
const search = ref('')
const appliedSearch = ref('')
const searchField = ref('')
const appliedField = ref('')
const statusFilter = ref('')
const documentNumber = ref('')
const loading = ref(false)
const saving = ref(false)
const error = ref('')
const status = ref('')
const result = shallowRef<{ label: string, value: string }>()
const operation = shallowRef<Operation>()
const values = ref<Values>({})
const selectedSku = ref<Record<string, Item | undefined>>({})
const options = shallowRef<Record<string, Choice[]>>({})
const loadingOptions = ref<Record<string, boolean>>({})
const pending = shallowRef<PendingCommand>()
const life = new AbortController()
let view = new AbortController()
let form = new AbortController()
let fieldRequests = new Map<string, AbortController>()
const dialog = ref<HTMLDialogElement>()
const dialogTitle = ref<HTMLElement>()
const locked = computed(() => saving.value || !!pending.value || loading.value)
const dictionary: Record<string, string> = {
  draft: '草稿', posted: '已过账', submitted: '待审批', confirmed: '已确认', approved: '已通过',
  cancelled: '已取消', rejected: '已驳回', active: '生效中', completed: '已完成', pending: '待处理',
  resolved: '已处理', closed: '已关闭', pending_approval: '待审批', completed_no_adjustment: '无差异已完成',
  qualified: '合格', quarantined: '隔离', in_transit: '在途', reversed: '已冲销', succeeded: '已成功',
  processing: '处理中', review: '待复核', failed: '失败',
}

function has(capability: string): boolean {
  return props.access.capabilities.includes(capability)
}
function identifier(item: RecordRow, target = resource.value): string {
  return text(item[target?.id ?? 'id'])
}
function eligible(item: Operation, row = document.value): boolean {
  if (item.capability && !has(item.capability)) return false
  if (item.action && !(Array.isArray(row?.allowed_actions) && row.allowed_actions.includes(item.action))) return false
  return !item.visible || !!row && item.visible(row, props.access)
}
function print(column: Column, row: RecordRow): string {
  const value = row[column.key]
  if (column.format) return column.format(value, row)
  if (column.key === 'status' || column.key === 'quality' || column.key === 'progress') return dictionary[text(value)] || '—'
  return text(value) || '—'
}
const availableActions = computed(() => (resource.value?.operations ?? []).filter(item => eligible(item)))
function fields(item?: Operation): Field[] {
  return typeof item?.fields === 'function' ? item.fields(document.value) : item?.fields ?? []
}
const canLeave = (): boolean => !saving.value && (!(operation.value || pending.value) || window.confirm('本次操作尚未保存或结果待确认。确认离开？'))
defineExpose({ canLeave })

async function load(stack = cursors.value): Promise<void> {
  const target = resource.value
  if (!target || !has(target.capability)) return
  view.abort()
  view = new AbortController()
  const signal = AbortSignal.any([view.signal, life.signal])
  loading.value = true
  error.value = ''
  try {
    if (target.search?.fields && !appliedSearch.value) {
      entries.value = undefined
      return
    }
    const page = await props.read<Page<RecordRow>>(target.path, signal, {
      ...target.listQuery,
      ...(statusFilter.value ? { status: statusFilter.value } : {}),
      ...(target.search && appliedSearch.value ? { [appliedField.value || target.search.key]: appliedSearch.value } : {}),
      limit: '20', cursor: stack.at(-1),
    })
    signal.throwIfAborted()
    entries.value = page
    cursors.value = stack
  }
  catch (cause) {
    if (signal.aborted) return
    entries.value = undefined
    if (cause instanceof ApiError && cause.status === 410 && stack.length > 1) return load([undefined])
    error.value = message(cause)
  }
  finally { if (!signal.aborted) loading.value = false }
}

function switchResource(next: Resource): void {
  if (resource.value === next) return
  resource.value = next
  entries.value = undefined
  document.value = undefined
  status.value = ''
  search.value = ''
  appliedSearch.value = ''
  searchField.value = next.search?.key ?? ''
  appliedField.value = searchField.value
  statusFilter.value = ''
  documentNumber.value = ''
  void load([undefined])
}
watch(resources, choices => {
  if (choices.some(item => item === resource.value)) return
  if (choices[0]) switchResource(choices[0])
  else { resource.value = undefined; entries.value = undefined; document.value = undefined }
}, { immediate: true })
watch(() => props.access, () => {
  if (operation.value && !eligible(operation.value)) clearForm()
})

function clearForm(): void {
  form.abort()
  fieldRequests = new Map()
  form = new AbortController()
  operation.value = undefined
  values.value = {}
  pending.value = undefined
  options.value = {}
  loadingOptions.value = {}
  selectedSku.value = {}
}

async function readDocument(id: string): Promise<void> {
  if (!resource.value || !has(resource.value.capability)) return
  view.abort()
  view = new AbortController()
  const signal = AbortSignal.any([life.signal, view.signal])
  loading.value = true
  error.value = ''
  document.value = undefined
  currentId.value = id
  try {
    const reply = await props.read<RecordRow>(`${resource.value.path}/${id}`, signal)
    signal.throwIfAborted()
    const row = { ...reply, id: reply.id ?? id }
    const current = resource.value.enrich ? await resource.value.enrich(row, props.read, signal) : row
    signal.throwIfAborted()
    document.value = current
  }
  catch (cause) { if (!signal.aborted) error.value = message(cause) }
  finally { if (!signal.aborted) loading.value = false }
}

function open(id: string): void {
  if (!id || locked.value) return
  clearForm()
  status.value = ''
  result.value = undefined
  dialog.value?.showModal()
  void nextTick(() => dialogTitle.value?.focus())
  void readDocument(id)
}

function openByNumber(): void {
  const id = documentNumber.value.trim()
  if (!/^[a-f\d]{8}(?:-[a-f\d]{4}){3}-[a-f\d]{12}$/iu.test(id)) {
    error.value = '请输入完整的记录编号。'
    return
  }
  open(id)
}

function close(): void {
  if (!canLeave()) return
  view.abort()
  loading.value = false
  clearForm()
  dialog.value?.close()
  document.value = undefined
  currentId.value = ''
  status.value = ''
  result.value = undefined
  void load()
}

function context(signal: AbortSignal) {
  return { row: document.value, values: values.value, options: options.value, access: props.access, read: props.read, signal }
}
async function fetchOptions(field: Field): Promise<void> {
  if (!field.choices || Array.isArray(field.choices)) return
  fieldRequests.get(field.key)?.abort()
  const request = new AbortController()
  fieldRequests.set(field.key, request)
  const signal = AbortSignal.any([life.signal, form.signal, request.signal])
  options.value = { ...options.value, [field.key]: [] }
  loadingOptions.value[field.key] = true
  try {
    const choices = await field.choices(context(signal))
    signal.throwIfAborted()
    options.value = { ...options.value, [field.key]: choices }
  }
  catch (cause) { if (!signal.aborted) error.value = message(cause) }
  finally { if (!signal.aborted) loadingOptions.value[field.key] = false }
}

function start(item: Operation, create = false): void {
  if (locked.value || !eligible(item)) return
  clearForm()
  if (create) {
    document.value = undefined
    currentId.value = ''
    dialog.value?.showModal()
  }
  error.value = ''
  status.value = ''
  result.value = undefined
  values.value = Object.fromEntries(fields(item).map(field =>
    [field.key, typeof field.default === 'function' ? field.default(document.value) : field.default ?? '']))
  operation.value = item
  for (const field of fields(item)) void fetchOptions(field)
}

function changeValue(field: Field, value: string): void {
  values.value[field.key] = value
  for (const next of fields(operation.value)) {
    if (!next.depends?.includes(field.key)) continue
    values.value[next.key] = ''
    void fetchOptions(next)
  }
}

function submit(): void {
  const item = operation.value
  if (!item || locked.value || !eligible(item) || Object.values(loadingOptions.value).some(Boolean)) return
  for (const field of fields(item)) {
    if ((!field.visible || field.visible(values.value)) && field.required !== false && !values.value[field.key]?.trim()) {
      error.value = `请填写${field.label}。`
      return
    }
  }
  try {
    const { path, body } = item.request(context(form.signal))
    pending.value = { operation: item, path, key: newIdempotencyKey(), body: JSON.stringify(body) }
    void send()
  }
  catch (cause) { error.value = cause instanceof Error ? cause.message : '请核对办理内容。' }
}

async function send(): Promise<void> {
  const command = pending.value
  if (!command || saving.value || !eligible(command.operation)) return
  saving.value = true
  error.value = ''
  try {
    const reply = await props.write<RecordRow>(command.path, command.key, command.body, life.signal, command.operation.method)
    life.signal.throwIfAborted()
    const target = currentId.value || identifier(reply) || text(reply.id)
    clearForm()
    status.value = `${command.operation.title}已提交。`
    const reveal = command.operation.reveal
    if (reveal && text(reply[reveal.key])) result.value = { label: reveal.label, value: text(reply[reveal.key]) }
    if (reply.code === 'TICKET_ALREADY_ISSUED') status.value = '票据已签发。原票据仅在首次提交成功时显示。'
    if (target && resource.value) await readDocument(target)
  }
  catch (cause) {
    if (life.signal.aborted) return
    if (cause instanceof ApiError && cause.status < 500 && cause.status !== 429) {
      pending.value = undefined
      if (currentId.value && [403, 404, 409].includes(cause.status)) await readDocument(currentId.value)
      error.value = message(cause)
    } else error.value = '提交结果待确认，请重试原提交。'
  }
  finally { saving.value = false }
}
onUnmounted(() => life.abort())
</script>

<template>
  <section class="operations">
    <h1>{{ title }}</h1>
    <nav v-if="resources.length > 1" class="actions operation-tabs" :aria-label="title">
      <button v-for="item in resources" :key="item.path" type="button" :aria-current="item === resource ? 'page' : undefined"
        @click="switchResource(item)">{{ item.title }}</button>
    </nav>
    <template v-if="resource">
      <div class="title-row operation-heading">
        <h2>{{ resource.title }}</h2>
        <div class="actions">
          <button v-if="resource.create && eligible(resource.create)" class="primary" type="button" :disabled="locked"
            @click="start(resource.create, true)">{{ resource.create.title }}</button>
          <button type="button" :disabled="locked" @click="load()">刷新</button>
        </div>
      </div>
      <p v-if="error && !dialog?.open" class="notice notice-danger" role="alert">{{ error }}</p>
      <form v-if="resource.search" class="filters" @submit.prevent="appliedField = searchField; appliedSearch = search.trim(); load([undefined])">
        <label v-if="resource.search.fields">核销来源<select v-model="searchField">
          <option v-for="choice in resource.search.fields" :key="choice.value" :value="choice.value">{{ choice.label }}</option>
        </select></label>
        <label>{{ resource.search.label }}<input v-model="search" type="search" :required="!!resource.search.fields"></label>
        <button type="submit">查找</button>
      </form>
      <div v-if="resource.statusFilter?.capability.some(has)" class="filters">
        <label>凭证状态<select v-model="statusFilter" :disabled="locked" @change="load([undefined])">
          <option value="">已过账</option>
          <option v-for="choice in resource.statusFilter.choices" :key="choice.value" :value="choice.value">{{ choice.label }}</option>
        </select></label>
      </div>
      <form v-if="resource.lookupLabel" class="filters" @submit.prevent="openByNumber">
        <label>{{ resource.lookupLabel }}<input v-model="documentNumber" type="search" required></label>
        <button type="submit" :disabled="locked">按编号打开</button>
      </form>
      <div class="grid-frame">
        <div class="table-scroll" :aria-label="resource.title" role="region" tabindex="0">
          <table>
            <thead><tr><th v-for="column in resource.columns" :key="column.key" scope="col">{{ column.label }}</th>
              <th scope="col"><span class="visually-hidden">操作</span></th></tr></thead>
            <tbody><tr v-for="entry in entries?.items" :key="identifier(entry)">
              <td v-for="column in resource.columns" :key="column.key">{{ print(column, entry) }}</td>
              <td><button type="button" class="text-button" :disabled="locked" @click="open(identifier(entry))">查看详情</button></td>
            </tr></tbody>
          </table>
        </div>
        <p v-if="loading || !entries?.items.length" role="status" class="empty">
          {{ loading ? '正在读取…' : resource.search?.fields && !appliedSearch ? '请输入往来项或凭证编号查看对应的核销记录。' : '暂无记录。' }}
        </p>
        <footer v-if="entries" class="table-footer actions">
          <span>第 {{ cursors.length }} 页</span>
          <div class="actions">
            <button type="button" :disabled="locked || cursors.length < 2" @click="load(cursors.slice(0, -1))">上一页</button>
            <button type="button" :disabled="locked || !entries.next_cursor" @click="load([...cursors, entries.next_cursor ?? undefined])">下一页</button>
          </div>
        </footer>
      </div>
    </template>
    <dialog ref="dialog" class="operations-dialog" aria-labelledby="business-operation-title" @cancel.prevent="close">
      <header>
        <h2 id="business-operation-title" ref="dialogTitle" tabindex="-1">{{ operation?.title || resource?.title }}
          <span v-if="document">{{ text(document[resource?.label ?? 'doc_no']) }}</span>
        </h2>
        <button type="button" :disabled="saving" @click="close">关闭</button>
      </header>
      <div class="operations-body">
        <p v-if="loading" class="subline" role="status">正在读取…</p>
        <template v-if="document && resource">
          <dl class="permissions">
            <template v-for="column in resource.detail ?? resource.columns" :key="column.key">
              <dt>{{ column.label }}</dt><dd>{{ print(column, document) }}</dd>
            </template>
          </dl>
          <section v-for="group in (resource.lines ?? []).filter(item => rows(document?.[item.key]).length)" :key="group.key" class="operation-panel">
            <h3>{{ group.title }}</h3>
            <div class="table-scroll" role="region" :aria-label="group.title" tabindex="0">
              <table>
                <thead><tr><th v-for="column in group.columns" :key="column.key">{{ column.label }}</th></tr></thead>
                <tbody><tr v-for="(item, index) in rows(document[group.key])" :key="index">
                  <td v-for="column in group.columns" :key="column.key">{{ print(column, item) }}</td>
                </tr></tbody>
              </table>
            </div>
          </section>
          <div v-if="!operation" class="actions detail-actions">
            <button v-for="item in availableActions" :key="item.title" type="button" :disabled="locked" @click="start(item)">{{ item.title }}</button>
          </div>
        </template>
        <form v-if="operation" class="operation-panel" @submit.prevent="submit">
          <fieldset class="receipt-fields" :disabled="locked">
            <div class="form-grid">
              <template v-for="field in fields(operation)" :key="field.key">
                <template v-if="!field.visible || field.visible(values)">
                  <CatalogueSelect v-if="field.type === 'sku'" :model-value="selectedSku[field.key]"
                    :label="field.label" resource="skus" :read="read" :locked="locked" @update:model-value="item => {
                      selectedSku[field.key] = item
                      changeValue(field, item?.id ?? '')
                    }" />
                  <label v-else class="form-label">
                    {{ field.label }}
                    <select v-if="field.type === 'select'" :value="values[field.key]" :required="field.required !== false"
                      :disabled="loadingOptions[field.key]" @change="changeValue(field, ($event.target as HTMLSelectElement).value)">
                      <option value="">{{ loadingOptions[field.key] ? '正在读取…' : '请选择' }}</option>
                      <option v-for="choice in Array.isArray(field.choices) ? field.choices : options[field.key]" :key="choice.value" :value="choice.value">
                        {{ choice.label }}
                      </option>
                    </select>
                    <textarea v-else-if="field.type === 'textarea'" v-model="values[field.key]" :required="field.required !== false" rows="2" maxlength="500" />
                    <input v-else v-model="values[field.key]" :type="field.type === 'decimal' ? 'text' : field.type ?? 'text'"
                      @change="changeValue(field, ($event.target as HTMLInputElement).value)"
                      :inputmode="field.type === 'decimal' ? 'decimal' : undefined" :required="field.required !== false">
                  </label>
                </template>
              </template>
            </div>
            <div class="operation-actions">
              <button v-if="document" type="button" @click="clearForm">返回</button>
              <button type="submit" class="primary">{{ operation.title.startsWith('确认') ? operation.title : `确认${operation.title}` }}</button>
            </div>
          </fieldset>
        </form>
        <p v-if="status" class="notice notice-success" role="status">{{ status }}</p>
        <label v-if="result" class="form-label">{{ result.label }}
          <input :value="result.value" readonly autocomplete="off" spellcheck="false">
        </label>
        <p v-if="error" class="notice notice-danger" role="alert">{{ error }}</p>
        <button v-if="pending && !saving" type="button" @click="send">重试原提交</button>
      </div>
    </dialog>
  </section>
</template>

<style scoped>
.operation-tabs, .detail-actions { flex-wrap: wrap; margin-block: 12px; }
.operation-tabs [aria-current="page"] { color: var(--accent); background: var(--accent-soft); border-color: var(--accent); }
.operation-heading { margin-block: 16px 10px; }
.operations-dialog { width: 100%; height: 100dvh; max-width: none; max-height: none; inset: 0; padding: 0; margin: 0; border: 0; background: var(--surface); color: var(--ink); }
.operations-dialog[open] { display: flex; flex-direction: column; }
.operations-dialog header { display: flex; justify-content: space-between; align-items: center; gap: 12px; padding: 12px 24px; border-block-end: 1px solid var(--rule); }
.operations-dialog header h2 { overflow-wrap: anywhere; }
.operations-body { padding: 12px clamp(12px, 3vw, 40px) 24px; min-height: 0; overflow: auto; overscroll-behavior: contain; }
.operations-body > * { max-inline-size: 1440px; margin-inline: auto; }
</style>
