/**
 * Per-person memory entry drafts plus the server's ordering rule for a person's
 * memory timeline, kept out of React so the ownership rules can be unit tested.
 */

export interface MemoryEntryDraft {
  eventDate: string
  eventText: string
  source: string
}

/** Person id -> in-progress draft for that person's entry form. */
export type MemoryDraftMap = Record<string, MemoryEntryDraft>

export function emptyMemoryEntryDraft(eventDate: string): MemoryEntryDraft {
  return { eventDate, eventText: '', source: 'manual' }
}

export function readMemoryEntryDraft(
  drafts: MemoryDraftMap,
  personId: string,
  eventDate: string
): MemoryEntryDraft {
  return drafts[personId] ?? emptyMemoryEntryDraft(eventDate)
}

export function patchMemoryEntryDraft(
  drafts: MemoryDraftMap,
  personId: string,
  patch: Partial<MemoryEntryDraft>,
  eventDate: string
): MemoryDraftMap {
  const current = readMemoryEntryDraft(drafts, personId, eventDate)
  return { ...drafts, [personId]: { ...current, ...patch } }
}

export function sameMemoryEntryDraft(
  a: MemoryEntryDraft,
  b: MemoryEntryDraft
): boolean {
  return (
    a.eventDate === b.eventDate &&
    a.eventText === b.eventText &&
    a.source === b.source
  )
}

/**
 * Drops the draft only when it still holds the version that was submitted.
 * Text typed while the request was in flight stays.
 */
export function clearSubmittedMemoryDraft(
  drafts: MemoryDraftMap,
  personId: string,
  submitted: MemoryEntryDraft
): MemoryDraftMap {
  const current = drafts[personId]
  if (!current) return drafts
  if (!sameMemoryEntryDraft(current, submitted)) return drafts
  const next = { ...drafts }
  delete next[personId]
  return next
}

export interface MemoryEntryOrderKey {
  eventDate: string
  createdAt: string
}

/** Same order the server lists memories in: `event_date ASC, created_at ASC`. */
export function compareMemoryEntries(
  a: MemoryEntryOrderKey,
  b: MemoryEntryOrderKey
): number {
  if (a.eventDate !== b.eventDate) return a.eventDate < b.eventDate ? -1 : 1
  if (a.createdAt !== b.createdAt) return a.createdAt < b.createdAt ? -1 : 1
  return 0
}

/**
 * Inserts a newly created entry at the position the server would return it,
 * so backfilled events do not jump to the end of the timeline.
 */
export function insertMemoryEntry<T extends MemoryEntryOrderKey>(
  entries: readonly T[],
  entry: T
): T[] {
  const next: T[] = []
  let inserted = false
  for (const item of entries) {
    if (!inserted && compareMemoryEntries(entry, item) < 0) {
      next.push(entry)
      inserted = true
    }
    next.push(item)
  }
  if (!inserted) next.push(entry)
  return next
}

/**
 * Replaces an edited entry and re-inserts it in server order, so changing a
 * memory's date moves it to the day it now belongs to.
 */
export function replaceMemoryEntry<T extends MemoryEntryOrderKey & { id: string }>(
  entries: readonly T[],
  entry: T
): T[] {
  // A delayed PUT can arrive after a DELETE for the same entry. An edit is not a create.
  const rest = entries.filter((item) => item.id !== entry.id)
  return rest.length === entries.length ? rest : insertMemoryEntry(rest, entry)
}

export function removeMemoryEntry<T extends { id: string }>(
  entries: readonly T[],
  memoryId: string
): T[] {
  return entries.filter((item) => item.id !== memoryId)
}
