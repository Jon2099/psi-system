import assert from 'node:assert/strict'
import { it } from 'node:test'
import { claimBusinessReceipt, clearBusinessReceipts } from '../src/business-receipts.ts'

it('recovers the original key without storing the submitted financial information', async () => {
  const entries = new Map()
  const storage = {
    getItem: key => entries.get(key) ?? null,
    setItem: (key, value) => entries.set(key, value),
    removeItem: key => entries.delete(key),
  }
  const context = ['member-one', 'session-one', 'finance', 'org-one', 'settlements']
  const body = '{"bank_reference":"fixture bank reference"}'
  const first = await claimBusinessReceipt(storage, context, body, 'initial-key')
  assert.equal(first.recovered, false)
  assert.doesNotMatch([...entries.values()].join(), /member-one|session-one|fixture bank reference/)
  const retry = await claimBusinessReceipt(storage, context, body, 'new-key')
  assert.equal(retry.recovered, true)
  assert.equal(retry.key, first.key)
  const other = await claimBusinessReceipt(storage, ['different-member', ...context.slice(1)], body, 'other-key')
  assert.equal(other.key, 'other-key')
  retry.settle()
  assert.equal((await claimBusinessReceipt(storage, context, body, 'new-key')).key, 'new-key')
  clearBusinessReceipts(storage)
  assert.equal(entries.size, 0)
})
