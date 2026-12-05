import type { Field, FormContext, Operation, RecordRow, Resource } from './operations'
import { allPages } from './api'
import { quantity, quantityWithUnit } from './format'
import { action, businessDate, businessDateColumn, documentNo, enumChoices, evidence, field, optional, reason, rows, selected, sku, statusColumn, text, warehouse } from './operations'
import { scaled, unscaled } from './receiving'

const stockColumns = [documentNo, businessDateColumn, statusColumn]
const product = { key: 'sku_description', label: '商品' }
const trace = { key: 'internal_no', label: '批次／序列号', format: (_: unknown, row: RecordRow) => text(row.serial_no || row.internal_no) || '按数量' }
const countQty = (key: string, label: string) => ({ key, label, format: (value: unknown) => value == null ? '—' : quantity(text(value)) })
const quantityField = (key: string, label: string) => field(key, label, 'decimal')
const bucket: Field = {
  key: 'bucket_id', label: '库存批次／序列号', type: 'select', depends: ['warehouse_id', 'sku_id'],
  choices: async ({ values, read, signal }) => {
    if (!values.warehouse_id || !values.sku_id) return []
    const buckets = await allPages<RecordRow>((path, query) => read(path, signal, query), 'inventory/balances', {
      warehouse_id: values.warehouse_id, sku_id: values.sku_id,
    })
    return buckets.filter(row => !row.frozen && (scaled(text(row.on_hand)) ?? 0n) > 0n).map(data => ({
      value: text(data.bucket_id),
      label: `${trace.format(undefined, data)} · ${({ qualified: '合格', pending: '待检', quarantined: '隔离' } as Record<string,string>)[text(data.quality)]} · 在库 ${quantityWithUnit(text(data.on_hand),text(data.base_unit))}`,
      data,
    }))
  },
}
function qty(value: string, max?: unknown): string {
  const amount = scaled(value.trim())
  if (!amount || max != null && amount > (scaled(text(max)) ?? 0n)) throw new Error('请输入在可办理范围内的正数。')
  return unscaled(amount)
}
function statusAction(title: string, code: string, path: string, needsReason = false): Operation {
  const operation = action(title, code, path)
  return { ...operation, fields: needsReason ? [reason] : operation.fields }
}

const lossFields = [warehouse(), sku, bucket, businessDate, quantityField('base_qty', '报损基本量'), {
  key: 'loss_reason_code', label: '损耗类别', type: 'select',
  choices: enumChoices({ damaged: '破损', expired: '过期', count_shortage: '盘点短缺', other: '其他' }),
} satisfies Field, reason, evidence]
function lossBody(context: FormContext): object {
  const { values, access } = context
  const source = selected(context, 'bucket_id')
  if (!source.bucket_id) throw new Error('请从授权库存中选择报损来源。')
  return { business_date: values.business_date, lines: [{
    warehouse_id: values.warehouse_id, sku_id: values.sku_id, loss_bucket_id: values.bucket_id,
    lot_id: source.lot_id, serial_no: source.serial_no, base_qty: qty(values.base_qty, source.on_hand),
    reason: values.reason.trim(), loss_reason_code: values.loss_reason_code, evidence_ref: values.evidence_ref.trim(),
    responsible_member_id: access.member_id,
  }] }
}

