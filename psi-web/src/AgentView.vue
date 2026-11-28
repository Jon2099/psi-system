<script setup lang="ts">
import type { AgentApi, ConditionSource, Context, PaymentStatement, Conversation, Evidence, EvidencePage, Page, QueryCondition, Run, Turn, Window } from './agent-api'
import type { AgentSubmission } from './agent-submissions'
import type { ScopedRead } from './api'
import type { Item } from './types'
import { computed, nextTick, onMounted, onUnmounted, reactive, ref, shallowRef, useId, watch } from 'vue'
import { active, agentError, runError } from './agent-api'
import { consumeEvents } from './agent-events'
import { allPages, ApiError } from './api'
import { agentScopes, servicePaths } from './config'
import { displayTime, displayTimestamp } from './format'
import { navigate } from './navigation'
import AgentPreferences from './AgentPreferences.vue'
import CatalogueSelect from './CatalogueSelect.vue'

const props = defineProps<{
  api?: AgentApi
  organization: string
  orgId: string
  panelMode?: 'side' | 'modal' | 'inline' | 'page'
  preferencesPage?: boolean
  navigationRevision?: number
  pending?: boolean
  authorizationNotice?: string
  context?: Context
  contextLabel?: string
  catalogue?: ScopedRead
  canOpenPurchasePayment?: boolean
}>()
const emit = defineEmits<{ authorize: [], close: [], openPurchasePayment: [order: string], showPreferences: [], showConversation: [] }>()
const heading = useId()
const titleElement = ref<HTMLElement>()
const composer = useId()
const submissionMessage = useId()
const evidenceHeadingId = useId()
const draftInput = ref<HTMLTextAreaElement>()
const latest = ref<HTMLElement>()
const evidenceHeading = ref<HTMLElement>()
const messageElement = ref<HTMLElement>()
const conversations = shallowRef<Conversation[]>([])
const conversation = ref('')
const directoryCursor = ref('')
const messageCursor = ref('')
const turns = shallowRef<Turn[]>([])
const announcement = ref('')
const stage = shallowRef<Record<string, string>>({})
const draft = ref('')
const includeContext = ref(true)
const selection = shallowRef<{ text: string, run: string, context?: Context }>()
const resumeFrom = shallowRef<{ run: string, turn: number }>()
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
const showHistory = ref(false)
const showFilters = ref(false)
const allowStatements = agentScopes.split(/\s+/).includes('payment.differences.read')
const useStatement = ref(false)
const merchantRef = ref('')
const statementDate = ref('')
const statementKind = ref<PaymentStatement['report_kind']>('trade')
const statementScope = ref('')
const selectedStatement = computed<PaymentStatement | undefined>(() => {
  if (!useStatement.value || !merchantRef.value.trim() || !statementDate.value || !statementScope.value.trim()) return
  return {
    merchant_ref: merchantRef.value.trim(),
    statement_date: statementDate.value,
    report_kind: statementKind.value,
    report_scope: statementScope.value.trim(),
  }
})
const showSettings = ref(false)
const allWarehouses = '__visible_warehouses__'
const warehouse = ref('')
const warehouseInput = ref<HTMLSelectElement>()
const product = shallowRef<Item>()
const clearProduct = ref(false)
const warehouses = shallowRef<Item[]>([])
const evidence = shallowRef<{ run: string, item: Evidence, page?: EvidencePage }>()
let evidenceTrigger: HTMLButtonElement | undefined
const evidenceError = ref('')
const readingEvidence = ref(false)
let lifetime = new AbortController()
let dialogue = new AbortController()
let evidenceRequest = new AbortController()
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
  base_unit: '单位', delta_qty: '数量变化', delta_value_minor: '货值变化（分）',
  internal_no: '批次编号', loss_reason_code: '报损原因', quality: '库存状态',
  doc_line_id: '单据行引用', original_line_id: '原单行引用',
  item_id: '往来行', posting_id: '过账凭证', line_id: '源单行', allocation_id: '核销记录',
  settlement_id: '付款凭证', reverses_allocation_id: '原核销记录', entry_type: '凭证类型',
  original_minor: '原额（分）', applied_minor: '已核销（分）', unapplied_minor: '未核销（分）',
  amount_minor: '金额（分）', source: '资金来源', direction: '方向', status: '状态',
  debit: '借方依据', credit: '贷方依据',
}
const financeValues: Record<string, string> = {
  bank: '银行', cash: '现金', payment: '渠道', reversal: '冲销',
  forward: '核销', reverse: '反核销', out: '付款', in: '收款',
  receipt: '收货应付', purchase_return: '退货贷项', posted: '已入账', reversed: '已冲销',
}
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

