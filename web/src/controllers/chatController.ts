import { useCallback, useEffect, useRef, useState } from 'react'
import { toast } from 'sonner'
import type { ComposerMention } from '@/components/RichComposer'
import { api, CHAT_PAGE_SIZE, sendMessageStream, subscribeConversationLive } from '@/lib/api'
import { quoteFromMessage } from '@/lib/chat'
import {
  OPTIMISTIC_ID_PREFIX, dropOptimisticMessage, fillHistoryGap, findHistoryGap,
  isOptimisticMessageId, mergeServerMessages, prependOlderMessages,
  replaceOptimisticMessage, upsertMessage, type HistoryGap,
} from '@/lib/messageMerge'
import { networkFailureOutcome, sendFailureNotice, type SendOutcome } from '@/lib/sendOutcome'
import { MEMORY_RESOURCES } from '@/lib/workspaceLoad'
import type { AttachmentDto, ChatMessageDto, DeleteConversationsResponse, StreamToolEvent } from '@/types/domain'
import type { AppStateController, ConvStream, LiveReplyState, WorkspaceController } from './types'

function omitMapKeys<T>(record: Record<string, T>, ids: readonly string[]) {
  const next = { ...record }
  for (const id of ids) delete next[id]
  return next
}

function mergeToolEvent(tools: readonly StreamToolEvent[], ev: StreamToolEvent): StreamToolEvent[] {
  if (ev.status === 'running') return [...tools, ev]
  const next = [...tools]
  const idx = next.findLastIndex((x) => x.toolName === ev.toolName && x.status === 'running')
  if (idx >= 0) { next[idx] = ev; return next }
  return [...next, ev]
}

