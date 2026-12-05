import type { Field, FormContext, Operation, Resource } from './operations'
import { allPages } from './api'
import { displayLocalTime, quantity } from './format'
import { action, documentNo, enumChoices, evidence, field, optional, reason, rows, selected, sku, statusColumn, text, warehouse } from './operations'
import { scaled, unscaled } from './receiving'

const inspectedAt: Field = { key: 'inspected_at', label: '质检时间', type: 'datetime-local', required: false }
const receiptSource: Field = {
  key: 'source_kind', label: '质检来源', type: 'select', default: 'receipts',
  choices: enumChoices({ receipts: '采购收货', 'sales-returns': '销售退货' }),
}
const sourceDoc: Field = {
  key: 'source_id', label: '原单', type: 'select', depends: ['source_kind'],
  choices: async ({ values, read, signal }) => {
    const path = values.source_kind === 'sales-returns' ? 'sales-returns' : 'receipts'
    const result = await allPages<Record<string, unknown>>((name, query) => read(name, signal, query), path, { status: 'posted' })
    return result.map(data => ({ value: text(data.id), label: `${text(data.doc_no)} · ${text(data.business_date)}`, data }))
  },
}
const sourceLine: Field = {
  key: 'source_stock_line_id', label: '待检明细', type: 'select', depends: ['source_id', 'source_kind'],
  choices: async ({ values, read, signal }) => {
    if (!values.source_id) return []
    const path = values.source_kind === 'sales-returns' ? 'sales-returns' : 'receipts'
    const doc = await read<Record<string, unknown>>(`${path}/${values.source_id}`, signal)
    return rows(doc.lines).filter(item => item.target_quality === 'pending' || item.target_quality === 'quarantined' || item.quality === 'pending')
      .map(data => ({ value: text(data.line_id), label: `${text(data.sku_description)} · ${text(data.internal_no || data.serial_no || data.base_qty)}`, data }))
  },
}
const inspectionFields: Field[] = [
  inspectedAt, field('result', '检验结论', 'textarea'),
  { ...field('qualified_qty', '合格基本量', 'decimal'), default: '0' },
  { ...field('quarantined_qty', '隔离基本量', 'decimal'), default: '0' },
  optional('measured_temp','实测温度','decimal'), {
    ...optional('temperature_unit','温度单位','select'), visible: values => !!values.measured_temp,
    choices: enumChoices({ Celsius: '摄氏度', Fahrenheit: '华氏度' }),
  }, optional('evidence_ref', '质检凭据编号'),
]
function inspectionBody({ values, row }: FormContext): object {
  const qualified = scaled(values.qualified_qty.trim())
  const quarantine = scaled(values.quarantined_qty.trim())
  if (qualified === undefined || quarantine === undefined || qualified + quarantine <= 0n) {
    throw new Error('请核对合格与隔离数量，合计须大于零。')
  }
  const timestamp = values.inspected_at ? new Date(values.inspected_at) : undefined
  if (timestamp && (!Number.isFinite(timestamp.getTime()) || timestamp.getTime() > Date.now())) {
    throw new Error('质检时间不能晚于当前时间，请核对质检时间。')
  }
  return { source_stock_line_id: values.source_stock_line_id || row?.source_stock_line_id,
    inspected_at: timestamp?.toISOString(),
    result: values.result.trim(), qualified_qty: unscaled(qualified), quarantined_qty: unscaled(quarantine),
    measured_temp: values.measured_temp || undefined, temperature_unit: values.temperature_unit || undefined,
    evidence_ref: values.evidence_ref || undefined }
}
const usesExpiry = (line: Record<string, unknown>) => line.expiry_required ?? !!line.date_rule_version
const canVerifyDates = (line: Record<string, unknown>) => usesExpiry(line) && !!line.lot_id
  && !!line.lot_version && !!line.date_rule_version && !line.date_locked_at
