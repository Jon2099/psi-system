import assert from 'node:assert/strict'
import { it } from 'node:test'
import { AgentSubmissions } from '../src/agent-submissions.ts'

it('retains an unconfirmed submission per conversation in the current authorization', () => {
  const submissions = new AgentSubmissions()
  const first = submissions.begin('first', '上周库存', '{"text":"上周库存"}')
  const other = submissions.begin('other', first.text, first.body)

  assert.equal(submissions.begin('first', first.text, first.body), first)
  assert.notEqual(other.key, first.key)
  assert.equal(submissions.get('first'), first)
  assert.equal(new AgentSubmissions().get('first'), undefined)
})

it('settles only the accepted request and forgets submissions in a deleted conversation', () => {
  const submissions = new AgentSubmissions()
  const first = submissions.begin('first', '上周库存', '{"text":"上周库存"}')
  const edited = submissions.begin('first', '上月库存', '{"text":"上月库存"}')

  submissions.settle(first)
  assert.equal(submissions.get('first'), edited)
  assert.notEqual(edited.key, first.key)
  submissions.settle(edited)
  assert.equal(submissions.get('first'), undefined)
  assert.notEqual(submissions.begin('first', first.text, first.body).key, first.key)

  submissions.discard('first')
  assert.equal(submissions.get('first'), undefined)
})

it('keeps the same secure fallback idempotency key on retry without randomUUID', () => {
  const original = Object.getOwnPropertyDescriptor(crypto, 'randomUUID')
  Object.defineProperty(crypto, 'randomUUID', { configurable: true, value: undefined })
  try {
    const submissions = new AgentSubmissions()
    const first = submissions.begin('conversation', '上周库存', '{"text":"上周库存"}')
    const retry = submissions.begin('conversation', first.text, first.body)
    const edited = submissions.begin('conversation', '本周库存', '{"text":"本周库存"}')

    assert.match(first.key, /^[A-Za-z0-9_-]{43}$/)
    assert.equal(retry.key, first.key)
    assert.notEqual(edited.key, first.key)
  }
  finally {
    if (original) Object.defineProperty(crypto, 'randomUUID', original)
    else Reflect.deleteProperty(crypto, 'randomUUID')
  }
})