const detailFields = computed(() => Object.keys(detailLabels).filter(field =>
  evidence.value?.page?.items.some(row => row[field] !== undefined && row[field] !== null)))
const evidenceTitle = computed(() => {
  const item = evidence.value?.item
  if (!item) return ''
  if (item.tool === 'inventory_evidence_page') return '报损单明细'
  if (item.display_label) return `${item.display_label} · 明细`
  return `${sourceNames[item.source] ?? item.source}${item.source === 'finance-server' ? '证据明细' : '快照明细'}`
})
const warehouseNames = computed(() => new Map(warehouses.value.map(item => [item.id, item.name])))

function interval(window: Window): string {
  const start = displayTime(window.start_inclusive, window.timezone, true)
  const end = displayTime(window.end_exclusive, window.timezone, true)
  return `${start} 至 ${end}（截止不含，${window.timezone}）`
}

function cutoffLabel(cutoff: NonNullable<Evidence['cutoff']>): string {
  return `${displayTime(cutoff.end_exclusive, cutoff.timezone, true)}（截止不含，${cutoff.timezone}）`
}

function cell(key: string, value: unknown): string {
  if ((key === 'debit' || key === 'credit') && value && typeof value === 'object') {
    const side = value as { kind?: string, id?: string }
    if (side.id) return `${side.kind === 'settlement' ? '资金凭证' : '往来行'} ${side.id}`
  }
  if (typeof value !== 'string' && typeof value !== 'number' && typeof value !== 'boolean') return '—'
  if (key === 'posted_at' && typeof value === 'string') {
    const page = evidence.value?.page
    return displayTimestamp(value, page?.window?.timezone ?? page?.cutoff?.timezone, true)
  }
  if (key === 'warehouse_id' && typeof value === 'string') return warehouseNames.value.get(value) || value
  if (key === 'doc_kind') {
    if (value === 'loss') return '报损'
    if (value === 'reversal' && evidence.value?.item.tool === 'inventory_evidence_page') return '报损冲销'
  }
  if (evidence.value?.item.source === 'finance-server' && typeof value === 'string' && Object.hasOwn(financeValues, value)) {
    return financeValues[value]
  }
  return String(value)
}

function updateConversationUrl(id: string, mode: 'push' | 'replace' = 'replace'): void {
  if (props.panelMode) return
  const url = new URL(location.href)
  if (id) url.searchParams.set('conversation', id)
  else url.searchParams.delete('conversation')
  navigate(url, mode)
}

function resetDialogue(): void {
  resumeFrom.value = undefined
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
  closeEvidence()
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
    if (!evidence.value) (trigger?.isConnected ? trigger : titleElement.value)?.focus()
  })
}

async function list(append = false): Promise<void> {
  const api = props.api
  if (!api) return
  const signal = lifetime.signal
  const cursor = append ? directoryCursor.value : ''
  try {
    const params = new URLSearchParams({ limit: '25' })
    if (cursor) params.set('cursor', cursor)
    const page = await api.read<Page<Conversation>>(`conversations?${params}`, signal)
    signal.throwIfAborted()
    conversations.value = append ? [...conversations.value, ...page.items] : page.items
    directoryCursor.value = page.next_cursor || ''
  }
  catch (error) {
    if (signal.aborted) return
    if (append && error instanceof ApiError && error.code === 'CURSOR_EXPIRED') await list()
    else banner.value = agentError(error)
  }
}

async function open(id: string, preserveDraft = false, mode: 'push' | 'replace' = 'replace'): Promise<void> {
  resetDialogue()
  if (!preserveDraft) draft.value = ''
  conversation.value = id
  pendingSubmission.value = props.api?.submissions.get(id)
  updateConversationUrl(id, mode)
  showHistory.value = false
  banner.value = ''
  if (id) await loadTurns()
}

