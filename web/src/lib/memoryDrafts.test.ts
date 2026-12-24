import { describe, expect, test } from 'bun:test'
import {
  clearSubmittedMemoryDraft,
  emptyMemoryEntryDraft,
  insertMemoryEntry,
  patchMemoryEntryDraft,
  readMemoryEntryDraft,
  removeMemoryEntry,
  replaceMemoryEntry,
  type MemoryDraftMap,
} from './memoryDrafts'

const DATE = '2026-05-01'

describe('memory entry drafts keyed by person', () => {
  test('typing for A does not show up on B', () => {
    let drafts: MemoryDraftMap = {}
    drafts = patchMemoryEntryDraft(drafts, 'A', { eventText: 'A 的事件' }, DATE)

    expect(readMemoryEntryDraft(drafts, 'A', DATE).eventText).toBe('A 的事件')
    expect(readMemoryEntryDraft(drafts, 'B', DATE)).toEqual(
      emptyMemoryEntryDraft(DATE)
    )
  })

  test('switching back and forth keeps each person draft', () => {
    let drafts: MemoryDraftMap = {}
    drafts = patchMemoryEntryDraft(drafts, 'A', { eventText: 'A' }, DATE)
    drafts = patchMemoryEntryDraft(drafts, 'B', { eventText: 'B' }, DATE)
    drafts = patchMemoryEntryDraft(drafts, 'A', { eventDate: '2026-04-02' }, DATE)

    expect(readMemoryEntryDraft(drafts, 'A', DATE)).toEqual({
      eventDate: '2026-04-02',
      eventText: 'A',
      source: 'manual',
    })
    expect(readMemoryEntryDraft(drafts, 'B', DATE).eventText).toBe('B')
  })

  test('only the submitted draft version is cleared', () => {
    const submitted = { eventDate: DATE, eventText: '提交内容', source: 'manual' }
    const drafts: MemoryDraftMap = { A: { ...submitted } }

    expect(clearSubmittedMemoryDraft(drafts, 'A', submitted).A).toBeUndefined()
    // Other people's drafts are untouched.
    expect(clearSubmittedMemoryDraft({ ...drafts, B: submitted }, 'A', submitted).B).toEqual(
      submitted
    )
  })

  test('an edit made while the request was in flight survives', () => {
    const submitted = { eventDate: DATE, eventText: '第一版', source: 'manual' }
    const drafts: MemoryDraftMap = {
      A: { ...submitted, eventText: '第二版' },
    }

    const next = clearSubmittedMemoryDraft(drafts, 'A', submitted)
    expect(next.A?.eventText).toBe('第二版')
  })
})

describe('insertMemoryEntry', () => {
  const entry = (eventDate: string, createdAt: string, id: string) => ({
    id,
    eventDate,
    createdAt,
  })

  test('matches the server order event_date ASC, created_at ASC', () => {
    const existing = [
      entry('2026-04-29', '2026-04-29T10:00:00Z', 'a'),
      entry('2026-05-02', '2026-05-02T09:00:00Z', 'b'),
    ]
    const backfilled = entry('2026-04-30', '2026-05-03T08:00:00Z', 'c')

    expect(insertMemoryEntry(existing, backfilled).map((e) => e.id)).toEqual([
      'a',
      'c',
      'b',
    ])
  })

  test('same day entries sort by created_at and equal keys append', () => {
    const existing = [
      entry('2026-05-01', '2026-05-01T08:00:00Z', 'a'),
      entry('2026-05-01', '2026-05-01T12:00:00Z', 'b'),
    ]
    const sameKey = entry('2026-05-01', '2026-05-01T12:00:00Z', 'c')
    const earlier = entry('2026-05-01', '2026-05-01T09:00:00Z', 'd')

    expect(insertMemoryEntry(existing, sameKey).map((e) => e.id)).toEqual([
      'a',
      'b',
      'c',
    ])
    expect(insertMemoryEntry(existing, earlier).map((e) => e.id)).toEqual([
      'a',
      'd',
      'b',
    ])
  })

  test('does not mutate the existing list', () => {
    const existing = [entry('2026-05-02', '2026-05-02T09:00:00Z', 'a')]
    insertMemoryEntry(existing, entry('2026-04-01', '2026-04-01T09:00:00Z', 'b'))
    expect(existing).toHaveLength(1)
  })
})

describe('replaceMemoryEntry and removeMemoryEntry', () => {
  const entry = (id: string, eventDate: string, createdAt: string) => ({
    id,
    eventDate,
    createdAt,
  })
  const existing = [
    entry('a', '2026-03-01', '2026-03-01T09:00:00Z'),
    entry('b', '2026-03-20', '2026-03-20T09:00:00Z'),
  ]

  test('an edited date moves the entry to its new position instead of duplicating it', () => {
    const moved = replaceMemoryEntry(existing, entry('b', '2026-02-01', '2026-03-20T09:00:00Z'))

    expect(moved.map((item) => item.id)).toEqual(['b', 'a'])
    expect(moved).toHaveLength(2)
    expect(existing.map((item) => item.id)).toEqual(['a', 'b'])
  })

  test('an edit that keeps the date stays in place', () => {
    const kept = replaceMemoryEntry(existing, entry('a', '2026-03-01', '2026-03-01T09:00:00Z'))
    expect(kept.map((item) => item.id)).toEqual(['a', 'b'])
  })

  test('removing one entry leaves the others untouched', () => {
    expect(removeMemoryEntry(existing, 'a').map((item) => item.id)).toEqual(['b'])
    expect(removeMemoryEntry(existing, 'missing').map((item) => item.id)).toEqual(['a', 'b'])
    expect(existing).toHaveLength(2)
  })
})
