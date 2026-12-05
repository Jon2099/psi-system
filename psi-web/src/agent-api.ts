import type { Credential } from './types'
import * as oauth from 'oauth4webapi'
import { ref } from 'vue'
import { AgentSubmissions } from './agent-submissions'
import { ApiError } from './api'
import { agentPath } from './config'
import { retryAfterMs } from './retry-after'

export interface AgentCredential extends Credential {
  organization: string
  dpop: oauth.DPoPHandle
  ensure: (signal: AbortSignal) => Promise<void>
  dispose: () => Promise<void>
}

export type Reference = { kind: 'purchase_order' | 'lot' | 'instruction' | 'channel_payment' | 'psi_member' | 'finance_member', id: string }
export interface PaymentStatement {
  merchant_ref: string
  statement_date: string
  report_kind: 'trade' | 'fund_flow' | 'settlement'
  report_scope: string
}
export interface Context {
  payment_statement?: PaymentStatement
  reference?: Reference
  warehouse_ids?: string[]
  sku_ids?: string[]
  clear_warehouse_filter?: boolean
  clear_sku_filter?: boolean
  inventory_grouping?: 'warehouse' | 'total'
}
export interface Conversation {
  conversation_id: string
  title: string
  created_at: string
  last_activity_at: string
  active_run_id: string | null
}
export interface Window {
  timezone: string
  start_inclusive: string
  end_exclusive: string
}
export interface EvidenceCutoff {
  end_exclusive: string
  timezone: string
}
export interface Evidence {
  evidence_id: string
  source: string
  tool?: string
  display_label?: string
  window?: Window
  cutoff?: EvidenceCutoff | null
  period_role?: 'primary' | 'comparison'
  read_at: string
  source_watermark?: string
  views: ('detail' | 'record')[]
  warehouse_ids?: string[]
  warehouse_scope?: 'enterprise' | 'selected_warehouses' | null
  warehouse_labels?: { id: string, name: string }[]
  group_by?: 'warehouse'
}
export interface Answer {
  text: string
  coverage: 'complete' | 'partial' | 'clarification'
  facts: { label: string, value: string, unit?: string, evidence_id: string, cost?: boolean }[]
  evidence: Evidence[]
  missing: string[]
  candidates?: { label: string, text: string, context: Context, specification?: string, code?: string }[]
  time_choices?: { label: string, window: Window }[]
  history_choices?: { run_id: string, turn_seq: number, label: string, question: string, window: Window, comparison?: Window }[]
  metric_choices?: string[]
  metric_window?: Window
  choose_warehouse?: boolean
  action?: { kind: 'purchase_payment', order_id: string }
}
export type RunStatus = 'queued' | 'running' | 'completed' | 'clarification' | 'failed' | 'cancelled'
export type QueryCondition = 'intent' | 'window' | 'comparison' | 'warehouse' | 'product' | 'grouping' | 'ranking' | 'reference' | 'payment_statement'
export type ConditionSource = 'message' | 'inherited' | 'preference' | 'default' | 'model'
export interface FailedInput {
  context: Context
  reply_to_run_id?: string | null
  resume_from_run_id?: string | null
}
export interface Run {
  run_id: string
  status: RunStatus
  error_code?: string
  answer?: Answer
  policy_version?: number | null
  start_new_task?: boolean
  failed_input?: FailedInput | null
  condition_sources?: Partial<Record<QueryCondition, ConditionSource>>
}
export interface Turn extends Run {
  message_id: string
  turn_seq: number
  received_at: string
  text: string
}
export interface Page<T> {
  items: T[]
  next_cursor: string | null
  active_run_id?: string | null
}
export interface EvidencePage {
  items: Record<string, unknown>[]
  next_cursor: string | null
  restricted_fields?: string[]
  window?: Window
  cutoff?: EvidenceCutoff | null
  read_at: string
  source_watermark?: string
  warehouse_scope?: Evidence['warehouse_scope']
  policy_version?: number
}
export interface Memory { key: string, version: number, value: string | null }

export function active(status: RunStatus): boolean {
  return status === 'queued' || status === 'running'
}

export class AgentApi {
  readonly submissions = new AgentSubmissions()
  private readonly submissionDeadline = ref(0)

  constructor(private credential: AgentCredential, private scope: AbortSignal, private rejected: () => void) {}

  get submissionRetryAt(): number {
    return this.submissionDeadline.value
  }

