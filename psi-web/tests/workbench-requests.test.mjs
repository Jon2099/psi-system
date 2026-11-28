import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { it } from 'node:test'
import ts from 'typescript'
import * as vue from 'vue'
import { compileScript, parse } from 'vue/compiler-sfc'

const id = '10000000-0000-4000-8000-000000000001'
const nextRequest = () => new Promise(resolve => setImmediate(resolve))

function deferred() {
  let resolve
  let reject
  const promise = new Promise((done, fail) => { resolve = done; reject = fail })
  return { promise, resolve, reject }
}

function setup(filename, props) {
  const { descriptor } = parse(readFileSync(new URL('../src/' + filename, import.meta.url), 'utf8'), { filename })
  const { outputText } = ts.transpileModule(compileScript(descriptor, { id: filename }).content, {
    compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 },
  })
  const modules = {
    vue: { ...vue, onMounted() {}, onUnmounted() {} },
    './api': { allPages: async (read, path) => (await read(path)).items, ApiError: class extends Error {}, message: String },
    './format': { yuan: String },
    './idempotency': { newIdempotencyKey: () => crypto.randomUUID() },
    './navigation': { navigate() {} },
  }
  const exports = {}
  const browser = { confirm: () => true, addEventListener() {}, removeEventListener() {} }
  const location = new URL('https://workbench.invalid/warehouse/inventory')
  new Function('exports', 'require', 'window', 'location', outputText)(exports, name => modules[name], browser, location)
  return exports.default.setup(props, { expose() {}, emit() {} })
}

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
  assert.equal(page.draftStatus(), undefined)
})
