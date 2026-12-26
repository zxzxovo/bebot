import { describe, expect, test } from 'bun:test'
import { parseChatMessageDto } from './apiParsers'
import { classifyStreamEvent, createSseParser } from './sse'

const message = {
  id: 'm1', conversationId: 'c1', senderRole: 'assistant', senderName: '小鹿', content: '你好',
  sentAt: '12:00', memoryRefs: [], toolCalls: [], attachments: [], replyTo: null, senderHandle: null, deliveryStatus: null,
}

describe('createSseParser', () => {
  test('dispatches a frame on the blank line and resets the event name', () => {
    const p = createSseParser()
    expect(p.push('event: delta\ndata: {"text":"hi"}\n\n')).toEqual([{ event: 'delta', data: '{"text":"hi"}' }])
    expect(p.push('data: plain\n\n')).toEqual([{ event: 'message', data: 'plain' }])
  })
  test('joins multi-line data and ignores comments and unknown fields', () => {
    expect(createSseParser().push(': heartbeat\nid: 7\nretry: 1000\nevent: done\ndata: line1\ndata: line2\n\n')).toEqual([{ event: 'done', data: 'line1\nline2' }])
  })
  test('handles chunks split inside a line and inside a CRLF pair', () => {
    const p = createSseParser()
    expect([...p.push('event: del'), ...p.push('ta\r'), ...p.push('\ndata: {"text":"a"}\r\n'), ...p.push('\r\n')]).toEqual([{ event: 'delta', data: '{"text":"a"}' }])
  })
  test('a frame without data does not dispatch', () => {
    expect(createSseParser().push('event: delta\n\n')).toEqual([])
  })
  test('flush discards a trailing frame that lacks the blank line', () => {
    const p = createSseParser()
    expect(p.push('event: delta\ndata: {"text":"tail"}')).toEqual([])
    expect(p.flush()).toEqual([])
    expect(p.flush()).toEqual([])
  })
})

describe('classifyStreamEvent', () => {
  test('classifies each known event', () => {
    const tool = { toolName: 'search', label: '搜索', summary: '查找资料', status: 'running' }
    expect(classifyStreamEvent({ event: 'delta', data: '{"text":"hi"}' })).toEqual({ kind: 'delta', text: 'hi' })
    expect(classifyStreamEvent({ event: 'tool_call', data: JSON.stringify(tool) })).toEqual({ kind: 'tool_call', tool })
    expect(classifyStreamEvent({ event: 'user_message', data: JSON.stringify(message) })).toEqual({ kind: 'user_message', message })
    expect(classifyStreamEvent({ event: 'done', data: JSON.stringify(message) })).toEqual({ kind: 'done', message })
    expect(classifyStreamEvent({ event: 'error', data: JSON.stringify({ error: '模型超时' }) })).toEqual({ kind: 'error', message: '模型超时' })
  })
  test('unknown event names stay distinguishable from invalid payloads', () => {
    expect(classifyStreamEvent({ event: 'thinking', data: '{"phase":"plan"}' })).toEqual({ kind: 'unknown', event: 'thinking' })
  })
  test('broken JSON and missing fields are reported as invalid, not as done', () => {
    expect(classifyStreamEvent({ event: 'done', data: '{oops' }).kind).toBe('invalid')
    expect(classifyStreamEvent({ event: 'done', data: JSON.stringify({ id: 'm1', content: 'hi' }) }).kind).toBe('invalid')
    expect(classifyStreamEvent({ event: 'delta', data: '{}' }).kind).toBe('invalid')
  })
})

describe('parseChatMessageDto', () => {
  test('accepts a complete message and reports the failing path', () => {
    expect(parseChatMessageDto(message, 'msg')).toEqual(message)
    expect(() => parseChatMessageDto({ ...message, attachments: undefined }, 'msg')).toThrow(/msg\.attachments 应为数组/)
  })
})
