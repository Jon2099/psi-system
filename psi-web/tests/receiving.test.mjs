import assert from 'node:assert/strict'
import { describe, it } from 'node:test'
import { converted, positiveQuantityError, remaining, scaled, unscaled } from '../src/receiving.ts'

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

  it('classifies errors on the quantity field at the SKU precision', () => {
    assert.equal(positiveQuantityError('1.2345678', 6), '数量最多保留 6 位小数。')
    assert.equal(positiveQuantityError('1e0', 6), '请输入普通数字，如 1.25。')
    assert.equal(positiveQuantityError('-1', 6), '数量必须大于 0。')
    assert.equal(positiveQuantityError('0.000', 6), '数量必须大于 0。')
    assert.equal(positiveQuantityError('1.01', 0), '此商品的数量必须是整数。')
    assert.equal(positiveQuantityError('999999999999999'), '数量超出可录入范围。')
    assert.equal(positiveQuantityError(' 1.234567 ', 6), '')
  })
})
