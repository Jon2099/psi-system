import assert from 'node:assert/strict'
import { it } from 'node:test'
import { authorizationMemory } from '../src/authorization-memory.ts'

const issuer = 'https://account.test'
const client = 'workbench'
const identity = {
  generation: '',
  subject: '10000000-0000-4000-8000-000000000001',
  sessionId: '10000000-0000-4000-8000-000000000002',
}
const originalGrant = '10000000-0000-4000-8000-000000000003'
const newGrant = '10000000-0000-4000-8000-000000000004'
const anotherSession = '10000000-0000-4000-8000-000000000005'
const organization = '10000000-0000-4000-8000-000000000006'

function storage() {
  const values = new Map()
  return {
    getItem: key => values.get(key) ?? null,
    setItem: (key, value) => values.set(key, value),
    removeItem: key => values.delete(key),
    values,
  }
}

it('restores grant identifiers in a fresh tab for the same issuer and client', () => {
  const durable = storage()
  const first = authorizationMemory(durable, storage(), issuer, client, () => '')
  first.remember('account', { ...identity, accessToken: 'access', refreshToken: 'refresh' }, originalGrant)
  first.remember('agent', identity, newGrant, organization)
  first.clearTab()

  const reopened = authorizationMemory(durable, storage(), issuer, client, () => '')
  const saved = { ...identity, business: { account: originalGrant }, agent: { [organization]: newGrant } }
  assert.deepEqual(reopened.remembered(), saved)
  assert.deepEqual([...durable.values.values()].map(value => JSON.parse(value)), [saved])
  assert.equal(authorizationMemory(durable, storage(), issuer, 'another-client', () => '').remembered(), undefined)
  assert.equal(authorizationMemory(durable, storage(), 'https://other.test', client, () => '').remembered(), undefined)
})

it('migrates prior page data following successful renewal, and falls back when durable writes are blocked', () => {
  const tab = storage()
  const durable = storage()
  const legacyKey = 'psi-oidc-grants'
  tab.setItem(legacyKey, JSON.stringify({ ...identity, business: { account: originalGrant, finance: 'invalid' }, agent: {} }))
  const memory = authorizationMemory(durable, tab, issuer, client, () => '')
  assert.deepEqual(memory.remembered()?.business, { account: originalGrant })

  const blocked = authorizationMemory({ ...durable, setItem: () => { throw Error('blocked') } }, tab, issuer, client, () => '')
  blocked.remember('account', identity, newGrant)
  assert.equal(blocked.remembered()?.business.account, newGrant)
  assert.equal(tab.getItem(legacyKey), null)
  assert.equal(durable.values.size, 0)

  memory.remember('account', identity, newGrant)
  assert.equal(tab.values.size, 0)
  assert.equal(authorizationMemory(durable, storage(), issuer, client, () => '').remembered()?.business.account, newGrant)
})

it('keeps a grant replaced by another tab and clears grants when the account session changes', () => {
  const durable = storage()
  const first = authorizationMemory(durable, storage(), issuer, client, () => '')
  const second = authorizationMemory(durable, storage(), issuer, client, () => '')
  first.remember('account', identity, originalGrant)
  first.remember('agent', identity, originalGrant, organization)
  second.remember('account', identity, newGrant)
  first.forget('account', originalGrant)
  assert.equal(second.remembered()?.business.account, newGrant)
  first.forget('agent', originalGrant, organization)
  assert.deepEqual(second.remembered()?.agent, {})

  first.remember('finance', { ...identity, sessionId: anotherSession }, originalGrant)
  assert.deepEqual(second.remembered()?.business, { finance: originalGrant })
})

it('invalidates saved pointers and ignores late results after explicit logout', () => {
  const durable = storage()
  let generation = ''
  const first = authorizationMemory(durable, storage(), issuer, client, () => generation)
  const reopened = authorizationMemory(durable, storage(), issuer, client, () => generation)
  first.remember('account', identity, originalGrant)
  generation = 'logged-out'
  assert.equal(reopened.remembered(), undefined)
  first.clear()
  reopened.remember('account', identity, newGrant)
  assert.equal(durable.values.size, 0)
  reopened.remember('account', { ...identity, generation, sessionId: anotherSession }, newGrant)
  first.clearTab()
  assert.equal(reopened.remembered()?.business.account, newGrant)
})
