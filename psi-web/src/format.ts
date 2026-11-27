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

export function displayTime(value: string): string {
  return new Date(value).toLocaleString('zh-CN', { hour12: false, dateStyle: 'short', timeStyle: 'short' })
}
