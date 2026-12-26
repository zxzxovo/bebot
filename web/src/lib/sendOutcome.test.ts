import { describe, expect, test } from 'bun:test'
import type { ChatMessageDto } from '@/types/domain'
import { replaceOptimisticMessage, upsertMessage } from './messageMerge'
import { INCOMPLETE_NOTICE, isAbortLike, networkFailureOutcome, readFailureOutcome, sendFailureNotice, shouldRestoreDraft, type SendOutcome } from './sendOutcome'

const persisted: ChatMessageDto = {
  id: 'm1', conversationId: 'c1', senderRole: 'user', senderName: '你', content: '你好', sentAt: '12:00',
  memoryRefs: [], toolCalls: [], attachments: [], replyTo: null, senderHandle: null, deliveryStatus: null,
}
const doneOutcome: SendOutcome = { kind: 'done', message: { ...persisted, id: 'm2', senderRole: 'assistant' } }

describe('send outcomes', () => {
  test('an abort signal wins over the error text', () => {
    const c = new AbortController(); c.abort()
    expect(isAbortLike(new Error('network down'), c.signal)).toBe(true)
    expect(isAbortLike(new Error('anything'))).toBe(false)
    expect(isAbortLike({ name: 'AbortError' })).toBe(true)
  })
  test('a fetch rejection is reported as a connection failure', () => {
    const out = networkFailureOutcome(new TypeError('Failed to fetch'))
    expect(out.kind).toBe('error')
    if (out.kind === 'error') expect(out.message).toContain('无法连接服务器')
  })
  test('an abort is not reported as a connection failure', () => {
    const c = new AbortController(); c.abort()
    expect(networkFailureOutcome(new Error('aborted'), c.signal)).toEqual({ kind: 'aborted' })
    expect(readFailureOutcome(new Error('aborted'), c.signal)).toEqual({ kind: 'aborted' })
  })
  test('every failure kind has its own toast text and abort stays silent', () => {
    expect(sendFailureNotice(doneOutcome)).toBeNull()
    expect(sendFailureNotice({ kind: 'aborted' })).toBeNull()
    expect(sendFailureNotice({ kind: 'rejected', message: '模型未配置' })).toBe('模型未配置')
    expect(sendFailureNotice({ kind: 'error', message: '平台发送失败' })).toBe('平台发送失败')
    expect(sendFailureNotice({ kind: 'incomplete' })).toBe(INCOMPLETE_NOTICE)
  })
  test('the draft comes back only when the user message was never persisted', () => {
    for (const [o, p, exp] of [
      [doneOutcome, true, false], [{ kind: 'rejected', message: 'x' }, true, false], [{ kind: 'rejected', message: 'x' }, false, true],
      [{ kind: 'error', message: 'x' }, false, true], [{ kind: 'incomplete' }, false, true], [{ kind: 'incomplete' }, true, false],
      [{ kind: 'aborted' }, false, true], [{ kind: 'aborted' }, true, false], [doneOutcome, false, false],
    ] as Array<[SendOutcome, boolean, boolean]>) {
      expect(shouldRestoreDraft(o, p)).toBe(exp)
    }
  })
  test('the optimistic bubble is swapped for the persisted receipt in place', () => {
    const bot = { ...persisted, id: 'm-bot', senderRole: 'assistant', content: '回复' }
    const replaced = replaceOptimisticMessage([{ ...persisted, id: 'temp-r1', sentAt: '刚刚' }, bot], 'temp-r1', persisted)
    expect(replaced.map((m) => m.id)).toEqual(['m1', 'm-bot'])
    expect(replaced.some((m) => m.id === 'temp-r1')).toBe(false)
    expect(replaced[0]).toEqual(persisted)
  })
  test('upserting an already-persisted receipt never doubles a bubble', () => {
    const bot = { ...persisted, id: 'm-bot', senderRole: 'assistant' }
    const second = upsertMessage(upsertMessage([persisted], bot), { ...bot, content: '更新后的内容' })
    expect(second.map((m) => m.id)).toEqual(['m1', 'm-bot'])
    expect(second[1]?.content).toBe('更新后的内容')
  })
})
