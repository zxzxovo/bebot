import { describe, expect, test } from 'bun:test'
import {
  initialMemoryView,
  resolveMemoryView,
  selectMemoryPerson,
  setMemoryQuery,
  type MemoryFocusRequest,
  type MemoryViewState,
} from './memoryFocus'

const PEOPLE = [{ id: 'A' }, { id: 'B' }, { id: 'C' }]
const jump = (id: string, seq: number): MemoryFocusRequest => ({ id, seq })

/** Mimics one render: the state the page stores and the view it shows. */
function render(state: MemoryViewState, focus: MemoryFocusRequest | null) {
  return resolveMemoryView(state, focus)
}

describe('memory page filter and chat jump', () => {
  test('without a jump the first person is selected and the filter is empty', () => {
    const state = initialMemoryView(PEOPLE, null)
    expect(render(state, null)).toEqual({ query: '', personId: 'A' })
  })

  test('mounting with a pending jump opens on the target person', () => {
    const focus = jump('C', 1)
    const state = initialMemoryView(PEOPLE, focus)
    expect(render(state, focus)).toEqual({ query: '', personId: 'C' })
  })

  test('a newer jump clears the filter and selects its target', () => {
    let state = initialMemoryView(PEOPLE, null)
    state = setMemoryQuery(state, null, '群梗')
    state = selectMemoryPerson(state, null, 'B')
    expect(render(state, null)).toEqual({ query: '群梗', personId: 'B' })

    const focus = jump('C', 1)
    expect(render(state, focus)).toEqual({ query: '', personId: 'C' })
  })

  test('the jump is consumed once: later typing keeps the jumped-to person', () => {
    const focus = jump('C', 1)
    const state = initialMemoryView(PEOPLE, null)
    const afterTyping = setMemoryQuery(state, focus, '阿狸')

    expect(render(afterTyping, focus)).toEqual({ query: '阿狸', personId: 'C' })
  })

  test('the jump is consumed once: a later selection wins over it', () => {
    const focus = jump('C', 1)
    const state = initialMemoryView(PEOPLE, null)
    const afterPick = selectMemoryPerson(state, focus, 'A')

    expect(render(afterPick, focus)).toEqual({ query: '', personId: 'A' })
  })

  test('a second jump overrides a filter and selection typed after the first', () => {
    let focus = jump('C', 1)
    let state = initialMemoryView(PEOPLE, null)
    state = setMemoryQuery(state, focus, '关键词')
    state = selectMemoryPerson(state, focus, 'B')

    focus = jump('A', 2)
    expect(render(state, focus)).toEqual({ query: '', personId: 'A' })
  })

  test('clearing the jump request keeps what the user typed and picked', () => {
    const focus = jump('C', 1)
    let state = initialMemoryView(PEOPLE, null)
    state = setMemoryQuery(state, focus, '关键词')
    state = selectMemoryPerson(state, focus, 'B')

    expect(render(state, null)).toEqual({ query: '关键词', personId: 'B' })
  })

  test('an empty people list selects nobody', () => {
    const state = initialMemoryView([], null)
    expect(render(state, null)).toEqual({ query: '', personId: '' })
  })
})
