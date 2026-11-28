import assert from 'node:assert/strict'
import { it } from 'node:test'
import { consumeEvents } from '../src/agent-events.ts'

const encoder = new TextEncoder()

function stream(chunks) {
  return new Response(new ReadableStream({
    start(controller) {
      for (const chunk of chunks) controller.enqueue(typeof chunk === 'string' ? encoder.encode(chunk) : chunk)
      controller.close()
    },
  }), { headers: { 'content-type': 'text/event-stream; charset=utf-8' } })
}

async function collect(chunks) {
  const events = []
  await consumeEvents(stream(chunks), (...event) => {
    events.push(event)
    return true
  })
  return events
}

it('decodes split UTF-8 and line endings, including an ending CR at EOF', async () => {
  const bytes = encoder.encode(':keepalive\r\nid: 1\r\nevent: tool_status\r\ndata: {"source":\r\ndata: "进销存"}\r\r')
  const chunks = Array.from(bytes, byte => Uint8Array.of(byte))
  assert.deepEqual(await collect(chunks), [['1', 'tool_status', { source: '进销存' }]])
})

it('accepts many small events within one large chunk and discards an incomplete last event', async () => {
  const count = 2000
  const complete = Array.from({ length: count }, (_, index) => `id: ${index + 1}\nevent: progress\ndata: {}\n\n`).join('')
  assert.ok(complete.length > 65_536)
  const events = await collect([complete + 'id: 2001\nevent: answer_ready\ndata: {}\n'])
  assert.equal(events.length, count)
  assert.deepEqual(events.at(-1), ['2000', 'progress', {}])
})

it('rejects an oversized individual event even across separate chunks', async () => {
  await assert.rejects(collect(['id: 1\nevent: progress\ndata: ' + 'x'.repeat(32_768), 'y'.repeat(32_768)]), /事件过长/)
})
