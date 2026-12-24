import { afterEach, describe, expect, test } from 'bun:test'
import { sendMessageStream } from './api'
import type { ChatMessageDto } from '@/types/generated/ChatMessageDto'

const originalFetch = globalThis.fetch

afterEach(() => {
  globalThis.fetch = originalFetch
})

const assistantMessage: ChatMessageDto = {
  id: 'm-done',
  conversationId: 'c1',
  senderRole: 'assistant',
  senderName: '小鹿',
  content: '你好',
  sentAt: '12:00',
  memoryRefs: [],
  toolCalls: [],
  attachments: [],
  replyTo: null,
  senderHandle: null,
  deliveryStatus: null,
}

const request = { content: '你好', attachments: [], replyToMessageId: null }

function stubFetch(impl: (init?: RequestInit) => Promise<Response>) {
  globalThis.fetch = ((_input: RequestInfo | URL, init?: RequestInit) =>
    impl(init)) as typeof fetch
}

function frame(event: string, data: unknown): string {
  return `event: ${event}\ndata: ${JSON.stringify(data)}\n\n`
}

function streamResponse(
  chunks: string[],
  failAfterChunks?: Error
): Response {
  const encoder = new TextEncoder()
  let index = 0
  // One chunk per pull, so a read failure happens after the chunks the server sent.
  const stream = new ReadableStream<Uint8Array>({
    pull(controller) {
      const chunk = chunks[index]
      index += 1
      if (chunk !== undefined) {
        controller.enqueue(encoder.encode(chunk))
        return
      }
      if (failAfterChunks) controller.error(failAfterChunks)
      else controller.close()
    },
  })
  return new Response(stream, {
    status: 200,
    headers: { 'Content-Type': 'text/event-stream' },
  })
}

