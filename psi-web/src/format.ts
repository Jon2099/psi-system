export function quantity(value: string): string {
  const [whole, fraction] = value.split('.')
  const precision = fraction?.replace(/0+$/, '')
  const grouped = whole.replace(/\B(?=(\d{3})+(?!\d))/g, ',')
  return precision ? `${grouped}.${precision}` : grouped
}

export function quantityWithUnit(value: string, unit?: string): string {
  return unit ? `${quantity(value)} ${unit}` : quantity(value)
}

export function yuan(minor?: string): string {
  if (minor === undefined || !/^-?\d+$/.test(minor)) return '—'
  const negative = minor.startsWith('-')
  const digits = minor.replace(/^-/, '').padStart(3, '0')
  return `${negative ? '−' : ''}¥${quantity(digits.slice(0, -2))}.${digits.slice(-2)}`
}

export const stockDocuments: Readonly<Record<string, string>> = {
  opening: '期初入库', receipt: '采购收货', shipment: '销售出库', sales_return: '销售退货',
  purchase_return: '采购退供', loss: '报损', other_issue: '其他出库', quality_change: '质态变更',
  transfer_dispatch: '调拨发出', transfer_receive: '调拨收货', transfer_back: '调拨退回',
  count_adjust: '盘点调整', reversal: '冲销',
}

export const traceKinds: Readonly<Record<string, string>> = {
  balance: '库存余额', reservation: '订单预留', movement: '库存流水', shipment: '销售发货',
  disposition: '召回处置', in_transit: '调拨在途', transit_loss: '在途报损', recall: '批次召回', notice: '通知记录',
}

export function displayFactValue(label: string, value: string): string {
  if (label === '追溯记录 · 类型' && /^[a-z_]+$/.test(value)) return Object.hasOwn(traceKinds, value) ? traceKinds[value] : '其他追溯记录'
  if (label === '追溯记录 · 数量变化' && /^-?\d+(?:\.\d+)?$/.test(value)) return quantity(value)
  return value
}

const timestampPattern = /T\d{2}:\d{2}:\d{2}(?:\.(\d+))?(?:Z|[+-]\d{2}:\d{2})$/i

export function displayTime(value: string, timezone = 'UTC', exact = false, showOffset = exact): string {
  const timestamp = value.match(timestampPattern)
  if (!timestamp) return '—'
  try {
    const precision: Intl.DateTimeFormatOptions = exact ? {
      year: 'numeric', month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit', second: '2-digit',
      timeZoneName: showOffset && timezone !== 'UTC' ? 'longOffset' : undefined,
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

export function displayLocalTimestamp(value: string): string {
  return displayTimestamp(value, new Intl.DateTimeFormat().resolvedOptions().timeZone)
}

export function displayLocalTime(value: string, exact = false): string {
  return displayTime(value, new Intl.DateTimeFormat().resolvedOptions().timeZone, exact, false)
}

const reportInstant = String.raw`\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}(?:\.\d+)? [+-]\d{2}:\d{2}`
const reportBoundaryLine = new RegExp(`^((?:本期 |对照期 |截至 )?${reportInstant}(?: 至 ${reportInstant})?)（截止不含，[A-Za-z0-9_+/-]+）。$`, 'gm')

export function displayReportText(text: string): string {
  return text
    .replace(reportBoundaryLine, (_line, boundary: string) => `${boundary.replace(/ [+-]\d{2}:\d{2}(?= |$)/g, '')}（截止不含）。`)
    .replace(/^(追溯记录 · (?:类型|数量变化))：[ \t]*([^\r\n]+)$/gm,
      (_line, label: string, value: string) => `${label}：${displayFactValue(label, value)}`)
}
