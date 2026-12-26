import { describe, expect, test } from 'bun:test'
import { initialMemoryView, resolveMemoryView, selectMemoryPerson, setMemoryQuery, type MemoryFocusRequest } from './memoryFocus'

const PEOPLE = [{ id: 'A' }, { id: 'B' }, { id: 'C' }]
const jump = (id: string, seq: number): MemoryFocusRequest => ({ id, seq })

describe('memory page filter and chat jump', () => {
  test('without a jump the first person is selected and the filter is empty', () => {
    expect(resolveMemoryView(initialMemoryView(PEOPLE, null), null)).toEqual({ query: '', personId: 'A' })
  })
  test('mounting with a pending jump opens on the target person', () => {
    const focus = jump('C', 1)
    expect(resolveMemoryView(initialMemoryView(PEOPLE, focus), focus)).toEqual({ query: '', personId: 'C' })
  })
  test('a newer jump clears the filter and selects its target', () => {
    const state = selectMemoryPerson(setMemoryQuery(initialMemoryView(PEOPLE, null), null, '群梗'), null, 'B')
    expect(resolveMemoryView(state, null)).toEqual({ query: '群梗', personId: 'B' })
    expect(resolveMemoryView(state, jump('C', 1))).toEqual({ query: '', personId: 'C' })
  })
  test('the jump is consumed once: later typing keeps the jumped-to person', () => {
    const focus = jump('C', 1)
    expect(resolveMemoryView(setMemoryQuery(initialMemoryView(PEOPLE, null), focus, '阿狸'), focus)).toEqual({ query: '阿狸', personId: 'C' })
  })
  test('the jump is consumed once: a later selection wins over it', () => {
    const focus = jump('C', 1)
    expect(resolveMemoryView(selectMemoryPerson(initialMemoryView(PEOPLE, null), focus, 'A'), focus)).toEqual({ query: '', personId: 'A' })
  })
  test('a second jump overrides a filter and selection typed after the first', () => {
    const focus = jump('C', 1)
    const state = selectMemoryPerson(setMemoryQuery(initialMemoryView(PEOPLE, null), focus, '关键词'), focus, 'B')
    expect(resolveMemoryView(state, jump('A', 2))).toEqual({ query: '', personId: 'A' })
  })
  test('clearing the jump request keeps what the user typed and picked', () => {
    const focus = jump('C', 1)
    const state = selectMemoryPerson(setMemoryQuery(initialMemoryView(PEOPLE, null), focus, '关键词'), focus, 'B')
    expect(resolveMemoryView(state, null)).toEqual({ query: '关键词', personId: 'B' })
  })
  test('an empty people list selects nobody', () => {
    expect(resolveMemoryView(initialMemoryView([], null), null)).toEqual({ query: '', personId: '' })
  })
})
