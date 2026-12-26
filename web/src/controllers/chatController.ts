import { useCallback, useEffect, useRef, useState } from 'react'
import { toast } from 'sonner'
import type { ComposerMention } from '@/components/RichComposer'
import {
  api,
  CHAT_PAGE_SIZE,
  sendMessageStream,
  subscribeConversationLive,
} from '@/lib/api'
import { quoteFromMessage } from '@/lib/chat'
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
  type HistoryGap,
} from '@/lib/messageMerge'
import {
  networkFailureOutcome,
  sendFailureNotice,
  type SendOutcome,
} from '@/lib/sendOutcome'
import { MEMORY_RESOURCES } from '@/lib/workspaceLoad'
import type {
  AttachmentDto,
  ChatMessageDto,
  DeleteConversationsResponse,
  StreamToolEvent,
} from '@/types/domain'
import type {
  AppStateController,
  ChatController,
  ConvStream,
  LiveReplyState,
  WorkspaceController,
} from './types'

function omitMapKeys<T>(
  record: Record<string, T>,
  ids: readonly string[]
): Record<string, T> {
  const next = { ...record }
  for (const id of ids) delete next[id]
  return next
}

function mergeToolEvent(
  tools: readonly StreamToolEvent[],
  ev: StreamToolEvent
): StreamToolEvent[] {
  if (ev.status === 'running') return [...tools, ev]
  const next = [...tools]
  const runningIndex = next.findLastIndex(
    (item) => item.toolName === ev.toolName && item.status === 'running'
  )
  if (runningIndex >= 0) {
    next[runningIndex] = ev
    return next
  }
  return [...next, ev]
}

