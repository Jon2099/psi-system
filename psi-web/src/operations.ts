import type { ScopedRead } from './api'
import type { Access, Item } from './types'
import { allPages } from './api'
import { localDay } from './receiving'

export type RecordRow = Record<string, unknown>
export type Values = Record<string, string>
export interface Choice { value: string, label: string, data?: RecordRow }
export interface FormContext {
  row?: RecordRow
  values: Values
  options: Record<string, Choice[]>
  access: Access & { member_id?: string }
  read: ScopedRead
  signal: AbortSignal
}
export interface Field {
  key: string
  label: string
  type?: 'text' | 'textarea' | 'date' | 'datetime-local' | 'decimal' | 'select' | 'sku'
  required?: boolean
  default?: string | ((row?: RecordRow) => string)
  choices?: Choice[] | ((context: FormContext) => Promise<Choice[]> | Choice[])
  depends?: string[]
  visible?: (values: Values) => boolean
}
export interface Operation {
  title: string
  description?: string
  capability?: string
  action?: string
  method?: 'POST' | 'PUT'
  fields?: Field[] | ((row?: RecordRow) => Field[])
  visible?: (row: RecordRow, access: FormContext['access']) => boolean
  reveal?: { key: string, label: string }
  unavailable?: (access: FormContext['access']) => string | undefined
  request: (context: FormContext) => { path: string, body: object }
}
export interface Column {
  key: string
  label: string
  format?: (value: unknown, row: RecordRow) => string
}
export interface Resource {
  title: string
  path: string
  capability: string
  id?: string
  label: string
  listQuery?: { status?: string, doc_no?: string, pending_my_approval?: string }
  lookupLabel?: string
  search?: { key: string, label: string, fields?: Choice[] }
  statusFilter?: { choices: Choice[], capability: string[], parameter?: 'enabled', label?: string, defaultLabel?: string }
  refreshAfterWrite?: boolean
  showDetailsDuringEdit?: false
  columns: Column[]
  detail?: Column[]
  lines?: { key: string, title: string, columns: Column[] }[]
  enrich?: (row: RecordRow, read: ScopedRead, signal: AbortSignal) => Promise<RecordRow>
  links?: { key: string, label: string }[]
  create?: Operation
  operations?: Operation[]
}
export const text = (value: unknown): string => typeof value === 'string' || typeof value === 'number' ? String(value) : ''
export const rows = (value: unknown): RecordRow[] => Array.isArray(value) ? value.filter(item => item && typeof item === 'object') : []
export const field = (key: string, label: string, type?: Field['type']): Field => ({ key, label, type })
export const optional = (key: string, label: string, type?: Field['type']): Field => ({ key, label, type, required: false })
export const businessDate: Field = { key: 'business_date', label: '业务日期', type: 'date',
  default: () => localDay(Intl.DateTimeFormat().resolvedOptions().timeZone) }
export const reason: Field = field('reason', '办理原因', 'textarea')
export const evidence: Field = field('evidence_ref', '凭据编号')
export const documentNo: Column = { key: 'doc_no', label: '单据号' }
export const statusColumn: Column = { key: 'status', label: '状态' }
export const businessDateColumn: Column = { key: 'business_date', label: '业务日期' }
export const sku: Field = field('sku_id', '商品', 'sku')
export const warehouse = (key = 'warehouse_id', label = '仓库'): Field => ({
  key, label, type: 'select',
  choices: async ({ read, signal }) => (await allPages<Item>((path, query) => read(path, signal, query), 'warehouses', { enabled: 'true' }))
    .map(item => ({ value: item.id, label: item.name })),
})
export const selected = ({ values, options }: FormContext, key: string): RecordRow =>
  options[key]?.find(choice => choice.value === values[key])?.data ?? {}

export function action(title: string, code: string, path: string): Operation {
  return {
    title, action: code, fields: [optional('reason', '办理说明', 'textarea')],
    request: ({ row, values }) => ({
      path: `${path}/${text(row?.id)}/${code.split('.')[1].replaceAll('_', '-')}`,
      body: { expected_version: row?.version, reason: values.reason || undefined },
    }),
  }
}

export function enumChoices(values: Record<string, string>): Choice[] {
  return Object.entries(values).map(([value, label]) => ({ value, label }))
}
