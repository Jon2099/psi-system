import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { it } from 'node:test'
import ts from 'typescript'
import * as vue from 'vue'
import { compileScript, parse } from 'vue/compiler-sfc'
import * as receiving from '../src/receiving.ts'
import { quantityWithUnit } from '../src/format.ts'

const id = '10000000-0000-4000-8000-000000000001'
const nextRequest = () => new Promise(resolve => setImmediate(resolve))

function deferred() {
  let resolve
  let reject
  const promise = new Promise((done, fail) => { resolve = done; reject = fail })
  return { promise, resolve, reject }
}

function setup(filename, props, path = '/warehouse/inventory', emit = () => {}) {
  const { descriptor } = parse(readFileSync(new URL('../src/' + filename, import.meta.url), 'utf8'), { filename })
  const { outputText } = ts.transpileModule(compileScript(descriptor, { id: filename }).content, {
    compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 },
  })
  const modules = {
    vue: { ...vue, onMounted() {}, onUnmounted() {}, useId: () => crypto.randomUUID() },
    './api': { allPages: async (read, path) => (await read(path)).items, ApiError: class extends Error {}, message: String },
    './format': { yuan: String, quantity: String, quantityWithUnit },
    './idempotency': { newIdempotencyKey: () => crypto.randomUUID() },
    './navigation': { navigate() {} },
    './PurchasePayment.vue': {},
    './FinanceRequestAudit.vue': {},
    './DocumentProcessingHistory.vue': {},
    './TransitTransfers.vue': {},
    './ReceiptDraft.vue': {},
    './OrderDraft.vue': {},
    './OrderActions.vue': {},
    './ReservationActions.vue': {},
    './ReturnDraft.vue': {},
    './receiving': receiving,
    './agent-api': {},
    './agent-events': {},
    './config': { agentScopes: '', servicePaths: {} },
    './AgentPreferences.vue': {},
    './CatalogueSelect.vue': {},
  }
  const exports = {}
  const browser = { confirm: () => true, addEventListener() {}, removeEventListener() {} }
  const location = new URL(path, 'https://workbench.invalid')
  new Function('exports', 'require', 'window', 'location', outputText)(exports, name => modules[name], browser, location)
  return exports.default.setup(props, { expose() {}, emit })
}

it('submits the selected order action and rechecks its current authorization', () => {
  const order = { id, version: 3, allowed_actions: ['order.close_remainder'],
    lines: [{ line_id: id, sku_description: '测试商品', ordered: '2', received: '1', closed: '0' }] }
  const events = []
  const page = setup('OrderActions.vue', { order, disabled: false }, undefined, (...event) => events.push(event))
  page.start(page.allowed.value[0])
  page.reason.value = '结束履约'
  page.submit()
  assert.deepEqual(events, [['apply', 'close-remainder', { expected_version: 3, reason: '结束履约', line_ids: [id] }]])

  const restricted = setup('OrderActions.vue', { order: { ...order, allowed_actions: [] }, disabled: false }, undefined,
    () => assert.fail('an unauthorized operation must not be emitted'))
  restricted.start(page.allowed.value[0])
  restricted.reason.value = '越权尝试'
  restricted.submit()
})

it('discards a late stock search after the filters are cleared', async () => {
  const search = deferred()
  const page = setup('InventoryView.vue', { read: async path => path === 'skus'
    ? search.promise
    : path === 'me/access' ? { field_access: { cost: false } } : { items: [] } })
  page.keyword.value = 'old query'
  const lookup = page.searchProducts()
  page.resetFilters()
  search.resolve({ items: [{ id }] })
  await lookup
  assert.equal(page.keyword.value, '')
  assert.deepEqual(page.catalogue.value, [])
})

