import type { ChatMessageDto } from '@/types/generated/ChatMessageDto'

/** Id prefix for the optimistic user bubble shown before the server confirms it. */
export const OPTIMISTIC_ID_PREFIX = 'temp-'

export function isOptimisticMessageId(id: string): boolean {
  return id.startsWith(OPTIMISTIC_ID_PREFIX)
}

function dedupeById(list: readonly ChatMessageDto[]): ChatMessageDto[] {
  const seen = new Set<string>()
  const out: ChatMessageDto[] = []
  for (const msg of list) {
    if (seen.has(msg.id)) continue
    seen.add(msg.id)
    out.push(msg)
  }
  return out
}

export function mergeServerMessages(
  current: readonly ChatMessageDto[],
  server: readonly ChatMessageDto[],
  keepHistory = false
): ChatMessageDto[] {
  if (server.length === 0) return [...current]
  const latest = dedupeById(server)
  const ids = new Set(latest.map((msg) => msg.id))
  const firstSharedIndex = current.findIndex((msg) => ids.has(msg.id))
  const lastSharedIndex = current.findLastIndex((msg) => ids.has(msg.id))
  const prefix = keepHistory
    ? current.slice(0, firstSharedIndex < 0 ? current.length : firstSharedIndex)
        .filter((msg) => !isOptimisticMessageId(msg.id))
    : []
  const suffix = current.filter((msg, index) =>
    !ids.has(msg.id) && (
      isOptimisticMessageId(msg.id) || (index > lastSharedIndex && (!keepHistory || lastSharedIndex >= 0))
    )
  )
  return [...prefix, ...latest, ...suffix]
}

export interface HistoryGap {
  afterId: string
  beforeId: string
}

// IDs are opaque and timestamps can tie. Only an overlapping server page proves continuity.
export function findHistoryGap(
  previous: readonly string[],
  latest: readonly ChatMessageDto[]
): HistoryGap | undefined {
  const afterId = previous.at(-1)
  const beforeId = latest[0]?.id
  const ids = new Set(previous)
  if (afterId && beforeId && !latest.some((msg) => ids.has(msg.id))) {
    return { afterId, beforeId }
  }
}

export function fillHistoryGap(
  current: readonly ChatMessageDto[],
  older: readonly ChatMessageDto[],
  gap: HistoryGap
): ChatMessageDto[] {
  const anchor = current.findIndex((msg) => msg.id === gap.beforeId)
  if (anchor < 0) return [...current]
  const boundary = older.findIndex((msg) => msg.id === gap.afterId)
  const bridge = dedupeById(older.slice(boundary + 1))
  const bridgeIds = new Set(bridge.map((msg) => msg.id))
  const tail = current.slice(anchor)
  const tailIds = new Set(tail.map((msg) => msg.id))
  return [
    ...current.slice(0, anchor).filter((msg) => !bridgeIds.has(msg.id)),
    ...bridge.filter((msg) => !tailIds.has(msg.id)),
    ...tail,
  ]
}

export function prependOlderMessages(
  current: readonly ChatMessageDto[],
  older: readonly ChatMessageDto[]
): ChatMessageDto[] {
  const ids = new Set(current.map((msg) => msg.id))
  return [...dedupeById(older).filter((msg) => !ids.has(msg.id)), ...current]
}

/** Removes the temporary row owned by the completed request. */
export function dropOptimisticMessage(
  messages: readonly ChatMessageDto[],
  optimisticId: string
): ChatMessageDto[] {
  return messages.filter((msg) => msg.id !== optimisticId)
}

/** Appends the message, or replaces the row with the same id so nothing is duplicated. */
export function upsertMessage(
  messages: readonly ChatMessageDto[],
  message: ChatMessageDto
): ChatMessageDto[] {
  const index = messages.findIndex((msg) => msg.id === message.id)
  if (index === -1) return [...messages, message]
  const next = [...messages]
  next[index] = message
  return next
}

/**
 * Swaps the optimistic bubble for the persisted receipt, keeping the bubble's position
 * and removing any other copy of the receipt.
 */
export function replaceOptimisticMessage(
  messages: readonly ChatMessageDto[],
  optimisticId: string,
  persisted: ChatMessageDto
): ChatMessageDto[] {
  const index = messages.findIndex((msg) => msg.id === optimisticId)
  const next = messages.filter(
    (msg) => msg.id !== optimisticId && msg.id !== persisted.id
  )
  if (index === -1) return [...next, persisted]
  next.splice(Math.min(index, next.length), 0, persisted)
  return next
}
