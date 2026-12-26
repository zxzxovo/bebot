import { describe, expect, test } from 'bun:test'
import type { ChatMessageDto } from '@/types/domain'
import {
  OPTIMISTIC_ID_PREFIX, dropOptimisticMessage, fillHistoryGap, findHistoryGap,
  isOptimisticMessageId, mergeServerMessages, prependOlderMessages, replaceOptimisticMessage, upsertMessage,
} from './messageMerge'

const msg = (id: string, content: string, senderRole = 'user'): ChatMessageDto => ({
  id, conversationId: 'c1', senderRole, senderName: senderRole === 'assistant' ? '小鹿' : '你',
  content, sentAt: '12:00', memoryRefs: [], toolCalls: [], attachments: [], replyTo: null, senderHandle: null, deliveryStatus: null,
})

describe('mergeServerMessages', () => {
  test('does not duplicate a message the server returns twice', () => {
    expect(mergeServerMessages([], [msg('m1', '你好'), msg('m1', '你好'), msg('m2', '回复', 'assistant')]).map((m) => m.id)).toEqual(['m1', 'm2'])
  })
  test('keeps the just-completed reply when a stale poll has not seen it yet', () => {
    expect(mergeServerMessages([msg('m1', '你好'), msg('m2', '刚生成的回复', 'assistant')], [msg('m1', '你好')]).map((m) => m.id)).toEqual(['m1', 'm2'])
  })
  test('drops the old message evicted when the 100-message window advances', () => {
    const current = Array.from({ length: 100 }, (_, i) => msg(`m${i + 1}`, '旧消息'))
    const merged = mergeServerMessages(current, [...current.slice(1), msg('m101', '最新消息')])
    expect(merged).toHaveLength(100)
    expect([merged.at(0)?.id, merged.at(-1)?.id, merged.some((m) => m.id === 'm1')]).toEqual(['m2', 'm101', false])
  })
  test('keeps pages already loaded when consecutive latest windows advance', () => {
    const all = Array.from({ length: 103 }, (_, i) => msg(`m${i + 1}`, '消息'))
    let merged = all.slice(0, 100)
    let expanded = prependOlderMessages(merged, [msg('older', '更早的消息'), all[0]!])
    for (let end = 101; end <= 103; end += 1) {
      const latest = all.slice(end - 100, end)
      merged = mergeServerMessages(merged, latest)
      expanded = mergeServerMessages(expanded, latest, true)
      expect([merged.length, merged.at(-1)?.id]).toEqual([100, `m${end}`])
    }
    expect(merged.map((m) => m.id)).toEqual(all.slice(3).map((m) => m.id))
    expect(expanded.map((m) => m.id)).toEqual(['older', ...all.map((m) => m.id)])
  })
  test('a previous persisted message with identical text does not own a new bubble', () => {
    const opt = msg(`${OPTIMISTIC_ID_PREFIX}r1`, '你好')
    expect(mergeServerMessages([opt], [msg('m1', '你好')]).map((m) => m.id)).toEqual(['m1', opt.id])
    expect(isOptimisticMessageId(opt.id)).toBe(true)
  })
  test('keeps the optimistic bubble while the server has not persisted it', () => {
    expect(mergeServerMessages([msg(`${OPTIMISTIC_ID_PREFIX}r1`, '你好')], [msg('m0', '上一条')]).map((m) => m.id)).toEqual(['m0', `${OPTIMISTIC_ID_PREFIX}r1`])
  })
  test('replaces a temp bubble with the persisted receipt by id', () => {
    const opt = msg(`${OPTIMISTIC_ID_PREFIX}r1`, '你好')
    const receipt = msg('m1', '你好')
    expect(replaceOptimisticMessage([opt, receipt], opt.id, receipt).map((m) => m.id)).toEqual(['m1'])
  })
  test('a server edit of a persisted row wins over the local copy', () => {
    const merged = mergeServerMessages([msg('m2', '发送中…', 'assistant')], [{ ...msg('m2', '发送失败', 'assistant'), deliveryStatus: 'failed' }])
    expect(merged).toHaveLength(1)
    expect(merged[0]?.deliveryStatus).toBe('failed')
  })
})

describe('history gaps', () => {
  const rows = Array.from({ length: 450 }, (_, i) => msg(`row-${i + 1}`, 'fixture'))
  test('only disjoint server windows need a gap cursor', () => {
    const ids = rows.slice(50, 150).map((r) => r.id)
    expect(findHistoryGap([], rows.slice(200, 300))).toBeUndefined()
    expect(findHistoryGap(ids, rows.slice(149, 249))).toBeUndefined()
    expect(findHistoryGap(ids, rows.slice(200, 300))).toEqual({ afterId: 'row-150', beforeId: 'row-201' })
  })
  test('fills a gap across multiple pages and keeps cached and optimistic rows in order', () => {
    const cached = rows.slice(50, 150)
    const latest = rows.slice(350)
    const opt = msg(`${OPTIMISTIC_ID_PREFIX}r1`, 'pending')
    const gap = findHistoryGap(cached.map((r) => r.id), latest)!
    const cur = mergeServerMessages([...cached, rows[199]!, opt], latest, true)
    const p1 = fillHistoryGap(cur, rows.slice(250, 350), gap)
    const p2 = fillHistoryGap(p1, rows.slice(150, 250), { ...gap, beforeId: 'row-251' })
    const done = fillHistoryGap(p2, [...rows.slice(50, 150), rows[149]!], { ...gap, beforeId: 'row-151' })
    expect(done.map((r) => r.id)).toEqual([...rows.slice(50), opt].map((r) => r.id))
  })
})

describe('optimistic helpers', () => {
  test('a failed request drops only its own temp row, not a newer identical send', () => {
    const list = [msg(`${OPTIMISTIC_ID_PREFIX}r1`, '你好'), msg(`${OPTIMISTIC_ID_PREFIX}r2`, '你好'), msg('m1', '你好'), msg('m2', '回复', 'assistant')]
    expect(dropOptimisticMessage(list, `${OPTIMISTIC_ID_PREFIX}r1`).map((m) => m.id)).toEqual([`${OPTIMISTIC_ID_PREFIX}r2`, 'm1', 'm2'])
  })
  test('replaceOptimisticMessage appends when the optimistic row is already gone', () => {
    expect(replaceOptimisticMessage([msg('m0', '上一条')], `${OPTIMISTIC_ID_PREFIX}r1`, msg('m1', '你好')).map((m) => m.id)).toEqual(['m0', 'm1'])
  })
  test('upsertMessage appends unknown ids and replaces known ones', () => {
    const a = msg('m1', '你好')
    const b = msg('m2', '回复', 'assistant')
    expect(upsertMessage([a], b).map((m) => m.id)).toEqual(['m1', 'm2'])
    expect(upsertMessage([a, b], { ...a, content: '改' }).map((m) => m.content)).toEqual(['改', '回复'])
  })
})