it('invalidates an old stock search as soon as the keyword changes', async () => {
  const priorSearch = deferred()
  const product = { id, name: '已选商品', code: 'SKU-B' }
  let priorSignal
  const page = setup('InventoryView.vue', { read: async (_path, signal, query) => {
    if (query.q === 'SKU-A') {
      priorSignal = signal
      return priorSearch.promise
    }
    return { items: [product] }
  } })
  page.selectedProduct.value = product
  page.sku.value = id
  page.keyword.value = 'SKU-A'
  const first = page.searchProducts()
  page.keyword.value = 'SKU-B'
  assert.equal(priorSignal.aborted, true)
  priorSearch.resolve({ items: [{ id: 'different', code: 'SKU-A' }] })
  await first
  assert.deepEqual(page.catalogue.value, [])
  assert.equal(page.selectedProduct.value, product)
  await page.searchProducts()
  assert.deepEqual(page.catalogue.value, [product])
})

it('resolves the selected SKU on a deep link even when the balance is empty', async () => {
  const product = { id, code: 'SKU-B', name: '测试商品' }
  const page = setup('InventoryView.vue', { read: async path => {
    if (path === 'warehouses') return { items: [{ id, name: '授权仓' }] }
    if (path === 'me/access') return { field_access: { cost: false } }
    if (path === 'skus/' + id) return product
    return { items: [] }
  } }, `/warehouse/inventory?sku=${id}`)
  await page.refreshScope()
  await nextRequest()
  assert.equal(page.selectedProduct.value, product)
  assert.deepEqual(page.result.value.items, [])
})

it('distinguishes no assigned warehouse from an authorized warehouse with no stock', async () => {
  let granted = false
  let balanceReads = 0
  const page = setup('InventoryView.vue', { read: async path => {
    if (path === 'warehouses') return { items: granted ? [{ id, name: '授权仓' }] : [] }
    if (path === 'me/access') return { field_access: { cost: false } }
    assert.equal(path, 'inventory/balances')
    balanceReads++
    return { items: [] }
  } })
  await page.refreshScope()
  assert.equal(page.noWarehouses.value, true)
  assert.equal(balanceReads, 0)
  granted = true
  await page.refreshScope()
  assert.equal(page.noWarehouses.value, false)
  assert.equal(balanceReads, 1)
  assert.deepEqual(page.result.value.items, [])
})

it('blocks a withdrawn warehouse and keeps the SKU when an authorized warehouse is selected', async () => {
  const available = '10000000-0000-4000-8000-000000000002'
  const directory = deferred()
  const balances = []
  let updated = false
  const page = setup('InventoryView.vue', { read: async (path, _signal, query) => {
    if (path === 'warehouses') return updated ? directory.promise : { items: [{ id, name: '旧仓' }] }
    if (path === 'me/access') return { field_access: { cost: false } }
    if (path === 'skus/' + id) return { id, code: 'SKU-B', name: '测试商品' }
    assert.equal(path, 'inventory/balances')
    balances.push(query)
    return { items: [] }
  } }, `/warehouse/inventory?warehouse=${id}&sku=${id}`)
  await page.refreshScope()
  updated = true
  const refreshed = page.refreshScope()
  assert.equal(page.checkingWarehouses.value, true)
  assert.equal(page.names.value.has(id), false)
  assert.equal(page.result.value, undefined)
  directory.resolve({ items: [{ id: available, name: '可用仓' }] })
  await refreshed
  assert.equal(page.warehouseUnavailable.value, true)
  assert.equal(balances.length, 1)
  page.warehouse.value = available
  await page.filter()
  assert.equal(page.warehouseUnavailable.value, false)
  assert.equal(balances[1].warehouse_id, available)
  assert.equal(balances[1].sku_id, id)
})

it('clears existing finance details and discards a late success after permission is denied', async () => {
  const item = { instruction_id: id, status: 'succeeded', amount_minor: '2200' }
  const lateDetails = deferred()
  let access = true
  let detailReads = 0
  let lateSignal
  const page = setup('FinanceAccess.vue', { read: async (path, signal) => {
    if (path === 'me/access') {
      if (!access) throw new Error('permission denied')
      return { capabilities: ['instruction.read'] }
    }
    assert.equal(path, 'fund-instructions/' + id)
    if (++detailReads === 2) {
      lateSignal = signal
      return lateDetails.promise
    }
    return item
  } }, `/finance?instruction=${id}`)
  await nextRequest()
  assert.equal(page.instruction.value, item)
  access = false
  const denied = page.load()
  assert.equal(page.instruction.value, undefined)
  await denied
  assert.match(page.error.value, /permission denied/)

  access = true
  const reauthorized = page.load()
  await nextRequest()
  access = false
  await page.load()
  assert.equal(lateSignal.aborted, true)
  lateDetails.resolve(item)
  await reauthorized
  assert.equal(page.instruction.value, undefined)
  assert.equal(detailReads, 2)

  access = true
  await page.load()
  assert.equal(page.instruction.value, item)
})