const countScope: Field = {
  key: 'scope_id', label: '冻结范围', type: 'select',
  choices: ({ row }) => rows(row?.scopes).filter(scope => scope.state === 'frozen').map((data, i) => ({
    value: text(data.scope_id), label: `盘点范围 ${i + 1}`, data,
  })),
}
const countBucket: Field = {
  key: 'bucket_id', label: '盘点明细', type: 'select', depends: ['scope_id'],
  choices: ({ row, values }) => rows(row?.lines).filter(line => line.scope_id === values.scope_id).map((data, i) => ({
    value: text(data.bucket_id), label: `第 ${i + 1} 行 · ${trace.format(undefined,data)} · 实盘 ${text(data.actual_qty) || '未录入'}`, data,
  })),
}
const countRecord: Operation = {
  title: '录入实盘', action: 'count.record', method: 'PUT', fields: [countScope, countBucket, quantityField('actual_qty', '实盘基本量')],
  request: ({ row, values }) => {
    const amount = scaled(values.actual_qty.trim())
    if (amount === undefined) throw new Error('请填写非负实盘数量。')
    return { path: `counts/${row?.id}/results`,
      body: { expected_version: row?.version, results: [{ scope_id: values.scope_id, bucket_id: values.bucket_id, actual_qty: unscaled(amount) }] } }
  },
}
const zeroScope: Operation = {
  title: '确认空范围', action: 'count.record', method: 'PUT', fields: [{ ...countScope,
    choices: ({ row }) => rows(row?.scopes).filter(scope => scope.state === 'frozen' && !rows(row?.lines).some(item => item.scope_id === scope.scope_id))
      .map((scope, i) => ({ value: text(scope.scope_id), label: `空盘点范围 ${i + 1}` })),
  }],
  visible: row => rows(row.scopes).some(scope => scope.state === 'frozen' && !rows(row.lines).some(item => item.scope_id === scope.scope_id)),
  request: ({ row, values }) => ({ path: `counts/${row?.id}/results`, body: { expected_version: row?.version, empty_scope_ids: [values.scope_id] } }),
}
const approveCount: Operation = {
  ...statusAction('审批盘点差异', 'count.approve', 'counts'),
  fields: row => [optional('reason', '办理说明', 'textarea'), ...estimateLines(row).map((item, index) =>
    quantityField('estimate_' + text(item.bucket_id), `第 ${index + 1} 项盘盈估价（元）`))],
  request: ({ row, values }) => ({ path: `counts/${row?.id}/approve`, body: {
    expected_version: row?.version, reason: values.reason || undefined,
    estimates: estimateLines(row).map(item => {
      const bucket = text(item.bucket_id)
      const value = scaled(values['estimate_' + bucket]?.trim() || '', 2)
      if (value === undefined) throw new Error('请填写盘盈库存的估价。')
      return { bucket_id: bucket, value_minor: (value / 10000n).toString() }
    }),
  } }),
}
const estimateLines = (row?: RecordRow): RecordRow[] => rows(row?.lines).filter(item =>
  scaled(text(item.book_qty)) === 0n && (scaled(text(item.actual_qty)) ?? 0n) > 0n)
