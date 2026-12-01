<script setup lang="ts">
import type { AgentApi, ConditionSource, Context, PaymentStatement, Conversation, Evidence, EvidencePage, FailedInput, Page, QueryCondition, Run, Turn, Window } from './agent-api'
import type { AgentSubmission } from './agent-submissions'
import type { ScopedRead } from './api'
import type { Item } from './types'
import { computed, nextTick, onDeactivated, onMounted, onUnmounted, reactive, ref, shallowRef, useId, watch } from 'vue'
import { active, agentError, runError } from './agent-api'
import { consumeEvents } from './agent-events'
import { allPages, ApiError } from './api'
import { agentPreferencesPath, agentScopes, servicePaths } from './config'
import { displayFactValue, displayLocalTime, displayReportText, displayTime, quantity, stockDocuments, yuan } from './format'
import { navigate } from './navigation'
import AgentPreferences from './AgentPreferences.vue'
import CatalogueSelect from './CatalogueSelect.vue'

const props = defineProps<{
  api?: AgentApi
  organization: string
  orgId: string
  panelMode?: 'side' | 'modal' | 'inline' | 'page'
  historyMode?: boolean
  preferencesPage?: boolean
  navigationRevision?: number
  pending?: boolean
  authorizationNotice?: string
  context?: Context
  contextLabel?: string
  catalogue?: ScopedRead
  canOpenPurchasePayment?: boolean
}>()
const emit = defineEmits<{
  authorize: [], close: [], openRecord: [href: string],
  conversationChanged: [id: string],
  openPurchasePayment: [order: string], showPreferences: [], showConversation: [],
}>()
const heading = useId()
const titleElement = ref<HTMLElement>()
const composer = useId()
const submissionMessage = useId()
const evidenceHeadingId = useId()
const resultBodyId = useId()
const filterHeadingId = useId()
const filterDialogId = useId()
const preferencesHeadingId = useId()
const warehouseNoticeId = useId()
const merchantHintId = useId()
const statementScopeHintId = useId()
const draftInput = ref<HTMLTextAreaElement>()
const latest = ref<HTMLElement>()
const evidenceHeading = ref<HTMLElement>()
const evidenceList = ref<HTMLOListElement>()
const threadElement = ref<HTMLElement>()
const resultDialog = ref<HTMLDialogElement>()
const resultScroll = ref<HTMLElement>()
const filterDialog = ref<HTMLDialogElement>()
const filterButton = ref<HTMLButtonElement>()
const filterOpen = ref(false)
const historyDialog = ref<HTMLDialogElement>()
const historyOpen = ref(false)
const preferencesDialog = ref<HTMLDialogElement>()
const preferencesOpen = ref(false)
const dialogBounds = shallowRef<Record<string, string>>({})
let dialogResize: ResizeObserver | undefined
const messageElement = ref<HTMLElement>()
const conversations = shallowRef<Conversation[]>([])
const conversation = ref('')
const directoryCursor = ref('')
const directoryReady = ref(false)
const directoryError = ref('')
const messageCursor = ref('')
const turns = shallowRef<Turn[]>([])
const announcement = ref('')
const stage = shallowRef<Record<string, string>>({})
const draft = ref('')
const includeContext = ref(true)
const selection = shallowRef<{ text: string, run: string, context?: Context }>()
const resumeFrom = shallowRef<{ run: string, turn: number, text: string }>()
watch(draft, value => {
  if (resumeFrom.value && value.trim() !== resumeFrom.value.text) resumeFrom.value = undefined
})
const retryQuery = shallowRef<{ input: FailedInput, text: string, turn: number }>()
const retryProducts = shallowRef<Item[]>([])
const checkingRetryProducts = ref(false)
const startNewTask = ref(false)
const startsTaskByText = computed(() => /^(?:请\s*)?(?:另查|(?:换个问题|另起查询|新问题)(?=$|[\s。，,：:]))/u.test(draft.value.trim()))
const startsTask = computed(() => startNewTask.value || startsTaskByText.value)
const banner = ref('')
const submissionProblem = ref('')
const historyError = ref('')
const sending = ref(false)
const submissionWaiting = ref(false)
let submissionTimer: ReturnType<typeof setTimeout> | undefined
const historyLoading = ref<'refresh' | 'append'>()
const opening = computed(() => historyLoading.value !== undefined)
const creating = ref(false)
const allowStatements = agentScopes.split(/\s+/).includes('payment.differences.read')
const useStatement = ref(false)
const merchantRef = ref('')
const statementDate = ref('')
const statementKind = ref<PaymentStatement['report_kind']>('trade')
const statementScope = ref('')
const statementScopeHints: Record<PaymentStatement['report_kind'], string> = {
  trade: '填写签约配置中交易账单的交易范围代码。',
  fund_flow: '填写签约配置中资金流水账单的账户或资金范围代码。',
  settlement: '填写签约配置中清算账单的清算范围或文件类型代码。',
}
const selectedStatement = computed<PaymentStatement | undefined>(() => {
  if (!useStatement.value || !merchantRef.value.trim() || !statementDate.value || !statementScope.value.trim()) return
  return {
    merchant_ref: merchantRef.value.trim(),
    statement_date: statementDate.value,
    report_kind: statementKind.value,
    report_scope: statementScope.value.trim(),
  }
})
const allWarehouses = '__visible_warehouses__'
const warehouse = ref('')
const warehouseInput = ref<HTMLSelectElement>()
const product = shallowRef<Item>()
const clearProduct = ref(false)
const warehouses = shallowRef<Item[]>([])
const checkingWarehouses = ref(false)
const warehouseDirectoryError = ref(false)
const chosenWarehouse = computed(() => !!warehouse.value && warehouse.value !== allWarehouses)
const warehouseUnavailable = computed(() => chosenWarehouse.value
  && !checkingWarehouses.value && !warehouses.value.some(item => item.id === warehouse.value))
const retryWarehouses = computed(() => retryQuery.value?.input.context.warehouse_ids ?? [])
const retryProductIds = computed(() => retryQuery.value?.input.context.sku_ids ?? [])
const retryWarehouseUnavailable = computed(() => !warehouse.value && !checkingWarehouses.value
  && retryWarehouses.value.some(id => !warehouses.value.some(item => item.id === id)))
const retryProductUnavailable = computed(() => !product.value && !clearProduct.value && !checkingRetryProducts.value
  && retryProductIds.value.length !== retryProducts.value.length)
const retryScopePending = computed(() => (retryWarehouses.value.length > 0 && checkingWarehouses.value)
  || (retryProductIds.value.length > 0 && checkingRetryProducts.value))
const showFilterSource = computed(() => !!props.contextLabel && !retryQuery.value && !resumeFrom.value)
const filterSource = computed(() => showFilterSource.value && includeContext.value ? props.context : undefined)
const hasQueryFilters = computed(() => !!props.catalogue || allowStatements || showFilterSource.value)
const sourceWarehouseLabel = computed(() => {
  const ids = filterSource.value?.warehouse_ids
  return ids?.length ? ids.map(id => warehouseNames.value.get(id) ?? '引用仓库').join('、') : ''
})
const warehouseDefaultLabel = computed(() => {
  if (sourceWarehouseLabel.value) return `沿用来源（${sourceWarehouseLabel.value}）`
  if (retryWarehouses.value.length) return '沿用原选仓库'
  if (startsTask.value) return '使用个人偏好'
  if (resumeFrom.value) return '沿用历史查询'
  return '沿用会话或个人偏好'
})
const filterSummary = computed(() => {
  const labels: string[] = []
  const source = filterSource.value
  if (source?.reference && !source.sku_ids?.length && props.contextLabel) labels.push(props.contextLabel)
  if (warehouse.value === allWarehouses) labels.push('全部可见仓库')
  else if (warehouse.value) labels.push(warehouseNames.value.get(warehouse.value) ?? '原选仓库')
  else if (retryWarehouses.value.length) labels.push(`沿用 ${retryWarehouses.value.length} 个仓库`)
  else if (sourceWarehouseLabel.value) labels.push(sourceWarehouseLabel.value)
  if (clearProduct.value) labels.push('全部商品')
  else if (product.value) labels.push(product.value.name)
  else if (retryProductIds.value.length) labels.push(retryProducts.value.map(item => item.name).join('、') || '沿用原选商品')
  else if (source?.sku_ids?.length && props.contextLabel) labels.push(props.contextLabel)
  if (useStatement.value) labels.push(selectedStatement.value ? `渠道账单 ${selectedStatement.value.statement_date}` : '渠道账单待补全')
  return labels.join(' · ')
})
const evidence = shallowRef<{ run: string, item: Evidence, page?: EvidencePage }>()
const selectedResult = ref('')
let evidenceTrigger: HTMLButtonElement | undefined
let resultTrigger: HTMLButtonElement | undefined
const evidenceError = ref('')
const readingEvidence = ref(false)
let lifetime = new AbortController()
let dialogue = new AbortController()
let evidenceRequest = new AbortController()
let warehouseRequest = new AbortController()
let retryProductRequest = new AbortController()
let historyVersion = 0
let oldestLoadedTurn: number | undefined
interface RunProgress {
  cursor: string
  pollDetails: boolean
  terminalEvent: boolean
  retryStreamAt: number
}
const progressTimeoutMs = 75_000
const progressFailureLimit = 5
const streams = new Map<string, AbortController>()
const pausedProgress = reactive(new Map<string, RunProgress>())
const cancellations = reactive(new Map<string, 'pending' | 'cancelled'>())
const pendingSubmission = shallowRef<AgentSubmission>()
const canSend = computed(() => !!draft.value.trim() && !busy.value && !submissionWaiting.value
  && !(chosenWarehouse.value && checkingWarehouses.value) && !warehouseUnavailable.value
  && !retryScopePending.value && !retryWarehouseUnavailable.value && !retryProductUnavailable.value
  && (!useStatement.value || !!selectedStatement.value))
const busy = computed(() => sending.value || opening.value || creating.value)
const currentClarification = computed(() => {
  const last = turns.value.filter(turn => turn.status !== 'failed' && turn.status !== 'cancelled').at(-1)
  return last?.status === 'clarification' ? last : undefined
})

const suggestions = ['上周库存和损耗是多少？', '查看未核销的应付款', '我的账号状态如何？']
const sourceNames: Record<string, string> = {
  'psi-server': '进销存', 'finance-server': '财务', 'account-server': '账号', 'payment-server': '支付渠道',
}
const conditionNames: Record<QueryCondition, string> = {
  intent: '查询指标', window: '统计期', comparison: '对照期', warehouse: '仓库',
  product: '商品', grouping: '分组方式', ranking: '排行方式', reference: '查询对象', payment_statement: '渠道账单',
}
const conditionSourceNames: Record<ConditionSource, string> = {
  message: '本轮指定', inherited: '沿用历史查询', preference: '个人偏好', default: '系统默认', model: '模型识别',
}
const statusText = { queued: '正在排队', running: '正在核对', completed: '已完成', clarification: '需要确认', failed: '查询失败', cancelled: '已停止' }
const detailLabels: Record<string, string> = {
  doc_no: '单据编号', doc_kind: '单据类型', posted_at: '过账时间', warehouse_id: '仓库',
  base_unit: '单位', delta_qty: '数量变化', delta_value_minor: '货值变化（元）',
  internal_no: '批次编号', loss_reason_code: '报损原因', quality: '库存状态',
  doc_line_id: '单据行引用', original_line_id: '原单行引用',
  item_id: '往来行', posting_id: '过账凭证', line_id: '源单行', allocation_id: '核销记录',
  partner_name: '往来单位', partner_id: '往来单位编号', original_item_id: '原往来行',
  settlement_id: '付款凭证', reverses_allocation_id: '原核销记录', entry_type: '凭证类型',
  original_minor: '原额（元）', applied_minor: '已核销（元）', unapplied_minor: '未核销（元）',
  amount_minor: '金额（元）', item_count: '往来笔数', source: '资金来源', direction: '方向', status: '状态',
  debit: '借方依据', credit: '贷方依据',
}
const financeValues: Record<string, string> = {
  bank: '银行', cash: '现金', payment: '渠道', reversal: '冲销',
  forward: '核销', reverse: '反核销', out: '付款', in: '收款',
  receipt: '收货应付', purchase_return: '退货贷项', posted: '已入账', reversed: '已冲销',
  shipment: '销售应收', sales_return: '销售退货贷项', debit: '借方', credit: '贷方',
}
const stockQualities: Record<string, string> = { pending: '待检', qualified: '合格', quarantined: '隔离' }
const moneyFields = new Set(['delta_value_minor', 'original_minor', 'applied_minor', 'unapplied_minor', 'amount_minor'])
const evidenceNames: Record<string, string> = {
  inventory_period_summary: '库存统计快照', inventory_evidence_page: '报损单明细',
  inventory_loss_ranking: '批次排行依据', lot_trace: '批次追溯', order_fulfillment: '订单履约',
  finance_open_items: '往来账款', finance_allocation_trace: '核销记录', finance_settlement_evidence: '资金凭证',
  finance_instruction_status: '财务资金指令', finance_differences: '财务对账差异',
  account_self_status: '本人账号状态', account_subject_status: '账号状态', payment_operation_status: '渠道执行状态',
  payment_refund_summary: '渠道退款汇总', payment_statement_differences: '渠道账单差异',
}