it('shows a finance result awaiting confirmation as pending', async () => {
  const page = setup('FinanceAccess.vue', { read: async path => path === 'me/access'
    ? { capabilities: ['instruction.read', 'instruction.read'] }
    : { instruction_id: id, status: 'unknown', amount_minor: '725' },
  }, `/finance?instruction=${id}`)
  await nextRequest()
  assert.equal(page.instructionStates[page.instruction.value.status], '待核实')
  assert.equal(page.instructionTone.value, 'pending')
  assert.deepEqual(page.capabilities.value, ['instruction.read'])
})

it('clears the loaded finance record and cancels a pending read when its number is edited', async () => {
  const item = { instruction_id: id, status: 'succeeded', amount_minor: '4161' }
  const lateDetails = deferred()
  let detailReads = 0
  let lateSignal
  const page = setup('FinanceAccess.vue', { read: async (path, signal) => {
    if (path === 'me/access') return { capabilities: ['instruction.read'] }
    if (++detailReads === 1) return item
    lateSignal = signal
    return lateDetails.promise
  } }, `/finance?instruction=${id}`)
  await nextRequest()
  assert.equal(page.instruction.value, item)
  page.instructionId.value = id.slice(0, -1) + '2'
  assert.equal(page.instruction.value, undefined)

  const read = page.loadInstruction()
  assert.equal(page.readingInstruction.value, true)
  page.instructionId.value = id.slice(0, -1) + '3'
  assert.equal(lateSignal.aborted, true)
  lateDetails.resolve(item)
  await read
  assert.equal(page.instruction.value, undefined)
  assert.equal(page.readingInstruction.value, false)
})

function payment(write) {
  const order = { id, doc_no: 'PO-test', version: 1, kind: 'purchase_order', partner_id: id, currency: 'CNY', coverage: 'full', status: 'confirmed' }
  const readOrder = async () => order
  const props = vue.reactive({
    orderId: id, readOrder, write,
    read: async path => path === 'me/access'
      ? { capabilities: ['settlement.create'] }
      : { items: [{ bank_account_id: id, currency: 'CNY', kind: 'bank' }] },
  })
  const page = setup('PurchasePayment.vue', props)
  async function reauthorize() {
    props.readOrder = readOrder
    await nextRequest()
  }
  async function fill() {
    await nextRequest()
    Object.assign(page.draft.value, { account: id, amount: '1', reference: 'bank-reference', date: '2026-11-28',
      counterparty: 'supplier', suffix: '1234', evidence: 'fixture' })
  }
  return { page, props, fill, reauthorize }
}

it('cancels the pre-submit check when order authorization is lost', async () => {
  let writes = 0
  const { page, props, fill, reauthorize } = payment(async () => { writes += 1 })
  const lookup = deferred()
  await fill()
  const order = page.order.value
  let reads = 0
  props.readOrder = () => ++reads === 1 ? Promise.resolve(order) : lookup.promise
  await nextRequest()
  const submit = page.submit()
  await nextRequest()
  props.readOrder = undefined
  await vue.nextTick()
  lookup.resolve(order)
  await submit
  await reauthorize()
  assert.equal(writes, 0)
  assert.equal(page.saving.value, false)
  assert.equal(page.draft.value.reference, 'bank-reference')
})

