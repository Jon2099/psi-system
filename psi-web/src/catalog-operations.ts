import type { Field, FormContext, Operation, RecordRow, Resource } from './operations'
import { enumChoices, field, optional, reason, rows, text } from './operations'
import { scaled } from './receiving'

const capability = 'catalog.manage'
const modes: Record<string, string> = { quantity: '按数量', lot: '按批次', serial: '按序列号' }
const yesNo = enumChoices({ true: '是', false: '否' })
const code = { key: 'code', label: '编码' }
const name = { key: 'name', label: '名称' }
const enabled = { key: 'enabled', label: '状态', format: (value: unknown) => value ? '启用' : '停用' }
const search = { key: 'q', label: '编码或名称' }
const catalogDefaults = {
  label: 'name', capability, search, refreshAfterWrite: true, showDetailsDuringEdit: false as const,
  statusFilter: { parameter: 'enabled' as const, label: '档案状态', defaultLabel: '全部状态',
    choices: enumChoices({ true: '启用', false: '停用' }), capability: [capability] },
}
const identity = [field('code', '编码'), field('name', '名称')]
const tracking: Field = { key: 'tracking_mode', label: '追踪模式', type: 'select', choices: enumChoices(modes), default: 'quantity' }
const expiry: Field = {
  key: 'expiry_required', label: '要求效期', type: 'select', choices: yesNo, default: 'false',
  visible: values => values.tracking_mode === 'lot',
}
const trackFields: Field[] = [
  { ...tracking, default: row => text(row?.tracking_mode) || 'quantity' },
  { ...expiry, default: row => String(row?.expiry_required === true) },
]
const trackingColumn = { key: 'tracking_mode', label: '追踪模式', format: (value: unknown) => modes[text(value)] || '—' }
const booleanColumn = (key: string, label: string) => ({ key, label, format: (value: unknown) => value ? '是' : '否' })
const isExpiry = (values: Record<string, string>) => values.tracking_mode === 'lot' && values.expiry_required === 'true'
const days = (key: string, label: string): Field => ({ ...field(key, label, 'decimal'), default: '0', visible: isExpiry })
const expiryFields = [days('min_receipt_days','最少收货效期（天）'), days('min_ship_days','最少发货效期（天）'),
  days('warning_days','到期预警（天）')]
const skuFields: Field[] = [...identity, optional('specification','规格'), field('base_unit','基本单位'),
  { ...field('qty_scale','允许小数位','decimal'),default:'0' }]
const inspection: Field = { key:'inspection_required',label:'需要质检',type:'select',choices:yesNo,default:'false' }
const storage = optional('storage_requirements','储存要求')
const unitCode = field('unit_code','包装单位')
const measure: Field = { key:'measure_mode',label:'包装计量方式',type:'select',
  choices:enumChoices({fixed:'固定换算',weighed:'变重'}),default:'fixed' }
const ratio = field('base_per_unit','每包装折基本量','decimal')

function whole(value: string, label: string, max = 2_147_483_647): number {
  const input = value.trim()
  const number = Number(input)
  if (!/^\d+$/.test(input) || !Number.isSafeInteger(number) || number > max) {
    throw new Error(`请填写有效的${label}（0 到 ${max} 的整数）。`)
  }
  return number
}

function skuSettings(values: FormContext['values'], trackingMode: string, required: boolean) {
  const qtyScale = whole(values.qty_scale, '允许小数位', 6)
  if (trackingMode === 'serial' && qtyScale) throw new Error('按序列号追踪的商品只能按整数计量。')
  return {
    code:values.code.trim(), name:values.name.trim(), specification:values.specification.trim(), base_unit:values.base_unit.trim(),
    qty_scale:qtyScale, inspection_required:values.inspection_required==='true',
    min_receipt_days:required?whole(values.min_receipt_days,'最少收货效期'):0,
    min_ship_days:required?whole(values.min_ship_days,'最少发货效期'):0,
    warning_days:required?whole(values.warning_days,'到期预警'):0,
    storage_requirements:values.storage_requirements.trim() || undefined,
  }
}

