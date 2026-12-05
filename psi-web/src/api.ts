// @env browser
import type { Credential, Domain, Page } from './types'
import { retryAfterMs } from './retry-after'
import { servicePaths } from './config'

export class ApiError extends Error {
  constructor(readonly status: number, readonly code?: string, readonly retryAfterMs?: number, readonly details?: unknown, readonly requestId?: string) {
    super(`HTTP ${status}`)
  }
}

export type Query = Record<string, string | undefined>
export type Read = <T>(path: string, query?: Query) => Promise<T>
export type ScopedRead = <T>(path: string, signal: AbortSignal, query?: Query) => Promise<T>
export type Write = <T>(path: string, key: string, body: string, signal: AbortSignal, method?: 'POST' | 'PUT') => Promise<T>
export interface Mutation { key: string, body: string, method?: 'POST' | 'PUT' }

export function message(error: unknown): string {
  if (error instanceof ApiError) {
    if (error.status === 401) return '会话已过期，请重新登录。'
    if (error.status === 403) return '当前权限无法读取此范围。'
    if (error.status === 404) return '记录不可见或不存在。'
    if (error.status === 410) return '查询已过期，请重新读取第一页。'
    if (error.code === 'VERSION_CONFLICT') return '单据版本已变化，请核对最新状态后再办理。'
    if (error.code === 'COUNT_FROZEN') return '指定仓库的商品正在盘点，暂不能过账。'
    if (error.code === 'INSPECTION_TIME_IN_FUTURE') return '质检时间不能晚于服务端当前时间，请核对质检时间，也可留空。'
    if (error.code === 'ALLOCATION_ALREADY_REVERSED') return '这条核销记录已被反核销，请查看反向记录。'
    if (error.code === 'CATALOG_CODE_DUPLICATE') return '该编码已被本企业的同类档案使用，请换一个编码。'
    if (error.code === 'CATALOG_STRUCTURE_LOCKED') return '此档案已有业务记录，基本单位、已用换算或仓库时区等规则已锁定。'
    if (error.code === 'WAREHOUSE_IN_USE') return '仓库仍有库存或未完成的订单、调拨、盘点及仓储单据，处理完毕后可停用。'
    if (error.code === 'WAREHOUSE_TIMEZONE_INVALID') return '请填写有效的仓库时区，例如 Asia/Shanghai。'
    if (error.code === 'IDEMPOTENCY_CONFLICT') return '该提交键已绑定其他内容，请先核对单据。'
    if (error.status === 409) return '单据状态、剩余数量或追踪标识已变化，请重新核对。'
    if (error.status === 400 || error.status === 422) return '单据内容未通过校验，请检查数量、日期和追踪标识。'
  }
  return '服务暂不可用，请重试。'
}

export async function request<T>(
  domain: Domain,
  credential: Credential,
  path: string,
  org: string | undefined,
  signal: AbortSignal,
  query?: Query,
  mutation?: Mutation,
  gateway: Domain = domain,
): Promise<T> {
  if (credential.expiresAt <= Date.now()) throw new ApiError(401)
  const base = servicePaths[gateway]
  if (!base?.startsWith('/') || base.startsWith('//')) throw new Error('业务地址需要配置同源网关路径')
  const url = new URL(`${base.replace(/\/$/, '')}/${path}`, location.origin)
  if (url.origin !== location.origin) throw new Error('业务网关地址必须同源')
  for (const [key, value] of Object.entries(query || {})) {
    if (value) url.searchParams.set(key, value)
  }
  const response = await fetch(url, {
    method: mutation ? mutation.method ?? 'POST' : 'GET',
    body: mutation?.body,
    headers: {
      Authorization: `Bearer ${credential.accessToken}`,
      ...(org ? { 'X-Org-Id': org } : {}),
      ...(mutation ? { 'Content-Type': 'application/json', 'Idempotency-Key': mutation.key } : {}),
    },
    credentials: 'omit',
    cache: 'no-store',
    redirect: 'error',
    signal: AbortSignal.any([signal, AbortSignal.timeout(15_000)]),
  })
  if (!response.ok) {
    const body = await response.json().catch(() => null)
    const requestId = response.headers.get('x-request-id') ?? (typeof body?.request_id === 'string' ? body.request_id : undefined)
    throw new ApiError(response.status, body?.code, retryAfterMs(response.headers.get('retry-after')), body?.details, requestId)
  }
  return response.json()
}

export async function allPages<T>(read: Read, path: string, query?: Query): Promise<T[]> {
  const items: T[] = []
  const visited = new Set<string>()
  let cursor: string | undefined
  do {
    const page: Page<T> = await read<Page<T>>(path, { ...query, limit: '100', cursor })
    items.push(...page.items)
    cursor = page.next_cursor || undefined
    if (cursor && visited.has(cursor)) throw new Error('服务返回了重复的分页游标')
    if (cursor) visited.add(cursor)
  } while (cursor)
  return items
}