it('lets a sent payment finish and retries an uncertain write with the same key after reauthorization', async () => {
  const writes = []
  const firstResponse = deferred()
  const { page, props, fill, reauthorize } = payment((_path, key, body, signal) => {
    writes.push({ key, body, signal })
    return writes.length === 1 ? firstResponse.promise : { settlement_id: id, status: 'draft' }
  })
  await fill()
  const submit = page.submit()
  await nextRequest()
  assert.equal(writes.length, 1)
  props.readOrder = undefined
  await vue.nextTick()
  assert.equal(writes[0].signal.aborted, false)
  firstResponse.reject(new TypeError('response lost'))
  await submit
  await reauthorize()
  assert.ok(page.order.value)
  assert.equal(page.saving.value, false)
  assert.equal(page.draftStatus(), 'pending')
  await page.submit()
  assert.equal(writes.length, 2)
  assert.equal(writes[1].key, writes[0].key)
  assert.equal(writes[1].body, writes[0].body)
  assert.equal(page.receipt.value.settlement_id, id)
  assert.equal(page.receipt.value.order.doc_no, 'PO-test')
  assert.equal(page.receipt.value.amount, '100')
  assert.equal(page.orderLink.value, `/purchasing/receipts?order=${id}`)
  assert.equal(page.draftStatus(), undefined)
})

it('distinguishes rejected, uncertain and unsent receipt commands', async () => {
  const first = deferred()
  const writes = []
  const page = setup('PurchaseReceipts.vue', { write: (...args) => {
    writes.push(args.slice(0, 3))
    return first.promise
  } })
  page.firstLine.value = 'draft-line'
  page.offline.value = true
  page.makeCommand('draft', 'receipts', { business_date: '2026-11-29', lines: [] })
  assert.equal(writes.length, 0)
  assert.equal(page.draftStatus(), 'editing')
  assert.match(page.submissionError.value, /网络已断开，收货草稿未提交/)

  page.offline.value = false
  page.makeCommand('draft', 'receipts', { business_date: '2026-11-29', lines: [] })
  assert.equal(writes.length, 1)
  assert.equal(page.draftStatus(), 'pending')
  assert.equal(page.draftStatus(true), 'rejected')
  first.reject(new TypeError('connection dropped'))
  await nextRequest()
  assert.equal(page.draftStatus(true), 'pending')

  page.offline.value = true
  await page.send(true)
  assert.equal(writes.length, 1)
  assert.match(page.submissionError.value, /本次重试未发送/)
  page.offline.value = false
  await page.send(true)
  assert.deepEqual(writes[0], writes[1])
})

for (const scenario of [
  { file: 'PurchaseReceipts.vue', route: '/purchasing/receipts', resource: 'purchase-orders', scope: 'purchase.read', search: 'searchOrders' },
  { file: 'SalesFulfillment.vue', route: '/sales', resource: 'sales-orders', scope: 'sales.read', search: 'search' },
]) {
  it(`keeps a submitted ${scenario.resource} search while the warehouse directory loads`, async () => {
    const warehouseDirectory = deferred()
    const filteredOrders = deferred()
    const requests = []
    const found = { id, doc_no: 'QA-MATCH' }
    const page = setup(scenario.file, {
      initialAccess: Promise.resolve({ capabilities: [scenario.scope] }),
      read: (path, signal, query) => {
        if (path === 'warehouses') return warehouseDirectory.promise
        assert.equal(path, scenario.resource)
        requests.push({ signal, number: query.doc_no })
        return query.doc_no ? filteredOrders.promise : Promise.resolve({ items: [{ doc_no: 'UNFILTERED' }] })
      },
    }, scenario.route)

    const initializing = page.initialize()
    await nextRequest()
    page.documentNo.value = found.doc_no
    page[scenario.search]()
    assert.equal(requests[0].number, found.doc_no)

    warehouseDirectory.resolve({ items: [] })
    await initializing
    assert.equal(requests.length, 1)
    assert.equal(requests[0].signal.aborted, false)
    assert.equal(page.loading.value, true)

    filteredOrders.resolve({ items: [found] })
    await nextRequest()
    assert.deepEqual(page.list.value.items, [found])
    assert.equal(page.loading.value, false)
  })
}

it('ignores a delayed purchase order after its details are closed', async () => {
  const details = deferred()
  let signal
  const page = setup('PurchaseReceipts.vue', { read: (_path, active) => {
    signal = active
    return details.promise
  } }, '/purchasing/receipts')
  const opening = page.selectOrder(id)
  assert.equal(page.detailOpen.value, true)
  assert.equal(page.loadingDetail.value, true)
  page.closeDetail()
  assert.equal(signal.aborted, true)
  details.resolve({ id, doc_no: 'PO-delayed' })
  await opening
  assert.equal(page.detailOpen.value, false)
  assert.equal(page.loadingDetail.value, false)
  assert.equal(page.order.value, undefined)
})

