import type { ChatMessageDto } from '@/types/domain'

export const OPTIMISTIC_ID_PREFIX = 'temp-'
export const isOptimisticMessageId = (id: string) => id.startsWith(OPTIMISTIC_ID_PREFIX)
export interface HistoryGap { afterId: string; beforeId: string }

function dedupeById(list: readonly ChatMessageDto[]): ChatMessageDto[] {
  const seen = new Set<string>()
  return list.filter((m) => !seen.has(m.id) && (seen.add(m.id), true))
}

export function mergeServerMessages(current: readonly ChatMessageDto[], server: readonly ChatMessageDto[], keepHistory = false): ChatMessageDto[] {
  if (!server.length) return [...current]
  const latest = dedupeById(server)
  const ids = new Set(latest.map((m) => m.id))
  const firstIdx = current.findIndex((m) => ids.has(m.id))
  const lastIdx = current.findLastIndex((m) => ids.has(m.id))
  const prefix = keepHistory ? current.slice(0, firstIdx < 0 ? current.length : firstIdx).filter((m) => !isOptimisticMessageId(m.id)) : []
  const suffix = current.filter((m, i) => !ids.has(m.id) && (isOptimisticMessageId(m.id) || (i > lastIdx && (!keepHistory || lastIdx >= 0))))
  return [...prefix, ...latest, ...suffix]
}

export function findHistoryGap(previous: readonly string[], latest: readonly ChatMessageDto[]): HistoryGap | undefined {
  const afterId = previous.at(-1)
  const beforeId = latest[0]?.id
  const ids = new Set(previous)
  if (afterId && beforeId && !latest.some((m) => ids.has(m.id))) return { afterId, beforeId }
}

export function fillHistoryGap(current: readonly ChatMessageDto[], older: readonly ChatMessageDto[], gap: HistoryGap): ChatMessageDto[] {
  const anchor = current.findIndex((m) => m.id === gap.beforeId)
  if (anchor < 0) return [...current]
  const bridge = dedupeById(older.slice(older.findIndex((m) => m.id === gap.afterId) + 1))
  const bridgeIds = new Set(bridge.map((m) => m.id))
  const tail = current.slice(anchor)
  const tailIds = new Set(tail.map((m) => m.id))
  return [...current.slice(0, anchor).filter((m) => !bridgeIds.has(m.id)), ...bridge.filter((m) => !tailIds.has(m.id)), ...tail]
}

export function prependOlderMessages(current: readonly ChatMessageDto[], older: readonly ChatMessageDto[]): ChatMessageDto[] {
  const ids = new Set(current.map((m) => m.id))
  return [...dedupeById(older).filter((m) => !ids.has(m.id)), ...current]
}

export const dropOptimisticMessage = (messages: readonly ChatMessageDto[], optimisticId: string) =>
  messages.filter((m) => m.id !== optimisticId)

export function upsertMessage(messages: readonly ChatMessageDto[], message: ChatMessageDto): ChatMessageDto[] {
  const idx = messages.findIndex((m) => m.id === message.id)
  if (idx === -1) return [...messages, message]
  const next = [...messages]; next[idx] = message; return next
}

export function replaceOptimisticMessage(messages: readonly ChatMessageDto[], optimisticId: string, persisted: ChatMessageDto): ChatMessageDto[] {
  const idx = messages.findIndex((m) => m.id === optimisticId)
  const next = messages.filter((m) => m.id !== optimisticId && m.id !== persisted.id)
  if (idx === -1) return [...next, persisted]
  next.splice(Math.min(idx, next.length), 0, persisted)
  return next
}
