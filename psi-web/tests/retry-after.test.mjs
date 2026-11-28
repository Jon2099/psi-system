import assert from 'node:assert/strict'
import { it } from 'node:test'
import { retryAfterMs } from '../src/retry-after.ts'

it('uses seconds and HTTP dates for Retry-After', () => {
  const responseTime = Date.parse('Sat, 28 Nov 2026 14:00:00 GMT')
  assert.equal(retryAfterMs(' 10 ', responseTime), 10_000)
  assert.equal(retryAfterMs('0', responseTime), 0)
  assert.equal(retryAfterMs('Sat, 28 Nov 2026 14:00:08 GMT', responseTime), 8_000)
  assert.equal(retryAfterMs('Sat, 28 Nov 2026 13:59:55 GMT', responseTime), 0)
})

it('ignores absent, malformed and unsafe Retry-After values', () => {
  for (const value of [null, '', '-1', '1.5', 'Wed, not a date', 'Sat Nov', '9007199254740991']) {
    assert.equal(retryAfterMs(value), undefined)
  }
})