it('cancels a receipt number search when the number is edited', async () => {
  const previous = deferred()
  const reads = []
  const page = setup('PurchaseReceipts.vue', { read: (path, signal, query) => {
    reads.push({ path, signal, query })
    if (query?.doc_no) return previous.promise
    return Promise.resolve({ items: [] })
  } }, '/purchasing/receipts')
  page.access.value = { capabilities: ['purchase.read', 'receipt.read'] }
  page.receiptNumber.value = 'rc-' + id
  const first = page.lookupReceipt({ submitter: null })
  page.receiptNumber.value = id
  page.changeReceiptNumber()
  assert.equal(reads[0].signal.aborted, true)
  assert.equal(page.receiptLookupPending.value, false)
  await page.lookupReceipt({ submitter: null })
  previous.resolve({ items: [{ id }] })
  await first
  assert.deepEqual(reads.map(read => [read.path, read.query]), [
    ['receipts', { doc_no: 'RC-' + id, limit: '1' }],
    ['receipts', { posting_id: id, limit: '1' }],
  ])
  assert.equal(page.detailOpen.value, false)
  assert.match(page.receiptLookupError.value, /没有找到可查看的收货单/)
})

it('opens the original receipt from a return, including receipts outside the selected order', async () => {
  const originalId = '10000000-0000-4000-8000-000000000002'
  const original = { id: originalId, doc_no: 'RC-original', kind: 'receipt' }
  const reads = []
  const page = setup('PurchaseReceipts.vue', { read: async path => {
    reads.push(path)
    return original
  } }, '/purchasing/receipts')
  const selectedOrder = { id, source_refs: [{ id: originalId, kind: 'receipt' }] }

  page.order.value = selectedOrder
  page.openOriginalReceipt(originalId)
  await nextRequest()
  assert.deepEqual(page.order.value, selectedOrder)
  assert.deepEqual(page.receipt.value, original)

  page.order.value = { id, source_refs: [] }
  page.openOriginalReceipt(originalId)
  await nextRequest()
  assert.equal(page.order.value, undefined)
  assert.deepEqual(page.receipt.value, original)
  assert.deepEqual(reads, [`receipts/${originalId}`, `receipts/${originalId}`])
})

it('offers only enabled source lines with remaining return quantity in both workbenches', () => {
  const enabled = { id, name: '启用仓', enabled: true }
  const paused = { id: 'paused', name: '停用仓', enabled: false }
  const lines = [
    { line_id: 'partial', warehouse_id: enabled.id, remaining_return_qty: '1.25' },
    { line_id: 'finished', warehouse_id: enabled.id, remaining_return_qty: '0.000000' },
    { line_id: 'unknown', warehouse_id: enabled.id },
    { line_id: 'paused', warehouse_id: paused.id, remaining_return_qty: '3' },
  ]
  const props = { read: async () => assert.fail('eligibility must use the original document'), write: async () => {} }
  const purchase = setup('PurchaseReceipts.vue', props)
  purchase.warehouses.value = new Map([[id, enabled], [paused.id, paused]])
  purchase.receipt.value = { status: 'posted', lines }
  assert.deepEqual(purchase.returnableReceiptLines.value.map(line => line.line_id), ['partial'])

  const sales = setup('SalesFulfillment.vue', props)
  sales.warehouses.value = [enabled, paused]
  sales.shipment.value = { status: 'posted', lines }
  assert.deepEqual(sales.returnableShipmentLines.value.map(line => line.line_id), ['partial'])
})