const receiptLot: Field = {
  key: 'lot_id', label: '待核验批次', type: 'select',
  choices: ({ row }) => rows(row?.lines).filter(canVerifyDates)
    .map(data => ({ value: text(data.lot_id), label: `${text(data.sku_description)} · ${text(data.internal_no)}`, data })),
}
const recallLot: Field = {
  key: 'lot_id', label: '召回批次', type: 'select', depends: ['warehouse_id','sku_id'],
  choices: async ({ values, read, signal }) => {
    if (!values.sku_id || !values.warehouse_id) return []
    const stock = await allPages<Record<string, unknown>>((path, query) => read(path, signal, query), 'inventory/balances', {
      warehouse_id: values.warehouse_id, sku_id: values.sku_id,
    })
    return [...new Map(stock.filter(item => item.lot_id).map(data => [
      text(data.lot_id), { value: text(data.lot_id), label: text(data.internal_no), data },
    ])).values()]
  },
}
const recallShipment: Field = {
  key: 'shipment_line_id', label: '受影响发货', type: 'select',
  choices: ({ row }) => rows(row?.shipments).map(data => ({
    value: text(data.id), label: `${text(data.customer_name)} · 尚待处理 ${quantity(text(data.outstanding_qty))}`, data,
  })),
}
const recallKind: Field = {
  key: 'kind', label: '处置方式', type: 'select',
  choices: enumChoices({ returned: '退回', destroyed: '现场销毁' }),
}
const lookupReturn: Field = {
  key: 'return_doc', label: '已过账退货单', type: 'select', visible: values => values.kind === 'returned', depends: ['kind'],
  choices: async ({ values, read, signal }) => {
    if (values.kind !== 'returned') return []
    const items = await allPages<Record<string, unknown>>((path, query) => read(path, signal, query), 'sales-returns', { status: 'posted' })
    return items.map(data => ({ value: text(data.id), label: text(data.doc_no) }))
  },
}
const lookupReturnLine: Field = {
  key: 'return_line_id', label: '退货明细', type: 'select', visible: values => values.kind === 'returned', depends: ['return_doc'],
  choices: async ({ values, read, signal }) => {
    if (!values.return_doc) return []
    const reply = await read<Record<string, unknown>>(`sales-returns/${values.return_doc}`, signal)
    return rows(reply.lines).map(data => ({ value: text(data.line_id), label: `${text(data.sku_description)} · ${text(data.base_qty)}`, data }))
  },
}
function reviewRequest(kind: 'close' | 'release'): Operation {
  return {
    title: kind === 'close' ? '申请召回结案' : '申请批次解禁', action: `recall.request_${kind}`,
    fields: [...(kind === 'release' ? [{ key: 'lot_id', label: '批次', type: 'select',
      choices: ({ row }) => rows(row?.lots).filter(item => !item.released_at)
        .map((item,i) => ({ value: text(item.lot_id), label: `召回批次 ${i+1}` })),
    } satisfies Field] : []), reason, evidence],
    request: ({ row, values }) => ({ path: `recalls/${row?.id}/reviews`, body: {
      expected_version: row?.version, kind, lot_id: values.lot_id || undefined,
      reason: values.reason.trim(), evidence_ref: values.evidence_ref.trim(),
    } }),
  }
}
function reviewDecision(decision: 'approve' | 'reject' | 'withdraw', title: string): Operation {
  const eligible = (row: Record<string, unknown>) => rows(row.reviews).filter(item => Array.isArray(item.allowed_actions) && item.allowed_actions.includes(decision))
  return {
    title, visible: row => !!eligible(row).length, fields: [{
      key: 'review_id', label: '待办申请', type: 'select',
      choices: ({ row }) => row ? eligible(row).map(data => ({
        value: text(data.id), label: `${data.kind === 'release' ? '解禁' : '结案'} · ${text(data.reason)}`, data,
      })) : [],
    }, reason],
    request: context => ({ path: `recalls/${context.row?.id}/reviews/${context.values.review_id}/decision`, body: {
      decision, expected_version: selected(context, 'review_id').case_version, reason: context.values.reason.trim(),
    } }),
  }
}