  async fetch(path: string, signal: AbortSignal, options: {
    method?: string, body?: string, key?: string, cursor?: string, stream?: boolean,
  } = {}): Promise<Response> {
    const submission = options.method === 'POST'
      && (path === 'conversations' || /^conversations\/[^/?]+\/messages$/.test(path))
    const waiting = this.submissionRetryAt - performance.now()
    if (submission && waiting > 0) throw new ApiError(429, 'RATE_LIMITED', waiting)
    const url = new URL(`${agentPath?.replace(/\/$/, '')}/${path}`, location.origin)
    if (!agentPath?.startsWith('/') || agentPath.startsWith('//') || url.origin !== location.origin) {
      throw new Error('经营对话须使用同源网关')
    }
    const activeSignal = AbortSignal.any([this.scope, signal, AbortSignal.timeout(options.stream ? 38_000 : 20_000)])
    try {
      await this.credential.ensure(activeSignal)
    }
    catch (error) {
      activeSignal.throwIfAborted()
      if (this.credential.expiresAt <= Date.now()) {
        if (error instanceof ApiError && error.code === 'DPOP_REPLAY_UNAVAILABLE') throw error
        this.rejected()
        throw new ApiError(401)
      }
    }
    activeSignal.throwIfAborted()
    const headers = new Headers({
      'X-Org-Id': this.credential.organization,
      Accept: options.stream ? 'text/event-stream' : 'application/json',
    })
    if (options.body) headers.set('Content-Type', 'application/json')
    if (options.key) headers.set('Idempotency-Key', options.key)
    if (options.cursor) headers.set('Last-Event-ID', options.cursor)
    const send = () => oauth.protectedResourceRequest(
      this.credential.accessToken, options.method || 'GET', url, headers, options.body,
      { DPoP: this.credential.dpop, signal: activeSignal, [oauth.customFetch]: (target, init) =>
        fetch(target, { ...init, credentials: 'omit', cache: 'no-store', redirect: 'error' } as RequestInit) },
    )
    let response: Response
    try {
      try { response = await send() }
      catch (error) {
        if (!oauth.isDPoPNonceError(error)) throw error
        response = await send()
      }
    }
    catch (error) {
      if (error instanceof oauth.WWWAuthenticateChallengeError && error.response.status === 401) {
        this.rejected()
        throw new ApiError(401)
      }
      throw error
    }
    if (!response.ok) {
      const serverTime = Date.parse(response.headers.get('date') ?? '')
      const wait = retryAfterMs(response.headers.get('retry-after'), Number.isFinite(serverTime) ? serverTime : Date.now())
      if (submission && response.status === 429) {
        this.submissionDeadline.value = Math.max(this.submissionRetryAt, performance.now() + (wait ?? 10_000))
      }
      const body = await response.json().catch(() => null)
      if (response.status === 401) this.rejected()
      throw new ApiError(response.status, body?.code, wait)
    }
    return response
  }

  async read<T>(path: string, signal: AbortSignal, options?: Parameters<AgentApi['fetch']>[2]): Promise<T> {
    return (await this.fetch(path, signal, options)).json()
  }
}

export function agentError(error: unknown): string {
  if (error instanceof ApiError) {
    switch (error.code) {
      case 'CONTENT_BLOCKED': return '请调整提问内容后重试。'
      case 'CONTENT_POLICY_UNAVAILABLE': return '内容检查暂不可用，请稍后重试。'
      case 'DPOP_REPLAY_UNAVAILABLE': return '经营对话暂时暂停，请稍后重试。'
      case 'SNAPSHOT_EXPIRED': return '原快照已过期，请发起新查询。'
      case 'HISTORY_NOT_COVERED': return '当前没有覆盖该历史截止点的可核验证据。'
      case 'HISTORY_PROJECTION_PENDING': return '历史账目尚未处理到指定截止点，请稍后重试。'
      case 'CURSOR_EXPIRED': return '分页已过期，请从第一页重新读取。'
      case 'VERSION_CONFLICT': return '设置已更新，请核对最新值后重新保存。'
      case 'IDEMPOTENCY_CONFLICT': return '提交内容已变化，请重新发送。'
      case 'SUBJECT_RUN_LIMIT': return '当前账号还有多条查询待处理。请等待已有查询完成，或停止一条后重试。'
    }
    if (error.status === 401) return '经营对话授权已失效，请重新授权。'
    if (error.status === 403 || error.status === 404) return '当前权限无法读取这项记录。'
    if (error.status === 429) return '查询较多，请稍后重试。'
    if (error.status === 400 || error.status === 422) return '请检查查询条件后重试。'
  }
  return '服务暂不可用，请稍后重试。'
}

export function runError(code?: string): string {
  switch (code) {
    case 'MODEL_UNAVAILABLE': return '对话暂时无法生成答案，请稍后重试。'
    case 'HISTORY_CHANGED': return '查询期间会话历史发生变化，请重新提问。'
    case 'HISTORY_REFERENCE_UNAVAILABLE': return '这条历史查询已不可用，请重新选择。'
    case 'CLARIFICATION_CHANGED': return '查询条件已更新，请刷新后重新选择。'
    case 'CONTENT_BLOCKED': return '本次查询结果无法显示。你可以换个问法或调整查询条件后重试。'
    case 'CONTENT_POLICY_UNAVAILABLE': return '内容检查暂不可用，请稍后重试。'
    case 'AUTHORIZATION_REQUIRED': return '本轮授权已失效，请重新授权后再次提问。'
    case 'RUN_DEADLINE': return '本轮查询已超时，请重新提问。'
    case 'RUN_BUDGET': return '本轮查询已达到处理上限，请缩小查询范围后重新提问。'
    case 'RUN_SUBJECT_MODEL_BUDGET': return '当前账号今日的模型额度已用完。请改用明确的经营查询，或在额度恢复后再试。'
    case 'RUN_CONTRACT_UNAVAILABLE': return '等待查询版本超过时限，请重新提问。'
    case 'RUN_CHECKPOINT_INVALID': return '本轮查询无法恢复，请重新提问。'
    case 'TOOL_PLAN_CHANGED': return '查询依据在处理期间发生变化，请重新提问。'
    default: return '查询失败，可以重新提问。'
  }
}