describe('sendMessageStream', () => {
  test.each([
    ['invalid then done in one chunk', ['event: delta\ndata: {}\n\n' + frame('done', assistantMessage)]],
    ['invalid then done across chunks', ['event: delta\ndata: {}\n\n', frame('done', assistantMessage)]],
    ['error then done', [frame('error', { error: 'failed first' }) + frame('done', assistantMessage)]],
  ])('%s keeps the first failure and dispatches no completion', async (_name, chunks) => {
    stubFetch(async () => streamResponse(chunks))
    const completed: ChatMessageDto[] = []
    const errors: string[] = []
    const outcome = await sendMessageStream('c1', request, {
      onDone: (message) => completed.push(message),
      onError: (message) => errors.push(message),
    })
    expect(outcome.kind).toBe('error')
    expect(completed).toEqual([])
    expect(errors).toHaveLength(1)
  })

  test('done is terminal within the same chunk', async () => {
    stubFetch(async () => streamResponse([
      frame('done', assistantMessage) +
      frame('delta', { text: 'too late' }) +
      frame('error', { error: 'too late' }) +
      frame('done', { ...assistantMessage, id: 'second' }),
    ]))
    const observed: string[] = []
    const outcome = await sendMessageStream('c1', request, {
      onDone: (message) => observed.push(message.id),
      onDelta: (text) => observed.push(text),
      onError: (error) => observed.push(error),
    })
    expect(outcome).toEqual({ kind: 'done', message: assistantMessage })
    expect(observed).toEqual(['m-done'])
  })

  test.each(['', '\n', '\r', '\r\n'])('EOF does not dispatch an unclosed done ending %j', async (ending) => {
    stubFetch(async () => streamResponse([
      `event: done\ndata: ${JSON.stringify(assistantMessage)}${ending}`,
    ]))
    const completed: ChatMessageDto[] = []
    const outcome = await sendMessageStream('c1', request, {
      onDone: (message) => completed.push(message),
    })
    expect(outcome).toEqual({ kind: 'incomplete' })
    expect(completed).toEqual([])
  })

  test('a malformed frame remains the failure if the next read would reject', async () => {
    stubFetch(async () => streamResponse(['event: delta\ndata: {}\n\n'], new Error('later transport error')))
    const errors: string[] = []
    const outcome = await sendMessageStream('c1', request, {
      onError: (message) => errors.push(message),
    })
    expect(outcome).toEqual({ kind: 'error', message: errors[0] })
    expect(errors).toHaveLength(1)
  })

  test('rejects a receipt belonging to another conversation', async () => {
    stubFetch(async () => streamResponse([frame('done', { ...assistantMessage, conversationId: 'other' })]))
    const completed: ChatMessageDto[] = []
    const outcome = await sendMessageStream('c1', request, {
      onDone: (message) => completed.push(message),
    })
    expect(outcome.kind).toBe('error')
    expect(completed).toEqual([])
  })

  test('returns done with the persisted message on a valid completion', async () => {
    stubFetch(async () =>
      streamResponse([
        frame('delta', { text: '你' }),
        frame('delta', { text: '好' }),
        frame('done', assistantMessage),
      ])
    )
    const deltas: string[] = []
    const outcome = await sendMessageStream('c1', request, {
      onDelta: (text) => deltas.push(text),
    })
    expect(outcome).toEqual({ kind: 'done', message: assistantMessage })
    expect(deltas).toEqual(['你', '好'])
  })

  test('reports an HTTP 500 with the server error text', async () => {
    stubFetch(async () =>
      new Response(JSON.stringify({ error: '模型未配置' }), { status: 500 })
    )
    const outcome = await sendMessageStream('c1', request, {})
    expect(outcome).toEqual({ kind: 'rejected', message: '模型未配置' })
  })

  test('reports a fetch rejection as a network failure, not a success', async () => {
    stubFetch(async () => {
      throw new TypeError('Failed to fetch')
    })
    const outcome = await sendMessageStream('c1', request, {})
    expect(outcome.kind).toBe('error')
    if (outcome.kind === 'error') {
      expect(outcome.message).toContain('无法连接服务器')
      expect(outcome.message).toContain('Failed to fetch')
    }
  })

  test('reports a read error after partial text', async () => {
    stubFetch(async () =>
      streamResponse([frame('delta', { text: '半截' })], new Error('socket closed'))
    )
    const deltas: string[] = []
    const outcome = await sendMessageStream('c1', request, {
      onDelta: (text) => deltas.push(text),
    })
    expect(deltas).toEqual(['半截'])
    expect(outcome.kind).toBe('error')
    if (outcome.kind === 'error') {
      expect(outcome.message).toContain('读取回复中断')
      expect(outcome.message).toContain('socket closed')
    }
  })

  test('reports an SSE error event', async () => {
    stubFetch(async () =>
      streamResponse([
        frame('delta', { text: '部分' }),
        frame('error', { error: '平台发送失败' }),
      ])
    )
    const outcome = await sendMessageStream('c1', request, {})
    expect(outcome).toEqual({ kind: 'error', message: '平台发送失败' })
  })

  test('never treats a premature EOF after partial text as completion', async () => {
    stubFetch(async () =>
      streamResponse([frame('delta', { text: '半截回复' })])
    )
    const deltas: string[] = []
    const outcome = await sendMessageStream('c1', request, {
      onDelta: (text) => deltas.push(text),
    })
    expect(deltas).toEqual(['半截回复'])
    expect(outcome).toEqual({ kind: 'incomplete' })
  })

  test('rejects a broken frames-only stream instead of calling it complete', async () => {
    stubFetch(async () =>
      streamResponse([`event: done\ndata: {"id":"half"\n\n`])
    )
    const outcome = await sendMessageStream('c1', request, {})
    expect(outcome.kind).toBe('error')
    if (outcome.kind === 'error') {
      expect(outcome.message).toContain('收到无法解析的流式事件')
    }
  })

  test('returns aborted when the user cancels before the response arrives', async () => {
    const controller = new AbortController()
    stubFetch(
      (init) =>
        new Promise<Response>((_resolve, reject) => {
          init?.signal?.addEventListener('abort', () => {
            reject(new DOMException('The operation was aborted.', 'AbortError'))
          })
        })
    )
    const pending = sendMessageStream('c1', request, {}, controller.signal)
    controller.abort()
    expect(await pending).toEqual({ kind: 'aborted' })
  })

  test('returns aborted when the user cancels mid-stream', async () => {
    const controller = new AbortController()
    const encoder = new TextEncoder()
    const stream = new ReadableStream<Uint8Array>({
      start(streamController) {
        streamController.enqueue(encoder.encode(frame('delta', { text: '生成中' })))
        controller.signal.addEventListener('abort', () => {
          streamController.error(
            new DOMException('The operation was aborted.', 'AbortError')
          )
        })
      },
    })
    stubFetch(async () => new Response(stream, { status: 200 }))

    const deltas: string[] = []
    const pending = sendMessageStream(
      'c1',
      request,
      { onDelta: (text) => deltas.push(text) },
      controller.signal
    )
    await new Promise((resolve) => setTimeout(resolve, 0))
    controller.abort()
    expect(await pending).toEqual({ kind: 'aborted' })
    expect(deltas).toEqual(['生成中'])
  })
})