it('rejects more than the remaining quantity and accepts an exact final return', async () => {
  const line = { line_id: id, sku_id: id, warehouse_id: id, base_qty: '5', base_unit: '件', remaining_return_qty: '1.25' }
  const events = []
  const form = setup('ReturnDraft.vue', {
    kind: 'sales', lines: [line], disabled: false, warehouses: new Map([[id, { timezone: 'Asia/Shanghai' }]]),
  }, undefined, (...event) => events.push(event))
  await form.choose(id)
  form.reason.value = '分次退货'
  form.amount.value = '1.250001'
  form.save()
  assert.match(form.error.value, /剩余可退量（1\.25 件）/)
  assert.equal(events.length, 0)

  form.amount.value = '1.25'
  form.save()
  assert.equal(events.length, 1)
  assert.equal(events[0][1].lines[0].base_qty, '1.25')
})

it('clears the previous sales result when starting another return on the same shipment', () => {
  const page = setup('SalesFulfillment.vue', { read: async () => {}, write: async () => {} }, '/sales')
  const previous = { id, doc_no: 'SR-test', status: 'posted' }
  page.salesReturn.value = previous
  page.salesReturns.value = [previous]
  page.feedback.value = '退货已过账。'
  page.startReturn()
  assert.equal(page.returning.value, true)
  assert.equal(page.feedback.value, '')
  assert.equal(page.salesReturn.value, previous)
  assert.deepEqual(page.salesReturns.value, [previous])

  page.returning.value = false
  page.submitError.value = '上笔退单失败。'
  page.startReturn()
  assert.equal(page.submitError.value, '')
})

it('checks the actual shipment lot and reuses the exact posting command after a lost response', async () => {
  const writes = []
  const page = setup('SalesFulfillment.vue', { write: async (path, key, body) => {
    writes.push({ path, key, body })
    if (writes.length === 1) throw new TypeError('response lost')
    return { id }
  } }, '/sales')
  page.shipment.value = {
    id, version: 1, allowed_actions: ['shipment.post'], lines: [{
      line_id: 'line', reservation_id: 'reservation', sku_description: '批次品', tracking_mode: 'lot',
      lot_id: 'lot', internal_no: 'QA-LOT', base_qty: '1.000000',
    }],
  }
  page.confirmations.value = { line: 'wrong lot' }
  page.postShipment()
  assert.equal(writes.length, 0)
  page.access.value = { capabilities: ['shipment.post'] }
  page.postShipment()
  assert.match(page.submitError.value, /实发批号或序列号/)
  assert.equal(writes.length, 0)

  page.confirmations.value = { line: 'QA-LOT' }
  page.postShipment()
  await nextRequest()
  assert.equal(page.draftStatus(true), 'pending')
  assert.equal(writes.length, 1)
  assert.deepEqual(JSON.parse(writes[0].body), {
    expected_version: 1, lines: [{ reservation_id: 'reservation', line_id: 'line', actual_qty: '1', lot_id: 'lot' }],
  })
  await page.send()
  assert.deepEqual(writes[1], writes[0])
  assert.equal(page.draftStatus(), undefined)
})

it('restores a failed query and blocks sending after the original product becomes unavailable', async () => {
  const sku = '10000000-0000-4000-8000-000000000002'
  const other = '10000000-0000-4000-8000-000000000003'
  let productVisible = true
  const page = setup('AgentView.vue', { catalogue: async (path) => {
    if (path === 'warehouses') return { items: [{ id, name: '原仓库' }] }
    if (path === `skus/${sku}` && productVisible) return { id: sku, name: '原商品' }
    throw new Error('商品不可见')
  } }, '/agent')
  const original = { context: { warehouse_ids: [id], sku_ids: [sku] }, resume_from_run_id: other }
  page.retryTurn({ text: '继续查询', turn_seq: 2, failed_input: original })
  assert.equal(page.canSend.value, false)
  await nextRequest()
  assert.equal(page.canSend.value, true)
  assert.deepEqual(JSON.parse(page.submissionBody('继续查询')), {
    text: '继续查询', context: original.context, resume_from_run_id: other,
  })

  productVisible = false
  await page.refreshRetryProducts()
  assert.equal(page.retryProductUnavailable.value, true)
  assert.equal(page.canSend.value, false)
  page.product.value = { id: other, name: '明确重选的商品' }
  assert.equal(page.canSend.value, true)
  assert.deepEqual(JSON.parse(page.submissionBody('继续查询')).context, { warehouse_ids: [id], sku_ids: [other] })
})
