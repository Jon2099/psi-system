import assert from 'node:assert/strict'
import test from 'node:test'
import { displayTime, displayTimestamp } from '../src/format.ts'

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