const units = (values: FormContext['values'], base: string) => {
  const unit = values.unit_code.trim()
  const ratio = values.base_per_unit.trim()
  if (!unit && !ratio) return []
  if (!unit || unit === base) throw new Error('换算单位须填写且须区别于基本单位。')
  if (values.measure_mode === 'weighed') return [{ unit_code: unit, measure_mode: 'weighed' }]
  if ((scaled(ratio) ?? 0n) <= 0n) throw new Error('固定包装换算须大于零，且最多有 6 位小数。')
  return [{ unit_code: unit, measure_mode: 'fixed', base_per_unit: ratio }]
}
const partnerTypes = [['is_supplier','供应商'],['is_customer','客户'],['is_producer','生产方']] as const
const partnerFields: Field[] = [...identity,...partnerTypes.map(([key,label]):Field=>
  ({key,label,type:'select',choices:yesNo,default:'false'})),
  {...field('min_delivery_days','最短交货天数','decimal'),default:'0'}, optional('contact_ref','联系人档案编号')]
function partnerSettings(values: FormContext['values']) {
  const types = Object.fromEntries(partnerTypes.map(([key])=>[key,values[key]==='true']))
  if (!Object.values(types).some(Boolean)) throw new Error('请至少选择一种往来单位类型。')
  return {code:values.code.trim(),name:values.name.trim(),...types,
    min_delivery_days:whole(values.min_delivery_days,'最短交货天数'),contact_ref:values.contact_ref.trim()||undefined}
}

const warehouseKinds = { saleable:'实物仓', quarantine:'隔离仓' }
const legacyWarehouseKinds = { ...warehouseKinds, transit:'历史在途仓' }
const timezone: Field = {...field('timezone','仓库时区'), default:'Asia/Shanghai'}
const warehouseFields: Field[] = [...identity, timezone,
  {key:'kind',label:'仓库类型',type:'select',choices:enumChoices(warehouseKinds),default:'saleable'}]
function warehouseSettings(values: FormContext['values']) {
  return {code:values.code.trim(), name:values.name.trim(), timezone:values.timezone.trim(), kind:values.kind}
}

const editable = (fields: Field[]) => fields.map(item => ({
  ...item, default: (row?: RecordRow) => typeof row?.[item.key] === 'boolean' ? String(row[item.key]) : text(row?.[item.key]),
}))
function update(path: string, {row,values}:FormContext, data: unknown) {
  return {path:`${path}/${row?.id}`,
    body:{revision:{expected_version:row?.catalog_version,reason:values.reason.trim()},data}}
}
function statusActions(path:string, name:string):Operation[] {
  return [false,true].map(activate=>({
    title:`${activate?'启用':'停用'}${name}`, capability, method:'PUT',
    description:activate ? `启用后，有权限的用户可以在新业务中选择该${name}。`
      : `停用后，新业务不能选择该${name}。历史单据和档案记录会保留。`,
    visible:row=>row.enabled!==activate, fields:[reason],
    request:context=>{
      const request=update(path,context,activate)
      return {...request,path:`${request.path}/status`}
    },
  }))
}
const skuPath='catalog/skus'
const partnerPath='catalog/partners'
const warehousePath='catalog/warehouses'
function unitOperation(context:FormContext, data:object) {
  const request=update(skuPath,context,data)
  return {...request,path:`${request.path}/units`}
}

