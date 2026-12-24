/**
 * Filter and selection rules for the memory page.
 *
 * A jump from chat (`focusPerson`) is a one-shot request carrying a monotonic
 * `seq`: it selects the target person and clears the filter hiding them. The
 * page stores the state the user asked for, tagged with the newest jump `seq`
 * that state answers, so a newer jump is resolved while rendering instead of
 * through an effect that sets state.
 */
export interface MemoryFocusRequest {
  id: string
  seq: number
}

export interface MemoryViewState {
  query: string
  personId: string
  /** Newest jump `seq` already folded into `query` and `personId`. */
  focusSeq: number
}

export interface MemoryView {
  query: string
  personId: string
}

export function initialMemoryView(
  people: readonly { id: string }[],
  focus: MemoryFocusRequest | null
): MemoryViewState {
  return {
    query: '',
    personId: focus?.id ?? people[0]?.id ?? '',
    focusSeq: focus?.seq ?? 0,
  }
}

/** The view as shown: a jump newer than the stored state wins. */
export function resolveMemoryView(
  state: MemoryViewState,
  focus: MemoryFocusRequest | null
): MemoryView {
  const pending = pendingFocus(state, focus)
  if (!pending) return { query: state.query, personId: state.personId }
  return { query: '', personId: pending.id }
}

/** Typing a filter keeps the jumped-to person as the selection. */
export function setMemoryQuery(
  state: MemoryViewState,
  focus: MemoryFocusRequest | null,
  query: string
): MemoryViewState {
  return { ...foldFocus(state, focus), query }
}

/** Picking a person keeps the filter the user typed after the jump. */
export function selectMemoryPerson(
  state: MemoryViewState,
  focus: MemoryFocusRequest | null,
  personId: string
): MemoryViewState {
  return { ...foldFocus(state, focus), personId }
}

function pendingFocus(
  state: MemoryViewState,
  focus: MemoryFocusRequest | null
): MemoryFocusRequest | null {
  if (!focus || focus.seq <= state.focusSeq) return null
  return focus
}

/** Fold a pending jump into the state so later edits start from it. */
function foldFocus(
  state: MemoryViewState,
  focus: MemoryFocusRequest | null
): MemoryViewState {
  const pending = pendingFocus(state, focus)
  if (!pending) return state
  return { query: '', personId: pending.id, focusSeq: pending.seq }
}
