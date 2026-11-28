export function quantity(value: string): string {
  const [whole, fraction] = value.split('.')
  const precision = fraction?.replace(/0+$/, '')
  const grouped = whole.replace(/\B(?=(\d{3})+(?!\d))/g, ',')
  return precision ? `${grouped}.${precision}` : grouped
}

export function yuan(minor?: string): string {
  if (minor === undefined || !/^-?\d+$/.test(minor)) return '—'
  const negative = minor.startsWith('-')
  const digits = minor.replace(/^-/, '').padStart(3, '0')
  return `${negative ? '−' : ''}¥${quantity(digits.slice(0, -2))}.${digits.slice(-2)}`
}

const timestampPattern = /T\d{2}:\d{2}:\d{2}(?:\.(\d+))?(?:Z|[+-]\d{2}:\d{2})$/i

export function displayTime(value: string, timezone = 'UTC', exact = false): string {
  const timestamp = value.match(timestampPattern)
  if (!timestamp) return '—'
  try {
    const precision: Intl.DateTimeFormatOptions = exact ? {
      year: 'numeric', month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit', second: '2-digit',
      timeZoneName: timezone === 'UTC' ? undefined : 'longOffset',
    } : { dateStyle: 'medium', timeStyle: 'short' }
    const formatter = new Intl.DateTimeFormat('zh-CN', { ...precision, timeZone: timezone, hourCycle: 'h23' })
    const instant = new Date(value)
    const fraction = exact ? timestamp[1] : undefined
    if (!fraction) return formatter.format(instant)
    return formatter.formatToParts(instant).map(part => part.type === 'second' ? `${part.value}.${fraction}` : part.value).join('')
  }
  catch { return '—' }
}

export function displayTimestamp(value: string, timezone = 'UTC', exact = false): string {
  const formatted = displayTime(value, timezone, exact)
  return formatted === '—' ? formatted : `${formatted}（${timezone}）`
}
