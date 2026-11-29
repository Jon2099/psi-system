import assert from 'node:assert/strict'
import test from 'node:test'
import { displayFactValue, displayLocalTime, displayLocalTimestamp, displayReportText, displayTime, displayTimestamp } from '../src/format.ts'

test('renders archived trace enum and quantity values in Chinese', () => {
  const original = '追溯记录 · 类型：balance\n追溯记录 · 类型：movement\n追溯记录 · 数量变化：-5.000000\n召回原因：movement'
  assert.equal(displayReportText(original), '追溯记录 · 类型：库存余额\n追溯记录 · 类型：库存流水\n追溯记录 · 数量变化：-5\n召回原因：movement')
  assert.equal(displayFactValue('追溯记录 · 类型', 'recall'), '批次召回')
})

test('renders equivalent service timestamps in UTC regardless of the supplied offset', () => {
  const utc = displayTimestamp('2026-11-26T00:30:00Z')
  assert.match(utc, /2026年11月26日 00:30（UTC）/)
  assert.equal(displayTimestamp('2026-11-25T16:30:00-08:00'), utc)
})

test('formats a calendar boundary in the report timezone without rounding the fraction', () => {
  const reportTime = displayTime('2028-02-29T16:00:00.123456Z', 'Asia/Shanghai', true)
  assert.match(reportTime, /2028\/03\/01/)
  assert.match(reportTime, /00:00:00\.123456/)
  assert.match(reportTime, /GMT\+08:00/)
})

test('distinguishes the two occurrences of a clock time when daylight saving ends', () => {
  const earlier = displayTime('2026-11-01T08:15:00Z', 'America/Los_Angeles', true)
  const later = displayTime('2026-11-01T09:15:00Z', 'America/Los_Angeles', true)
  assert.match(earlier, /GMT-07:00/)
  assert.match(later, /GMT-08:00/)
  assert.match(earlier, /01:15:00/)
  assert.match(later, /01:15:00/)
})

test('does not infer a timezone for an offsetless timestamp', () => {
  assert.equal(displayTimestamp('2026-11-26T00:30:00'), '—')
  assert.equal(displayTimestamp('2026-11-26T00:30:00Z', 'unrecognized'), '—')
})

test('formats the same conversation instant in the current system timezone', () => {
  const previous = process.env.TZ
  try {
    const instant = '2026-11-26T00:30:00Z'
    process.env.TZ = 'Asia/Shanghai'
    assert.match(displayLocalTimestamp(instant), /2026年11月26日 08:30（Asia\/Shanghai）/)
    assert.equal(displayLocalTime(instant), '2026年11月26日 08:30')
    assert.match(displayLocalTime('2026-11-26T00:30:00.123456Z', true), /08:30:00\.123456$/)
    process.env.TZ = 'America/Los_Angeles'
    assert.match(displayLocalTimestamp(instant), /2026年11月25日 16:30（America\/Los_Angeles）/)
    assert.equal(displayLocalTime(instant), '2026年11月25日 16:30')
    assert.equal(displayLocalTimestamp('2026-11-26T00:30:00'), '—')
  }
  finally {
    if (previous === undefined) delete process.env.TZ
    else process.env.TZ = previous
  }
})

test('removes visible timezone labels from generated accounting boundaries only', () => {
  const range = '本期 2026-11-01 01:15:00 -07:00 至 2026-11-01 01:15:00.123456 -08:00（截止不含，America/Los_Angeles）。'
  const cutoff = '截至 2026-11-29 12:35:17.62681 +08:00（截止不含，Asia/Shanghai）。'
  const note = '原单备注 Asia/Shanghai +08:00'
  assert.equal(displayReportText([range, cutoff, note].join('\n')), [
    '本期 2026-11-01 01:15:00 至 2026-11-01 01:15:00.123456（截止不含）。',
    '截至 2026-11-29 12:35:17.62681（截止不含）。', note,
  ].join('\n'))
  assert.equal(displayTime('2028-02-29T16:00:00.123456Z', 'Asia/Shanghai', true, false), '2028/03/01 00:00:00.123456')
})
