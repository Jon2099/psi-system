import assert from 'node:assert/strict'
import { describe, it } from 'node:test'
import { converted, remaining, scaled, unscaled } from '../src/receiving.ts'

describe('receipt quantities', () => {
  it('keeps the available balance accurate across the full database scale', () => {
    const rest = remaining({
      ordered: '99999999999999.123456',
      received: '99999999999999.100000',
      closed: '0.000001',
    })
    assert.equal(unscaled(rest), '0.023455')
  })

  it('rounds a fixed package conversion once at the SKU precision', () => {
    assert.equal(converted('1', '1.235', 2), '1.24')
    assert.equal(converted('3', '0.333333', 2), '1')
    assert.equal(converted('12', '0.0001', 3), '0.001')
  })

  it('rejects exponent notation, overflow and digits beyond the SKU precision', () => {
    assert.equal(scaled('1e3'), undefined)
    assert.equal(scaled('999999999999999'), undefined)
    assert.equal(scaled('0.001', 2), undefined)
    assert.equal(scaled('0.01', 2), 10000n)
  })
})