function selectConversation(id: string): void {
  if (conversation.value === id) showHistory.value = false
  else void open(id, false, 'push')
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
    const text = turn.status === 'failed' ? runError(turn.error_code) : turn.answer?.text
    return `第 ${turn.turn_seq} 轮${statusText[turn.status]}。${text ?? ''}`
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
  if (!append && !keepEvidence) closeEvidence()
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
  const source = startsTask.value ? undefined : resumeFrom.value?.run
  const reply = source || startsTask.value ? undefined : choice?.run ?? typedReplyTo(text)
  const historyReply = reply && currentClarification.value?.run_id === reply
    && currentClarification.value?.answer?.history_choices?.length
  const context = { ...(includeContext.value && !source && !historyReply ? props.context : undefined), ...choice?.context }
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
  if (selectedStatement.value) context.payment_statement = selectedStatement.value
  return JSON.stringify({
    text,
    context,
    reply_to_run_id: reply,
    resume_from_run_id: source,
    start_new_task: startNewTask.value || undefined,
  })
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
  let checkDetailsFirst = resume
  if (resume) progress('正在更新处理进度')
  void (async () => {
    while (!signal.aborted) {
      const canStream = !checkDetailsFirst && !entry.pollDetails && !entry.terminalEvent && performance.now() >= entry.retryStreamAt
      let retryDelay = canStream || checkDetailsFirst ? 400 : 1800
      checkDetailsFirst = false
      const previousCursor = entry.cursor
      if (canStream) {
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
  void details(run, item)
  evidenceTrigger = trigger
  const signal = evidenceRequest.signal
  void nextTick(() => {
    if (!signal.aborted) evidenceHeading.value?.focus()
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
    location.assign(url)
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
  startNewTask.value = false
  resumeFrom.value = undefined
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

function retryTurn(turn: Turn): void {
  suggest(turn.text)
  startNewTask.value = turn.start_new_task ?? false
}

function canResumeTurn(turn: Turn): boolean {
  return turn.status === 'completed' && !!turn.answer?.evidence.some(item =>
    item.window && ['inventory_period_summary', 'inventory_loss_ranking', 'inventory_evidence_page'].includes(item.tool || ''))
}

function resumeTurn(turn: Turn, question?: string): void {
  const hadNewTask = startsTask.value
  startNewTask.value = false
  const hadChoice = selection.value?.text === draft.value
  selection.value = undefined
  resumeFrom.value = { run: turn.run_id, turn: turn.turn_seq }
  clearFilters()
  if (question || hadChoice || hadNewTask || !draft.value.trim()) draft.value = question ?? '沿用这一轮查询'
  void nextTick(() => draftInput.value?.focus())
}

async function refreshWarehouses(): Promise<void> {
  const read = props.catalogue
  if (!read) return
  const signal = lifetime.signal
  try {
    const items = await allPages<Item>((path, query) => read(path, signal, query), 'warehouses')
    if (!signal.aborted) warehouses.value = items
  }
  catch { /* The Agent checks warehouse permissions again when sending the query. */ }
}

function chooseWarehouse(run: string): void {
  warehouse.value = ''
  warehouses.value = []
  suggest('按已选范围继续', run)
  showFilters.value = true
  void refreshWarehouses()
  void nextTick(() => warehouseInput.value?.focus())
}

async function foreground(): Promise<void> {
  if (!document.hidden && props.api) {
    syncSubmissionWait()
    await Promise.all([list(), loadTurns()])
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

function restoreConversation(preserveDraft: boolean): void {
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
  warehouses.value = []
  showSettings.value = false
  if (!api) return
  void refreshWarehouses()
  await list()
  if (signal.aborted) return
  if (props.panelMode) {
    const recent = conversations.value[0]
    if (recent && (recent.active_run_id || api.submissions.get(recent.conversation_id))) await open(recent.conversation_id, true)
  }
  else restoreConversation(true)
}, { immediate: true })

watch(() => props.navigationRevision, () => {
  if (props.api && !props.panelMode) restoreConversation(false)
})

watch(() => props.preferencesPage, (show) => {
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
  focused?.focus({ preventScroll: true })
}

function closePanelFromKey(event: KeyboardEvent): void {
  if (props.panelMode && props.panelMode !== 'modal' && !event.defaultPrevented && !event.isComposing) {
    event.preventDefault()
    emit('close')
  }
}

watch(() => props.panelMode, showPanel, { flush: 'post' })
onMounted(() => {
  document.addEventListener('visibilitychange', foreground)
  showPanel()
})
onUnmounted(() => {
  document.removeEventListener('visibilitychange', foreground)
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
      'agent-panel-side': panelMode === 'side' || panelMode === 'inline',
      'agent-panel-modal': panelMode === 'modal',
      'agent-panel-page': panelMode === 'page',
    }"
    :data-ui="panelMode ? '' : undefined" :aria-labelledby="heading" @cancel.prevent="emit('close')" @keydown.esc="closePanelFromKey">
    <p class="visually-hidden" role="status" aria-atomic="true">{{ announcement }}</p>
    <header class="agent-header">
      <div>
        <h1 :id="heading" ref="titleElement" tabindex="-1">{{ preferencesPage ? '个人偏好' : '经营对话' }}</h1>
        <p>{{ organization }}<template v-if="!preferencesPage"> <span aria-hidden="true">·</span> 只读查询</template></p>
      </div>
      <div class="agent-actions">
        <template v-if="!panelMode">
          <button v-if="preferencesPage" type="button" @click="emit('showConversation')">返回对话</button>
          <button v-else type="button" @click="emit('showPreferences')">个人偏好</button>
        </template>
        <button v-else-if="api" type="button" :aria-expanded="showSettings" @click="showSettings = !showSettings">个人偏好</button>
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
      <AgentPreferences v-if="preferencesPage || showSettings" class="agent-settings" :api="api" :catalogue="catalogue" />

      <div v-show="!preferencesPage" class="agent-layout">
        <aside class="agent-directory" :class="{ 'agent-directory-open': showHistory }" aria-label="对话历史">
          <div class="agent-directory-title"><h2>历史对话</h2><button type="button" :disabled="busy || submissionWaiting" @click="newConversation">新对话</button></div>
          <p v-if="!conversations.length" class="agent-muted">暂无对话</p>
          <ul v-else>
            <li v-for="item in conversations" :key="item.conversation_id">
              <button type="button" :disabled="sending || creating" :aria-current="conversation === item.conversation_id ? 'true' : undefined" @click="selectConversation(item.conversation_id)">
                <span>{{ item.title }}</span><time :datetime="item.last_activity_at">{{ displayTimestamp(item.last_activity_at) }}</time>
              </button>
            </li>
          </ul>
          <button v-if="directoryCursor" type="button" class="quiet" @click="list(true)">更多对话</button>
        </aside>

        <div class="agent-thread">
          <div class="agent-thread-bar">
            <button class="agent-mobile-history" type="button" :aria-expanded="showHistory" @click="showHistory = !showHistory">历史对话</button>
            <h2>{{ conversation ? '本次对话' : '新对话' }}</h2>
            <div v-if="conversation" class="agent-actions">
              <button type="button" class="quiet" :disabled="busy" @click="loadTurns()">刷新</button>
              <button type="button" class="quiet" :disabled="busy" @click="remove">删除</button>
            </div>
          </div>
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
              <div class="agent-question"><p>{{ turn.text }}</p><time :datetime="turn.received_at">{{ displayTimestamp(turn.received_at) }}</time></div>
              <div class="agent-reply">
                <div class="agent-reply-heading">
                  <h3>{{ turn.status === 'clarification' ? '请确认查询条件' : '经营助手' }}</h3>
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
                  <p class="agent-answer">{{ turn.answer.text }}</p>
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
                  <ul v-if="turn.answer.facts.length" class="agent-facts" aria-label="核验事实">
                    <li v-for="(fact, index) in turn.answer.facts" :key="index"><span>{{ factLabel(fact.label, fact.evidence_id, turn.answer.evidence) }}</span><strong>{{ fact.value }}<small v-if="fact.unit"> {{ fact.unit }}</small></strong></li>
                  </ul>
                  <details v-if="turn.condition_sources && Object.keys(turn.condition_sources).length" class="agent-conditions">
                    <summary>查询条件来源</summary>
                    <dl>
                      <template v-for="(source, field) in turn.condition_sources" :key="field">
                        <dt v-if="source">{{ conditionNames[field] }}</dt><dd v-if="source">{{ conditionSourceNames[source] }}</dd>
                      </template>
                    </dl>
                  </details>
                  <div v-if="turn.answer.missing.length" class="agent-gaps">
                    <strong>未覆盖</strong>
                    <ul><li v-for="gap in turn.answer.missing" :key="gap">{{ gap }}</li></ul>
                    <button v-if="currentClarification?.run_id === turn.run_id" type="button" class="quiet"
                      :disabled="busy" @click="loadTurns()">刷新查询条件</button>
                  </div>
                  <section v-if="turn.answer.evidence.length" class="agent-sources">
                    <h4>数据来源</h4>
                    <section v-for="[source, items] in evidenceBySource(turn.answer.evidence)" :key="source" class="agent-source-group">
                      <h5>{{ sourceNames[source] ?? source }}</h5>
                      <ul class="agent-source-items">
                        <li v-for="item in items" :key="item.evidence_id">
                          <div class="agent-source-meta">
                            <strong>{{ evidenceLabel(item, turn.answer.evidence) }}</strong>
                            <p>读取于 <time :datetime="item.read_at">{{ displayTimestamp(item.read_at) }}</time></p>
                            <p v-if="item.window">{{ item.period_role === 'primary' ? '本期 · ' : item.period_role === 'comparison' ? '对照期 · ' : '' }}{{ interval(item.window) }}</p>
                            <p v-if="item.cutoff">历史截止 {{ cutoffLabel(item.cutoff) }}</p>
                            <p v-if="item.warehouse_ids?.length">{{ item.group_by === 'warehouse' ? '仓库分项' : item.warehouse_scope === 'enterprise' ? '企业全仓' : item.warehouse_scope === 'selected_warehouses' ? '可见仓合计' : '仓库范围' }} {{ item.warehouse_ids.map(id => warehouseNames.get(id) || id).join('、') }}</p>
                            <p v-if="item.source_watermark">数据水位 {{ item.source_watermark }}</p>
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
                    <button type="button" @click="emit('openPurchasePayment', turn.answer.action.order_id)">前往财务办理采购付款</button>
                  </div>
                </template>
                <p v-else-if="turn.status === 'failed'" class="agent-error">
                  {{ runError(turn.error_code) }}
                  <button v-if="turn.error_code === 'CLARIFICATION_CHANGED'" type="button" class="quiet" @click="loadTurns()">刷新查询条件</button>
                  <button v-else type="button" class="quiet" @click="retryTurn(turn)">重新提问</button>
                </p>
                <p v-else-if="turn.status === 'cancelled'">已停止查询。</p>
              </div>
            </li>
          </ol>
          <div ref="latest" />
          <button v-if="messageCursor" type="button" class="quiet" :disabled="opening" @click="loadTurns({ append: true })">加载较早消息</button>

          <section v-if="evidence" :aria-labelledby="evidenceHeadingId" class="agent-evidence">
            <div class="agent-thread-bar">
              <h2 :id="evidenceHeadingId" ref="evidenceHeading" tabindex="-1">{{ evidenceTitle }}</h2>
              <button type="button" @click="closeEvidence(true)">关闭明细</button>
            </div>
            <p v-if="evidence.page?.window">{{ interval(evidence.page.window) }}</p>
            <p v-if="evidence.page?.cutoff">历史截止 {{ cutoffLabel(evidence.page.cutoff) }}</p>
            <p v-if="evidence.page">原证据读取于 <time :datetime="evidence.page.read_at">{{ displayTimestamp(evidence.page.read_at) }}</time></p>
            <p v-if="evidence.page?.items.some(row => row.simulated === true)" class="agent-gaps">模拟回执，仅供联调。</p>
            <p v-if="evidence.page?.restricted_fields?.includes('cost')">当前权限下成本金额不可见。</p>
            <p v-if="evidence.page?.restricted_fields?.includes('content')">部分明细按当前内容策略隐藏。</p>
            <p v-if="readingEvidence" role="status">正在核对证据…</p>
            <p v-if="evidenceError" class="agent-error" role="alert">{{ evidenceError }} <button type="button" @click="details(evidence.run, evidence.item)">重试读取</button></p>
            <div v-if="detailFields.length" class="table-scroll" role="region" tabindex="0" aria-label="证据明细，可横向滚动">
              <table><thead><tr><th v-for="key in detailFields" :key="key" scope="col">{{ detailLabels[key] }}</th>
                <th v-if="evidence.page?.items.some(rowRecord)" scope="col">原单</th></tr></thead>
                <tbody><tr v-for="(row, index) in evidence.page?.items" :key="index">
                  <template v-for="key in detailFields" :key="key">
                    <th v-if="key === 'doc_no' && row[key]" scope="row">{{ cell(key, row[key]) }}</th>
                    <td v-else>{{ cell(key, row[key]) }}</td>
                  </template>
                  <td v-if="evidence.page?.items.some(rowRecord)"><a v-if="rowRecord(row)" :href="rowRecord(row)">打开当前收货单</a></td></tr></tbody>
              </table>
            </div>
            <p v-else-if="evidence.page && !readingEvidence">当前没有可显示的明细行。</p>
            <button v-if="evidence.page?.next_cursor" type="button" :disabled="readingEvidence" @click="details(evidence.run, evidence.item, true)">更多明细</button>
          </section>

          <form class="agent-composer" @submit.prevent="send()">
            <div v-if="startsTask" class="agent-context"><span>本次另起查询</span></div>
            <div v-if="resumeFrom" class="agent-context">
              <span>沿用第 {{ resumeFrom.turn }} 轮查询</span>
              <button type="button" class="quiet" @click="resumeFrom = undefined">移除历史查询</button>
            </div>
            <div v-else-if="contextLabel && includeContext" class="agent-context"><span>本次引用 {{ contextLabel }}</span><button type="button" class="quiet" @click="includeContext = false">移除引用</button></div>
            <button v-else-if="contextLabel" type="button" class="quiet" @click="includeContext = true">恢复引用 {{ contextLabel }}</button>
            <div v-if="showFilters && (catalogue || allowStatements)" class="agent-filters">
              <template v-if="catalogue">
                <label>仓库
                  <select ref="warehouseInput" v-model="warehouse" :disabled="busy">
                    <option value="">{{ startsTask ? '使用个人偏好' : resumeFrom ? '沿用历史查询' : '沿用会话或个人偏好' }}</option>
                    <option :value="allWarehouses">全部可见仓库</option>
                    <option v-for="item in warehouses" :key="item.id" :value="item.id">{{ item.name }}</option>
                  </select>
                </label>
                <CatalogueSelect v-model="product" label="商品" resource="skus" :read="catalogue" :locked="busy || clearProduct" optional />
                <label class="agent-statement-toggle"><input v-model="clearProduct" type="checkbox" :disabled="busy"> 取消商品筛选（全部商品）</label>
              </template>
              <fieldset v-if="allowStatements" class="agent-statement">
                <legend>渠道账单</legend>
                <label class="agent-statement-toggle"><input v-model="useStatement" type="checkbox" :disabled="busy"> 随本次问题提交账单条件</label>
                <div v-if="useStatement" class="agent-statement-fields">
                  <label>商户引用 <input v-model="merchantRef" maxlength="256" autocomplete="off" required></label>
                  <label>账单日 <input v-model="statementDate" type="date" required></label>
                  <label>账单类型
                    <select v-model="statementKind">
                      <option value="trade">交易</option>
                      <option value="fund_flow">资金流水</option>
                      <option value="settlement">清算</option>
                    </select>
                  </label>
                  <label>账单范围 <input v-model="statementScope" maxlength="256" autocomplete="off" required></label>
                </div>
              </fieldset>
            </div>
            <label :for="composer" class="visually-hidden">输入经营问题</label>
            <textarea :id="composer" ref="draftInput" v-model="draft" placeholder="输入经营问题…" maxlength="2000" rows="2"
              :aria-describedby="submissionProblem || submissionWaiting ? submissionMessage : undefined"
              @keydown.meta.enter.prevent="send()" @keydown.ctrl.enter.prevent="send()" />
            <div class="agent-composer-footer">
              <button v-if="catalogue || allowStatements" type="button" class="quiet" :aria-expanded="showFilters" @click="showFilters = !showFilters">查询条件{{ warehouse || product || clearProduct || selectedStatement ? ' · 已选择' : '' }}</button>
              <button v-if="turns.length && !startsTaskByText" type="button" class="quiet" :disabled="busy" :aria-pressed="startNewTask" @click="toggleNewTask">另起查询</button>
              <button type="submit" class="agent-primary" :disabled="!canSend">{{ sending ? '正在发送…' : '发送问题' }} <span aria-hidden="true">↑</span></button>
            </div>
          </form>
        </div>
      </div>
    </template>
  </component>
</template>

<style scoped>
.agent { --agent-tint: var(--surface-subtle); --agent-accent: var(--accent); --agent-muted: var(--quiet); color: var(--ink); width: 100%; }
.agent-header, .agent-thread-bar, .agent-directory-title, .agent-composer-footer { display: flex; align-items: center; justify-content: space-between; gap: 12px; }
.agent-header { flex-wrap: wrap; margin-bottom: 20px; padding-bottom: 14px; border-bottom: 1px solid var(--rule); }
.agent-header p, .agent-muted { color: var(--agent-muted); font-size: 13px; }
.agent-actions { display: flex; align-items: center; flex-wrap: wrap; gap: 8px; }
.agent-time-choices { display: grid; gap: 8px; margin-top: 10px; }
.agent-time-choices button { display: grid; gap: 4px; padding: 10px 14px; text-align: left; overflow-wrap: anywhere; justify-items: start; }
.agent-time-choices span { color: var(--agent-muted); font-size: 12px; font-weight: 400; }
.agent-conditions { margin: 14px 0; border: 1px solid var(--rule); border-radius: 8px; padding: 4px 14px 10px; font-size: 13px; background: var(--surface); }
.agent-conditions summary { cursor: pointer; font-weight: 500; color: var(--ink-soft); padding-block: 8px; }
.agent-conditions dl { display: grid; grid-template-columns: minmax(5rem, max-content) 1fr; gap: 6px 14px; margin: 8px 0 4px; padding-top: 8px; border-top: 1px solid var(--rule); }
.agent-conditions dd { margin: 0; color: var(--agent-muted); }
.agent-layout { display: grid; align-items: start; grid-template-columns: minmax(180px, 228px) minmax(0, 1fr); gap: clamp(16px, 2.8vw, 32px); }
.agent-directory {
  position: sticky;
  top: 14px;
  max-height: calc(100dvh - 28px);
  overflow: auto;
  background: var(--agent-tint);
  border: 1px solid var(--rule);
  padding: 14px 12px;
  border-radius: 12px;
  min-width: 0;
}
.agent-directory-title { align-items: center; padding-inline: 4px; }
.agent-directory-title h2 { font-size: 14px; color: var(--ink-soft); }
.agent-directory-title button { border-color: var(--rule); background: var(--surface); font-size: 13px; padding: 0 10px; }
.agent-directory ul, .agent-turns, .agent-facts { list-style: none; margin: 0; padding: 0; }
.agent-directory ul { margin: 12px 0 6px; display: grid; gap: 4px; }
.agent-directory li button {
  display: grid;
  justify-items: start;
  gap: 3px;
  text-align: left;
  width: 100%;
  min-height: 48px;
  padding: 8px 10px;
  background: transparent;
  border-color: transparent;
  border-radius: 8px;
  font-weight: 400;
}
.agent-directory li button span { width: 100%; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; font-weight: 500; }
.agent-directory li button:hover:not(:disabled):not([aria-current]) { background: var(--surface-hover); }
.agent-directory li button[aria-current] {
  background: var(--surface);
  color: var(--accent);
  box-shadow: 0 1px 3px rgba(21, 33, 32, 0.06);
}
.agent time { font-size: 12px; color: var(--agent-muted); }
.agent-directory > p { margin: 14px 6px; }
.agent-thread { min-width: 0; }
.agent-thread-bar { flex-wrap: wrap; margin-bottom: 14px; min-height: 36px; }
.agent-thread-bar h2 { margin-right: auto; }
.agent-mobile-history { display: none; }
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
  margin: 14px 0;
  background: var(--agent-tint);
  border: 1px solid var(--rule);
  border-radius: 10px;
  padding: 4px 16px;
}
.agent-facts li { display: flex; justify-content: space-between; align-items: baseline; gap: 14px; padding: 10px 0; }
.agent-facts li + li { border-top: 1px solid var(--rule); }
.agent-facts li span { color: var(--quiet); }
.agent-facts strong { text-align: end; font-weight: 600; }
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
.agent-sources { max-inline-size: 52rem; margin-top: 16px; }
.agent-source-group {
  margin-block-start: 10px;
  border: 1px solid var(--rule);
  border-radius: 8px;
  overflow: hidden;
  background: var(--surface);
}
.agent-source-group h5 {
  margin: 0;
  padding: 6px 12px;
  background: var(--agent-tint);
  border-bottom: 1px solid var(--rule);
  font-size: 12px;
  font-weight: 600;
  color: var(--quiet);
}
.agent-source-items { list-style: none; margin: 0; padding: 0 12px; }
.agent-source-items li { display: flex; align-items: flex-start; flex-wrap: wrap; gap: 4px 12px; padding-block: 10px; }
.agent-source-items li + li { border-block-start: 1px solid var(--rule); }
.agent-source-meta { flex: 1 1 18rem; min-width: 0; }
.agent-source-meta time { font-size: inherit; }
.agent-source-items .text-button { max-width: 100%; text-align: start; }
.agent-source-meta p, .agent-evidence p { color: var(--agent-muted); font-size: 13px; }
.agent-settings { margin-bottom: 20px; }
.agent-evidence {
  margin-block: 18px 20px;
  background: var(--agent-tint);
  border: 1px solid var(--rule);
  border-radius: 10px;
  padding: 16px;
  overflow-wrap: anywhere;
}
.agent-evidence .table-scroll {
  margin-top: 12px;
  border: 1px solid var(--rule);
  border-radius: 8px;
  background: var(--surface);
}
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
  min-height: 62px;
  padding: 6px 4px;
  color: var(--ink);
  outline: none;
}
.agent-composer-footer {
  flex-wrap: wrap;
  justify-content: flex-end;
  gap: 8px;
  padding-top: 8px;
  border-top: 1px solid var(--rule);
}
.agent-composer-footer .quiet { margin-right: auto; }
.agent-context, .agent-filters { display: flex; flex-wrap: wrap; align-items: flex-start; gap: 10px; padding: 6px 4px 10px; }
.agent-context { align-items: center; color: var(--agent-accent); font-size: 13px; font-weight: 500; }
.agent-filters {
  margin-bottom: 8px;
  padding: 12px;
  border-radius: 8px;
  background: var(--agent-tint);
  border: 1px solid var(--rule);
}
.agent-filters label { display: grid; gap: 5px; font-size: 12px; color: var(--quiet); font-weight: 500; }
.agent-statement { flex-basis: 100%; min-width: 0; margin: 0; border: 0; border-top: 1px solid var(--rule); padding: 10px 0 0; }
.agent-statement legend { font-weight: 600; font-size: 13px; color: var(--ink-soft); }
.agent-filters .agent-statement-toggle { display: flex; align-items: center; margin-bottom: 8px; font-size: 13px; color: var(--ink-soft); }
.agent-statement-fields { display: grid; gap: 10px; grid-template-columns: repeat(auto-fit, minmax(min(100%, 148px), 1fr)); }

.agent-filters :deep(.catalogue-select) { min-width: 0; max-width: 100%; flex-basis: 100%; }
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
.agent-panel .agent-layout { display: block; }
.agent-panel .agent-mobile-history { display: inline-flex; }
.agent-panel .agent-directory:not(.agent-directory-open) { display: none; }
.agent-panel .agent-directory { position: static; margin-bottom: 14px; }
@media (max-width: 820px) {
  .agent-layout { display: block; }
  .agent-directory { position: static; margin-bottom: 14px; }
  .agent-directory:not(.agent-directory-open) { display: none; }
  .agent-mobile-history { display: inline-flex; }
}
@media (max-width: 400px) {
  .agent-panel-modal { padding: 14px; }
  .agent-thread-bar { gap: 4px; }
  .agent-thread-bar button { padding-inline: 8px; }
}
</style>