export const qualityResources: Resource[] = [
  {
    title: '质检单', label: 'doc_no', path: 'inspections', capability: 'inspection.read', columns: [documentNo, statusColumn],
    detail: [documentNo,statusColumn, { key: 'result', label: '检验结论' },
      { key: 'qualified_qty', label: '合格量', format: value => quantity(text(value)) },
      { key: 'quarantined_qty', label: '隔离量', format: value => quantity(text(value)) },
      { key: 'inspected_at', label: '质检时间', format: value => displayLocalTime(text(value)) }],
    create: { title: '登记质检', capability: 'inspection.create', fields: [receiptSource,sourceDoc,sourceLine,...inspectionFields],
      request: context => ({ path: 'inspections', body: inspectionBody(context) }) },
    operations: [
      { title: '修改质检结论', action: 'inspection.edit', method: 'PUT',
        fields: inspectionFields.map(item => ({ ...item, default: item.key === 'inspected_at' ? undefined : row => text(row?.[item.key]) })),
        request: context => ({ path: `inspections/${context.row?.id}`, body: { ...inspectionBody(context), expected_version: context.row?.version } }) },
      ...[['复核放行','inspection.approve','approve'], ['质检过账','inspection.post','post']].map(([title,code,endpoint]): Operation => ({
        title, action: code, request: ({ row }) => ({ path: `inspections/${row?.id}/${endpoint}`, body: { expected_version: row?.version } }),
      })),
    ],
  },
  {
    title: '收货效期核验', label: 'doc_no', path: 'receipts', capability: 'lot.verify_dates', columns: [documentNo,statusColumn], listQuery: { status: 'posted' },
    lines: [{ key: 'lines', title: '收货批次', columns: [{ key: 'sku_description', label: '商品' }, { key: 'internal_no', label: '批次' },
      { key: 'label_produced_on', label: '原标签生产日' }, { key: 'label_expires_on', label: '原标签到期日' },
      { key: 'verified_at', label: '核验状态', format: (value, line) => !usesExpiry(line) ? '不适用' : value ? '已核验' : '待核验' }] }],
    operations: [{
      title: '核验批次日期', capability: 'lot.verify_dates', visible: row => rows(row.lines).some(canVerifyDates),
      fields: [receiptLot, field('produced_on','生产日期','date'), field('expires_on','到期日期','date'), optional('best_before_on','最佳食用日期','date'),
        { key: 'date_source', label: '日期来源', type: 'select', choices: enumChoices({ supplier_label: '供应商标签', manual: '人工核验', gs1_ai17: '条码到期日', gs1_ai15_derived: '条码最佳食用日换算' }) }, evidence],
      request: context => {
        const { values } = context
        const line = selected(context, 'lot_id')
        return { path: `lots/${values.lot_id}/verify-dates`, body: {
          warehouse_id: line.warehouse_id, expected_version: line.lot_version, date_rule_version: line.date_rule_version,
          produced_on: values.produced_on, expires_on: values.expires_on, date_source: values.date_source,
          best_before_on: values.best_before_on || undefined, evidence_ref: values.evidence_ref.trim(),
        } }
      },
    }],
  },
  {
    title: '召回处理', label: 'case_no', path: 'recalls', capability: 'recall.read', columns: [{ key: 'case_no', label: '案件号' },statusColumn],
    detail: [{ key: 'case_no', label: '案件号' },statusColumn,{ key: 'reason', label: '召回原因' }],
    enrich: async (row, read, signal) => ({ ...row,
      shipments: await allPages((path, query) => read(path, signal, query), `recalls/${row.id}/shipments`),
      reviews: await allPages((path, query) => read(path, signal, query), `recalls/${row.id}/reviews`),
    }),
    lines: [{ key:'shipments', title:'受影响客户与发货', columns: [{ key:'customer_name',label:'客户' },{ key:'shipped_qty',label:'发货量' },
      { key:'returned_qty',label:'已退回' },{ key:'destroyed_qty',label:'已销毁' },{ key:'outstanding_qty',label:'待处置' }] },
      { key:'reviews',title:'结案与解禁申请',columns:[{ key:'kind',label:'类型',format: value => value === 'release' ? '解禁' : '结案' },statusColumn,{key:'reason',label:'原因'}] }],
    create: { title: '新建召回案件', capability: 'recall.create', fields: [warehouse(),sku,recallLot,reason],
      request: ({ values }) => ({ path: 'recalls', body: { lot_ids: [values.lot_id], reason: values.reason.trim() } }) },
    operations: [
      { ...action('激活召回','recall.activate','recalls'), fields: [],
        request: ({ row }) => ({ path: `recalls/${row?.id}/activate`, body: { expected_version: row?.version } }) },
      { title:'登记客户通知', action:'recall.notify', method:'PUT', fields:[recallShipment,evidence,optional('outstanding_reason','未完成原因','textarea')],
        request: ({ row, values }) => ({ path: `recalls/${row?.id}/notifications/${values.shipment_line_id}`,
          body: { expected_version: row?.version, notified_at: new Date().toISOString(), evidence_ref: values.evidence_ref.trim(), outstanding_reason: values.outstanding_reason || undefined } }) },
      { title:'登记召回处置',action:'recall.disposition',fields:[recallShipment,recallKind,lookupReturn,lookupReturnLine,field('quantity','处置数量','decimal'),field('evidence_line_key','凭据分项编号'),evidence],
        request: context => {
          const { row, values } = context
          const shipment = selected(context,'shipment_line_id')
          const amount = scaled(values.quantity.trim())
          if (!amount) throw new Error('处置数量须大于零。')
          return { path: `recalls/${row?.id}/dispositions`, body: {
            shipment_line_id: values.shipment_line_id, lot_id: shipment.lot_id, customer_id: shipment.customer_id,
            kind: values.kind, quantity: unscaled(amount), evidence_line_key: values.evidence_line_key.trim(),
            evidence_ref: values.evidence_ref.trim(), return_line_id: values.return_line_id || undefined,
          } }
        } },
      reviewRequest('close'), reviewRequest('release'), reviewDecision('approve','通过召回复核'),
      reviewDecision('reject','驳回召回复核'), reviewDecision('withdraw','撤回召回复核'),
    ],
  },
]
