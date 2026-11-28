import assert from 'node:assert/strict'
import { it } from 'node:test'
import { enableBusinessRefresh } from '../src/business-refresh.ts'

const principal = () => ({ accessToken: 'old', expiresAt: Date.now(), subject: 'member', sessionId: 'session' })

it('coalesces simultaneous renewal and skips a replay of an already replaced access token', async () => {
  const session = new AbortController()
  const calls = []
  const credential = enableBusinessRefresh(principal(), 'refresh-one', async token => {
    calls.push(token)
    return { accessToken: 'new', expiresAt: Date.now() + 60_000, refreshToken: 'refresh-two' }
  })
  await Promise.all([credential.renew(session.signal), credential.renew(session.signal, 'old')])
  await credential.renew(session.signal, 'old')
  assert.equal(credential.accessToken, 'new')
  assert.deepEqual(calls, ['refresh-one'])
  assert.equal(credential.canRenew(), true)
})

it('discards the old refresh token after an uncertain response', async () => {
  const session = new AbortController()
  let calls = 0
  const credential = enableBusinessRefresh(principal(), 'refresh-one', async () => {
    calls += 1
    throw new TypeError('connection closed')
  })
  await assert.rejects(credential.renew(session.signal), TypeError)
  await credential.renew(session.signal, 'old')
  assert.equal(calls, 1)
  assert.equal(credential.canRenew(), false)
})

it('discards a renewal response arriving after session logout', async () => {
  const session = new AbortController()
  const credential = enableBusinessRefresh(principal(), 'refresh-one', async () => {
    session.abort()
    return { accessToken: 'new', expiresAt: Date.now() + 60_000, refreshToken: 'refresh-two' }
  })
  await assert.rejects(credential.renew(session.signal), { name: 'AbortError' })
  assert.equal(credential.accessToken, 'old')
  assert.equal(credential.canRenew(), false)
})
