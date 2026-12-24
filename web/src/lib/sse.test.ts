import { describe, expect, test } from 'bun:test'
import { classifyStreamEvent, createSseParser } from './sse'
import { parseChatMessageDto } from './apiParsers'

const message = {
  id: 'm1',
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

describe('createSseParser', () => {
  test('dispatches a frame on the blank line and resets the event name', () => {
    const parser = createSseParser()
    const frames = parser.push('event: delta\ndata: {"text":"hi"}\n\n')
    expect(frames).toEqual([{ event: 'delta', data: '{"text":"hi"}' }])
    // The next frame without an event field falls back to "message".
    expect(parser.push('data: plain\n\n')).toEqual([
      { event: 'message', data: 'plain' },
    ])
  })

  test('joins multi-line data and ignores comments and unknown fields', () => {
    const parser = createSseParser()
    const frames = parser.push(
      ': heartbeat\nid: 7\nretry: 1000\nevent: done\ndata: line1\ndata: line2\n\n'
    )
    expect(frames).toEqual([{ event: 'done', data: 'line1\nline2' }])
  })

  test('handles chunks split inside a line and inside a CRLF pair', () => {
    const parser = createSseParser()
    const frames = [
      ...parser.push('event: del'),
      ...parser.push('ta\r'),
      ...parser.push('\ndata: {"text":"a"}\r\n'),
      ...parser.push('\r\n'),
    ]
    expect(frames).toEqual([{ event: 'delta', data: '{"text":"a"}' }])
  })

  test('a frame without data does not dispatch', () => {
    const parser = createSseParser()
    expect(parser.push('event: delta\n\n')).toEqual([])
  })

  test('flush discards a trailing frame that lacks the blank line', () => {
    const parser = createSseParser()
    expect(parser.push('event: delta\ndata: {"text":"tail"}')).toEqual([])
    expect(parser.flush()).toEqual([])
    expect(parser.flush()).toEqual([])
  })
})

describe('classifyStreamEvent', () => {
  test('classifies each known event', () => {
    expect(
      classifyStreamEvent({ event: 'delta', data: '{"text":"hi"}' })
    ).toEqual({ kind: 'delta', text: 'hi' })
    expect(
      classifyStreamEvent({
        event: 'tool_call',
        data: JSON.stringify({
          toolName: 'search',
          label: '搜索',
          summary: '查找资料',
          status: 'running',
        }),
      })
    ).toEqual({
      kind: 'tool_call',
      tool: {
        toolName: 'search',
        label: '搜索',
        summary: '查找资料',
        status: 'running',
      },
    })
    expect(
      classifyStreamEvent({
        event: 'user_message',
        data: JSON.stringify(message),
      })
    ).toEqual({ kind: 'user_message', message })
    expect(
      classifyStreamEvent({ event: 'done', data: JSON.stringify(message) })
    ).toEqual({ kind: 'done', message })
    expect(
      classifyStreamEvent({
        event: 'error',
        data: JSON.stringify({ error: '模型超时' }),
      })
    ).toEqual({ kind: 'error', message: '模型超时' })
  })

  test('unknown event names stay distinguishable from invalid payloads', () => {
    expect(
      classifyStreamEvent({ event: 'thinking', data: '{"phase":"plan"}' })
    ).toEqual({ kind: 'unknown', event: 'thinking' })
  })

  test('broken JSON and missing fields are reported as invalid, not as done', () => {
    const broken = classifyStreamEvent({ event: 'done', data: '{oops' })
    expect(broken.kind).toBe('invalid')

    const missingField = classifyStreamEvent({
      event: 'done',
      data: JSON.stringify({ id: 'm1', content: 'hi' }),
    })
    expect(missingField.kind).toBe('invalid')

    const badDelta = classifyStreamEvent({ event: 'delta', data: '{}' })
    expect(badDelta.kind).toBe('invalid')
  })
})

describe('parseChatMessageDto', () => {
  test('accepts a complete message and reports the failing path', () => {
    expect(parseChatMessageDto(message, 'msg')).toEqual(message)
    expect(() =>
      parseChatMessageDto({ ...message, attachments: undefined }, 'msg')
    ).toThrow(/msg\.attachments 应为数组/)
  })
})