const transferLine = (receiving: boolean): Field => ({
  key: 'line_id', label: '调拨明细', type: 'select',
  choices: ({ row }) => rows(row?.lines).filter(item => (receiving ? !!item.destination_warehouse_id : !!item.source_warehouse_id)
    && (scaled(text(item.remaining_qty)) ?? 0n) > 0n).map(data => ({
    value: text(data.line_id), label: `${text(data.sku_description)} · ${trace.format(undefined,data)} · 尚在途 ${quantity(text(data.remaining_qty))}`, data,
  })),
})
function settleTransfer(title: string, kind: 'receive' | 'send-back' | 'losses'): Operation {
  const code = kind === 'losses' ? 'loss' : kind.replace('-', '_')
  return {
    title, action: `transfer.${code}`, fields: [transferLine(kind !== 'send-back'), businessDate, quantityField('base_qty', '本次办理基本量'),
      ...(kind === 'receive' ? [] : [reason]), ...(kind === 'losses' ? [evidence] : [])],
    request: context => {
      const { row, values, access } = context
      const line = selected(context, 'line_id')
      return { path: `transfers/${row?.id}/${kind}`, body: {
        dispatch_line_id: values.line_id, expected_version: line.version, base_qty: qty(values.base_qty, line.remaining_qty),
        business_date: values.business_date, reason: values.reason || undefined, evidence_ref: values.evidence_ref || undefined,
        responsible_member_id: kind === 'losses' ? access.member_id : undefined,
      } }
    },
  }
}
export const warehouseResources: Resource[] = [
  {
    title: '报损单', label: 'doc_no', path: 'losses', search: { key: 'doc_no', label: '单据号' }, capability: 'loss.read', columns: stockColumns,
    lines: [{ key: 'lines', title: '报损明细', columns: [product, trace, countQty('base_qty','数量'), { key: 'reason', label: '报损原因' }] }],
    create: { title: '新建报损单', capability: 'loss.create', fields: lossFields,
      unavailable: access => access.warehouse_ids?.length === 0 ? '当前账号没有可办理报损的仓库。请联系企业管理员分配仓库权限。' : undefined,
      request: context => ({ path: 'losses', body: lossBody(context) }) },
    operations: [
      { title: '修改报损草稿', action: 'loss.edit', method: 'PUT', fields: lossFields,
        request: context => ({ path: `losses/${context.row?.id}`, body: { ...lossBody(context), expected_version: context.row?.version } }) },
      statusAction('提交报损审批', 'loss.submit', 'losses'),
      statusAction('批准报损', 'loss.approve', 'losses'), statusAction('驳回报损', 'loss.reject', 'losses', true),
      statusAction('撤回报损审批', 'loss.withdraw_approval', 'losses', true),
      statusAction('取消报损单', 'loss.cancel', 'losses', true), statusAction('报损过账', 'loss.post', 'losses'),
    ],
  },
  {
    title: '盘点单', label: 'doc_no', path: 'counts', search: { key: 'doc_no', label: '单据号' }, capability: 'count.read', columns: stockColumns,
    lines: [{ key: 'lines', title: '实盘明细', columns: [trace, { key: 'quality', label: '质态' },
      countQty('book_qty','账面'), countQty('actual_qty','实盘'), countQty('difference','差异')] }],
    create: { title: '新建盘点单', capability: 'count.create', fields: [warehouse(), sku, businessDate],
      request: ({ values }) => ({ path: 'counts', body: { business_date: values.business_date,
        scopes: [{ warehouse_id: values.warehouse_id, sku_id: values.sku_id }] } }) },
    operations: [
      statusAction('冻结盘点范围', 'count.freeze', 'counts'), countRecord, zeroScope,
      { title: '登记盘点发现', action: 'count.discover', fields: [countScope, quantityField('actual_qty','发现基本量'),
        { key: 'quality', label: '库存质态', type: 'select', choices: enumChoices({ pending: '待检', qualified: '合格', quarantined: '隔离' }) },
        optional('internal_no','内部批号'), optional('serial_no','序列号'), optional('supplier_lot_no','供应商批号'),
        optional('produced_on','生产日','date'), optional('expires_on','到期日','date')],
        request: ({ row, values }) => ({ path: `counts/${row?.id}/discoveries`, body: {
          expected_version: row?.version, scope_id: values.scope_id, quality: values.quality, actual_qty: qty(values.actual_qty),
          internal_no: values.internal_no || undefined, serial_no: values.serial_no || undefined, supplier_lot_no: values.supplier_lot_no || undefined,
          produced_on: values.produced_on || undefined, expires_on: values.expires_on || undefined,
        } }) },
      statusAction('提交盘点差异', 'count.submit', 'counts'), approveCount,
      statusAction('驳回盘点差异', 'count.reject', 'counts', true), statusAction('撤回盘点审批','count.withdraw_approval','counts',true),
      statusAction('盘点差异过账', 'count.post', 'counts'), statusAction('确认零差异', 'count.confirm', 'counts', true),
      statusAction('取消并解冻', 'count.cancel', 'counts', true),
    ],
  },
  {
    title: '调拨单', label: 'doc_no', path: 'transfers', search: { key: 'doc_no', label: '单据号' }, capability: 'transfer.read', columns: [...stockColumns, { key: 'progress', label: '在途进度' }],
    lines: [{ key: 'lines', title: '调拨明细', columns: [product, trace, countQty('dispatched_qty','已发'),
      countQty('received_qty','已签收'), countQty('remaining_qty','尚在途'), countQty('sent_back_qty','已退回'), countQty('lost_qty','已报损')] }],
    create: { title: '新建调拨单', capability: 'transfer.create', fields: [
      warehouse('warehouse_id','发出仓库'), warehouse('destination_warehouse_id','接收仓库'), sku, bucket, businessDate, quantityField('base_qty','发出基本量'),
    ], request: context => {
      const { values } = context
      if (values.warehouse_id === values.destination_warehouse_id) throw new Error('请选择不同的发出仓与接收仓。')
      const source = selected(context, 'bucket_id')
      return { path: 'transfers', body: { business_date: values.business_date, source_warehouse_id: values.warehouse_id,
        destination_warehouse_id: values.destination_warehouse_id, lines: [{ bucket_id: values.bucket_id, base_qty: qty(values.base_qty, source.on_hand) }] } }
    } },
    operations: [
      statusAction('发运调拨', 'transfer.dispatch', 'transfers'), statusAction('取消调拨', 'transfer.cancel', 'transfers', true),
      settleTransfer('签收调拨', 'receive'), settleTransfer('退回调拨', 'send-back'), settleTransfer('登记在途损耗', 'losses'),
    ],
  },
]