function evidenceBySource(entries: Evidence[]): Map<string, Evidence[]> {
  const groups = new Map<string, Evidence[]>()
  for (const item of entries) {
    const group = groups.get(item.source)
    if (group) group.push(item)
    else groups.set(item.source, [item])
  }
  return groups
}

function evidenceLabel(item: Evidence, entries: Evidence[]): string {
  if (item.display_label) return item.display_label
  const label = evidenceNames[item.tool || ''] || sourceNames[item.source] || item.source
  if (item.source !== 'finance-server' || !item.views.includes('detail')) return label
  const related = entries.filter(entry => entry.source === item.source && entry.tool === item.tool && entry.views.includes('detail'))
  return related.length > 1 ? `${label} ${related.findIndex(entry => entry.evidence_id === item.evidence_id) + 1}` : label
}

function factLabel(label: string, id: string, entries: Evidence[]): string {
  const source = entries.find(item => item.evidence_id === id)?.display_label
  return source ? `${source} · ${label}` : label
}

const evidenceMetrics = ['delta_qty', 'delta_value_minor', 'original_minor', 'applied_minor', 'unapplied_minor', 'amount_minor']
const evidenceReferences = new Set(['doc_line_id', 'original_line_id', 'item_id', 'posting_id', 'line_id', 'allocation_id',
  'partner_id', 'original_item_id',
  'settlement_id', 'reverses_allocation_id', 'debit', 'credit'])
const evidenceCards = computed(() => (evidence.value?.page?.items ?? []).flatMap((row, index) => {
  const available = Object.keys(detailLabels).filter(key => row[key] !== undefined && row[key] !== null && row[key] !== '')
  const href = rowRecord(row)
  if (!available.length && !href) return []
  const titleKey = ['doc_no', 'doc_kind', 'entry_type'].find(key => available.includes(key))
  const title = titleKey ? cell(titleKey, row[titleKey])
    : row.allocation_id ? '核销记录' : row.settlement_id ? '收付款凭证' : row.item_id ? '往来明细' : '证据明细'
  const fields = available.filter(key => key !== titleKey && !(key === 'base_unit' && available.includes('delta_qty')))
  const format = (key: string) => ({ key, label: detailLabels[key], value: cell(key, row[key]) })
  const metrics = evidenceMetrics.filter(key => fields.includes(key)).map((key) => {
    const metric = format(key)
    if (key !== 'delta_qty') return metric
    const amount = /^-?\d+(?:\.\d+)?$/.test(metric.value) ? quantity(metric.value) : metric.value
    return { ...metric, value: typeof row.base_unit === 'string' && row.base_unit ? `${amount} ${row.base_unit}` : amount }
  })
  return [{
    index, title, href, metrics,
    fields: fields.filter(key => !evidenceMetrics.includes(key) && !evidenceReferences.has(key)).map(format),
    references: fields.filter(key => evidenceReferences.has(key)).map(format),
  }]
}))
const evidenceTitle = computed(() => {
  const current = evidence.value
  if (!current) return ''
  const { item, run } = current
  if (item.tool === 'inventory_evidence_page') return '报损单明细'
  if (item.display_label) return `${item.display_label} · 明细`
  if (item.source === 'finance-server' && item.tool && Object.hasOwn(evidenceNames, item.tool)) {
    const entries = turns.value.find(turn => turn.run_id === run)?.answer?.evidence ?? []
    return `${evidenceLabel(item, entries)} · 明细`
  }
  return `${sourceNames[item.source] ?? item.source}${item.source === 'finance-server' ? '证据明细' : '快照明细'}`
})
function longResult(answer: NonNullable<Turn['answer']>): boolean {
  const maxInlineItems = 6
  return Math.max(answer.facts.length, answer.evidence.length, answer.missing.length,
    answer.candidates?.length ?? 0, answer.history_choices?.length ?? 0, answer.time_choices?.length ?? 0,
    answer.text.trim().split('\n').length) > maxInlineItems
}
const visibleResult = computed(() => turns.value.find(turn =>
  turn.run_id === selectedResult.value && turn.answer && longResult(turn.answer),
))
const resultOpen = computed(() => !!visibleResult.value || !!evidence.value)
const warehouseNames = computed(() => new Map(warehouses.value.map(item => [item.id, item.name])))
function evidenceWarehouseScope(item: Evidence): string {
  const names = item.warehouse_ids?.map(id =>
    item.warehouse_labels?.find(label => label.id === id)?.name || warehouseNames.value.get(id) || id) || []
  const prefix = item.group_by === 'warehouse' ? '仓库分项'
    : item.warehouse_scope === 'enterprise' ? '企业全仓'
      : names.length === 1 ? '仓库' : '可见仓合计'
  return `${prefix} ${names.join('、')}`
}

function interval(window: Window): string {
  const start = displayTime(window.start_inclusive, window.timezone, true, false)
  const end = displayTime(window.end_exclusive, window.timezone, true, false)
  return `${start} 至 ${end}（截止不含）`
}

function cutoffLabel(cutoff: NonNullable<Evidence['cutoff']>): string {
  return `${displayTime(cutoff.end_exclusive, cutoff.timezone, true, false)}（截止不含）`
}

function cell(key: string, value: unknown): string {
  if ((key === 'debit' || key === 'credit') && value && typeof value === 'object') {
    const side = value as { kind?: string, id?: string }
    if (side.id) return `${side.kind === 'settlement' ? '资金凭证' : '往来行'} ${side.id}`
  }
  if (typeof value !== 'string' && typeof value !== 'number' && typeof value !== 'boolean') return '—'
  if (key === 'posted_at' && typeof value === 'string') return displayLocalTime(value, true)
  if (key === 'warehouse_id' && typeof value === 'string') return warehouseNames.value.get(value) || value
  if (moneyFields.has(key)) {
    return yuan(typeof value === 'string' || typeof value === 'number' && Number.isSafeInteger(value) ? String(value) : undefined)
  }
  if (typeof value === 'string') {
    if (key === 'doc_kind') {
      if (value === 'reversal' && evidence.value?.item.tool === 'inventory_evidence_page') return '报损冲销'
      if (Object.hasOwn(stockDocuments, value)) return stockDocuments[value]
    }
    if (key === 'quality' && Object.hasOwn(stockQualities, value)) return stockQualities[value]
    if (evidence.value?.item.source === 'finance-server') {
      if (key === 'direction' && (value === 'debit' || value === 'credit')) return value === 'debit' ? '借方' : '贷方'
      if (Object.hasOwn(financeValues, value)) return financeValues[value]
    }
  }
  return String(value)
}

function hasConversationRoute(): boolean {
  return location.pathname === '/agent' || location.pathname === agentPreferencesPath
}

function updateConversationUrl(id: string, mode: 'push' | 'replace' = 'replace'): void {
  if (props.panelMode || props.historyMode) return
  emit('conversationChanged', id)
  if (!hasConversationRoute()) return
  const url = new URL(location.href)
  if (id) url.searchParams.set('conversation', id)
  else url.searchParams.delete('conversation')
  navigate(url, mode)
}

function alignDialogs(): void {
  const bounds = threadElement.value?.getBoundingClientRect()
  if (!bounds) return
  const position: Record<string, string> = {
    '--dialog-width': `${bounds.width}px`,
    '--dialog-center': `${bounds.left + bounds.width / 2}px`,
  }
  const anchor = filterOpen.value && filterButton.value?.getBoundingClientRect()
  if (anchor) {
    const gap = 6
    const viewportHeight = document.documentElement.clientHeight
    const above = Math.max(0, Math.min(viewportHeight, anchor.top - gap))
    const below = Math.max(0, Math.min(viewportHeight, viewportHeight - anchor.bottom - gap))
    const placeAbove = above >= below
    position['--filter-top'] = placeAbove ? 'auto' : `${viewportHeight - below}px`
    position['--filter-bottom'] = placeAbove ? `${viewportHeight - above}px` : 'auto'
    position['--filter-height'] = `${Math.max(0, (placeAbove ? above : below) - 8)}px`
  }
  dialogBounds.value = position
}

function closeResult(restoreFocus = true): void {
  const trigger = resultTrigger
  resultTrigger = undefined
  selectedResult.value = ''
  closeEvidence()
  if (resultDialog.value?.open) resultDialog.value.close()
  if (restoreFocus) void nextTick(() => (trigger?.isConnected ? trigger : draftInput.value)?.focus({ preventScroll: true }))
}

function openResult(run: string, event: MouseEvent): void {
  resultTrigger = event.currentTarget as HTMLButtonElement
  selectedResult.value = run
}

watch(resultOpen, (open) => {
  const dialog = resultDialog.value
  if (!dialog) return
  if (open && !dialog.open) {
    alignDialogs()
    dialog.showModal()
    resultScroll.value?.scrollTo({ top: 0 })
    evidenceHeading.value?.focus({ preventScroll: true })
  } else if (!open && dialog.open) closeResult()
}, { flush: 'post' })

function openFilters(): void {
  const dialog = filterDialog.value
  if (!dialog || dialog.open) return
  filterButton.value?.scrollIntoView({ block: 'nearest', behavior: 'instant' })
  filterOpen.value = true
  alignDialogs()
  dialog.showModal()
}

function closeFilters(): void {
  filterOpen.value = false
  if (filterDialog.value?.open) filterDialog.value.close()
}

watch(filterOpen, (open, _, onCleanup) => {
  if (!open) return
  window.addEventListener('scroll', alignDialogs, true)
  onCleanup(() => window.removeEventListener('scroll', alignDialogs, true))
})

function openHistory(): void {
  if (!historyDialog.value || historyDialog.value.open) return
  historyOpen.value = true
  historyDialog.value.showModal()
}

function closeHistory(refresh = true): void {
  const dialog = historyDialog.value
  if (!dialog?.open) return
  historyOpen.value = false
  dialog.close()
  if (refresh) void loadTurns()
}

function openPreferences(): void {
  const dialog = preferencesDialog.value
  if (!dialog || dialog.open) return
  preferencesOpen.value = true
  dialog.showModal()
}

function closePreferences(): void {
  preferencesOpen.value = false
  if (preferencesDialog.value?.open) preferencesDialog.value.close()
}

function openResultRecord(href: string): void {
  closeResult(false)
  closeHistory(false)
  emit('openRecord', href)
}

function openResultPayment(order: string): void {
  closeResult(false)
  closeHistory(false)
  emit('openPurchasePayment', order)
}

function resetDialogue(): void {
  resumeFrom.value = undefined
  clearRetryQuery()
  selection.value = undefined
  startNewTask.value = false
  clearFilters()
  dialogue.abort()
  dialogue = new AbortController()
  for (const controller of streams.values()) controller.abort()
  streams.clear()
  pausedProgress.clear()
  cancellations.clear()
  stage.value = {}
  turns.value = []
  announcement.value = ''
  oldestLoadedTurn = undefined
  messageCursor.value = ''
  pendingSubmission.value = undefined
  sending.value = false
  creating.value = false
  historyLoading.value = undefined
  historyError.value = ''
  submissionProblem.value = ''
  closeResult(false)
  closeFilters()
}

function closeEvidence(restoreFocus = false): void {
  const trigger = evidenceTrigger
  evidenceTrigger = undefined
  evidenceRequest.abort()
  evidenceRequest = new AbortController()
  evidence.value = undefined
  evidenceError.value = ''
  readingEvidence.value = false
  if (restoreFocus) void nextTick(() => {
    if (!evidence.value) (trigger?.isConnected ? trigger : evidenceHeading.value)?.focus()
  })
}

