import type { Query, ScopedRead } from './api'
import type { Page } from './types'
import { onUnmounted, ref, shallowRef } from 'vue'
import { ApiError, message } from './api'

export function useAdminDirectory<T>(read: ScopedRead, path: string, describe: (error: unknown) => string, onDenied: () => void) {
  const page = shallowRef<Page<T>>()
  const cursors = shallowRef<(string | undefined)[]>([undefined])
  const filters = shallowRef<Query>({})
  const loading = ref(false)
  const error = ref('')
  let request: AbortController | undefined

  function clear() {
    request?.abort()
    loading.value = false
    page.value = undefined
    error.value = ''
    cursors.value = [undefined]
  }

  async function load(stack = cursors.value, query = filters.value): Promise<void> {
    request?.abort()
    request = new AbortController()
    const { signal } = request
    loading.value = true
    error.value = ''
    page.value = undefined
    filters.value = query
    cursors.value = stack
    try {
      const result = await read<Page<T>>(path, signal, { ...query, limit: '20', cursor: stack.at(-1) })
      signal.throwIfAborted()
      page.value = result
    }
    catch (cause) {
      if (signal.aborted) return
      if (isAdminDenied(cause)) onDenied()
      else if (cause instanceof ApiError && cause.status === 410 && stack.length > 1) {
        await load([undefined], query)
      }
      else error.value = describe(cause)
    }
    finally {
      if (!signal.aborted) loading.value = false
    }
  }

  onUnmounted(clear)
  return { page, cursors, loading, error, clear, load }
}

export const isAdminDenied = (error: unknown): boolean => error instanceof ApiError && [401, 403].includes(error.status)
export const isWriteUncertain = (error: unknown): boolean => !(error instanceof ApiError) || error.status >= 500 || error.status === 429
export const uuidPattern = /^[a-f\d]{8}(?:-[a-f\d]{4}){3}-[a-f\d]{12}$/iu

export function adminError(error: unknown): string {
  if (!(error instanceof ApiError)) return message(error)
  switch (error.code) {
    case 'LOGIN_NAME_CONFLICT': return '登录名已被使用，请按完整登录名查询。'
    case 'INVALID_LOGIN_NAME': case 'INVALID_FILTER': return '请检查登录名和筛选条件。'
    case 'INVALID_REASON': case 'REASON_REQUIRED': return '请输入有效的办理原因，最多 500 个字符。'
    case 'MEMBER_ALREADY_EXISTS': case 'ALREADY_EXISTS': return '此账号已绑定到当前企业。'
    case 'LAST_FINANCE_ADMIN': case 'LAST_ADMIN_REQUIRED': return '当前企业至少需要保留一名启用的财务管理员。'
    case 'VERSION_CONFLICT': return '记录已更新。请核对最新信息与本次变更，再重新提交。'
    case 'STATE_CONFLICT': return '当前记录状态或岗位限制了此操作，请核对后重试。'
    case 'TICKET_ALREADY_ISSUED': return '原票据已签发。明文仅在首次签发时显示，如需重新签发，请核对账号状态并确认。'
    case 'DELIVERY_UNAVAILABLE': return '外部投递暂不可用，请核对配置或选择人工交付。'
  }
  if (error.status === 400 || error.status === 422) return '请核对输入和当前可授予的权限。'
  if (error.status === 409 && error.code !== 'IDEMPOTENCY_CONFLICT') return '当前记录无法应用此变更，请核对最新状态。'
  return message(error)
}
