import { describe, expect, test } from 'bun:test'
import {
  OPTIMISTIC_ID_PREFIX,
  dropOptimisticMessage,
  fillHistoryGap,
  findHistoryGap,
  isOptimisticMessageId,
  mergeServerMessages,
  prependOlderMessages,
  replaceOptimisticMessage,
  upsertMessage,
} from './messageMerge'
import type { ChatMessageDto } from '@/types/generated/ChatMessageDto'

function msg(id: string, content: string, role = 'user'): ChatMessageDto {
  return {
    id,
    conversationId: 'c1',
    senderRole: role,
    senderName: role === 'assistant' ? '小鹿' : '你',
    content,
    sentAt: '12:00',
    memoryRefs: [],
    toolCalls: [],
    attachments: [],
    replyTo: null,
    senderHandle: null,
    deliveryStatus: null,
  }
}

describe('mergeServerMessages', () => {
  test('does not duplicate a message the server returns twice', () => {
    const server = [msg('m1', '你好'), msg('m1', '你好'), msg('m2', '回复', 'assistant')]
    expect(mergeServerMessages([], server).map((m) => m.id)).toEqual(['m1', 'm2'])
  })

  test('keeps the just-completed reply when a stale poll has not seen it yet', () => {
    const done = msg('m2', '刚生成的回复', 'assistant')
    const local = [msg('m1', '你好'), done]
    const stalePoll = [msg('m1', '你好')]
    expect(mergeServerMessages(local, stalePoll).map((m) => m.id)).toEqual(['m1', 'm2'])
  })

  test('drops the old message evicted when the 100-message window advances', () => {
    const current = Array.from({ length: 100 }, (_, index) => msg(`m${index + 1}`, '旧消息'))
    const server = [...current.slice(1), msg('m101', '最新消息')]
    const merged = mergeServerMessages(current, server)
    expect(merged).toHaveLength(100)
    expect(merged.at(0)?.id).toBe('m2')
    expect(merged.at(-1)?.id).toBe('m101')
    expect(merged.some((message) => message.id === 'm1')).toBe(false)
  })

  test('keeps pages already loaded when consecutive latest windows advance', () => {
    const all = Array.from({ length: 103 }, (_, index) => msg(`m${index + 1}`, '消息'))
    let merged = all.slice(0, 100)
    let expanded = prependOlderMessages(merged, [msg('older', '更早的消息'), all[0]!])
    for (let end = 101; end <= 103; end += 1) {
      const latest = all.slice(end - 100, end)
      merged = mergeServerMessages(merged, latest)
      expanded = mergeServerMessages(expanded, latest, true)
      expect(merged).toHaveLength(100)
      expect(merged.at(-1)?.id).toBe(`m${end}`)
    }
    expect(merged.map((message) => message.id)).toEqual(all.slice(3).map((message) => message.id))
    expect(expanded.map((message) => message.id)).toEqual(['older', ...all.map((message) => message.id)])
  })

  test('a previous persisted message with identical text does not own a new bubble', () => {
    const optimistic = msg(`${OPTIMISTIC_ID_PREFIX}r1`, '你好')
    const merged = mergeServerMessages([optimistic], [msg('m1', '你好')])
    expect(merged.map((m) => m.id)).toEqual(['m1', optimistic.id])
    expect(isOptimisticMessageId(optimistic.id)).toBe(true)
  })

  test('keeps the optimistic bubble while the server has not persisted it', () => {
    const optimistic = msg(`${OPTIMISTIC_ID_PREFIX}r1`, '你好')
    const merged = mergeServerMessages([optimistic], [msg('m0', '上一条')])
    expect(merged.map((m) => m.id)).toEqual(['m0', `${OPTIMISTIC_ID_PREFIX}r1`])
  })

  test('replaces a temp bubble with the persisted receipt by id', () => {
    const optimistic = msg(`${OPTIMISTIC_ID_PREFIX}r1`, '你好')
    const receipt = msg('m1', '你好')
    const merged = replaceOptimisticMessage([optimistic, receipt], optimistic.id, receipt)
    expect(merged.map((m) => m.id)).toEqual(['m1'])
  })

  test('a server edit of a persisted row wins over the local copy', () => {
    const local = [msg('m2', '发送中…', 'assistant')]
    const server = [
      { ...msg('m2', '发送失败', 'assistant'), deliveryStatus: 'failed' as const },
    ]
    const merged = mergeServerMessages(local, server)
    expect(merged).toHaveLength(1)
    expect(merged[0]?.deliveryStatus).toBe('failed')
  })
})

describe('history gaps', () => {
  const rows = Array.from({ length: 450 }, (_, index) => msg(`row-${index + 1}`, 'fixture'))

  test('only disjoint server windows need a gap cursor', () => {
    const ids = rows.slice(50, 150).map((row) => row.id)
    expect(findHistoryGap([], rows.slice(200, 300))).toBeUndefined()
    expect(findHistoryGap(ids, rows.slice(149, 249))).toBeUndefined()
    expect(findHistoryGap(ids, rows.slice(200, 300))).toEqual({ afterId: 'row-150', beforeId: 'row-201' })
  })

  test('fills a gap across multiple pages and keeps cached and optimistic rows in order', () => {
    const cached = rows.slice(50, 150)
    const latest = rows.slice(350)
    const optimistic = msg(`${OPTIMISTIC_ID_PREFIX}r1`, 'pending')
    const gap = findHistoryGap(cached.map((row) => row.id), latest)!
    const receipt = rows[199]!
    const current = mergeServerMessages([...cached, receipt, optimistic], latest, true)
    const firstPage = fillHistoryGap(current, rows.slice(250, 350), gap)
    const secondPage = fillHistoryGap(firstPage, rows.slice(150, 250), { ...gap, beforeId: 'row-251' })
    const lastPage = [...rows.slice(50, 150), rows[149]!]
    const complete = fillHistoryGap(secondPage, lastPage, { ...gap, beforeId: 'row-151' })
    expect(complete.map((row) => row.id)).toEqual([...rows.slice(50), optimistic].map((row) => row.id))
  })
})

describe('optimistic helpers', () => {
  test('a failed request drops only its own temp row, not a newer identical send', () => {
    const list = [
      msg(`${OPTIMISTIC_ID_PREFIX}r1`, '你好'),
      msg(`${OPTIMISTIC_ID_PREFIX}r2`, '你好'),
      msg('m1', '你好'),
      msg('m2', '回复', 'assistant'),
    ]
    expect(dropOptimisticMessage(list, `${OPTIMISTIC_ID_PREFIX}r1`).map((m) => m.id))
      .toEqual([`${OPTIMISTIC_ID_PREFIX}r2`, 'm1', 'm2'])
  })

  test('replaceOptimisticMessage appends when the optimistic row is already gone', () => {
    const receipt = msg('m1', '你好')
    const merged = replaceOptimisticMessage([msg('m0', '上一条')], `${OPTIMISTIC_ID_PREFIX}r1`, receipt)
    expect(merged.map((m) => m.id)).toEqual(['m0', 'm1'])
  })

  test('upsertMessage appends unknown ids and replaces known ones', () => {
    const a = msg('m1', '你好')
    const b = msg('m2', '回复', 'assistant')
    expect(upsertMessage([a], b).map((m) => m.id)).toEqual(['m1', 'm2'])
    expect(upsertMessage([a, b], { ...a, content: '改' }).map((m) => m.content)).toEqual([
      '改',
      '回复',
    ])
  })
})