async function list(append = false): Promise<void> {
  const api = props.api
  if (!api) return
  const signal = lifetime.signal
  const cursor = append ? directoryCursor.value : ''
  directoryError.value = ''
  try {
    const params = new URLSearchParams({ limit: '25' })
    if (cursor) params.set('cursor', cursor)
    const page = await api.read<Page<Conversation>>(`conversations?${params}`, signal)
    signal.throwIfAborted()
    conversations.value = append ? [...conversations.value, ...page.items] : page.items
    directoryCursor.value = page.next_cursor || ''
    if (props.historyMode && !append && !conversation.value && page.items[0]) {
      void open(page.items[0].conversation_id)
    }
  }
  catch (error) {
    if (signal.aborted) return
    if (append && error instanceof ApiError && error.code === 'CURSOR_EXPIRED') await list()
    else if (props.historyMode) directoryError.value = agentError(error)
    else banner.value = agentError(error)
  }
  finally {
    if (!signal.aborted) directoryReady.value = true
  }
}

async function open(id: string, preserveDraft = false, mode: 'push' | 'replace' = 'replace'): Promise<void> {
  resetDialogue()
  if (!preserveDraft) draft.value = ''
  conversation.value = id
  pendingSubmission.value = props.api?.submissions.get(id)
  updateConversationUrl(id, mode)
  banner.value = ''
  if (id) await loadTurns()
}

function selectConversation(id: string): void {
  if (conversation.value !== id) void open(id)
}

function patchTurns(items: Turn[], keep = true): void {
  const byRun = new Map((keep ? turns.value : []).map(turn => [turn.run_id, turn]))
  for (const item of items) {
    const turn = withConfirmedCancellation(item)
    if (!active(turn.status)) pausedProgress.delete(turn.run_id)
    byRun.set(turn.run_id, turn)
  }
  turns.value = [...byRun.values()].sort((left, right) => left.turn_seq - right.turn_seq)
}

function withConfirmedCancellation(turn: Turn): Turn {
  return active(turn.status) && cancellations.get(turn.run_id) === 'cancelled'
    ? { ...turn, status: 'cancelled' }
    : turn
}

watch(turns, (current, previous) => {
  const running = new Set(previous.filter(turn => active(turn.status)).map(turn => turn.run_id))
  const finished = current.filter(turn => !active(turn.status) && running.has(turn.run_id))
  if (finished.length) announcement.value = finished.map(turn => {
    const detail = turn.status === 'failed' ? runError(turn.error_code) : '可在对话中查看结果。'
    return `第 ${turn.turn_seq} 轮${statusText[turn.status]}。${detail}`
  }).join('\n')
})

function hasStalePolicy(version?: number | null): boolean {
  return version != null && turns.value.some(turn => turn.policy_version != null && turn.policy_version !== version)
}

async function loadTurns({ append = false, keepEvidence = false }: {
  append?: boolean, keepEvidence?: boolean,
} = {}): Promise<void> {
  const api = props.api
  if (!api || !conversation.value) return
  const signal = dialogue.signal
  const id = conversation.value
  const version = ++historyVersion
  const oldest = append ? undefined : oldestLoadedTurn
  let cursor = append ? messageCursor.value : ''
  if (!append) {
    announcement.value = ''
    if (!keepEvidence) closeEvidence()
  }
  historyLoading.value = append ? 'append' : 'refresh'
  historyError.value = ''
  try {
    const items: Turn[] = []
    const activeRuns = new Set<string>()
    do {
      const params = new URLSearchParams({ limit: '20' })
      if (cursor) params.set('cursor', cursor)
      const page = await api.read<Page<Turn>>(`conversations/${id}/messages?${params}`, signal)
      signal.throwIfAborted()
      if (version !== historyVersion) return
      const policy = page.items[0]?.policy_version
      if (append && hasStalePolicy(policy)) {
        await loadTurns()
        return
      }
      if (items.length && page.items.length && items[0]?.policy_version !== policy) {
        throw new ApiError(503, 'CONTENT_POLICY_UNAVAILABLE')
      }
      items.push(...page.items)
      if (page.active_run_id) activeRuns.add(page.active_run_id)
      cursor = page.next_cursor || ''
    } while (cursor && oldest !== undefined && (items.at(-1)?.turn_seq ?? oldest) > oldest)

    patchTurns(items, append)
    oldestLoadedTurn = turns.value[0]?.turn_seq
    if (!append && keepEvidence && evidence.value) {
      const current = evidence.value
      const item = items.find(turn => turn.run_id === current.run)?.answer?.evidence.find(entry => entry.evidence_id === current.item.evidence_id)
      if (item) evidence.value = { ...current, item }
      else closeEvidence()
    }
    messageCursor.value = cursor
    for (const turn of items) if (active(turn.status)) activeRuns.add(turn.run_id)
    for (const run of activeRuns) track(run)
  }
  catch (error) {
    if (!signal.aborted && version === historyVersion) {
      if (append && error instanceof ApiError && error.code === 'CURSOR_EXPIRED') {
        await loadTurns()
        return
      }
      if (error instanceof ApiError && error.status === 404) {
        api.submissions.discard(id)
        await open('', true)
      }
      else if (error instanceof ApiError && [401, 403].includes(error.status)) resetDialogue()
      else if (!append || error instanceof ApiError && error.code === 'CONTENT_POLICY_UNAVAILABLE') {
        turns.value = []
        messageCursor.value = ''
        closeEvidence()
      }
      historyError.value = agentError(error)
    }
  }
  finally {
    if (!signal.aborted && version === historyVersion) historyLoading.value = undefined
  }
}

async function create(): Promise<string | undefined> {
  const api = props.api
  if (!api || creating.value) return
  const signal = dialogue.signal
  creating.value = true
  try {
    const result = await api.read<{ conversation_id: string }>('conversations', signal, { method: 'POST' })
    signal.throwIfAborted()
    conversation.value = result.conversation_id
    updateConversationUrl(result.conversation_id)
    void list()
    return result.conversation_id
  }
  catch (error) {
    if (!signal.aborted) banner.value = agentError(error)
  }
  finally {
    if (!signal.aborted) creating.value = false
  }
}

async function newConversation(): Promise<void> {
  if (submissionWaiting.value) return
  await open('', false, 'push')
  await create()
  await nextTick()
  draftInput.value?.focus()
}

function catalogueReplyText(text: string): string {
  return text.trim().replace(/[。！!？?]+$/u, '').trim()
    .replace(/^(我选|选)/u, '').trim().replace(/装$/u, '').replace(/\s/gu, '').toLowerCase()
}

function historyReplyTurn(text: string): number | undefined {
  const reply = text.trim().replace(/[。！!？?]+$/u, '').trim()
    .replace(/^请/u, '').trim().replace(/^(我选|选)/u, '').trim()
  const match = /^第\s*([1-9]\d*)\s*轮(?:查询)?$/u.exec(reply)
  if (match) return Number(match[1])
}

function typedReplyTo(text: string): string | undefined {
  const turn = currentClarification.value
  if (!turn?.answer) return
  const reply = catalogueReplyText(text)
  if (reply && turn.answer.candidates?.some(item => [item.label, item.code, item.specification]
    .some(value => value && catalogueReplyText(value) === reply))) return turn.run_id
  if (turn.answer.history_choices?.some(choice => choice.turn_seq === historyReplyTurn(text))) return turn.run_id
  if (turn.answer.metric_choices?.includes(text) || turn.answer.time_choices?.some(choice => choice.label === text)) return turn.run_id
}

function submissionBody(text: string): string {
  const choice = !startsTask.value && selection.value?.text === text ? selection.value : undefined
  const recovered = retryQuery.value?.input
  const sameQuestion = retryQuery.value?.text === text
  const source = startsTask.value ? undefined : resumeFrom.value?.run ?? (sameQuestion ? recovered?.resume_from_run_id ?? undefined : undefined)
  const originalReply = sameQuestion ? recovered?.reply_to_run_id ?? undefined : undefined
  const reply = source || startsTask.value ? undefined : originalReply ?? choice?.run ?? typedReplyTo(text)
  const historyReply = reply && currentClarification.value?.run_id === reply
    && currentClarification.value?.answer?.history_choices?.length
  const current = includeContext.value && !source && !historyReply ? props.context : undefined
  const context = { ...(recovered?.context ?? current), ...choice?.context }
  if (warehouse.value === allWarehouses) {
    delete context.warehouse_ids
    context.clear_warehouse_filter = true
  }
  else if (warehouse.value) {
    delete context.clear_warehouse_filter
    context.warehouse_ids = [warehouse.value]
  }
  if (clearProduct.value) {
    delete context.sku_ids
    context.clear_sku_filter = true
  }
  else if (product.value) {
    delete context.clear_sku_filter
    context.sku_ids = [product.value.id]
  }
  if (recovered && allowStatements) delete context.payment_statement
  if (selectedStatement.value) context.payment_statement = selectedStatement.value
  return JSON.stringify({
    text,
    context,
    reply_to_run_id: reply,
    resume_from_run_id: source,
    start_new_task: startNewTask.value || undefined,
  })
}

function onComposerEnter(event: KeyboardEvent): void {
  // Some IMEs report the key that confirms a candidate as 229.
  if (event.shiftKey || event.isComposing || event.keyCode === 229) return
  event.preventDefault()
  void send()
}

async function send(retry = false): Promise<void> {
  const api = props.api
  const prior = api?.submissions.get(conversation.value)
  if (!api || submissionWaiting.value || (retry ? busy.value || !prior : !canSend.value)) return
  const text = draft.value.trim()
  const body = submissionBody(text)
  banner.value = ''
  submissionProblem.value = ''
  const focused = document.activeElement
  const signal = dialogue.signal
  sending.value = true
  let attempted: AgentSubmission | undefined
  try {
    const id = conversation.value || await create()
    signal.throwIfAborted()
    if (!id) return
    const submit = retry && prior ? prior : api.submissions.begin(id, text, body)
    attempted = submit
    pendingSubmission.value = submit
    const accepted = await api.read<Turn>(`conversations/${submit.conversation}/messages`, signal,
      { method: 'POST', key: submit.key, body: submit.body })
    api.submissions.settle(submit)
    signal.throwIfAborted()
    const clearDraft = submissionBody(draft.value.trim()) === submit.body
    const existing = turns.value.find(turn => turn.run_id === accepted.run_id)
    if (!existing) patchTurns([{ ...accepted, text: submit.text }])
    pendingSubmission.value = api.submissions.get(id)
    if (clearDraft) {
      draft.value = ''
      clearTaskContext()
      startNewTask.value = false
    }
    if (!existing || active(existing.status)) track(accepted.run_id)
    if (historyLoading.value === 'refresh') void loadTurns()
    void list()
    await nextTick()
    latest.value?.scrollIntoView({ block: 'nearest' })
  }
  catch (error) {
    if (attempted && error instanceof ApiError && [400, 401, 403, 404, 409, 422].includes(error.status)) {
      api.submissions.settle(attempted)
    }
    if (!signal.aborted) {
      if (error instanceof ApiError && error.status === 404) await open('', true)
      else pendingSubmission.value = api.submissions.get(conversation.value)
      if (error instanceof ApiError && [400, 422].includes(error.status)) {
        submissionProblem.value = agentError(error)
        void nextTick(() => {
          if (!signal.aborted && (document.activeElement === focused || document.activeElement === document.body)) messageElement.value?.focus()
        })
      }
      else banner.value = agentError(error)
    }
  }
  finally {
    if (!signal.aborted) sending.value = false
  }
}

async function pullRun(runId: string, signal: AbortSignal): Promise<Run | undefined> {
  if (historyLoading.value === 'refresh') return
  const version = historyVersion
  const result = await props.api?.read<Run>(`runs/${runId}`, signal)
  signal.throwIfAborted()
  if (!result || version !== historyVersion) return
  if (result.answer?.choose_warehouse || hasStalePolicy(result.policy_version)) {
    await loadTurns()
    return result
  }
  const displayed = turns.value.find(turn => turn.run_id === runId)
  if (displayed && active(result.status)
    && (!active(displayed.status) || (displayed.status === 'running' && result.status === 'queued'))) return displayed
  turns.value = turns.value.map(turn => turn.run_id === runId ? { ...turn, ...result } : turn)
  if (!active(result.status)) pausedProgress.delete(runId)
  return result
}

