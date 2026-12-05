import type { Field, FormContext, Operation, RecordRow, Resource } from './operations'
import { allPages } from './api'
import { displayLocalTime, yuan } from './format'
import { businessDate, enumChoices, evidence, field, optional, reason, selected, statusColumn, text } from './operations'
import { scaled } from './receiving'

const currency = 'CNY'
const bookNames: Record<string, string> = { customer:'应收', supplier:'应付' }
const directions: Record<string, string> = { debit:'借方', credit:'贷方', in:'收款', out:'付款', forward:'核销', reverse:'反核销' }
const allocationState = { key:'reversed_by_allocation_id',label:'状态',format:(value:unknown,row:RecordRow)=>
  row.direction==='reverse'?'反核销记录':value?'已反核销':value===null?'有效':'—' }
const instructionTypes: Record<string,string> = { collection:'收款', payout:'付款', refund:'退款' }
const reference = (key: string, label: string) => ({ key, label })
const amount = (key: string, label: string) => ({ key, label, format: (value: unknown) => value == null ? '—' : yuan(text(value)) })
const book = { key:'book', label:'账簿', format:(value: unknown) => bookNames[text(value)] || '—' }
const direction = { key:'direction', label:'方向', format:(value: unknown) => directions[text(value)] || '—' }
const amountYuan = field('amount', '金额（元）', 'decimal')
const bookField = { key:'book', label:'往来类别', type:'select', choices:enumChoices(bookNames) } satisfies Field
const partnerId = field('partner_id','往来单位编号')
const evidenceRef = evidence
const bankDate = { ...businessDate, key:'bank_business_date', label:'流水业务日期' }
const booked = { key:'booked_at', label:'入账时间', format:(value: unknown) => value ? displayLocalTime(text(value)) : '—' }
function minor(value: string, signed = false): string {
  const normalized = value.trim()
  const absolute = scaled(normalized.replace(/^-/u,''), 2)
  if (!absolute || !signed && normalized.startsWith('-')) throw new Error('请输入有效的人民币金额，最多两位小数。')
  const result = absolute / 10000n
  if (result > 9223372036854775807n) throw new Error('金额超出可办理范围。')
  return (normalized.startsWith('-') ? -result : result).toString()
}
async function lookup(context: FormContext, path: string, query?: Record<string,string>): Promise<RecordRow[]> {
  return allPages<RecordRow>((name, params) => context.read(name, context.signal, params), path, query)
}
const bankAccount: Field = {
  key:'bank_account_id', label:'资金账户', type:'select',
  choices: async context => (await lookup(context,'bank-accounts')).filter(row => !row.closed_on)
    .map(data => ({ value:text(data.bank_account_id), label:`${text(data.account_name)} · ${data.kind === 'cash' ? '现金' : '银行'}`,data })),
}
const settlementKind = (context: FormContext): string => text(selected(context,'bank_account_id').kind)