export function useChatController(state: AppStateController, workspaceController: WorkspaceController) {
  const {
    authStatus, activeSection, conversations, selectedConversationId, messagesByConv,
    setMessagesByConv, setSelectedConversationId, setStreamsByConv, applyConversationList, refs,
  } = state
  const { workspace, scheduleAfter } = workspaceController
  const { activeRequestsRef, latestRequestIdsRef, requestSeqRef, pollSeqRef, deletedConvIdsRef, conversationsRef } = refs

  const retainedHistoryRef = useRef(new Set<string>())
  const latestWindowsRef = useRef(new Map<string, string[]>())
  const messageReadsRef = useRef(new Map<string, { foreground: boolean }>())
  const [gapsByConv, setGapsByConv] = useState<Record<string, HistoryGap[]>>({})
  const [historyEndByConv, setHistoryEndByConv] = useState<Record<string, boolean>>({})
  const [liveRepliesByConv, setLiveRepliesByConv] = useState<Record<string, LiveReplyState>>({})

  const selectedMessages = messagesByConv[selectedConversationId] ?? []
  const selectedChannel = conversations.find((c) => c.id === selectedConversationId)?.channel
  const liveReply = liveRepliesByConv[selectedConversationId] ?? null
  const hasOlderMessages = !!gapsByConv[selectedConversationId]?.length || (
    !historyEndByConv[selectedConversationId] &&
    selectedMessages.filter((m) => !isOptimisticMessageId(m.id)).length >= CHAT_PAGE_SIZE
  )

  const handleDismissLiveReply = useCallback((convId: string) => {
    setLiveRepliesByConv((p) => (convId in p ? omitMapKeys(p, [convId]) : p))
  }, [])

  const applyServerMessages = useCallback((convId: string, msgs: ChatMessageDto[]) => {
    if (deletedConvIdsRef.current.has(convId) || !msgs.length) return
    const gap = findHistoryGap(latestWindowsRef.current.get(convId) ?? [], msgs)
    latestWindowsRef.current.set(convId, msgs.map((m) => m.id))
    if (gap) {
      retainedHistoryRef.current.add(convId)
      setGapsByConv((p) => ({ ...p, [convId]: [...(p[convId] ?? []), gap] }))
    }
    const retain = retainedHistoryRef.current.has(convId)
    setMessagesByConv((p) => ({ ...p, [convId]: mergeServerMessages(p[convId] ?? [], msgs, retain) }))
  }, [deletedConvIdsRef, setMessagesByConv])

  const handleLoadOlderMessages = async (convId: string, beforeId: string, signal: AbortSignal, onPrepend: () => void) => {
    retainedHistoryRef.current.add(convId)
    const gap = gapsByConv[convId]?.at(-1)
    const older = await api.listMessages(convId, gap?.beforeId ?? beforeId, signal)
    if (signal.aborted || deletedConvIdsRef.current.has(convId)) return
    if (older.length) {
      onPrepend()
      setMessagesByConv((p) => ({
        ...p,
        [convId]: gap ? fillHistoryGap(p[convId] ?? [], older, gap) : prependOlderMessages(p[convId] ?? [], older),
      }))
    }
    if (gap) {
      const nextCursor = older.length === CHAT_PAGE_SIZE && !older.some((m) => m.id === gap.afterId) ? older[0]?.id : undefined
      setGapsByConv((p) => ({ ...p, [convId]: (p[convId] ?? []).flatMap((x) => x !== gap ? [x] : nextCursor ? [{ ...gap, beforeId: nextCursor }] : []) }))
    } else if (older.length < CHAT_PAGE_SIZE) {
      setHistoryEndByConv((p) => ({ ...p, [convId]: true }))
    }
  }

  const readMessages = useCallback(async (convId: string, foreground: boolean, isCurrent: () => boolean, signal?: AbortSignal) => {
    const reads = messageReadsRef.current
    if (!foreground && reads.get(convId)?.foreground) return
    const read = { foreground }
    reads.set(convId, read)
    try {
      const msgs = await api.listMessages(convId, undefined, signal)
      if (reads.get(convId) === read && isCurrent()) applyServerMessages(convId, msgs)
    } catch { /* keep local view */ }
    finally { if (reads.get(convId) === read) reads.delete(convId) }
  }, [applyServerMessages])

  useEffect(() => {
    if (!authStatus?.authenticated || activeSection !== 'chat' || !selectedConversationId) return
    const convId = selectedConversationId
    if (activeRequestsRef.current.has(convId)) return
    const controller = new AbortController()
    void readMessages(convId, true, () => !controller.signal.aborted, controller.signal)
    return () => controller.abort()
  }, [authStatus?.authenticated, activeSection, selectedConversationId, activeRequestsRef, readMessages])

  useEffect(() => {
    if (!authStatus?.authenticated || activeSection !== 'chat') return
    const convId = selectedConversationId
    let inFlight = false
    const runPoll = () => {
      if (inFlight || document.hidden) return
      inFlight = true
      const seq = pollSeqRef.current
      const known = conversationsRef.current
      void (async () => {
        try {
          const convs = await api.listConversations()
          if (pollSeqRef.current !== seq) return
          if (conversationsRef.current === known) {
            if (convs.some((c) => !known.some((x) => x.id === c.id))) workspace.invalidate(['chatPolicyOverview'])
            applyConversationList(convs)
          }
          if (!convId || activeRequestsRef.current.has(convId)) return
          await readMessages(convId, false, () => pollSeqRef.current === seq)
        } catch { /* silent background sync */ }
        finally { inFlight = false }
      })()
    }
    const onVisibility = () => { if (!document.hidden) runPoll() }
    const timer = window.setInterval(runPoll, 5000)
    document.addEventListener('visibilitychange', onVisibility)
    return () => { pollSeqRef.current += 1; window.clearInterval(timer); document.removeEventListener('visibilitychange', onVisibility) }
  }, [authStatus?.authenticated, activeSection, selectedConversationId, readMessages, applyConversationList, workspace, activeRequestsRef, conversationsRef, pollSeqRef])

  useEffect(() => {
    if (!authStatus?.authenticated || activeSection !== 'chat' || !selectedConversationId || !selectedChannel || selectedChannel === 'web') return
    const convId = selectedConversationId
    const controller = new AbortController()
    let retryTimer: number | null = null
    const alive = () => !controller.signal.aborted && !deletedConvIdsRef.current.has(convId)

    const patchLive = (runId: string, build: (cur: LiveReplyState | undefined) => LiveReplyState) => {
      if (!alive()) return
      setLiveRepliesByConv((p) => ({ ...p, [convId]: build(p[convId]?.runId === runId ? p[convId] : undefined) }))
    }
    const clearLive = (runId: string) => setLiveRepliesByConv((p) => (p[convId]?.runId === runId ? omitMapKeys(p, [convId]) : p))

    const connect = async () => {
      while (alive()) {
        const result = await subscribeConversationLive(convId, {
          onSnapshot: (s) => alive() && setLiveRepliesByConv((p) => ({ ...p, [convId]: { runId: s.runId, phase: s.phase, text: s.text, tools: s.tools, error: s.error ?? undefined } })),
          onDelta: (runId, delta) => patchLive(runId, (c) => ({ runId, phase: 'streaming', text: (c?.text ?? '') + delta, tools: c?.tools ?? [] })),
          onTool: (runId, tool) => patchLive(runId, (c) => ({ runId, phase: c?.phase ?? 'thinking', text: c?.text ?? '', tools: mergeToolEvent(c?.tools ?? [], tool), error: c?.error })),
          onMessage: (msg) => {
            if (!alive()) return
            setMessagesByConv((p) => ({ ...p, [convId]: upsertMessage(p[convId] ?? [], msg) }))
            void workspace.load(['conversations'], { silent: true })
          },
          onDone: (runId, msg) => {
            if (!alive()) return
            setMessagesByConv((p) => ({ ...p, [convId]: upsertMessage(p[convId] ?? [], msg) }))
            clearLive(runId)
            void workspace.load(['conversations'], { silent: true })
            if (msg.toolCalls.length > 0) workspace.invalidate(['routines'])
            scheduleAfter(2500, () => void workspace.load(MEMORY_RESOURCES, { silent: true }))
          },
          onError: (runId, error) => {
            patchLive(runId, (c) => ({ runId, phase: 'error', text: c?.text ?? '', tools: c?.tools ?? [], error }))
            void readMessages(convId, false, () => !controller.signal.aborted)
          },
          onCleared: (runId) => alive() && clearLive(runId),
        }, controller.signal)
        if (result === 'aborted' || controller.signal.aborted) return
        await new Promise<void>((r) => { retryTimer = window.setTimeout(() => { retryTimer = null; r() }, result === 'closed' ? 2000 : 10000) })
      }
    }
    void connect()
    return () => { controller.abort(); if (retryTimer !== null) window.clearTimeout(retryTimer) }
  }, [authStatus?.authenticated, activeSection, selectedConversationId, selectedChannel, deletedConvIdsRef, setMessagesByConv, workspace, scheduleAfter, readMessages])

  useEffect(() => {
    const requests = activeRequestsRef.current
    const latest = latestRequestIdsRef.current
    return () => { latest.clear(); requests.forEach((r) => r.controller.abort()); requests.clear() }
  }, [activeRequestsRef, latestRequestIdsRef])

  const handleCreateWebConversation = async () => {
    const created = await api.createConversation({ title: null })
    workspace.invalidate(['conversations', 'chatPolicyOverview'])
    applyConversationList([created, ...conversationsRef.current.filter((x) => x.id !== created.id)])
    setSelectedConversationId(created.id)
    setMessagesByConv((p) => ({ ...p, [created.id]: [] }))
  }

  const handleDeleteConversations = async (ids: string[], deleteRelatedMemory: boolean): Promise<DeleteConversationsResponse> => {
    const res = await api.deleteConversations({ ids, deleteRelatedMemory })
    pollSeqRef.current += 1
    const removed = new Set(ids)
    for (const id of ids) {
      deletedConvIdsRef.current.add(id)
      latestRequestIdsRef.current.delete(id)
      retainedHistoryRef.current.delete(id)
      latestWindowsRef.current.delete(id)
      messageReadsRef.current.delete(id)
      activeRequestsRef.current.get(id)?.controller.abort()
      activeRequestsRef.current.delete(id)
    }
    workspace.invalidate(['conversations', 'routines', 'chatPolicyOverview'])
    const remaining = conversationsRef.current.filter((c) => !removed.has(c.id))
    applyConversationList(remaining)
    setSelectedConversationId((c) => (c && !removed.has(c) ? c : (remaining[0]?.id ?? '')))
    setMessagesByConv((p) => omitMapKeys(p, ids))
    setHistoryEndByConv((p) => omitMapKeys(p, ids))
    setGapsByConv((p) => omitMapKeys(p, ids))
    setStreamsByConv((p) => omitMapKeys(p, ids))
    setLiveRepliesByConv((p) => omitMapKeys(p, ids))
    void workspace.load(['routines', 'chatPolicyOverview'], { silent: true })
    if (deleteRelatedMemory && res.deletedPeople + res.deletedLore + res.deletedEpisodes > 0) {
      void workspace.load(MEMORY_RESOURCES, { silent: true })
    }
    return res
  }

  const isActiveRequest = (convId: string, requestId: string) => activeRequestsRef.current.get(convId)?.requestId === requestId
  const patchStream = (convId: string, requestId: string, update: (s: ConvStream) => ConvStream) =>
    setStreamsByConv((p) => (p[convId]?.requestId === requestId ? { ...p, [convId]: update(p[convId]) } : p))
  const releaseRequest = (convId: string, requestId: string) => {
    if (activeRequestsRef.current.get(convId)?.requestId === requestId) activeRequestsRef.current.delete(convId)
    setStreamsByConv((p) => (p[convId]?.requestId === requestId ? omitMapKeys(p, [convId]) : p))
  }
  const handleCancelStream = (convId: string) => activeRequestsRef.current.get(convId)?.controller.abort()

  const handleSendMessage = async (
    convId: string, content: string, attachments: AttachmentDto[] = [],
    replyToMessageId: string | null = null, mentions: ComposerMention[] = []
  ) => {
    if (activeRequestsRef.current.has(convId)) {
      const outcome: SendOutcome = { kind: 'rejected', message: '该会话仍在生成上一条回复，请稍候' }
      toast.error(outcome.message)
      return { outcome, userMessagePersisted: false }
    }
    const targetConv = conversationsRef.current.find((c) => c.id === convId)
    const requestId = `r${++requestSeqRef.current}`
    const controller = new AbortController()
    activeRequestsRef.current.set(convId, { requestId, controller })
    latestRequestIdsRef.current.set(convId, requestId)
    pollSeqRef.current += 1
    messageReadsRef.current.delete(convId)
    setStreamsByConv((p) => ({ ...p, [convId]: { requestId, text: '', tools: [] } }))

    const optimisticId = targetConv && targetConv.channel !== 'web' ? null : `${OPTIMISTIC_ID_PREFIX}${requestId}`
    if (optimisticId) {
      const quoted = replyToMessageId ? (messagesByConv[convId] ?? []).find((m) => m.id === replyToMessageId) ?? null : null
      setMessagesByConv((p) => ({
        ...p,
        [convId]: upsertMessage(p[convId] ?? [], {
          id: optimisticId, conversationId: convId, senderRole: 'user', senderName: '你', content, sentAt: '刚刚',
          memoryRefs: [], toolCalls: [], attachments, replyTo: quoted ? quoteFromMessage(quoted) : null,
          senderHandle: null, deliveryStatus: null,
        }),
      }))
    }

    let userMessagePersisted = false
    let outcome: SendOutcome
    try {
      outcome = await sendMessageStream(convId, {
        content, attachments, replyToMessageId,
        mentions: mentions.map((m) => ({ name: m.name, handle: m.handle ?? '' })),
      }, {
        onUserMessage: (persisted) => {
          userMessagePersisted = true
          if (!isActiveRequest(convId, requestId)) return
          setMessagesByConv((p) => ({
            ...p,
            [convId]: optimisticId ? replaceOptimisticMessage(p[convId] ?? [], optimisticId, persisted) : upsertMessage(p[convId] ?? [], persisted),
          }))
        },
        onToolCall: (ev) => patchStream(convId, requestId, (s) => ({ ...s, tools: mergeToolEvent(s.tools, ev) })),
        onDelta: (delta) => patchStream(convId, requestId, (s) => ({ ...s, text: s.text + delta })),
        onDone: (botMsg) => isActiveRequest(convId, requestId) && setMessagesByConv((p) => ({ ...p, [convId]: upsertMessage(p[convId] ?? [], botMsg) })),
      }, controller.signal)
    } catch (error) { outcome = networkFailureOutcome(error, controller.signal) }

    const stillActive = isActiveRequest(convId, requestId)
    if (optimisticId && stillActive) setMessagesByConv((p) => ({ ...p, [convId]: dropOptimisticMessage(p[convId] ?? [], optimisticId) }))
    releaseRequest(convId, requestId)
    if (!stillActive) return { outcome, userMessagePersisted }

    if (outcome.kind === 'done') {
      userMessagePersisted = true
      void workspace.load(['conversations'], { silent: true })
      if (outcome.message.toolCalls.length > 0) workspace.invalidate(['routines'])
      scheduleAfter(2500, () => void workspace.load(MEMORY_RESOURCES, { silent: true }))
      return { outcome, userMessagePersisted }
    }
    const notice = sendFailureNotice(outcome)
    if (notice) toast.error(notice)
    await readMessages(convId, true, () => latestRequestIdsRef.current.get(convId) === requestId)
    if (latestRequestIdsRef.current.get(convId) === requestId && outcome.kind === 'incomplete') {
      void workspace.load(['conversations'], { silent: true })
    }
    return { outcome, userMessagePersisted }
  }

  return {
    hasOlderMessages, liveReply, handleDismissLiveReply, handleLoadOlderMessages,
    handleCreateWebConversation, handleDeleteConversations, handleCancelStream, handleSendMessage,
  }
}