function track(runId: string, resume = false): void {
  const api = props.api
  if (!api || streams.has(runId) || cancellations.get(runId) === 'cancelled') return
  const checkpoint = pausedProgress.get(runId)
  if (resume !== !!checkpoint) return
  const controller = new AbortController()
  const observation = AbortSignal.timeout(progressTimeoutMs)
  const signal = AbortSignal.any([dialogue.signal, controller.signal, observation])
  const entry: RunProgress = checkpoint ? { ...checkpoint } : {
    cursor: '', pollDetails: false, terminalEvent: false, retryStreamAt: 0,
  }
  streams.set(runId, controller)
  pausedProgress.delete(runId)
  const progress = (text: string) => { stage.value = { ...stage.value, [runId]: text } }
  let failedChecks = 0
  let reconnectDelay = 400
  let checkDetailsFirst = resume
  if (resume) progress('正在更新处理进度')
  void (async () => {
    while (!signal.aborted) {
      const canStream = !checkDetailsFirst && !entry.pollDetails && !entry.terminalEvent && performance.now() >= entry.retryStreamAt
      let retryDelay = canStream ? reconnectDelay : checkDetailsFirst ? 400 : 1800
      checkDetailsFirst = false
      const previousCursor = entry.cursor
      if (canStream) {
        const connectedAt = performance.now()
        try {
          const response = await api.fetch(`runs/${runId}/events`, signal, { cursor: entry.cursor, stream: true })
          await consumeEvents(response, (id, type, data) => {
            if (signal.aborted) return false
            if (!/^\d{1,19}$/.test(id)) throw new Error('事件编号无效')
            const received = BigInt(id)
            const previous = BigInt(entry.cursor || '0')
            if (received <= previous) return true
            if (received !== previous + 1n) throw new Error('事件编号不连续')
            entry.cursor = id
            const event = data as { stage?: string, source?: string } | null
            if (type === 'tool_status') progress(`正在核对${sourceNames[event?.source || ''] || '业务'}数据`)
            if (type === 'progress') progress(event?.stage === 'queued' ? '正在排队' : '正在分析问题')
            entry.terminalEvent = ['answer_ready', 'failed', 'cancelled'].includes(type)
            return !entry.terminalEvent
          })
        }
        catch (error) {
          if (signal.aborted) return
          if (error instanceof ApiError && [401, 403, 404].includes(error.status)) {
            if (error.status === 404) await open('', true)
            else resetDialogue()
            banner.value = agentError(error)
            return
          }
          entry.pollDetails = error instanceof ApiError && error.code === 'CURSOR_EXPIRED'
          const limited = error instanceof ApiError && error.status === 429
          if (limited) entry.retryStreamAt = performance.now() + Math.max(1800, error.retryAfterMs ?? 10_000)
          progress(entry.pollDetails || limited ? '正在更新处理进度' : '连接中断，正在恢复进度')
          retryDelay = 1800
        }
        reconnectDelay = performance.now() - connectedAt >= 5000 ? 400 : Math.min(1800, reconnectDelay * 2)
      }
      const advanced = entry.cursor !== previousCursor
      if (advanced) failedChecks = 0
      else if (canStream) retryDelay = 1800
      try {
        const seen = turns.value.some(turn => turn.run_id === runId)
        const result = await pullRun(runId, signal)
        if (result) failedChecks = 0
        if (result && !active(result.status)) {
          if (!seen || entry.pollDetails) await loadTurns()
          return
        }
      }
      catch (error) {
        if (signal.aborted) return
        if (error instanceof ApiError && [401, 403, 404].includes(error.status)) {
          if (error.status === 404) await open('', true)
          else resetDialogue()
          banner.value = agentError(error)
          return
        }
        if (!advanced && ++failedChecks >= progressFailureLimit) return
        if (!advanced) progress('连接中断，正在恢复进度')
        retryDelay = 1800
      }
      await new Promise(resolve => setTimeout(resolve, retryDelay))
    }
  })().finally(() => {
    if (streams.get(runId) !== controller) return
    streams.delete(runId)
    const turn = turns.value.find(turn => turn.run_id === runId)
    if (!dialogue.signal.aborted && !controller.signal.aborted && (!turn || active(turn.status))
      && (observation.aborted || failedChecks >= progressFailureLimit)) pausedProgress.set(runId, entry)
  })
}

async function cancel(run: string): Promise<void> {
  const api = props.api
  if (!api || cancellations.has(run)) return
  const signal = dialogue.signal
  banner.value = ''
  cancellations.set(run, 'pending')
  try {
    const receipt = await api.read<Pick<Run, 'run_id' | 'status'>>(`runs/${run}/cancel`, signal, { method: 'POST' })
    signal.throwIfAborted()
    if (receipt.run_id === run && receipt.status === 'cancelled') {
      cancellations.set(run, 'cancelled')
      pausedProgress.delete(run)
      turns.value = turns.value.map(withConfirmedCancellation)
      streams.get(run)?.abort()
      return
    }
    await pullRun(run, signal)
  }
  catch (error) { if (!signal.aborted) banner.value = agentError(error) }
  finally {
    if (!signal.aborted && cancellations.get(run) === 'pending') cancellations.delete(run)
  }
}

async function remove(): Promise<void> {
  const api = props.api
  const id = conversation.value
  if (!api || !id || !window.confirm('删除这段对话及其历史记录？')) return
  const signal = dialogue.signal
  try {
    await api.read(`conversations/${id}`, signal, { method: 'DELETE' })
    api.submissions.discard(id)
    signal.throwIfAborted()
    await open('')
    await list()
  }
  catch (error) { if (!signal.aborted) banner.value = agentError(error) }
}

function evidenceInvalidated(error: unknown): error is ApiError {
  return error instanceof ApiError && ([403, 404].includes(error.status)
    || ['CONTENT_BLOCKED', 'CONTENT_POLICY_UNAVAILABLE', 'CURSOR_EXPIRED', 'SNAPSHOT_EXPIRED', 'HISTORY_NOT_COVERED'].includes(error.code || ''))
}

function openEvidence(run: string, item: Evidence, event: MouseEvent): void {
  const trigger = event.currentTarget as HTMLButtonElement
  if (!visibleResult.value) resultTrigger = trigger
  void details(run, item)
  evidenceTrigger = trigger
  const signal = evidenceRequest.signal
  void nextTick(() => {
    if (!signal.aborted) {
      resultScroll.value?.scrollTo({ top: 0 })
      evidenceHeading.value?.focus({ preventScroll: true })
    }
  })
}

async function details(run: string, item: Evidence, append = false): Promise<void> {
  if (!append) {
    const trigger = evidence.value?.run === run && evidence.value.item.evidence_id === item.evidence_id ? evidenceTrigger : undefined
    closeEvidence()
    evidenceTrigger = trigger
    evidence.value = { run, item }
  }
  const signal = evidenceRequest.signal
  const conversationSignal = dialogue.signal
  const priorPage = append ? evidence.value?.page : undefined
  const cursor = priorPage?.next_cursor
  const params = new URLSearchParams({ view: 'detail' })
  if (item.source === 'psi-server') params.set('limit', '25')
  if (cursor) params.set('cursor', cursor)
  evidenceError.value = ''
  readingEvidence.value = true
  try {
    const page = await props.api?.read<EvidencePage>(`runs/${run}/evidence/${item.evidence_id}?${params}`, signal)
    signal.throwIfAborted()
    if (page) {
      const restrictedCost = page.restricted_fields?.includes('cost') || false
      if (priorPage && (page.policy_version !== priorPage.policy_version || restrictedCost !== (priorPage.restricted_fields?.includes('cost') || false))) {
        evidence.value = { run, item }
        await loadTurns({ keepEvidence: true })
        if (!signal.aborted && evidence.value) await details(run, evidence.value.item)
        return
      }
      if (priorPage) {
        page.items = [...priorPage.items, ...page.items]
        page.restricted_fields = Array.from(new Set([...(priorPage.restricted_fields || []), ...(page.restricted_fields || [])]))
      }
      evidence.value = { run, item, page }
      const showsCost = restrictedCost && turns.value.some(turn => turn.answer?.facts.some(fact => fact.cost))
      if (showsCost || hasStalePolicy(page.policy_version)) {
        await loadTurns({ keepEvidence: true })
      }
    }
  }
  catch (error) {
    if (!signal.aborted) {
      evidence.value = { run, item }
      if (append && error instanceof ApiError && error.code === 'CURSOR_EXPIRED') {
        await details(run, item)
        return
      }
      if (evidenceInvalidated(error)) {
        const notice = error.code === 'CONTENT_BLOCKED' ? '当前内容策略下无法显示这项证据。' : agentError(error)
        evidenceError.value = notice
        await loadTurns({ keepEvidence: true })
        if (!conversationSignal.aborted && !evidence.value && !historyError.value) banner.value = notice
        return
      }
      evidenceError.value = agentError(error)
    }
  }
  finally { if (!signal.aborted) readingEvidence.value = false }
}

async function moreEvidence(event: MouseEvent): Promise<void> {
  const current = evidence.value
  if (!current?.page?.next_cursor || readingEvidence.value) return
  const trigger = event.currentTarget
  const hadFocus = document.activeElement === trigger
  const firstNewRow = current.page.items.length
  await details(current.run, current.item, true)
  if (!hadFocus || evidence.value?.run !== current.run || evidence.value.item.evidence_id !== current.item.evidence_id) return
  if (document.activeElement !== trigger && document.activeElement !== document.body) return
  const card = Array.from(evidenceList.value?.querySelectorAll<HTMLElement>('[data-evidence-index]') ?? [])
    .find(element => Number(element.dataset.evidenceIndex) >= firstNewRow)
  if (card) card.focus()
  else if (trigger instanceof HTMLButtonElement && !trigger.isConnected) evidenceHeading.value?.focus()
}

async function record(run: string, item: Evidence): Promise<void> {
  const signal = dialogue.signal
  try {
    const data = await props.api?.read<{ target: { service: string, kind: string, id: string, org_id: string } }>(
      `runs/${run}/evidence/${item.evidence_id}?view=record`, signal,
    )
    signal.throwIfAborted()
    const target = data?.target
    if (!target || target.org_id !== props.orgId || !/^[0-9a-f-]{36}$/i.test(target.id)) throw new ApiError(404)
    let route: string
    let param: string
    if (target.service === 'psi-server' && ['purchase_order', 'receipt'].includes(target.kind)) {
      route = '/purchasing/receipts'
      param = target.kind === 'purchase_order' ? 'order' : 'receipt'
    }
    else if (target.service === 'finance-server' && target.kind === 'fund_instruction' && servicePaths.finance) {
      route = '/finance'
      param = 'instruction'
    }
    else throw new ApiError(404)
    const url = new URL(route, location.origin)
    url.searchParams.set('org', props.orgId)
    url.searchParams.set(param, target.id)
    openResultRecord(url.href)
  }
  catch (error) {
    if (signal.aborted) return
    if (evidenceInvalidated(error)) {
      if (evidence.value?.run === run) closeEvidence()
      banner.value = error.code === 'CONTENT_BLOCKED' ? '当前内容策略下无法显示这项证据。' : agentError(error)
      await loadTurns({ keepEvidence: true })
      return
    }
    banner.value = agentError(error)
  }
}

function rowRecord(row: Record<string, unknown>): string | undefined {
  const target = row.target as { service?: string, kind?: string, id?: string, org_id?: string } | undefined
  if (target?.service !== 'psi-server' || target.kind !== 'receipt' || target.org_id !== props.orgId
    || !target.id || !/^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$/i.test(target.id)) return undefined
  const query = new URLSearchParams({ org: props.orgId, receipt: target.id })
  return `/purchasing/receipts?${query}`
}

function suggest(text: string, run?: string, context?: Context): void {
  closeResult(false)
  startNewTask.value = false
  resumeFrom.value = undefined
  clearRetryQuery()
  if (context?.warehouse_ids?.length) warehouse.value = ''
  if (context?.sku_ids?.length) {
    product.value = undefined
    clearProduct.value = false
  }
  draft.value = text
  selection.value = run ? { text, run, context } : undefined
  void nextTick(() => draftInput.value?.focus())
}

function toggleNewTask(): void {
  startNewTask.value = !startNewTask.value
  if (!startNewTask.value) return
  clearTaskContext()
  void nextTick(() => draftInput.value?.focus())
}

function clearTaskContext(): void {
  resumeFrom.value = undefined
  clearRetryQuery()
  selection.value = undefined
  includeContext.value = false
  clearFilters()
}

function clearFilters(): void {
  warehouse.value = ''
  product.value = undefined
  clearProduct.value = false
  useStatement.value = false
  merchantRef.value = ''
  statementDate.value = ''
  statementKind.value = 'trade'
  statementScope.value = ''
}

watch(startsTaskByText, (starts) => {
  if (starts && !startNewTask.value) clearTaskContext()
}, { flush: 'sync' })

function clearRetryQuery(): void {
  retryProductRequest.abort()
  retryQuery.value = undefined
  retryProducts.value = []
  checkingRetryProducts.value = false
}