function openItem(key: string, label: string, filter: (row: RecordRow, context: FormContext) => boolean, dependencies: string[] = []): Field {
  return { key, label, type:'select', depends:dependencies,
    choices: async context => (await lookup(context,'open-items')).filter(data => Number(data.available_minor) > 0 && filter(data, context))
      .map(data => ({ value:text(data.item_id), label:`${bookNames[text(data.book)]} · ${directions[text(data.direction)]} · 可分配 ${yuan(text(data.available_minor))} · ${text(data.doc_id || data.item_id)}`, data })) }
}
const counterpartItem = openItem('counterpart_id','对应往来', (row, context) => {
  const current = context.row
  return !!current && row.item_id !== current.item_id && row.direction !== current.direction
    && row.partner_id === current.partner_id && row.book === current.book
})
const pendingSettlement: Operation['visible'] = (row, access) => row.status === 'draft' && row.registered_by !== access.member_id
const settlementActions = [
  ...(['approve','reject'] as const).map((decision): Operation => ({
    title: decision === 'approve' ? '通过凭证复核' : '驳回凭证', capability:'settlement.review', visible:pendingSettlement,
    fields:[decision === 'reject' ? field('review_note','复核说明','textarea') : optional('review_note','复核说明','textarea')],
    request:({ row, values, access }) => {
      if (row?.registered_by === access.member_id) throw new Error('凭证须由另一名有权限的成员复核。')
      return { path:`settlements/${row?.settlement_id}/review`, body:{ expected_version:row?.version, decision, review_note:values.review_note || undefined } }
    },
  })),
  {
    title:'凭证核销', capability:'allocation.create', visible:row => row.status === 'posted' && !row.reversal_of && Number(row.available_minor) > 0,
    fields:[openItem('item_id','待核销往来', (row,{row:source}) => row.partner_id === source?.partner_id && row.book === source?.book
      && row.direction === (source?.direction === 'in' ? 'debit' : 'credit')), amountYuan],
    request:context => ({ path:`settlements/${context.row?.settlement_id}/allocate`, body:{
      expected_settlement_version:context.row?.version, items:[{
        item_id:context.values.item_id, expected_version:selected(context,'item_id').version, amount_minor:minor(context.values.amount),
      }],
    } }),
  },
  {
    title:'资金凭证抵扣', capability:'allocation.create', visible:row => row.status === 'posted' && !row.reversal_of && Number(row.available_minor) > 0,
    fields:[{ key:'target_settlement_id', label:'对手凭证', type:'select', choices:async context =>
      (await lookup(context,'settlements')).filter(data => data.status === 'posted' && !data.reversal_of && data.partner_id === context.row?.partner_id
        && data.book === context.row?.book && data.direction !== context.row?.direction && Number(data.available_minor) > 0)
        .map(data => ({ value:text(data.settlement_id), label:`${directions[text(data.direction)]} · 可分配 ${yuan(text(data.available_minor))} · ${text(data.bank_reference || data.settlement_id)}`, data })) },amountYuan,reason],
    request:context => ({ path:`settlements/${context.row?.settlement_id}/offset`,body:{
      target_settlement_id:context.values.target_settlement_id, expected_version:context.row?.version,
      expected_target_version:selected(context,'target_settlement_id').version, amount_minor:minor(context.values.amount), reason:context.values.reason.trim(),
    } }),
  },
  {
    title:'登记费用',capability:'reconciliation.resolve',visible:row=>row.status==='posted',
    fields:[field('fee_kind','费用类别'),{ key:'direction',label:'费用方向',type:'select',choices:enumChoices({charge:'扣费',refund:'退费'}) },
      { ...field('original_fee_id','原费用编号'), visible:values=>values.direction==='refund' },
      amountYuan,{ ...businessDate,key:'statement_date',label:'账单日' },field('source_line_key','来源明细编号'),evidenceRef],
    request:({ row, values })=>({path:'fund-fees',body:{
      settlement_id:row?.settlement_id,fee_kind:values.fee_kind,direction:values.direction,amount_minor:minor(values.amount),
      currency,statement_date:values.statement_date,evidence_ref:values.evidence_ref,source_line_key:values.source_line_key,
      original_fee_id:values.original_fee_id||undefined,
    }}),
  },
] satisfies Operation[]