export const catalogResources: Resource[] = [
  {
    ...catalogDefaults, title: '商品档案', path: skuPath, columns: [code, name, enabled],
    detail: [code, name, enabled, {key:'specification',label:'规格'}, {key:'base_unit',label:'基本单位'},
      {key:'qty_scale',label:'允许小数位'}, trackingColumn, booleanColumn('expiry_required','要求效期'),
      booleanColumn('inspection_required','需要质检'), {key:'min_receipt_days',label:'最少收货效期（天）'},
      {key:'min_ship_days',label:'最少发货效期（天）'}, {key:'warning_days',label:'到期预警（天）'},
      {key:'storage_requirements',label:'储存要求'}],
    lines: [{key:'units',title:'包装与换算',columns:[{key:'unit_code',label:'单位'},
      {key:'measure_mode',label:'计量方式',format:value=>value==='weighed'?'变重':'固定'},
      {key:'base_per_unit',label:'每单位折基本量'}]}],
    create: {
      title:'新建商品', capability,
      fields:[...skuFields, tracking, expiry, inspection, ...expiryFields, storage, {...unitCode,required:false},
        {...measure,required:false,visible:values=>!!values.unit_code.trim()},
        {...ratio,required:false,visible:values=>!!values.unit_code.trim() && values.measure_mode==='fixed'}],
      request: ({values}) => {
        const required = isExpiry(values)
        return { path:skuPath,body:{
          ...skuSettings(values,values.tracking_mode,required), tracking_mode:values.tracking_mode,
          expiry_required:required, units:units(values,values.base_unit.trim()),
        } }
      },
    },
    operations: [{
      title:'编辑商品', capability, method:'PUT',
      fields:row=>[...editable([...skuFields,inspection,storage,
        ...(row?.expiry_required ? expiryFields.map(item=>({...item,visible:undefined})) : [])]),reason],
      request:context=>update(skuPath,context,skuSettings(context.values,text(context.row?.tracking_mode),context.row?.expiry_required===true)),
    }, {
      title:'修改追踪策略', capability, method:'PUT', fields:trackFields,
      visible:row=>row.enabled===true && Number.isInteger(row.rule_version),
      request:({row,values})=>({path:`skus/${row?.id}/tracking-policy`,body:{
        expected_version:row?.rule_version, tracking_mode:values.tracking_mode, expiry_required:isExpiry(values),
      }}),
    }, {
      title:'保存包装换算', capability, method:'PUT', fields:[unitCode,measure,
        {...ratio,visible:values=>values.measure_mode==='fixed'},reason],
      request:context=>unitOperation(context,{operation:'set',...units(context.values,text(context.row?.base_unit))[0]}),
    }, {
      title:'移除包装换算', capability, method:'PUT',
      visible:row=>rows(row.units).some(item=>item.unit_code!==row.base_unit),
      fields:[{...unitCode,type:'select',choices:({row})=>rows(row?.units)
        .filter(item=>item.unit_code!==row?.base_unit).map(item=>({value:text(item.unit_code),label:text(item.unit_code)}))},reason],
      request:context=>unitOperation(context,{operation:'remove',unit_code:context.values.unit_code}),
    }, ...statusActions(skuPath,'商品')],
  },
  {
    ...catalogDefaults, title:'往来单位档案', path:partnerPath, columns:[code,name,enabled],
    detail:[code,name,enabled,...partnerTypes.map(([key,label])=>booleanColumn(key,label)),
      {key:'min_delivery_days',label:'最短交货天数'},{key:'contact_ref',label:'联系人档案编号'}],
    create:{
      title:'新建往来单位', capability,
      fields:partnerFields, request:({values})=>({path:partnerPath,body:partnerSettings(values)}),
    },
    operations:[{title:'编辑往来单位',capability,method:'PUT',fields:[...editable(partnerFields),reason],
      request:context=>update(partnerPath,context,partnerSettings(context.values))},...statusActions(partnerPath,'往来单位')],
  },
  {
    ...catalogDefaults, title:'仓库档案', path:warehousePath,
    columns:[code,name,{key:'kind',label:'仓库类型',format:value=>legacyWarehouseKinds[text(value) as keyof typeof legacyWarehouseKinds] || '—'},enabled],
    detail:[code,name,{key:'kind',label:'仓库类型',format:value=>legacyWarehouseKinds[text(value) as keyof typeof legacyWarehouseKinds] || '—'},
      {key:'timezone',label:'仓库时区'},enabled],
    create:{title:'新建仓库',capability,fields:warehouseFields,request:({values})=>({path:warehousePath,body:warehouseSettings(values)})},
    operations:[{title:'编辑仓库',capability,method:'PUT',
      fields:row=>[...editable(warehouseFields.map(item=>item.key==='kind'&&row?.kind==='transit'
        ? {...item,choices:enumChoices(legacyWarehouseKinds)} : item)),reason],
      request:context=>update(warehousePath,context,warehouseSettings(context.values))},...statusActions(warehousePath,'仓库')],
  },
]
