import { describe, expect, test } from 'bun:test'
import {
  INCOMPLETE_NOTICE,
  isAbortLike,
  networkFailureOutcome,
  readFailureOutcome,
  sendFailureNotice,
  shouldRestoreDraft,
  type SendOutcome,
} from './sendOutcome'
import { replaceOptimisticMessage, upsertMessage } from './messageMerge'
import type { ChatMessageDto } from '@/types/generated/ChatMessageDto'

const persisted: ChatMessageDto = {
  id: 'm1',
  conversationId: 'c1',
  senderRole: 'user',
  senderName: '你',
  content: '你好',
  sentAt: '12:00',
  memoryRefs: [],
  toolCalls: [],
  attachments: [],
  replyTo: null,
  senderHandle: null,
  deliveryStatus: null,
}

const doneOutcome: SendOutcome = {
  kind: 'done',
  message: { ...persisted, id: 'm2', senderRole: 'assistant' },
}

describe('send outcomes', () => {
  test('an abort signal wins over the error text', () => {
    const controller = new AbortController()
    controller.abort()
    expect(isAbortLike(new Error('network down'), controller.signal)).toBe(true)
    expect(isAbortLike(new Error('anything'))).toBe(false)
    expect(isAbortLike({ name: 'AbortError' })).toBe(true)
  })

  test('a fetch rejection is reported as a connection failure', () => {
    const outcome = networkFailureOutcome(new TypeError('Failed to fetch'))
    expect(outcome.kind).toBe('error')
    if (outcome.kind === 'error') expect(outcome.message).toContain('无法连接服务器')
  })

  test('an abort is not reported as a connection failure', () => {
    const controller = new AbortController()
    controller.abort()
    expect(networkFailureOutcome(new Error('aborted'), controller.signal)).toEqual({
      kind: 'aborted',
    })
    expect(readFailureOutcome(new Error('aborted'), controller.signal)).toEqual({
      kind: 'aborted',
    })
  })

  test('every failure kind has its own toast text and abort stays silent', () => {
    expect(sendFailureNotice(doneOutcome)).toBeNull()
    expect(sendFailureNotice({ kind: 'aborted' })).toBeNull()
    expect(sendFailureNotice({ kind: 'rejected', message: '模型未配置' })).toBe(
      '模型未配置'
    )
    expect(sendFailureNotice({ kind: 'error', message: '平台发送失败' })).toBe(
      '平台发送失败'
    )
    expect(sendFailureNotice({ kind: 'incomplete' })).toBe(INCOMPLETE_NOTICE)
  })

  test('the draft comes back only when the user message was never persisted', () => {
    expect(shouldRestoreDraft(doneOutcome, true)).toBe(false)
    expect(shouldRestoreDraft({ kind: 'rejected', message: 'x' }, true)).toBe(false)
    expect(shouldRestoreDraft({ kind: 'rejected', message: 'x' }, false)).toBe(true)
    expect(shouldRestoreDraft({ kind: 'error', message: 'x' }, false)).toBe(true)
    expect(shouldRestoreDraft({ kind: 'incomplete' }, false)).toBe(true)
    expect(shouldRestoreDraft({ kind: 'incomplete' }, true)).toBe(false)
    expect(shouldRestoreDraft({ kind: 'aborted' }, false)).toBe(true)
    expect(shouldRestoreDraft({ kind: 'aborted' }, true)).toBe(false)
    // a completion always means the message is on the server
    expect(shouldRestoreDraft(doneOutcome, false)).toBe(false)
  })

  test('the optimistic bubble is swapped for the persisted receipt in place', () => {
    const optimistic = { ...persisted, id: 'temp-r1', sentAt: '刚刚' }
    const bot = { ...persisted, id: 'm-bot', senderRole: 'assistant', content: '回复' }
    const list = [optimistic, bot]
    const replaced = replaceOptimisticMessage(list, 'temp-r1', persisted)
    expect(replaced.map((m) => m.id)).toEqual(['m1', 'm-bot'])
    expect(replaced.some((m) => m.id === 'temp-r1')).toBe(false)
    expect(replaced[0]).toEqual(persisted)
  })

  test('upserting an already-persisted receipt never doubles a bubble', () => {
    const bot = { ...persisted, id: 'm-bot', senderRole: 'assistant' }
    const first = upsertMessage([persisted], bot)
    const second = upsertMessage(first, { ...bot, content: '更新后的内容' })
    expect(second.map((m) => m.id)).toEqual(['m1', 'm-bot'])
    expect(second[1]?.content).toBe('更新后的内容')
  })
})