function retryTurn(turn: Turn): void {
  if (!turn.failed_input || busy.value) return
  clearFilters()
  suggest(turn.text)
  includeContext.value = false
  startNewTask.value = turn.start_new_task ?? false
  const context = turn.failed_input.context
  retryQuery.value = { input: turn.failed_input, text: turn.text, turn: turn.turn_seq }
  if (context.clear_warehouse_filter) warehouse.value = allWarehouses
  else if (retryWarehouses.value.length === 1) warehouse.value = retryWarehouses.value[0]
  clearProduct.value = !!context.clear_sku_filter
  if (context.payment_statement && allowStatements) {
    const statement = context.payment_statement
    useStatement.value = true
    merchantRef.value = statement.merchant_ref
    statementDate.value = statement.statement_date
    statementKind.value = statement.report_kind
    statementScope.value = statement.report_scope
  }
  void refreshWarehouses()
  void refreshRetryProducts()
}

async function refreshRetryProducts(): Promise<void> {
  retryProductRequest.abort()
  retryProductRequest = new AbortController()
  const signal = AbortSignal.any([lifetime.signal, retryProductRequest.signal])
  const ids = retryProductIds.value
  const read = props.catalogue
  retryProducts.value = []
  checkingRetryProducts.value = !!read && ids.length > 0
  if (!read || !ids.length) return
  try {
    const items = await Promise.allSettled(ids.map(id => read<Item>(`skus/${id}`, signal)))
    if (!signal.aborted) retryProducts.value = items.flatMap((item, index) => item.status === 'fulfilled' && item.value.id === ids[index] ? [item.value] : [])
  }
  finally {
    if (!signal.aborted) checkingRetryProducts.value = false
  }
}

function canResumeTurn(turn: Turn): boolean {
  return turn.status === 'completed' && !!turn.answer?.evidence.some(item =>
    item.window && ['inventory_period_summary', 'inventory_loss_ranking', 'inventory_evidence_page'].includes(item.tool || ''))
}

function resumeTurn(turn: Turn, question?: string): void {
  closeResult(false)
  const hadNewTask = startsTask.value
  startNewTask.value = false
  const hadChoice = selection.value?.text === draft.value
  selection.value = undefined
  clearRetryQuery()
  clearFilters()
  if (question || hadChoice || hadNewTask || !draft.value.trim()) draft.value = question ?? '沿用这一轮查询'
  resumeFrom.value = { run: turn.run_id, turn: turn.turn_seq, text: draft.value.trim() }
  void nextTick(() => draftInput.value?.focus())
}

async function refreshWarehouses(): Promise<void> {
  warehouseRequest.abort()
  warehouseRequest = new AbortController()
  const signal = AbortSignal.any([lifetime.signal, warehouseRequest.signal])
  const read = props.catalogue
  warehouseDirectoryError.value = false
  if (!read) {
    warehouses.value = []
    checkingWarehouses.value = false
    return
  }
  checkingWarehouses.value = true
  try {
    const items = await allPages<Item>((path, query) => read(path, signal, query), 'warehouses')
    if (!signal.aborted) warehouses.value = items
  }
  catch {
    if (!signal.aborted) {
      warehouses.value = []
      warehouseDirectoryError.value = true
    }
  }
  finally {
    if (!signal.aborted) checkingWarehouses.value = false
  }
}

async function refreshDialogue(): Promise<void> {
  await Promise.all([loadTurns(), refreshWarehouses(), refreshRetryProducts()])
}

function chooseWarehouse(run: string): void {
  warehouse.value = ''
  warehouses.value = []
  suggest('按已选范围继续', run)
  openFilters()
  void refreshWarehouses()
  void nextTick(() => warehouseInput.value?.focus())
}

async function foreground(): Promise<void> {
  if (!document.hidden && props.api) {
    syncSubmissionWait()
    await Promise.all([list(), refreshDialogue()])
  }
}

function syncSubmissionWait(): void {
  clearTimeout(submissionTimer)
  const remaining = (props.api?.submissionRetryAt ?? 0) - performance.now()
  submissionWaiting.value = remaining > 0
  if (remaining > 0) {
    submissionTimer = setTimeout(syncSubmissionWait, Math.min(Math.ceil(remaining), 2_147_483_647))
  }
}

watch(() => props.api?.submissionRetryAt, syncSubmissionWait, { immediate: true })
watch(() => props.context, () => { includeContext.value = true })
watch(() => props.catalogue, () => {
  if (props.api) {
    void refreshWarehouses()
    void refreshRetryProducts()
  }
})

function restoreConversation(preserveDraft: boolean): void {
  if (!hasConversationRoute()) return
  const requested = new URLSearchParams(location.search).get('conversation')
  const valid = requested && /^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$/i.test(requested) ? requested : ''
  if (valid !== conversation.value || (requested !== null && !valid)) void open(valid, preserveDraft)
}

watch(() => props.api, async (api) => {
  lifetime.abort()
  lifetime = new AbortController()
  const signal = lifetime.signal
  resetDialogue()
  conversation.value = ''
  conversations.value = []
  directoryReady.value = false
  directoryError.value = ''
  warehouses.value = []
  closeHistory(false)
  closePreferences()
  if (!api) return
  void refreshWarehouses()
  await list()
  if (signal.aborted) return
  if (props.historyMode) return
  if (props.panelMode) {
    const recent = conversations.value[0]
    if (recent && (recent.active_run_id || api.submissions.get(recent.conversation_id))) await open(recent.conversation_id, true)
  }
  else restoreConversation(true)
}, { immediate: true })

watch(() => props.navigationRevision, () => {
  if (props.api && !props.panelMode && !props.historyMode) restoreConversation(false)
})

watch(() => props.preferencesPage, (show) => {
  closeHistory(false)
  closePreferences()
  void nextTick(() => {
    const target = show ? titleElement.value : (draftInput.value ?? titleElement.value)
    target?.focus({ preventScroll: true })
  })
})

const panelElement = ref<HTMLElement>()
const nativePanel = computed(() => props.panelMode === 'side' || props.panelMode === 'modal')

function showPanel(): void {
  const panel = panelElement.value
  if (!props.panelMode || !panel) return
  const activeElement = document.activeElement
  const focused = activeElement instanceof HTMLElement && panel.contains(activeElement) ? activeElement : undefined
  if (!nativePanel.value) {
    if (!focused) titleElement.value?.focus()
    return
  }
  const dialog = panel as HTMLDialogElement
  const scrollTop = dialog.scrollTop
  // Keep the dialog and its controls mounted when changing between modal and inline display.
  if (dialog.open) dialog.close()
  if (props.panelMode === 'modal') dialog.showModal()
  else dialog.show()
  dialog.scrollTop = scrollTop
  const focusTarget = focused ?? titleElement.value
  focusTarget?.focus({ preventScroll: true })
}

function closePanelFromKey(event: KeyboardEvent): void {
  if (props.panelMode && props.panelMode !== 'modal' && !event.defaultPrevented && !event.isComposing) {
    event.preventDefault()
    emit('close')
  }
}

watch(() => props.panelMode, showPanel, { flush: 'post' })
watch(threadElement, (element) => {
  dialogResize?.disconnect()
  if (element && typeof ResizeObserver === 'function') {
    dialogResize = new ResizeObserver(alignDialogs)
    dialogResize.observe(element)
  }
}, { flush: 'post' })
onMounted(() => {
  document.addEventListener('visibilitychange', foreground)
  window.addEventListener('resize', alignDialogs)
  showPanel()
  if (props.historyMode) titleElement.value?.focus({ preventScroll: true })
})
onDeactivated(() => {
  closeHistory(false)
  closePreferences()
  closeResult(false)
  closeFilters()
})
onUnmounted(() => {
  document.removeEventListener('visibilitychange', foreground)
  window.removeEventListener('resize', alignDialogs)
  dialogResize?.disconnect()
  clearTimeout(submissionTimer)
  lifetime.abort()
  dialogue.abort()
  evidenceRequest.abort()
})
</script>

