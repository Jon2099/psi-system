import type { Item } from './types'

export interface Warehouse extends Item {
  timezone: string
  enabled: boolean
}

export interface Product extends Item {
  enabled: boolean
  base_unit: string
  qty_scale: number
  tracking_mode: 'quantity' | 'lot' | 'serial'
  expiry_required: boolean
  units: ProductUnit[] | null
}

export interface ProductUnit {
  unit_code: string
  measure_mode: 'fixed' | 'weighed'
  base_per_unit: string | null
}

export interface Ref {
  kind: string
  id: string
  posting_id?: string
}

export interface Order {
  id: string
  doc_no: string
  status: string
  version: number
  coverage: 'full' | 'partial'
  allowed_actions: string[]
  source_refs: Ref[]
}

export interface OrderLine {
  line_id: string
  line_no: number
  sku_id: string
  warehouse_id: string
  sku_description: string
  ordered: string
  received: string
  closed: string
  unit_code: string
  base_per_unit: string | null
}

export interface OrderDetail extends Order {
  partner_name: string
  business_date: string
  due_on: string
  lines: OrderLine[]
}

export interface PurchaseInput {
  partner_id: string
  business_date: string
  due_on: string
  lines: Array<{
    warehouse_id: string
    sku_id: string
    unit_code: string
    unit_qty: string
    ordered: string
    net_price_per_base: string
  }>
}

export interface ReceiptLine {
  line_id: string
  purchase_line_id: string
  sku_description: string
  warehouse_id: string
  base_qty: string
  unit_qty: string
  unit_code: string
  internal_no?: string
  serial_no?: string
  target_quality?: string
  quality_reason?: string
}

export interface ReceiptHead {
  id: string
  doc_no: string
  status: 'draft' | 'posted' | 'cancelled'
  version: number
  posting_id?: string | null
  finance_status?: string | null
}

export interface Receipt extends ReceiptHead {
  allowed_actions: string[]
  coverage: 'full' | 'partial'
  lines: ReceiptLine[]
}

export interface ReceiptInput {
  business_date: string
  lines: {
    purchase_line_id: string
    sku_id: string
    warehouse_id: string
    base_qty: string
    unit_qty?: string
    unit_code?: string
    lot_id?: string
    internal_no?: string
    supplier_lot_no?: string
    produced_on?: string
    expires_on?: string
    serial_no?: string
  }[]
}

function decimal(raw: string, scale: number, precision: number): bigint | undefined {
  const match = /^(\d{1,20})(?:\.(\d{1,8}))?$/.exec(raw)
  if (!match) return undefined
  const [, whole, fraction = ''] = match
  if (fraction.length > precision || whole.replace(/^0+/, '').length > 20 - scale) return undefined
  return BigInt(whole + fraction.padEnd(scale, '0'))
}

export function scaled(raw: string, precision = 6): bigint | undefined {
  return decimal(raw, 6, precision)
}

export function orderLineMinor(ordered: string, price: string, precision: number): bigint | undefined {
  const base = scaled(ordered, precision)
  const yuan = decimal(price, 8, 8)
  if (base === undefined || base <= 0n || yuan === undefined) return undefined
  const divisor = 10n ** 12n
  const minor = (base * yuan + divisor / 2n) / divisor
  return minor <= 9223372036854775807n ? minor : undefined
}

export function unscaled(value: bigint): string {
  const magnitude = (value < 0n ? -value : value).toString().padStart(7, '0')
  const fraction = magnitude.slice(-6).replace(/0+$/, '')
  return `${value < 0n ? '-' : ''}${magnitude.slice(0, -6)}${fraction ? `.${fraction}` : ''}`
}

export function remaining(line: OrderLine): bigint {
  return (scaled(line.ordered) ?? 0n) - (scaled(line.received) ?? 0n) - (scaled(line.closed) ?? 0n)
}

export function converted(units: string, ratio: string, precision: number): string {
  const n = scaled(units)
  const r = scaled(ratio)
  if (n === undefined || r === undefined) return ''
  const factor = 10n ** BigInt(12 - precision)
  return unscaled(((n * r + factor / 2n) / factor) * 10n ** BigInt(6 - precision))
}

export function localDay(timezone: string): string {
  const date = new Date()
  const format = new Intl.DateTimeFormat('en', { timeZone: timezone, year: 'numeric', month: '2-digit', day: '2-digit' })
  const parts = Object.fromEntries(format.formatToParts(date).map(part => [part.type, part.value]))
  return `${parts.year}-${parts.month}-${parts.day}`
}
