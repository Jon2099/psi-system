export function retryAfterMs(header: string | null, now = Date.now()): number | undefined {
  const value = header?.trim() ?? ''
  if (/^\d+$/.test(value)) {
    const delay = Number(value) * 1000
    return Number.isSafeInteger(delay) ? delay : undefined
  }
  if (!/^[a-z]{3,9}[, ].*\d{2}:\d{2}:\d{2}/i.test(value)) return undefined
  const date = Date.parse(value)
  return Number.isFinite(date) ? Math.max(0, date - now) : undefined
}