<template>
  <component :is="nativePanel ? 'dialog' : 'section'" ref="panelElement" class="agent"
    :class="{
      'agent-panel': panelMode,
      'agent-history-view': historyMode,
      'agent-panel-side': panelMode === 'side' || panelMode === 'inline',
      'agent-panel-modal': panelMode === 'modal',
      'agent-panel-page': panelMode === 'page',
    }"
    :data-ui="panelMode ? '' : undefined" :aria-labelledby="heading" @cancel.prevent="emit('close')" @keydown.esc="closePanelFromKey">
    <p class="visually-hidden" role="status" aria-atomic="true">{{ announcement }}</p>
    <header class="agent-header">
      <div>
        <h1 :id="heading" ref="titleElement" tabindex="-1">{{ historyMode ? '历史对话' : preferencesPage ? '个人偏好' : '经营对话' }}</h1>
        <p v-if="!historyMode">{{ organization }}<template v-if="!preferencesPage"> <span aria-hidden="true">·</span> 只读查询</template></p>
      </div>
      <div class="agent-actions">
        <button v-if="historyMode" type="button" @click="emit('close')">返回对话</button>
        <button v-else-if="preferencesPage" type="button" @click="emit('showConversation')">返回对话</button>
        <template v-else>
          <button v-if="api" type="button" aria-haspopup="dialog" @click="openHistory">历史对话</button>
          <button v-if="api" type="button" aria-haspopup="dialog" @click="openPreferences">个人偏好</button>
          <button v-else-if="!panelMode" type="button" @click="emit('showPreferences')">个人偏好</button>
        </template>
        <button v-if="panelMode" type="button" @click="emit('close')">关闭</button>
      </div>
    </header>

    <section v-if="!api" class="agent-authorize">
      <h2>{{ preferencesPage ? '授权后管理个人偏好' : '授权后开始提问' }}</h2>
      <p v-if="!preferencesPage">使用当前企业的业务权限查询库存、订单和财务记录。</p>
      <button type="button" class="agent-primary" :disabled="pending" @click="emit('authorize')">{{ pending ? '正在授权…' : '授权经营对话' }}</button>
      <p v-if="authorizationNotice" class="agent-error" role="status">{{ authorizationNotice }}</p>
    </section>

    <template v-else>
      <AgentPreferences v-if="preferencesPage" :api="api" :catalogue="catalogue" />

      <dialog v-if="!historyMode && !preferencesPage" ref="historyDialog" class="agent-fullscreen" aria-label="历史对话"
        @cancel.stop.prevent="closeHistory()" @keydown.esc.stop>
        <AgentView v-if="historyOpen" history-mode :api="api" :organization="organization" :org-id="orgId"
          :catalogue="catalogue" :can-open-purchase-payment="canOpenPurchasePayment" @close="closeHistory()"
          @open-record="openResultRecord" @open-purchase-payment="openResultPayment" />
      </dialog>

      <dialog v-if="!historyMode && !preferencesPage" ref="preferencesDialog" class="agent-fullscreen agent-preferences-page" :aria-labelledby="preferencesHeadingId"
        @cancel.stop.prevent="closePreferences" @keydown.esc.stop>
        <div class="agent-preferences-content">
          <header class="agent-header">
            <div>
              <h1 :id="preferencesHeadingId" tabindex="-1" autofocus>个人偏好</h1>
              <p>{{ organization }}</p>
            </div>
            <button type="button" @click="closePreferences">返回对话</button>
          </header>
          <AgentPreferences v-if="preferencesOpen" :api="api" :catalogue="catalogue" />
        </div>
      </dialog>

      <div v-show="!preferencesPage" :class="{ 'agent-history-workspace': historyMode && conversations.length }">
        <aside v-if="historyMode && conversations.length" class="agent-history" aria-label="历史对话列表">
          <ul>
            <li v-for="item in conversations" :key="item.conversation_id">
              <button type="button" :disabled="sending || creating" :aria-current="conversation === item.conversation_id ? 'true' : undefined"
                @click="selectConversation(item.conversation_id)">
                <span :title="item.title">{{ item.title }}</span>
                <time :datetime="item.last_activity_at">{{ displayLocalTime(item.last_activity_at) }}</time>
              </button>
            </li>
          </ul>
          <button v-if="directoryCursor" type="button" class="quiet" @click="list(true)">更多对话</button>
          <p v-if="directoryError" role="alert" class="agent-error">{{ directoryError }}</p>
        </aside>
        <div v-if="historyMode && !conversations.length" class="agent-empty agent-history-placeholder">
          <p v-if="directoryError" role="alert">{{ directoryError }}</p>
          <p v-else-if="!directoryReady" role="status">正在读取历史对话…</p>
          <h2 v-else>暂无历史对话</h2>
          <button v-if="directoryError" type="button" @click="list()">重新读取</button>
        </div>

        <div v-if="!historyMode || conversation" ref="threadElement" class="agent-thread">
          <div class="agent-thread-bar">
            <h2>{{ conversation ? '本次对话' : '新对话' }}</h2>
            <div v-if="conversation" class="agent-actions">
              <button v-if="!historyMode" type="button" class="quiet" :disabled="busy || submissionWaiting" @click="newConversation">新对话</button>
              <button type="button" class="quiet" :disabled="busy" @click="refreshDialogue()">刷新</button>
              <button type="button" class="quiet" :disabled="busy" @click="remove">删除</button>
            </div>
          </div>
          <div class="agent-message-area">
            <div v-if="submissionProblem || banner || submissionWaiting || (pendingSubmission && !sending)" :id="submissionMessage" ref="messageElement"
              class="agent-error" role="alert" tabindex="-1">
              {{ submissionProblem || banner || (submissionWaiting ? '查询较多，请稍后重试。' : '上一条提交的结果待确认。') }}
              <button v-if="pendingSubmission" type="button" :disabled="busy || submissionWaiting" @click="send(true)">重试上一条提交</button>
            </div>
            <p v-if="historyError" class="agent-error" role="alert">{{ historyError }}</p>
            <div v-if="historyLoading === 'refresh'" class="agent-empty" role="status">正在读取会话…</div>
            <div v-else-if="!turns.length" class="agent-empty">
              <h3>你想核对什么？</h3>
              <p>可查询库存、财务与账号状态，并查看答案依据。</p>
              <div v-if="!panelMode" class="agent-examples">
                <button v-for="text in suggestions" :key="text" type="button" @click="suggest(text)">{{ text }} <span aria-hidden="true">↗</span></button>
              </div>
            </div>
            <ol v-else class="agent-turns">
              <li v-for="turn in turns" :key="turn.run_id">
                <div class="agent-question"><p>{{ turn.text }}</p><time :datetime="turn.received_at">{{ displayLocalTime(turn.received_at) }}</time></div>
                <div class="agent-reply">
                  <div class="agent-reply-heading">
                    <h3>经营助手</h3>
                    <p v-if="active(turn.status)" role="status">
                      {{ pausedProgress.has(turn.run_id) ? '暂时无法更新进度' : stage[turn.run_id] || statusText[turn.status] }}
                    </p>
                    <button v-if="active(turn.status) && pausedProgress.has(turn.run_id)" type="button" class="quiet"
                      :disabled="cancellations.get(turn.run_id) === 'pending'" @click="track(turn.run_id, true)">恢复进度</button>
                    <button v-if="active(turn.status)" type="button" class="quiet"
                      :disabled="cancellations.get(turn.run_id) === 'pending'" @click="cancel(turn.run_id)">
                      {{ cancellations.get(turn.run_id) === 'pending' ? '正在停止…' : '停止查询' }}
                    </button>
                  </div>
                  <template v-if="turn.answer">
                    <button v-if="longResult(turn.answer)" type="button" class="agent-result-link" aria-haspopup="dialog"
                      @click="openResult(turn.run_id, $event)">
                      <span>查看查询结果</span>
                      <small v-if="turn.answer.facts.length">{{ turn.answer.facts.length }} 项明细</small>
                      <span class="agent-link-arrow" aria-hidden="true" />
                    </button>
                    <Teleport v-if="!longResult(turn.answer) || visibleResult?.run_id === turn.run_id"
                      :to="'#' + resultBodyId" :disabled="!longResult(turn.answer)" defer>
                      <p class="agent-answer">{{ displayReportText(turn.answer.text) }}</p>
                      <p v-if="turn.answer.metric_window" class="subline">{{ interval(turn.answer.metric_window) }}</p>
                      <button v-if="turn.answer.choose_warehouse && catalogue && currentClarification?.run_id === turn.run_id"
                        type="button" :disabled="busy" @click="chooseWarehouse(turn.run_id)">选择仓库</button>
                      <div v-if="turn.answer.candidates?.length" class="agent-actions" role="group"
                        :aria-label="turn.answer.candidates.some(item => item.context.reference?.kind === 'purchase_order') ? '采购单候选' : '查询对象候选'">
                        <button v-for="item in turn.answer.candidates" :key="item.context.reference?.id ?? item.label" type="button"
                          :disabled="busy || currentClarification?.run_id !== turn.run_id" @click="suggest(item.text, turn.run_id, item.context)">
                          {{ item.label }}<span v-if="item.specification"> · {{ item.specification }}</span>
                        </button>
                      </div>
                      <div v-if="turn.answer.metric_choices?.length" class="agent-actions">
                        <button v-for="choice in turn.answer.metric_choices" :key="choice" type="button"
                          :disabled="busy || currentClarification?.run_id !== turn.run_id" @click="suggest(choice, turn.run_id)">{{ choice }}</button>
                      </div>
                      <div v-if="turn.answer.time_choices?.length" class="agent-time-choices">
                        <button v-for="choice in turn.answer.time_choices" :key="choice.label" type="button"
                          :disabled="busy || currentClarification?.run_id !== turn.run_id" @click="suggest(choice.label, turn.run_id)">
                          <strong>{{ choice.label }}</strong>
                          <span>{{ interval(choice.window) }}</span>
                        </button>
                      </div>
                      <div v-if="turn.answer.history_choices?.length" class="agent-time-choices" role="group" aria-label="历史查询候选">
                        <button v-for="choice in turn.answer.history_choices" :key="choice.run_id" type="button"
                          :disabled="busy || currentClarification?.run_id !== turn.run_id" @click="suggest(`第 ${choice.turn_seq} 轮`, turn.run_id)">
                          <strong>第 {{ choice.turn_seq }} 轮 · {{ choice.label }}</strong>
                          <span v-if="choice.question">{{ choice.question }}</span>
                          <span>{{ interval(choice.window) }}</span>
                          <span v-if="choice.comparison">对照期 {{ interval(choice.comparison) }}</span>
                        </button>
                      </div>
                      <div v-if="turn.answer.missing.length" class="agent-gaps">
                        <strong>未覆盖</strong>
                        <ul><li v-for="gap in turn.answer.missing" :key="gap">{{ gap }}</li></ul>
                        <button v-if="currentClarification?.run_id === turn.run_id" type="button" class="quiet"
                          :disabled="busy" @click="refreshDialogue()">刷新查询条件</button>
                      </div>
                      <details v-if="turn.answer.facts.length || (turn.condition_sources && Object.keys(turn.condition_sources).length)"
                        :open="visibleResult?.run_id === turn.run_id" class="agent-conditions">
                        <summary>核验明细<span v-if="turn.answer.facts.length"> · {{ turn.answer.facts.length }} 项</span></summary>
                        <ul v-if="turn.answer.facts.length" class="agent-facts" aria-label="核验事实">
                          <li v-for="(fact, index) in turn.answer.facts" :key="index">
                            <span>{{ factLabel(fact.label, fact.evidence_id, turn.answer.evidence) }}</span>
                            <strong>{{ displayFactValue(fact.label, fact.value) }}<small v-if="fact.unit"> {{ fact.unit }}</small></strong>
                          </li>
                        </ul>
                        <template v-if="turn.condition_sources && Object.keys(turn.condition_sources).length">
                          <h4>查询条件来源</h4>
                          <dl>
                            <template v-for="(source, field) in turn.condition_sources" :key="field">
                              <dt v-if="source">{{ conditionNames[field] }}</dt><dd v-if="source">{{ conditionSourceNames[source] }}</dd>
                            </template>
                          </dl>
                        </template>
                      </details>
                      <section v-if="turn.answer.evidence.length" class="agent-sources">
                        <h4>数据来源</h4>
                        <section v-for="[source, items] in evidenceBySource(turn.answer.evidence)" :key="source" class="agent-source-group">
                          <h5>{{ sourceNames[source] ?? source }}</h5>
                          <ul class="agent-source-items">
                            <li v-for="item in items" :key="item.evidence_id">
                              <div class="agent-source-meta">
                                <strong>{{ evidenceLabel(item, turn.answer.evidence) }}</strong>
                                <details class="agent-source-read">
                                  <summary>读取范围与时间</summary>
                                  <p>读取于 <time :datetime="item.read_at">{{ displayLocalTime(item.read_at) }}</time></p>
                                  <p v-if="item.window">{{ item.period_role === 'primary' ? '本期 · ' : item.period_role === 'comparison' ? '对照期 · ' : '' }}{{ interval(item.window) }}</p>
                                  <p v-if="item.cutoff">历史截止 {{ cutoffLabel(item.cutoff) }}</p>
                                  <p v-if="item.warehouse_ids?.length">{{ evidenceWarehouseScope(item) }}</p>
                                  <p v-if="item.source_watermark">数据水位 {{ item.source_watermark }}</p>
                                </details>
                              </div>
                              <div v-if="item.views.length" class="agent-actions">
                                <button v-if="item.views.includes('detail')" type="button" class="text-button" @click="openEvidence(turn.run_id, item, $event)">
                                  {{ item.display_label || evidenceNames[item.tool || ''] ? `查看${evidenceLabel(item, turn.answer.evidence)}` : '查看快照明细' }}
                                </button>
                                <button v-if="item.views.includes('record')" type="button" class="text-button" @click="record(turn.run_id, item)">
                                  打开当前原单
                                </button>
                              </div>
                            </li>
                          </ul>
                        </section>
                      </section>
                      <div v-if="canResumeTurn(turn)" class="agent-actions">
                        <button type="button" :disabled="busy" @click="resumeTurn(turn)">沿用这轮查询</button>
                        <template v-if="turn.answer.evidence.some(item => item.tool === 'inventory_period_summary')">
                          <button v-if="turn.answer.evidence.some(item => item.group_by === 'warehouse')" type="button"
                            :disabled="busy" @click="resumeTurn(turn, '看合计')">看合计</button>
                          <button v-else type="button" :disabled="busy" @click="resumeTurn(turn, '按仓库拆开')">按仓库拆开</button>
                        </template>
                      </div>
                      <div v-if="turn.answer.action?.kind === 'purchase_payment' && canOpenPurchasePayment" class="agent-actions">
                        <button type="button" @click="openResultPayment(turn.answer.action.order_id)">前往财务办理采购付款</button>
                      </div>
                    </Teleport>
                  </template>
                  <p v-else-if="turn.status === 'failed'" class="agent-error">
                    {{ runError(turn.error_code) }}
                    <button v-if="turn.error_code === 'CLARIFICATION_CHANGED'" type="button" class="quiet" @click="refreshDialogue()">刷新查询条件</button>
                    <button v-else-if="turn.failed_input" type="button" class="quiet" :disabled="busy" @click="retryTurn(turn)">重新提问</button>
                    <span v-else>原查询条件暂不可恢复。请重新选择查询条件后发起新查询。</span>
                  </p>
                  <p v-else-if="turn.status === 'cancelled'">已停止查询。</p>
                </div>
              </li>
            </ol>
            <div ref="latest" />
            <button v-if="messageCursor" type="button" class="quiet" :disabled="opening" @click="loadTurns({ append: true })">加载较早消息</button>
          </div>

          <dialog ref="resultDialog" class="agent-dialog" :style="dialogBounds" :aria-labelledby="evidenceHeadingId"
            @cancel.stop.prevent="closeResult()" @keydown.esc.stop>
            <header class="agent-dialog-header">
              <h2 :id="evidenceHeadingId" ref="evidenceHeading" tabindex="-1">{{ evidence ? evidenceTitle : '查询结果' }}</h2>
              <div class="agent-actions">
                <button v-if="evidence && visibleResult" type="button" class="quiet" @click="closeEvidence(true)">返回结果</button>
                <button type="button" @click="closeResult()">关闭</button>
              </div>
            </header>
            <div ref="resultScroll" class="agent-dialog-body">
              <div v-show="!evidence" :id="resultBodyId" class="agent-result-body" />
              <section v-if="evidence" :aria-labelledby="evidenceHeadingId" class="agent-evidence">
                <p v-if="evidence.page?.window">{{ interval(evidence.page.window) }}</p>
                <p v-if="evidence.page?.cutoff">历史截止 {{ cutoffLabel(evidence.page.cutoff) }}</p>
                <p v-if="evidence.page">原证据读取于 <time :datetime="evidence.page.read_at">{{ displayLocalTime(evidence.page.read_at) }}</time></p>
                <p v-if="evidence.page?.items.some(row => row.simulated === true)" class="agent-gaps">模拟回执，仅供联调。</p>
                <p v-if="evidence.page?.restricted_fields?.includes('cost')">当前权限下成本金额不可见。</p>
                <p v-if="evidence.page?.restricted_fields?.includes('content')">部分明细按当前内容策略隐藏。</p>
                <p v-if="readingEvidence" role="status">正在核对证据…</p>
                <p v-if="evidenceError" class="agent-error" role="alert">{{ evidenceError }} <button type="button" @click="details(evidence.run, evidence.item)">重试读取</button></p>
                <ol v-if="evidenceCards.length" ref="evidenceList" class="evidence-cards" aria-label="证据明细">
                  <li v-for="card in evidenceCards" :key="card.index" :data-evidence-index="card.index" class="evidence-card" tabindex="-1">
                    <h3>{{ card.title }}</h3>
                    <dl v-if="card.metrics.length" class="evidence-card-metrics">
                      <div v-for="metric in card.metrics" :key="metric.key"><dt>{{ metric.label }}</dt><dd>{{ metric.value }}</dd></div>
                    </dl>
                    <dl v-if="card.fields.length" class="evidence-card-fields">
                      <div v-for="field in card.fields" :key="field.key"><dt>{{ field.label }}</dt><dd>{{ field.value }}</dd></div>
                    </dl>
                    <details v-if="card.references.length" class="agent-source-read">
                      <summary>单据引用</summary>
                      <dl class="evidence-card-fields">
                        <div v-for="field in card.references" :key="field.key"><dt>{{ field.label }}</dt><dd class="code">{{ field.value }}</dd></div>
                      </dl>
                    </details>
                    <button v-if="card.href" type="button" class="text-button evidence-card-link"
                      @click="openResultRecord(card.href)">打开当前收货单</button>
                  </li>
                </ol>
                <p v-else-if="evidence.page && !readingEvidence">当前没有可显示的明细行。</p>
                <button v-if="evidence.page?.next_cursor" type="button" :disabled="readingEvidence" @click="moreEvidence">更多明细</button>
              </section>
            </div>
          </dialog>

          <dialog v-if="hasQueryFilters" :id="filterDialogId" ref="filterDialog" class="agent-dialog agent-filter-dialog"
            :style="dialogBounds" :aria-labelledby="filterHeadingId" @cancel.stop.prevent="closeFilters()" @keydown.esc.stop>
            <header class="agent-dialog-header">
              <h2 :id="filterHeadingId">查询条件</h2>
              <button type="button" @click="closeFilters()">完成</button>
            </header>
            <div class="agent-dialog-body">
              <div v-if="filterOpen" class="agent-filters">
                <div v-if="showFilterSource" class="agent-filter-source">
                  <div>
                    <span class="agent-muted">{{ includeContext ? '引用来源' : '已移除引用' }}</span>
                    <strong>{{ contextLabel }}</strong>
                  </div>
                  <button type="button" class="quiet" @click="includeContext = !includeContext">{{ includeContext ? '移除引用' : '恢复引用' }}</button>
                </div>
                <template v-if="catalogue">
                  <label class="agent-warehouse-filter">仓库
                    <select ref="warehouseInput" v-model="warehouse" :disabled="busy || checkingWarehouses"
                      :aria-describedby="warehouseUnavailable ? warehouseNoticeId : undefined">
                      <option value="">{{ warehouseDefaultLabel }}</option>
                      <option v-if="warehouseUnavailable" :value="warehouse" disabled>原仓库不可用</option>
                      <option :value="allWarehouses">全部可见仓库</option>
                      <option v-for="item in warehouses" :key="item.id" :value="item.id">{{ item.name }}</option>
                    </select>
                  </label>
                  <CatalogueSelect v-model="product" :label="retryProductIds.length ? '更换商品' : '商品'" resource="skus"
                    :read="catalogue" :locked="busy || clearProduct" :empty-option="filterSource?.sku_ids?.length ? '沿用来源商品' : undefined" optional />
                  <p v-if="retryProducts.length && !product && !clearProduct" class="agent-muted">沿用商品：{{ retryProducts.map(item => item.name).join('、') }}</p>
                  <label class="agent-statement-toggle"><input v-model="clearProduct" type="checkbox" :disabled="busy"> 取消商品筛选（全部商品）</label>
                </template>
                <fieldset v-if="allowStatements" class="agent-statement">
                  <legend>渠道账单</legend>
                  <label class="agent-statement-toggle"><input v-model="useStatement" type="checkbox" :disabled="busy"> 随本次问题提交账单条件</label>
                  <div v-if="useStatement" class="agent-statement-fields">
                    <div class="agent-statement-field">
                      <label>商户引用 <input v-model="merchantRef" :aria-describedby="merchantHintId" maxlength="256" autocomplete="off" required></label>
                      <p :id="merchantHintId">向本企业的支付对账管理员索取已授权的商户引用，并按对账任务记录原样填写。</p>
                    </div>
                    <label>账单日 <input v-model="statementDate" type="date" required></label>
                    <label>账单类型
                      <select v-model="statementKind">
                        <option value="trade">交易</option>
                        <option value="fund_flow">资金流水</option>
                        <option value="settlement">清算</option>
                      </select>
                    </label>
                    <div class="agent-statement-field">
                      <label>账单范围 <input v-model="statementScope" :aria-describedby="statementScopeHintId" maxlength="256" autocomplete="off" required></label>
                      <p :id="statementScopeHintId" role="status">{{ statementScopeHints[statementKind] }} 签约配置无细分时填 <code>default</code>。</p>
                    </div>
                  </div>
                </fieldset>
              </div>
            </div>
          </dialog>

          <form class="agent-composer" @submit.prevent="send()">
            <div v-if="startsTask" class="agent-context"><span>本次另起查询</span></div>
            <div v-if="retryQuery" class="agent-context">
              <span>重问第 {{ retryQuery.turn }} 轮，沿用原查询条件{{ retryQuery.input.context.reference ? '和单据引用' : '' }}</span>
              <button type="button" class="quiet" @click="clearTaskContext">清除原查询条件</button>
            </div>
            <p v-if="retryScopePending" role="status" class="notice">正在核对原查询的仓库和商品权限。</p>
            <p v-if="retryWarehouseUnavailable || retryProductUnavailable" role="status" class="notice">
              <template v-if="!catalogue">请先授权进销存以核对原查询范围。</template>
              <template v-else>
                <span v-if="retryWarehouseUnavailable">原查询包含当前不可用的仓库，请改选仓库。 </span>
                <span v-if="retryProductUnavailable">原商品当前无法核对，请刷新查询条件或重新选择商品。</span>
              </template>
            </p>
            <div v-if="!retryQuery && resumeFrom" class="agent-context">
              <span>沿用第 {{ resumeFrom.turn }} 轮查询</span>
              <button type="button" class="quiet" @click="resumeFrom = undefined">移除历史查询</button>
            </div>
            <p v-if="warehouseUnavailable" :id="warehouseNoticeId" role="status" class="notice">
              {{ warehouseDirectoryError ? '无法核对原仓库权限。请刷新后重试或改选仓库。' : '原选仓库当前不可用。请选择有权限的仓库，其他查询条件会保留。' }}
            </p>
            <label :for="composer" class="visually-hidden">输入经营问题</label>
            <textarea :id="composer" ref="draftInput" v-model="draft" placeholder="输入经营问题…" maxlength="2000" rows="4"
              :aria-describedby="submissionProblem || submissionWaiting ? submissionMessage : undefined"
              @keydown.enter="onComposerEnter" />
            <div class="agent-composer-footer">
              <button v-if="hasQueryFilters" ref="filterButton" type="button" class="agent-filter-summary"
                :class="{ 'agent-filter-selected': filterSummary }" :aria-controls="filterDialogId" aria-haspopup="dialog" @click="openFilters">
                <strong>查询条件</strong>
                <span v-if="filterSummary" class="agent-filter-values" :title="filterSummary">{{ filterSummary }}</span>
                <span class="agent-link-arrow" aria-hidden="true" />
              </button>
              <button v-if="turns.length && !startsTaskByText" type="button" class="quiet agent-new-query" :disabled="busy"
                :aria-pressed="startNewTask" @click="toggleNewTask">另起查询</button>
              <button type="submit" class="agent-primary" :disabled="!canSend" :aria-busy="sending || undefined">发送</button>
            </div>
          </form>
        </div>
      </div>
    </template>
  </component>