function instructionOperation(title: string, action: string, path: string, fields: Field[], body: (context: FormContext) => object): Operation {
  return { title, action, fields, request: context => ({ path:`fund-instructions/${context.row?.instruction_id}/${path}`, body:body(context) }) }
}
const selectedSources: Field = { ...openItem('item_id','关联应收／应付',(row, context) => {
  const kind = context.values.kind
  return row.partner_id === context.values.partner_id
    && (kind === 'payout' ? row.book === 'supplier' && row.direction === 'credit'
      : row.book === 'customer' && row.direction === (kind === 'refund' ? 'credit' : 'debit'))
},['kind','partner_id']),required:false }
const instructionPayee:Field = {
  key:'payee_account_id',label:'已核验收款账户',type:'select',depends:['partner_id','kind'],
  visible:values => values.kind === 'payout',
  choices: async context => context.values.kind !== 'payout' ? [] : (await lookup(context,'payee-accounts'))
    .filter(data => data.partner_id === context.values.partner_id && data.status === 'verified')
    .map(data=>({ value:text(data.payee_account_id),label:text(data.account_name || data.payee_name || data.payee_account_id),data })),
}
const instructionCreate:Operation = {
  title:'新建资金指令',capability:'instruction.create',
  fields:[{key:'kind',label:'收付类型',type:'select',choices:enumChoices(instructionTypes)},partnerId,amountYuan,
    field('merchant_id','渠道商户编号'),field('counterparty_ref','渠道对手方标识'),instructionPayee,
    { ...field('original_payment_id','原渠道收款操作编号'),visible:values=>values.kind==='refund' },
    { ...field('refund_reason','退款原因','textarea'),visible:values=>values.kind==='refund' },selectedSources],
  request: context=>{
    const { values } = context
    const amountMinor = minor(values.amount)
    if (values.kind !== 'collection' && !values.item_id) throw new Error('付款和退款须关联有效的往来项。')
    return {path:'fund-instructions',body:{
      partner_id:values.partner_id,kind:values.kind,currency,amount_minor:amountMinor,merchant_id:values.merchant_id,
      counterparty_ref:values.counterparty_ref,payee_account_id:values.payee_account_id||undefined,
      payee_version:selected(context,'payee_account_id').version,
      original_payment_id:values.original_payment_id||undefined,refund_reason:values.refund_reason||undefined,
      source_items:values.item_id ? [{item_id:values.item_id, amount_minor:amountMinor}] : [],
    }}
  },
}
const matchBank: Operation = {
  title: '登记银行流水匹配', capability: 'reconciliation.resolve',
  fields: [bankAccount, bankDate, field('bank_reference','银行流水号'), field('signed_amount','银行实收实付（元）','decimal'),
    field('merchant_ref','渠道商户编号'), field('batch_ref','渠道批次编号'),field('source_line_key','渠道分项编号'),
    { key:'settlement_id', label:'匹配的已过账凭证', type:'select', choices: async context =>
      (await lookup(context,'settlements')).filter(data => data.status === 'posted' && !data.reversal_of)
        .map(data => ({ value:text(data.settlement_id), label:`${directions[text(data.direction)]} · ${yuan(text(data.amount_minor))} · ${text(data.settlement_id)}`, data })) },
    field('line_amount','匹配金额（元）','decimal'), optional('fee_id','关联费用编号'), evidenceRef],
  reveal: { key:'bank_flow_id',label:'银行流水匹配编号' },
  request: ({ values }) => ({ path:'reconciliation/bank-matches', body:{
    bank_account_id:values.bank_account_id, bank_reference:values.bank_reference, bank_business_date:values.bank_business_date,
    currency, signed_minor:minor(values.signed_amount,true), evidence_ref:values.evidence_ref,
    lines:[{ merchant_ref:values.merchant_ref,batch_ref:values.batch_ref,source_line_key:values.source_line_key,
      settlement_id:values.settlement_id,currency,signed_minor:minor(values.line_amount,true),fee_id:values.fee_id||undefined }],
  } }),
}
export const financeResources:Resource[]=[
  {
    title:'应收应付',label:'item_id',id:'item_id',path:'open-items',capability:'open_item.read',
    columns:[reference('doc_id','来源单据'),book,direction,amount('original_minor','原金额'),amount('available_minor','可分配')],
    detail:[reference('posting_id','来源过账号'),reference('doc_id','来源单据'),book,direction,amount('original_minor','原金额'),
      amount('applied_minor','已核销'),amount('unapplied_minor','未核销'),amount('held_minor','占用'),amount('available_minor','可分配'),booked],
    operations:[{
      title:'往来项抵扣',capability:'allocation.create',visible:row=>Number(row.available_minor)>0,fields:[counterpartItem,amountYuan],
      request:context=>{
        const {row,values}=context
        const other=selected(context,'counterpart_id')
        const debit=row?.direction==='debit'?row:other
        const credit=row?.direction==='credit'?row:other
        return {path:'allocations',body:{debit_item_id:debit?.item_id,credit_item_id:credit?.item_id,
          expected_debit_version:debit?.version,expected_credit_version:credit?.version,amount_minor:minor(values.amount)}}
      },
    }],
  },
  {
    title:'收付款凭证',label:'settlement_id',id:'settlement_id',path:'settlements',capability:'settlement.read',
    lookupLabel:'收付款凭证编号',
    statusFilter:{ choices:enumChoices({draft:'待复核', rejected:'已驳回', reversed:'已冲销'}), capability:['settlement.create','settlement.review','reconciliation.resolve'] },
    columns:[reference('settlement_id','凭证编号'),reference('bank_business_date','业务日期'),book,direction,amount('amount_minor','金额'),statusColumn],
    detail:[reference('settlement_id','凭证编号'),reference('bank_reference','流水号'),reference('evidence_ref','凭据编号'),
      reference('bank_business_date','业务日期'),book,direction,amount('amount_minor','金额'),amount('available_minor','可分配'),statusColumn],
    create:{title:'登记收付款',capability:'settlement.create',fields:[bankAccount,{ key:'direction',label:'收付方向',type:'select',choices:enumChoices({in:'收款',out:'付款'}) },
      bookField,partnerId,amountYuan,bankDate,field('bank_reference','回单或现金凭证编号'),field('counterparty_name','往来单位名称'),
      optional('counterparty_last_four','对方账号后四位'),evidenceRef],
      request:context=>{
        const {values}=context
        const source=settlementKind(context)
        if (source==='bank' && !/^\d{4}$/u.test(values.counterparty_last_four)) throw new Error('银行凭证需要对方账号后四位。')
        return {path:'settlements',body:{source,bank_account_id:values.bank_account_id,bank_business_date:values.bank_business_date,
          bank_reference:values.bank_reference,partner_id:values.partner_id,book:values.book,direction:values.direction,
          amount_minor:minor(values.amount),currency,counterparty_name:values.counterparty_name,
          counterparty_last_four:values.counterparty_last_four||undefined,evidence_ref:values.evidence_ref}}
      }},
    operations:settlementActions,
  },
  {
    title:'核销记录',label:'allocation_id',id:'allocation_id',path:'allocations',capability:'allocation.read',
    search:{key:'settlement_id',label:'来源编号',fields:enumChoices({settlement_id:'收付款凭证',item_id:'应收应付往来项'})},
    columns:[reference('allocation_id','记录编号'),book,amount('amount_minor','金额'),direction,allocationState,booked],
    detail:[reference('allocation_id','记录编号'),book,amount('amount_minor','金额'),direction,allocationState,booked,
      reference('debit_item_id','借方来源'),reference('credit_item_id','贷方来源'),reference('reason','原因')],
    links:[{key:'reverses_allocation_id',label:'原核销记录'},{key:'reversed_by_allocation_id',label:'反向记录'}],
    enrich:async (row,read,signal)=>{
      if(row.direction!=='forward') return row
      if(!Object.hasOwn(row,'reversed_by_allocation_id')){
        const side=row.debit as RecordRow|undefined
        if (!side?.id) return row
        const key=side.kind==='settlement'?'settlement_id':'item_id'
        const candidates=await allPages<RecordRow>((path,query)=>read(path,signal,query),'allocations',{[key]:text(side.id)})
        const reversal=candidates.find(item=>item.reverses_allocation_id===row.allocation_id)
        row={...row,reversed_by_allocation_id:reversal?.allocation_id??null}
      }
      if (row.reversed_by_allocation_id) return row
      const sides=await Promise.all(['debit','credit'].map(async key=>{
        const side=row[key] as RecordRow|undefined
        if (!side?.id) return undefined
        return await read<RecordRow>(`${side.kind==='settlement'?'settlements':'open-items'}/${side.id}`,signal)
      }))
      return {...row,debit_version:sides[0]?.version,credit_version:sides[1]?.version}
    },
    operations:[{
      title:'反核销',capability:'allocation.reverse',visible:row=>row.direction==='forward'
        && row.reversed_by_allocation_id===null && !!row.debit_version && !!row.credit_version,fields:[reason],
      request:({row,values})=>({path:`allocations/${row?.allocation_id}/reverse`,body:{
        expected_debit_version:row?.debit_version,expected_credit_version:row?.credit_version,reason:values.reason.trim(),
      }}),
    }],
  },
  {
    title:'资金指令',label:'instruction_id',id:'instruction_id',path:'fund-instructions',capability:'instruction.read',
    columns:[reference('instruction_id','指令编号'),{key:'kind',label:'类型',format:value=>instructionTypes[text(value)]||'—'},amount('amount_minor','金额'),statusColumn],
    create:instructionCreate,
    operations:[
      instructionOperation('审批资金指令','approve','approve',[],({row})=>({expected_version:row?.version})),
      instructionOperation('驳回资金指令','reject','reject',[reason],({row,values})=>({expected_version:row?.version,reason:values.reason.trim()})),
      instructionOperation('重试失败指令','retry','retry',[],()=>({})),
      instructionOperation('凭证补记成功','confirm_success','confirm-success',[field('operation_id','渠道操作编号'),amountYuan,evidenceRef],
        ({row,values})=>({expected_version:row?.version,operation_id:values.operation_id,confirmed_amount_minor:minor(values.amount),evidence_ref:values.evidence_ref})),
    ],
  },
  {
    title:'对账差异',label:'difference_id',id:'difference_id',path:'reconciliation/differences',capability:'reconciliation.read',
    columns:[reference('difference_id','差异编号'),reference('statement_date','账单日'),amount('expected_minor','预期金额'),amount('actual_minor','实到金额'),statusColumn],
    detail:[reference('difference_id','差异编号'),reference('statement_date','账单日'),amount('expected_minor','预期金额'),amount('actual_minor','实到金额'),
      amount('difference_minor','差额'),statusColumn,reference('resolution','处置结论')],
    create: matchBank,
    operations:[{title:'处置对账差异',capability:'reconciliation.resolve',visible:row=>row.status!=='resolved',
      fields:[field('resolution','处置结论','textarea'),evidenceRef],request:({row,values})=>({
        path:`reconciliation/differences/${row?.difference_id}/resolve`,body:{resolution:values.resolution.trim(),evidence_ref:values.evidence_ref},
      })}],
  },
  {
    title:'公司资金账户',id:'bank_account_id',label:'account_name',path:'bank-accounts',capability:'bank_account.write',
    columns:[reference('account_name','账户名称'),reference('bank_name','开户银行'),reference('opened_on','开立日期'),reference('closed_on','关闭日期')],
    create:{title:'开立资金账户',capability:'bank_account.write',fields:[{
      key:'kind',label:'账户类型',type:'select',choices:enumChoices({bank:'银行账户',cash:'现金账户'}),
    },field('account_name','账户名称'),{ ...field('account_no_token','账号引用令牌'),visible:values=>values.kind==='bank' },
      { ...optional('bank_name','开户银行'),visible:values=>values.kind==='bank' },{ ...businessDate,key:'opened_on',label:'开立日期' }],
    request:({values})=>({path:'bank-accounts',body:{kind:values.kind,currency,account_name:values.account_name,
      account_no_token:values.account_no_token||undefined,bank_name:values.bank_name||undefined,opened_on:values.opened_on}})},
    operations:[{title:'关闭资金账户',capability:'bank_account.write',visible:row=>!row.closed_on,
      fields:[{ ...businessDate,key:'closed_on',label:'关闭日期' }],request:({row,values})=>({
        path:`bank-accounts/${row?.bank_account_id}/close`,body:{expected_version:row?.version,closed_on:values.closed_on},
      })}],
  },
]