export function useChatController(
  state: AppStateController,
  workspaceController: WorkspaceController
): ChatController {
  const {
    authStatus,
    activeSection,
    conversations,
    selectedConversationId,
    messagesByConv,
    setMessagesByConv,
    setSelectedConversationId,
    setStreamsByConv,
    applyConversationList,
    refs,
  } = state
  const { workspace, scheduleAfter } = workspaceController
  const {
    activeRequestsRef,
    latestRequestIdsRef,
    requestSeqRef,
    pollSeqRef,
    deletedConvIdsRef,
    conversationsRef,
  } = refs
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
    selectedMessages.filter((msg) => !isOptimisticMessageId(msg.id)).length >= CHAT_PAGE_SIZE
  )

  const handleDismissLiveReply = useCallback((conversationId: string) => {
    setLiveRepliesByConv((prev) =>
      conversationId in prev ? omitMapKeys(prev, [conversationId]) : prev
    )
  }, [])

  const applyServerMessages = useCallback(
    (conversationId: string, msgs: ChatMessageDto[]) => {
      if (deletedConvIdsRef.current.has(conversationId) || !msgs.length) return
      const previous = latestWindowsRef.current.get(conversationId) ?? []
      const gap = findHistoryGap(previous, msgs)
      latestWindowsRef.current.set(conversationId, msgs.map((msg) => msg.id))
      if (gap) {
        retainedHistoryRef.current.add(conversationId)
        setGapsByConv((prev) => ({
          ...prev,
          [conversationId]: [...(prev[conversationId] ?? []), gap],
        }))
      }
      const retainHistory = retainedHistoryRef.current.has(conversationId)
      setMessagesByConv((prev) => ({
        ...prev,
        [conversationId]: mergeServerMessages(prev[conversationId] ?? [], msgs, retainHistory),
      }))
    },
    [deletedConvIdsRef, setMessagesByConv]
  )

  const handleLoadOlderMessages = async (
    conversationId: string,
    beforeId: string,
    signal: AbortSignal,
    onPrepend: () => void
  ) => {
    retainedHistoryRef.current.add(conversationId)
    const gap = gapsByConv[conversationId]?.at(-1)
    const older = await api.listMessages(conversationId, gap?.beforeId ?? beforeId, signal)
    if (signal.aborted || deletedConvIdsRef.current.has(conversationId)) return

    if (older.length) {
      onPrepend()
      setMessagesByConv((prev) => {
        const current = prev[conversationId] ?? []
        return {
          ...prev,
          [conversationId]: gap ? fillHistoryGap(current, older, gap) : prependOlderMessages(current, older),
        }
      })
    }
    if (gap) {
      // Reaching the cached window closes this gap, independently of history exhaustion.
      const nextCursor = older.length === CHAT_PAGE_SIZE && !older.some((msg) => msg.id === gap.afterId)
        ? older[0]?.id
        : undefined
      setGapsByConv((prev) => ({
        ...prev,
        [conversationId]: (prev[conversationId] ?? []).flatMap((item) =>
          item !== gap ? [item] : nextCursor ? [{ ...gap, beforeId: nextCursor }] : []
        ),
      }))
    } else if (older.length < CHAT_PAGE_SIZE) {
      setHistoryEndByConv((prev) => ({ ...prev, [conversationId]: true }))
    }
  }

  const readMessages = useCallback(
    async (
      conversationId: string,
      foreground: boolean,
      isCurrent: () => boolean,
      signal?: AbortSignal
    ) => {
      const reads = messageReadsRef.current
      // A foreground read can replace a poll, but ticks cannot supersede it.
      if (!foreground && reads.get(conversationId)?.foreground) return
      const read = { foreground }
      reads.set(conversationId, read)
      try {
        const msgs = await api.listMessages(conversationId, undefined, signal)
        if (reads.get(conversationId) === read && isCurrent()) {
          applyServerMessages(conversationId, msgs)
        }
      } catch {
        // Keep the local view; the next poll or switch will reconcile it.
      } finally {
        if (reads.get(conversationId) === read) reads.delete(conversationId)
      }
    },
    [applyServerMessages]
  )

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
            if (convs.some((conv) => !known.some((item) => item.id === conv.id))) {
              workspace.invalidate(['chatPolicyOverview'])
            }
            applyConversationList(convs)
          }
          if (!convId || activeRequestsRef.current.has(convId)) return
          await readMessages(convId, false, () => pollSeqRef.current === seq)
        } catch {
          // Silent background sync.
        } finally {
          inFlight = false
        }
      })()
    }
    const onVisibilityChange = () => {
      if (!document.hidden) runPoll()
    }
    const timer = window.setInterval(runPoll, 5000)
    document.addEventListener('visibilitychange', onVisibilityChange)
    return () => {
      pollSeqRef.current += 1
      window.clearInterval(timer)
      document.removeEventListener('visibilitychange', onVisibilityChange)
    }
  }, [
    authStatus?.authenticated,
    activeSection,
    selectedConversationId,
    readMessages,
    applyConversationList,
    workspace,
    activeRequestsRef,
    conversationsRef,
    pollSeqRef,
  ])

  useEffect(() => {
    if (
      !authStatus?.authenticated ||
      activeSection !== 'chat' ||
      !selectedConversationId ||
      !selectedChannel ||
      selectedChannel === 'web'
    ) {
      return
    }
    const convId = selectedConversationId
    const controller = new AbortController()
    let retryTimer: number | null = null

    const connect = async () => {
      while (!controller.signal.aborted && !deletedConvIdsRef.current.has(convId)) {
        const result = await subscribeConversationLive(
          convId,
          {
            onSnapshot: (snap) => {
              if (controller.signal.aborted || deletedConvIdsRef.current.has(convId)) return
              setLiveRepliesByConv((prev) => ({
                ...prev,
                [convId]: {
                  runId: snap.runId,
                  phase: snap.phase,
                  text: snap.text,
                  tools: snap.tools,
                  error: snap.error ?? undefined,
                },
              }))
            },
            onDelta: (runId, delta) => {
              if (controller.signal.aborted || deletedConvIdsRef.current.has(convId)) return
              setLiveRepliesByConv((prev) => {
                const current = prev[convId]
                const sameRun = current && current.runId === runId
                return {
                  ...prev,
                  [convId]: {
                    runId,
                    phase: 'streaming',
                    text: sameRun ? current.text + delta : delta,
                    tools: sameRun ? current.tools : [],
                  },
                }
              })
            },
            onTool: (runId, tool) => {
              if (controller.signal.aborted || deletedConvIdsRef.current.has(convId)) return
              setLiveRepliesByConv((prev) => {
                const current = prev[convId]
                const sameRun = current && current.runId === runId
                return {
                  ...prev,
                  [convId]: {
                    runId,
                    phase: sameRun ? current.phase : 'thinking',
                    text: sameRun ? current.text : '',
                    tools: mergeToolEvent(sameRun ? current.tools : [], tool),
                    error: sameRun ? current.error : undefined,
                  },
                }
              })
            },
            onMessage: (message) => {
              if (controller.signal.aborted || deletedConvIdsRef.current.has(convId)) return
              setMessagesByConv((prev) => ({
                ...prev,
                [convId]: upsertMessage(prev[convId] ?? [], message),
              }))
              void workspace.load(['conversations'], { silent: true })
            },
            onDone: (runId, message) => {
              if (controller.signal.aborted || deletedConvIdsRef.current.has(convId)) return
              setMessagesByConv((prev) => ({
                ...prev,
                [convId]: upsertMessage(prev[convId] ?? [], message),
              }))
              setLiveRepliesByConv((prev) =>
                prev[convId]?.runId === runId ? omitMapKeys(prev, [convId]) : prev
              )
              void workspace.load(['conversations'], { silent: true })
              if (message.toolCalls.length > 0) {
                workspace.invalidate(['routines'])
              }
              scheduleAfter(2500, () => {
                void workspace.load(MEMORY_RESOURCES, { silent: true })
              })
            },
            onError: (runId, error) => {
              if (controller.signal.aborted || deletedConvIdsRef.current.has(convId)) return
              setLiveRepliesByConv((prev) => {
                const current = prev[convId]
                const sameRun = current && current.runId === runId
                return {
                  ...prev,
                  [convId]: {
                    runId,
                    phase: 'error',
                    text: sameRun ? current.text : '',
                    tools: sameRun ? current.tools : [],
                    error,
                  },
                }
              })
              void readMessages(convId, false, () => !controller.signal.aborted)
            },
            onCleared: (runId) => {
              if (controller.signal.aborted || deletedConvIdsRef.current.has(convId)) return
              setLiveRepliesByConv((prev) =>
                prev[convId]?.runId === runId ? omitMapKeys(prev, [convId]) : prev
              )
            },
          },
          controller.signal
        )
        if (result === 'aborted' || controller.signal.aborted) return
        const delayMs = result === 'closed' ? 2000 : 10000
        await new Promise<void>((resolve) => {
          retryTimer = window.setTimeout(() => {
            retryTimer = null
            resolve()
          }, delayMs)
        })
      }
    }

    void connect()
    return () => {
      controller.abort()
      if (retryTimer !== null) window.clearTimeout(retryTimer)
    }
  }, [
    authStatus?.authenticated,
    activeSection,
    selectedConversationId,
    selectedChannel,
    deletedConvIdsRef,
    setMessagesByConv,
    workspace,
    scheduleAfter,
    readMessages,
  ])

  useEffect(() => {
    const requests = activeRequestsRef.current
    const latestRequestIds = latestRequestIdsRef.current
    return () => {
      latestRequestIds.clear()
      requests.forEach((request) => request.controller.abort())
      requests.clear()
    }
  }, [activeRequestsRef, latestRequestIdsRef])

  const handleCreateWebConversation = async () => {
    const created = await api.createConversation({ title: null })
    workspace.invalidate(['conversations'])
    applyConversationList([
      created,
      ...conversationsRef.current.filter((item) => item.id !== created.id),
    ])
    setSelectedConversationId(created.id)
    setMessagesByConv((prev) => ({ ...prev, [created.id]: [] }))
    workspace.invalidate(['chatPolicyOverview'])
  }

  const handleDeleteConversations = async (
    ids: string[],
    deleteRelatedMemory: boolean
  ): Promise<DeleteConversationsResponse> => {
    const res = await api.deleteConversations({ ids, deleteRelatedMemory })
    pollSeqRef.current += 1
    const removedSet = new Set(ids)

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
    const remaining = conversationsRef.current.filter(
      (conv) => !removedSet.has(conv.id)
    )
    applyConversationList(remaining)
    setSelectedConversationId((current) =>
      current && !removedSet.has(current) ? current : (remaining[0]?.id ?? '')
    )
    setMessagesByConv((prev) => omitMapKeys(prev, ids))
    setHistoryEndByConv((prev) => omitMapKeys(prev, ids))
    setGapsByConv((prev) => omitMapKeys(prev, ids))
    setStreamsByConv((prev) => omitMapKeys(prev, ids))
    setLiveRepliesByConv((prev) => omitMapKeys(prev, ids))

    void workspace.load(['routines', 'chatPolicyOverview'], { silent: true })
    const removedMemory =
      res.deletedPeople + res.deletedLore + res.deletedEpisodes
    if (deleteRelatedMemory && removedMemory > 0) {
      void workspace.load(MEMORY_RESOURCES, { silent: true })
    }
    return res
  }

  const isActiveRequest = (conversationId: string, requestId: string) =>
    activeRequestsRef.current.get(conversationId)?.requestId === requestId

  const patchStream = (
    conversationId: string,
    requestId: string,
    update: (stream: ConvStream) => ConvStream
  ) => {
    setStreamsByConv((prev) => {
      const current = prev[conversationId]
      if (!current || current.requestId !== requestId) return prev
      return { ...prev, [conversationId]: update(current) }
    })
  }

  const releaseRequest = (conversationId: string, requestId: string) => {
    const active = activeRequestsRef.current.get(conversationId)
    if (active?.requestId === requestId) {
      activeRequestsRef.current.delete(conversationId)
    }
    setStreamsByConv((prev) => {
      const current = prev[conversationId]
      if (!current || current.requestId !== requestId) return prev
      return omitMapKeys(prev, [conversationId])
    })
  }

  const handleCancelStream = (conversationId: string) => {
    activeRequestsRef.current.get(conversationId)?.controller.abort()
  }

  const handleSendMessage = async (
    conversationId: string,
    content: string,
    attachments: AttachmentDto[] = [],
    replyToMessageId: string | null = null,
    mentions: ComposerMention[] = []
  ) => {
    if (activeRequestsRef.current.has(conversationId)) {
      const outcome: SendOutcome = {
        kind: 'rejected',
        message: '该会话仍在生成上一条回复，请稍候',
      }
      toast.error(outcome.message)
      return { outcome, userMessagePersisted: false }
    }

    const targetConv = conversationsRef.current.find((c) => c.id === conversationId)
    const isPlatformChat = !!targetConv && targetConv.channel !== 'web'

    const requestId = `r${++requestSeqRef.current}`
    const controller = new AbortController()
    activeRequestsRef.current.set(conversationId, { requestId, controller })
    latestRequestIdsRef.current.set(conversationId, requestId)
    pollSeqRef.current += 1
    messageReadsRef.current.delete(conversationId)
    setStreamsByConv((prev) => ({
      ...prev,
      [conversationId]: { requestId, text: '', tools: [] },
    }))

    const optimisticId = isPlatformChat
      ? null
      : `${OPTIMISTIC_ID_PREFIX}${requestId}`
    if (optimisticId) {
      const quotedMessage = replyToMessageId
        ? (messagesByConv[conversationId] ?? []).find(
            (m) => m.id === replyToMessageId
          ) ?? null
        : null
      const optimisticUser: ChatMessageDto = {
        id: optimisticId,
        conversationId,
        senderRole: 'user',
        senderName: '你',
        content,
        sentAt: '刚刚',
        memoryRefs: [],
        toolCalls: [],
        attachments,
        replyTo: quotedMessage ? quoteFromMessage(quotedMessage) : null,
        senderHandle: null,
        deliveryStatus: null,
      }
      setMessagesByConv((prev) => ({
        ...prev,
        [conversationId]: upsertMessage(
          prev[conversationId] ?? [],
          optimisticUser
        ),
      }))
    }

    let userMessagePersisted = false
    let outcome: SendOutcome
    try {
      outcome = await sendMessageStream(
        conversationId,
        {
          content,
          attachments,
          replyToMessageId,
          mentions: mentions.map((mention) => ({
            name: mention.name,
            handle: mention.handle ?? '',
          })),
        },
        {
          onUserMessage: (persisted) => {
            userMessagePersisted = true
            if (!isActiveRequest(conversationId, requestId)) return
            setMessagesByConv((prev) => {
              const current = prev[conversationId] ?? []
              return {
                ...prev,
                [conversationId]: optimisticId
                  ? replaceOptimisticMessage(current, optimisticId, persisted)
                  : upsertMessage(current, persisted),
              }
            })
          },
          onToolCall: (ev) => {
            patchStream(conversationId, requestId, (stream) => ({
              ...stream,
              tools: mergeToolEvent(stream.tools, ev),
            }))
          },
          onDelta: (delta) => {
            patchStream(conversationId, requestId, (stream) => ({
              ...stream,
              text: stream.text + delta,
            }))
          },
          onDone: (botMsg) => {
            if (!isActiveRequest(conversationId, requestId)) return
            setMessagesByConv((prev) => ({
              ...prev,
              [conversationId]: upsertMessage(prev[conversationId] ?? [], botMsg),
            }))
          },
        },
        controller.signal
      )
    } catch (error) {
      outcome = networkFailureOutcome(error, controller.signal)
    }

    const stillActive = isActiveRequest(conversationId, requestId)
    if (optimisticId && stillActive) {
      setMessagesByConv((prev) => ({
        ...prev,
        [conversationId]: dropOptimisticMessage(prev[conversationId] ?? [], optimisticId),
      }))
    }
    releaseRequest(conversationId, requestId)
    if (!stillActive) {
      return { outcome, userMessagePersisted }
    }

    if (outcome.kind === 'done') {
      userMessagePersisted = true
      void workspace.load(['conversations'], { silent: true })
      if (outcome.message.toolCalls.length > 0) {
        workspace.invalidate(['routines'])
      }
      scheduleAfter(2500, () => {
        void workspace.load(MEMORY_RESOURCES, { silent: true })
      })
      return { outcome, userMessagePersisted }
    }

    const notice = sendFailureNotice(outcome)
    if (notice) toast.error(notice)
    await readMessages(conversationId, true, () => latestRequestIdsRef.current.get(conversationId) === requestId)
    if (latestRequestIdsRef.current.get(conversationId) !== requestId) {
      return { outcome, userMessagePersisted }
    }
    if (outcome.kind === 'incomplete') {
      void workspace.load(['conversations'], { silent: true })
    }
    return { outcome, userMessagePersisted }
  }

  return {
    hasOlderMessages,
    liveReply,
    handleDismissLiveReply,
    handleLoadOlderMessages,
    handleCreateWebConversation,
    handleDeleteConversations,
    handleCancelStream,
    handleSendMessage,
  }
}