</template>

<style scoped>
.agent { --agent-tint: var(--surface-subtle); --agent-accent: var(--accent); --agent-muted: var(--quiet); color: var(--ink); width: 100%; }
.agent-header, .agent-thread-bar, .agent-composer-footer { display: flex; align-items: center; justify-content: space-between; gap: 12px; }
.agent-header { flex-wrap: wrap; margin-bottom: 20px; padding-bottom: 14px; border-bottom: 1px solid var(--rule); }
.agent-header p, .agent-muted { color: var(--agent-muted); font-size: 13px; }
.agent-actions { display: flex; align-items: center; flex-wrap: wrap; gap: 8px; }
.agent-time-choices { display: grid; gap: 8px; margin-top: 10px; }
.agent-time-choices button { display: grid; gap: 4px; padding: 10px 14px; text-align: left; overflow-wrap: anywhere; justify-items: start; }
.agent-time-choices span { color: var(--agent-muted); font-size: 12px; font-weight: 400; }
.agent-conditions { margin: 8px 0 0; max-inline-size: 52rem; font-size: 13px; }
.agent-conditions summary, .agent-source-read summary {
  width: fit-content;
  padding: 8px 4px;
  cursor: pointer;
  color: var(--accent);
  font-weight: 500;
}
.agent-conditions h4 { margin: 8px 0 0; font-size: inherit; }
.agent-conditions dl { display: grid; grid-template-columns: minmax(5rem, max-content) 1fr; gap: 5px 14px; margin: 6px 0 8px; }
.agent-conditions dd { margin: 0; color: var(--agent-muted); }
.agent-history-view { block-size: 100%; display: grid; grid-template-rows: auto minmax(0, 1fr); }
.agent-history-workspace {
  display: grid;
  grid-template-columns: minmax(13rem, 19rem) minmax(0, 1fr);
  min-height: 0;
  gap: clamp(12px, 2vw, 32px);
}
.agent-history {
  padding: 6px;
  border: 1px solid var(--rule);
  border-radius: 12px;
  background: var(--surface);
  overflow: auto;
  overscroll-behavior: contain;
}
.agent-history ul, .agent-turns, .agent-facts { list-style: none; margin: 0; padding: 0; }
.agent-history li + li { border-top: 1px solid var(--rule); }
.agent-history li button {
  display: flex;
  flex-wrap: wrap;
  justify-content: space-between;
  align-items: baseline;
  gap: 3px 16px;
  text-align: left;
  width: 100%;
  min-height: 48px;
  padding: 8px 10px;
  background: transparent;
  border-color: transparent;
  border-radius: 8px;
  font-weight: 400;
}
.agent-history li button span {
  flex: 1 1 100%;
  min-width: 0;
  overflow: hidden;
  overflow-wrap: anywhere;
  display: -webkit-box;
  -webkit-box-orient: vertical;
  -webkit-line-clamp: 2;
  font-weight: 500;
}
.agent-history li button:hover:not(:disabled):not([aria-current]) { background: var(--surface-hover); }
.agent-history li button[aria-current] {
  background: var(--accent-soft);
  color: var(--accent);
}
.agent time { font-size: 12px; color: var(--agent-muted); }
.agent-history > button { margin-top: 8px; }
.agent-history-placeholder { max-width: 46rem; margin: 0 auto; text-align: center; }
.agent-thread { min-width: 0; max-width: 68rem; margin-inline: auto; }
.agent-history-workspace .agent-thread { display: flex; flex-direction: column; min-height: 0; width: 100%; }
.agent-history-workspace .agent-message-area {
  flex: 1 1 auto;
  min-height: 0;
  padding-inline: 4px;
  overflow: auto;
  overscroll-behavior: contain;
}
.agent-history-workspace .agent-composer { flex: 0 0 auto; margin-top: 12px; }
.agent-history-workspace .agent-composer textarea { min-height: 86px; max-height: 30dvh; }
.agent-thread-bar { flex-wrap: wrap; margin-bottom: 14px; min-height: 36px; }
.agent-thread-bar h2 { margin-right: auto; }
.agent-empty, .agent-authorize {
  padding: clamp(24px, 5vw, 52px) clamp(16px, 4vw, 44px);
  background: var(--agent-tint);
  border: 1px solid var(--rule);
  border-radius: 12px;
}
.agent-authorize { max-width: 560px; }
.agent-empty h3, .agent-reply h3, .agent-sources h4 { margin: 0; }
.agent-empty h3 { font-size: clamp(19px, 2.6vw, 24px); line-height: 1.35; }
.agent-empty p, .agent-authorize p { margin-top: 8px; color: var(--quiet); }
.agent-examples { margin-top: 22px; display: flex; flex-wrap: wrap; align-items: flex-start; gap: 8px; }
.agent-examples button {
  border: 1px solid var(--rule);
  padding: 0 14px;
  background: var(--surface);
  color: var(--ink-soft);
  text-align: left;
  border-radius: 8px;
  font-weight: 400;
}
.agent-examples button:hover:not(:disabled) {
  border-color: var(--accent-border);
  background: var(--accent-soft);
  color: var(--accent);
}
.agent-examples span { margin-inline-start: 6px; color: var(--accent); }
.agent-primary { background: var(--agent-accent); color: #ffffff; border-color: var(--agent-accent); padding-inline: 16px; }
.agent-primary:hover:not(:disabled) { background: var(--accent-hover); border-color: var(--accent-hover); }
.agent-authorize button { margin-top: 20px; }
.agent-turns { display: grid; gap: 20px; }
.agent-turns > li + li { padding-top: 18px; border-top: 1px solid var(--rule); }
.agent-question {
  max-width: 88%;
  margin-inline-start: auto;
  width: fit-content;
  padding: 10px 14px;
  border-radius: 10px;
  border: 1px solid var(--accent-border);
  background: var(--accent-soft);
  overflow-wrap: anywhere;
}
.agent-question time { display: block; margin-top: 4px; text-align: right; }
.agent-question p, .agent-answer { white-space: pre-wrap; }
.agent-answer { max-inline-size: 76ch; line-height: 1.75; }
.agent-reply { padding: 14px 0 4px; overflow-wrap: anywhere; }
.agent-reply-heading { display: flex; flex-wrap: wrap; align-items: center; gap: 10px; margin-bottom: 10px; }
.agent-reply-heading h3, .agent-sources h4 { font-size: 14px; font-weight: 600; color: var(--ink-soft); }
.agent-reply-heading p[role="status"] {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 2px 9px;
  border-radius: 6px;
  background: var(--accent-soft);
  color: var(--accent);
  font-size: 12px;
  font-weight: 500;
}
.agent-facts {
  margin: 0 0 8px;
  padding: 4px 12px;
  border-inline-start: 2px solid var(--rule);
}
.agent-facts li { display: flex; flex-wrap: wrap; align-items: baseline; gap: 3px 12px; padding: 4px 0; }
.agent-facts li span { color: var(--quiet); }
.agent-facts strong { font-weight: 600; }
.agent-facts small { font-weight: 400; color: var(--quiet); }
.agent-gaps, .agent-error {
  color: var(--warn-ink);
  background: var(--warn-bg);
  border: 1px solid var(--warn-border);
  border-radius: 8px;
  margin-block: 12px;
  padding: 10px 14px;
  font-size: 13px;
}
.agent-gaps ul { padding-inline-start: 18px; margin: 6px 0 2px; }
.agent-sources { max-inline-size: 52rem; margin: 8px 0 12px; }
.agent-source-group {
  margin-block-start: 4px;
  padding-block-start: 6px;
  border-block-start: 1px solid var(--rule);
}
.agent-source-group h5 {
  margin: 0;
  font-size: 12px;
  font-weight: 600;
  color: var(--quiet);
}
.agent-source-items { list-style: none; margin: 0; padding: 0; }
.agent-source-items li { display: flex; align-items: flex-start; flex-wrap: wrap; gap: 0 12px; padding-block: 4px; }
.agent-source-items li + li { border-block-start: 1px solid var(--rule); }
.agent-source-meta { flex: 1 1 12rem; min-width: 0; }
.agent-source-read summary { font-size: 12px; }
.agent-source-meta time { font-size: inherit; }
.agent-source-items .text-button { max-width: 100%; text-align: start; }
.agent-source-meta p, .agent-evidence p { color: var(--agent-muted); font-size: 13px; }
.agent-fullscreen {
  position: fixed;
  inset: 0;
  width: 100%;
  height: 100dvh;
  max-width: none;
  max-height: none;
  margin: 0;
  padding: clamp(16px, 4vw, 40px);
  border: 0;
  background: var(--surface);
  color: var(--ink);
  overscroll-behavior: contain;
}
.agent-preferences-page { background: var(--surface-subtle); }
.agent-preferences-content { max-width: 46rem; margin-inline: auto; }
.agent-dialog {
  position: fixed;
  inset: 0 auto 0 var(--dialog-center, 50%);
  transform: translateX(-50%);
  inline-size: min(var(--dialog-width, 42rem), calc(100vw - 16px));
  max-inline-size: none;
  max-block-size: min(84dvh, 48rem);
  margin: auto 0;
  border: 1px solid var(--rule);
  border-radius: 12px;
  padding: 0;
  background: var(--surface);
  color: var(--ink);
  box-shadow: var(--shadow-panel);
  overflow: hidden;
}
.agent-dialog[open] { display: flex; flex-direction: column; }
.agent-filter-dialog {
  inset-block: var(--filter-top, 0) var(--filter-bottom, 0);
  margin-block: 0;
  max-block-size: min(84dvh, 48rem, var(--filter-height, 84dvh));
}
.agent-dialog::backdrop { background: rgba(21, 33, 32, 0.28); }
.agent-dialog-header {
  display: flex;
  justify-content: space-between;
  align-items: center;
  flex-wrap: wrap;
  gap: 6px 14px;
  padding: 12px 16px;
  border-bottom: 1px solid var(--rule);
  background: var(--surface-subtle);
}
.agent-dialog-header h2 { margin: 0; font-size: 16px; overflow-wrap: anywhere; }
.agent-dialog-body {
  min-block-size: 0;
  overflow: auto;
  overscroll-behavior: contain;
  padding: 14px 16px 16px;
  overflow-wrap: anywhere;
}
.agent-result-body > .agent-answer:first-child, .agent-evidence > p:first-child { margin-top: 0; }
.agent-result-link, .agent-filter-summary {
  display: inline-flex;
  align-items: center;
  min-width: 0;
  gap: 8px;
  color: var(--agent-accent);
}
.agent-result-link {
  justify-content: start;
  max-inline-size: 100%;
  border-color: var(--rule);
  background: var(--agent-tint);
  text-align: start;
}
.agent-result-link small { color: var(--quiet); font-weight: 400; }
.agent-link-arrow {
  flex: 0 0 6px;
  width: 6px;
  height: 6px;
  border-right: 1.5px solid currentColor;
  border-top: 1.5px solid currentColor;
  transform: rotate(45deg);
  margin-inline: 3px;
}
.evidence-cards {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  gap: 10px;
  margin: 12px 0;
  padding: 0;
  list-style: none;
}
.evidence-card {
  min-width: 0;
  padding: 14px;
  border: 1px solid var(--rule);
  border-radius: 10px;
  background: var(--surface);
}
.evidence-card h3 { font-size: 15px; line-height: 1.4; }
.evidence-card-metrics, .evidence-card-fields {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(min(100%, 118px), 1fr));
  gap: 8px 14px;
  margin: 10px 0 0;
}
.evidence-card-metrics { padding: 8px 10px; border-radius: 6px; background: var(--agent-tint); }
.evidence-card dt { color: var(--quiet); font-size: 12px; }
.evidence-card dd { margin: 0; }
.evidence-card-metrics dd { font-size: 16px; font-weight: 600; }
.evidence-card-fields dd { font-size: 13px; }
.evidence-card details[open] .evidence-card-fields { grid-template-columns: repeat(auto-fit, minmax(min(100%, 205px), 1fr)); }
.evidence-card-link { color: var(--accent); font-size: 13px; font-weight: 500; }
.agent-composer {
  background: var(--surface);
  border: 1px solid var(--control);
  border-radius: 12px;
  padding: 10px 12px;
  margin-top: 18px;
  transition: border-color 150ms ease, box-shadow 150ms ease;
}
.agent-composer:focus-within {
  border-color: var(--accent);
  box-shadow: 0 0 0 3px rgba(23, 109, 100, 0.12);
}
.agent-composer textarea {
  display: block;
  background: transparent;
  font: inherit;
  width: 100%;
  resize: vertical;
  border: 0;
  min-height: 112px;
  padding: 8px 4px;
  line-height: 1.6;
  color: var(--ink);
  outline: none;
}
.agent-composer-footer {
  gap: 8px;
  padding-top: 8px;
  border-top: 1px solid var(--rule);
}
.agent-composer-footer > :is(.agent-new-query, .agent-primary) { flex: 0 0 auto; white-space: nowrap; }
.agent-composer-footer .agent-primary { margin-inline-start: auto; }
.agent-filter-summary {
  justify-content: flex-start;
  border-color: transparent;
  border-radius: 6px;
  padding-inline: 6px 10px;
  background: transparent;
  text-align: start;
}
.agent-filter-summary:hover, .agent-filter-selected { background: var(--agent-tint); }
.agent-filter-summary strong { flex: 0 0 auto; font-size: 13px; white-space: nowrap; }
.agent-filter-values {
  min-inline-size: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--ink-soft);
  font-size: 13px;
  font-weight: 400;
}
.agent-filter-summary .agent-link-arrow { margin-inline-start: auto; }
.agent-context, .agent-filters { display: flex; flex-wrap: wrap; align-items: flex-start; gap: 8px; padding: 4px 4px 8px; }
.agent-context { align-items: center; color: var(--agent-accent); font-size: 13px; font-weight: 500; }
.agent-filters {
  align-items: end;
  gap: 10px 12px;
  padding: 0;
}
.agent-filter-source {
  display: flex;
  flex: 1 1 100%;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 4px 12px;
  padding-bottom: 8px;
  border-bottom: 1px solid var(--rule);
}
.agent-filter-source strong { display: block; font-size: 13px; overflow-wrap: anywhere; }
.agent-filters label { display: grid; gap: 3px; font-size: 12px; color: var(--quiet); font-weight: 500; }
.agent-warehouse-filter { flex: 1 1 148px; min-width: min(100%, 132px); }
.agent-filters .agent-muted { flex-basis: 100%; }
.agent-statement { flex-basis: 100%; min-width: 0; margin: 0; border: 0; border-top: 1px solid var(--rule); padding: 10px 0 0; }
.agent-statement legend { font-weight: 600; font-size: 13px; color: var(--ink-soft); }
.agent-filters .agent-statement-toggle { display: flex; align-items: center; font-size: 13px; color: var(--ink-soft); }
.agent-filters > .agent-statement-toggle { flex-basis: 100%; }
.agent-statement-fields { display: grid; align-items: start; gap: 10px; grid-template-columns: repeat(auto-fit, minmax(min(100%, 148px), 1fr)); }
.agent-statement-field p { margin-top: 3px; font-size: 12px; color: var(--quiet); overflow-wrap: anywhere; }

