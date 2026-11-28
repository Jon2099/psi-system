const frameLimit = 65_536

export async function consumeEvents(response: Response, receive: (id: string, type: string, body: unknown) => boolean): Promise<void> {
  const mediaType = response.headers.get('content-type')?.split(';', 1)[0]?.trim().toLowerCase()
  if (!response.body || mediaType !== 'text/event-stream') throw new Error('事件流格式无效')

  const reader = response.body.pipeThrough(new TextDecoderStream()).getReader()
  const ending = /\r\n?|\n/g
  let pending = ''
  let skipLF = false
  let id = ''
  let kind = ''
  let data: string[] = []
  let frameLength = 0
  try {
    while (true) {
      const next = await reader.read()
      if (next.done) return
      if (!next.value.length) continue

      const buffer: string = pending + (skipLF && next.value.startsWith('\n') ? next.value.slice(1) : next.value)
      skipLF = false
      ending.lastIndex = 0
      let offset = 0
      let boundary: RegExpExecArray | null
      while ((boundary = ending.exec(buffer)) !== null) {
        const line = buffer.slice(offset, boundary.index)
        offset = ending.lastIndex
        skipLF = boundary[0] === '\r' && offset === buffer.length

        if (!line) {
          if (id && kind && data.length && !receive(id, kind, JSON.parse(data.join('\n')))) return
          id = ''
          kind = ''
          data = []
          frameLength = 0
          continue
        }

        frameLength += line.length
        if (frameLength > frameLimit) throw new Error('事件过长')
        if (line.startsWith('id:')) id = line.slice(3).trim()
        else if (line.startsWith('event:')) kind = line.slice(6).trim()
        else if (line.startsWith('data:')) data.push(line.slice(5).replace(/^ /, ''))
      }
      pending = buffer.slice(offset)
      if (frameLength + pending.length > frameLimit) throw new Error('事件过长')
    }
  }
  finally {
    await reader.cancel().catch(() => {})
    reader.releaseLock()
  }
}