.agent-filters :deep(.catalogue-select) {
  flex: 1 1 300px;
  min-width: 0;
  max-width: 100%;
  grid-template-columns: repeat(auto-fit, minmax(min(100%, 134px), 1fr));
  gap: 6px 8px;
}
.agent-filters :deep(.catalogue-field) { gap: 3px; }
.agent-filters :deep(.search) { gap: 4px; }
.agent-filters :is(input, select), .agent-filters :deep(:is(input, select)) { padding-inline: 8px; }
@media (pointer: fine) {
  .agent-context, .agent-filters, .agent-filter-summary, .agent-new-query, .agent-conditions, .agent-source-read { --control-size: 36px; }
}
.agent-panel { margin: 0; min-width: 0; max-width: none; padding: 20px; border: 0; background: var(--surface); overflow: auto; overscroll-behavior: contain; }
.agent-panel-side {
  position: sticky;
  inset: 16px auto auto;
  max-height: calc(100dvh - 32px);
  border: 1px solid var(--rule);
  border-radius: 12px;
  box-shadow: var(--shadow-panel);
}
.agent-panel-modal { position: fixed; inset: 0; height: 100dvh; max-height: none; }
.agent-panel-modal::backdrop { background: rgba(21, 33, 32, 0.28); backdrop-filter: blur(2px); }
.agent-panel-page { padding: 0; overflow: visible; }
@media (max-width: 640px) {
  .agent-composer textarea { font-size: 16px; }
  .agent-history-workspace { grid-template-columns: minmax(0, 1fr); grid-template-rows: minmax(0, min(20dvh, 9rem)) minmax(0, 1fr); }
}
@media (max-width: 400px) {
  .agent-panel-modal { padding: 14px; }
  .agent-thread-bar { gap: 4px; }
  .agent-thread-bar button { padding-inline: 8px; }
}
</style>
