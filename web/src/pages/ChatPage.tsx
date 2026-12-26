import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type DragEvent,
  type MouseEvent as ReactMouseEvent,
} from 'react'
import {
  ArrowUp,
  AtSign,
  ImagePlus,
  Info,
  ListChecks,
  LoaderCircle,
  Menu,
  Quote,
  RotateCw,
  Search,
  SquarePen,
  Trash,
  UserRound,
  X,
} from '@/components/icons'
import { toast } from 'sonner'
import { ChannelTag } from '@/components/ChannelTag'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Checkbox } from '@/components/ui/checkbox'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import {
  Empty,
  EmptyDescription,
  EmptyHeader,
  EmptyTitle,
} from '@/components/ui/empty'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { Separator } from '@/components/ui/separator'
import { Sheet, SheetContent, SheetTitle, SheetTrigger } from '@/components/ui/sheet'
import { RichComposer, type ComposerMention, type RichComposerHandle } from '@/components/RichComposer'
import { MessageList } from '@/components/chat/MessageList'
import { api } from '@/lib/api'
import { messageSnippet } from '@/lib/chat'
import { isOptimisticMessageId } from '@/lib/messageMerge'
import {
  collectMentionParticipants,
  findPersonForSender,
  planMention,
} from '@/lib/personMatch'
import { shouldRestoreDraft, type SendResult } from '@/lib/sendOutcome'
import { cn } from '@/lib/utils'
import type {
  AttachmentDto,
  ChannelKind,
  ChatMessageDto,
  ConversationDetailDto,
  ConversationDto,
  DeleteConversationsResponse,
  PersonDto,
  StreamToolEvent,
} from '@/types/domain'
import type { LiveReplyState } from '@/controllers/types'

interface ChatPageProps {
  conversations: ConversationDto[]
  selectedConversationId: string
  onSelectConversation: (id: string) => void
  messages: ChatMessageDto[]
  hasOlderMessages: boolean
  onLoadOlderMessages: (
    conversationId: string,
    beforeId: string,
    signal: AbortSignal,
    onPrepend: () => void
  ) => Promise<void>
  streamingText: string | null
  activeTools: StreamToolEvent[]
  isStreaming: boolean
  liveReply?: LiveReplyState | null
  onDismissLiveReply?: () => void
  /** Aborts the in-flight reply of the selected conversation. */
  onCancelStream?: () => void
  hasChatModel: boolean
  botName?: string
  people?: PersonDto[]
  onOpenPersonProfile?: (personId: string) => void
  onSendMessage: (
    conversationId: string,
    content: string,
    attachments?: AttachmentDto[],
    replyToMessageId?: string | null,
    mentions?: ComposerMention[]
  ) => Promise<SendResult>
  onCreateWebConversation: () => Promise<void>
  onDeleteConversations: (
    ids: string[],
    deleteRelatedMemory: boolean
  ) => Promise<DeleteConversationsResponse>
  onOpenMemoryTab?: (kind: 'person' | 'lore' | 'episode') => void
  onGoConnections?: () => void
}

const CHANNEL_FILTERS: Array<{ value: 'all' | ChannelKind; label: string }> = [
  { value: 'all', label: '全部' },
  { value: 'web', label: 'Web' },
  { value: 'telegram', label: 'Telegram' },
  { value: 'qq', label: 'QQ' },
]

const MAX_PENDING_IMAGES = 4
const ACCEPTED_IMAGE_TYPES = ['image/png', 'image/jpeg', 'image/webp', 'image/gif']

// Refresh slightly before the server's one-hour orphan grace period.
const REFRESH_UPLOAD_MS = 55 * 60_000

interface PendingImage {
  id: string
  file: File
  name: string
  previewUrl: string
  uploading: boolean
  uploadedAt?: number
  attachment?: AttachmentDto
}

/** Composer content of one conversation: the text plus its mention chips. */
interface DraftValue {
  text: string
  mentions: ComposerMention[]
}

/** What one send took out of the composer, kept until the server confirms or refuses it. */
interface DraftSnapshot {
  text: string
  mentions: ComposerMention[]
  images: PendingImage[]
  quote: ChatMessageDto | null
}

const EMPTY_MENTIONS: ComposerMention[] = []
const EMPTY_IMAGES: PendingImage[] = []
const EMPTY_DRAFTS: Record<string, DraftValue> = {}
const EMPTY_IMAGES_BY_CONV: Record<string, PendingImage[]> = {}
const EMPTY_QUOTES: Record<string, ChatMessageDto | null> = {}

/** Releases preview URLs; every owner drops the entries first so a URL is revoked once. */
function revokePreviewImages(images: readonly PendingImage[]) {
  for (const image of images) URL.revokeObjectURL(image.previewUrl)
}

function omitKeys<T>(
  record: Record<string, T>,
  ids: readonly string[]
): Record<string, T> {
  const next = { ...record }
  for (const id of ids) delete next[id]
  return next
}

interface ContextMenuState {
  type: 'avatar' | 'message'
  x: number
  y: number
  message: ChatMessageDto
}

function readFileAsDataUrl(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader()
    reader.onload = () => resolve(String(reader.result ?? ''))
    reader.onerror = () => reject(new Error('读取图片失败'))
    reader.readAsDataURL(file)
  })
}

async function uploadDraftFile(file: File, stillActive: () => boolean) {
  const dataUrl = await readFileAsDataUrl(file)
  if (!stillActive()) return
  return api.uploadImage({
    filename: file.name || 'image',
    mimeType: file.type,
    dataBase64: dataUrl.slice(dataUrl.indexOf(',') + 1),
  })
}

export function ChatPage({
  conversations,
  selectedConversationId,
  onSelectConversation,
  messages,
  hasOlderMessages,
  onLoadOlderMessages,
  streamingText,
  activeTools,
  isStreaming,
  liveReply = null,
  onDismissLiveReply,
  onCancelStream,
  hasChatModel,
  botName = 'BeBot',
  people = [],
  onOpenPersonProfile,
  onSendMessage,
  onCreateWebConversation,
  onDeleteConversations,
  onOpenMemoryTab,
  onGoConnections,
}: ChatPageProps) {
  const [channelFilter, setChannelFilter] = useState<'all' | ChannelKind>('all')
  const [query, setQuery] = useState('')
  const [conversationSheetOpen, setConversationSheetOpen] = useState(false)
  const [historyLoadingFor, setHistoryLoadingFor] = useState('')
  const historyRequestRef = useRef<AbortController | null>(null)
  const prependAnchorRef = useRef<{ row: HTMLElement; top: number } | null>(null)
  // Everything the composer owns is keyed by conversation, so switching away keeps the
  // other conversation's text, attachments and quote intact.
  const [draftsByConv, setDraftsByConv] =
    useState<Record<string, DraftValue>>(EMPTY_DRAFTS)
  const [imagesByConv, setImagesByConv] =
    useState<Record<string, PendingImage[]>>(EMPTY_IMAGES_BY_CONV)
  const [quotesByConv, setQuotesByConv] =
    useState<Record<string, ChatMessageDto | null>>(EMPTY_QUOTES)
  const [refreshingFor, setRefreshingFor] = useState('')
  const [isDragOver, setIsDragOver] = useState(false)
  const [contextMenu, setContextMenu] = useState<ContextMenuState | null>(null)
  const endRef = useRef<HTMLDivElement>(null)
  const messageScrollRef = useRef<HTMLDivElement>(null)
  const messageContentRef = useRef<HTMLDivElement>(null)
  const stickToBottomRef = useRef(true)
  const lastScrollTopRef = useRef(0)
  const fileInputRef = useRef<HTMLInputElement>(null)
  const composerRef = useRef<RichComposerHandle>(null)

  const imagesRef = useRef<Record<string, PendingImage[]>>(EMPTY_IMAGES_BY_CONV)
  const inflightDraftsRef = useRef<Record<string, DraftSnapshot>>({})
  const deletedConvIdsRef = useRef(new Set<string>())
  const activeConvIdRef = useRef('')
  const detailRequestRef = useRef(0)

  // Batch selection state
  const [selectionMode, setSelectionMode] = useState(false)
  const [selectedIds, setSelectedIds] = useState<string[]>([])

  // Delete confirmation dialog state
  const [deleteTargetIds, setDeleteTargetIds] = useState<string[] | null>(null)
  const [deleteRelatedMemory, setDeleteRelatedMemory] = useState(false)
  const [isDeleting, setIsDeleting] = useState(false)

  // Conversation detail dialog state
  const [detailConvId, setDetailConvId] = useState<string | null>(null)
  const [detailData, setDetailData] = useState<ConversationDetailDto | null>(null)
  const [detailLoading, setDetailLoading] = useState(false)
  const [detailError, setDetailError] = useState<string | null>(null)

  const filteredConversations = useMemo(() => {
    return conversations.filter((conv) => {
      if (channelFilter !== 'all' && conv.channel !== channelFilter) {
        return false
      }
      if (!query.trim()) return true
      const q = query.trim().toLowerCase()
      return (
        conv.title.toLowerCase().includes(q) ||
        conv.lastMessagePreview.toLowerCase().includes(q)
      )
    })
  }, [conversations, channelFilter, query])

  const activeConversation =
    conversations.find((c) => c.id === selectedConversationId) ??
    conversations[0]

  const isPlatformChat =
    !!activeConversation && activeConversation.channel !== 'web'

  const activeConvId = activeConversation?.id ?? ''
  const draft = draftsByConv[activeConvId]?.text ?? ''
  const draftMentions = draftsByConv[activeConvId]?.mentions ?? EMPTY_MENTIONS
  const pendingImages = imagesByConv[activeConvId] ?? EMPTY_IMAGES
  const quoteTarget = quotesByConv[activeConvId] ?? null

  const mentionParticipants = useMemo(
    () => collectMentionParticipants(messages),
    [messages]
  )

  /**
   * Pending images are mutated through a ref as well as state, so a preview URL is
   * revoked in the event that drops it instead of inside a state updater.
   */
  const commitImages = (next: Record<string, PendingImage[]>) => {
    imagesRef.current = next
    setImagesByConv(next)
  }

  const dropPendingImage = (convId: string, pendingId: string) => {
    const current = imagesRef.current[convId]
    if (!current) return
    const target = current.find((item) => item.id === pendingId)
    if (!target) return
    URL.revokeObjectURL(target.previewUrl)
    commitImages({
      ...imagesRef.current,
      [convId]: current.filter((item) => item.id !== pendingId),
    })
  }

  // Keep selectedIds synced with existing conversations
  const validSelectedIds = useMemo(() => {
    const existing = new Set(conversations.map((c) => c.id))
    return selectedIds.filter((id) => existing.has(id))
  }, [conversations, selectedIds])

  const filteredIds = useMemo(
    () => filteredConversations.map((c) => c.id),
    [filteredConversations]
  )
  const allFilteredSelected =
    filteredIds.length > 0 &&
    filteredIds.every((id) => validSelectedIds.includes(id))

  // Switching conversations must not animate from the previous one's scroll position.
  useLayoutEffect(() => {
    stickToBottomRef.current = true
    endRef.current?.scrollIntoView({ block: 'end' })
    return () => {
      historyRequestRef.current?.abort()
      prependAnchorRef.current = null
    }
  }, [activeConvId])

  useLayoutEffect(() => {
    const anchor = prependAnchorRef.current
    const scroller = messageScrollRef.current
    if (!anchor || !scroller) return
    prependAnchorRef.current = null
    if (anchor.row.isConnected) {
      scroller.scrollTop += anchor.row.getBoundingClientRect().top - anchor.top
    }
  }, [messages, hasOlderMessages])

  const handleLoadOlderMessages = async () => {
    if (historyRequestRef.current && !historyRequestRef.current.signal.aborted) return
    const beforeId = messages.find((message) => !isOptimisticMessageId(message.id))?.id
    const scroller = messageScrollRef.current
    if (!beforeId || !scroller) return

    const controller = new AbortController()
    historyRequestRef.current = controller
    setHistoryLoadingFor(activeConvId)
    stickToBottomRef.current = false
    scroller.scrollTo({ top: scroller.scrollTop, behavior: 'instant' })
    try {
      await onLoadOlderMessages(activeConvId, beforeId, controller.signal, () => {
        const row = scroller.querySelector<HTMLElement>('[data-message-row]')
        if (row) prependAnchorRef.current = { row, top: row.getBoundingClientRect().top }
      })
    } catch (error) {
      if (!controller.signal.aborted) {
        toast.error(error instanceof Error ? error.message : '加载历史消息失败')
      }
    } finally {
      if (historyRequestRef.current === controller) {
        historyRequestRef.current = null
        setHistoryLoadingFor('')
      }
    }
  }

  const lastMessageId = messages.at(-1)?.id ?? ''

  useEffect(() => {
    const scroller = messageScrollRef.current
    const content = messageContentRef.current
    if (!scroller || !content) return
    const stickToBottom = () => {
      if (!stickToBottomRef.current) return
      scroller.scrollTop = scroller.scrollHeight
      lastScrollTopRef.current = scroller.scrollTop
    }
    const onScroll = () => {
      const remaining = scroller.scrollHeight - scroller.clientHeight - scroller.scrollTop
      const request = historyRequestRef.current
      const loadingOlder = !!request && !request.signal.aborted
      const scrolledUp = scroller.scrollTop < lastScrollTopRef.current - 2
      if (!loadingOlder) {
        if (remaining <= 48) {
          stickToBottomRef.current = true
        } else if (scrolledUp) {
          stickToBottomRef.current = false
        }
      }
      lastScrollTopRef.current = scroller.scrollTop
    }
    const observer = new ResizeObserver(stickToBottom)
    observer.observe(content)
    scroller.addEventListener('scroll', onScroll, { passive: true })
    stickToBottom()
    return () => {
      observer.disconnect()
      scroller.removeEventListener('scroll', onScroll)
    }
  }, [activeConversation?.id])

  useEffect(() => {
    const scroller = messageScrollRef.current
    if (scroller && stickToBottomRef.current) {
      scroller.scrollTop = scroller.scrollHeight
      lastScrollTopRef.current = scroller.scrollTop
    }
  }, [
    lastMessageId,
    messages.length,
    isStreaming,
    streamingText,
    activeTools.length,
    liveReply?.runId,
    liveReply?.phase,
    liveReply?.text,
    liveReply?.tools.length,
    liveReply?.error,
  ])

  // A switched-away draft keeps completed attachments, not work still reading/uploading.
  useLayoutEffect(() => {
    const previousId = activeConvIdRef.current
    activeConvIdRef.current = activeConvId
    if (!previousId || previousId === activeConvId) return
    const previousImages = imagesRef.current[previousId] ?? EMPTY_IMAGES
    revokePreviewImages(previousImages.filter((image) => image.uploading))
    const next = {
      ...imagesRef.current,
      [previousId]: previousImages.filter((image) => !image.uploading),
    }
    imagesRef.current = next
    setImagesByConv(next)
  }, [activeConvId])

  // Release every preview URL and invalidate the detail request when the page goes away.
  useEffect(
    () => () => {
      detailRequestRef.current += 1
      revokePreviewImages(
        Object.values(imagesRef.current).flatMap((list) => list)
      )
      revokePreviewImages(
        Object.values(inflightDraftsRef.current).flatMap(
          (snapshot) => snapshot.images
        )
      )
      imagesRef.current = {}
      inflightDraftsRef.current = {}
    },
    []
  )

  // Dismiss the custom context menu on outside click, scroll or Escape
  useEffect(() => {
    if (!contextMenu) return
    const close = () => setContextMenu(null)
    const onKeyDown = (e: globalThis.KeyboardEvent) => {
      if (e.key === 'Escape') setContextMenu(null)
    }
    window.addEventListener('mousedown', close)
    window.addEventListener('scroll', close, true)
    window.addEventListener('resize', close)
    window.addEventListener('keydown', onKeyDown)
    return () => {
      window.removeEventListener('mousedown', close)
      window.removeEventListener('scroll', close, true)
      window.removeEventListener('resize', close)
      window.removeEventListener('keydown', onKeyDown)
    }
  }, [contextMenu])

  const loadConversationDetail = async (convId: string) => {
    const seq = ++detailRequestRef.current
    setDetailLoading(true)
    setDetailError(null)
    try {
      const data = await api.getConversationDetail(convId)
      if (detailRequestRef.current !== seq) return
      setDetailData(data)
    } catch (err) {
      if (detailRequestRef.current !== seq) return
      setDetailError(
        err instanceof Error ? err.message : '加载对话详情失败'
      )
    } finally {
      if (detailRequestRef.current === seq) setDetailLoading(false)
    }
  }

  const handleOpenDetail = (convId: string) => {
    setDetailConvId(convId)
    setDetailData(null)
    void loadConversationDetail(convId)
  }

  const handleCloseDetail = () => {
    // A response that lands after closing must not reopen the dialog's content.
    detailRequestRef.current += 1
    setDetailConvId(null)
    setDetailData(null)
    setDetailError(null)
    setDetailLoading(false)
  }

  const handleToggleSelectionMode = () => {
    if (selectionMode) setSelectedIds([])
    setSelectionMode(!selectionMode)
  }

  const handleToggleItemSelect = (id: string) => {
    setSelectedIds((prev) =>
      prev.includes(id) ? prev.filter((item) => item !== id) : [...prev, id]
    )
  }

  const handleToggleSelectAllFiltered = () => {
    if (allFilteredSelected) {
      const filteredSet = new Set(filteredIds)
      setSelectedIds((prev) => prev.filter((id) => !filteredSet.has(id)))
    } else {
      setSelectedIds((prev) => Array.from(new Set([...prev, ...filteredIds])))
    }
  }

  const openDeleteDialog = (ids: string[]) => {
    if (ids.length === 0) return
    setDeleteRelatedMemory(false) // Default to false per requirement
    setDeleteTargetIds(ids)
  }

  /**
   * Releases the composer state of deleted conversations: preview URLs are revoked once
   * and the pending send snapshot is dropped so a late reply cannot restore it.
   */
  const pruneDeletedConversations = (ids: readonly string[]) => {
    for (const id of ids) {
      deletedConvIdsRef.current.add(id)
      const snapshot = inflightDraftsRef.current[id]
      if (snapshot) {
        revokePreviewImages(snapshot.images)
        delete inflightDraftsRef.current[id]
      }
    }
    const released = ids.flatMap((id) => imagesRef.current[id] ?? [])
    revokePreviewImages(released)
    commitImages(omitKeys(imagesRef.current, ids))
    setDraftsByConv((prev) => omitKeys(prev, ids))
    setQuotesByConv((prev) => omitKeys(prev, ids))
  }

  const handleConfirmDelete = async () => {
    if (!deleteTargetIds || deleteTargetIds.length === 0 || isDeleting) return
    setIsDeleting(true)
    try {
      const res = await onDeleteConversations(
        deleteTargetIds,
        deleteRelatedMemory
      )
      const memParts: string[] = []
      if (res.deletedPeople > 0) memParts.push(`${res.deletedPeople} 位人物`)
      if (res.deletedLore > 0) memParts.push(`${res.deletedLore} 条群梗`)
      if (res.deletedEpisodes > 0) memParts.push(`${res.deletedEpisodes} 条话题`)

      const suffix =
        deleteRelatedMemory && memParts.length > 0
          ? `，并清理 ${memParts.join('、')}`
          : ''
      toast.success(`已删除 ${res.deletedConversations} 个对话${suffix}`)

      const deletedSet = new Set(deleteTargetIds)
      pruneDeletedConversations(deleteTargetIds)
      setContextMenu(null)
      setSelectedIds((prev) => prev.filter((id) => !deletedSet.has(id)))
      if (selectionMode && deleteTargetIds.length >= validSelectedIds.length) {
        setSelectionMode(false)
      }
      if (detailConvId && deletedSet.has(detailConvId)) {
        handleCloseDetail()
      }
      setDeleteTargetIds(null)
    } catch (err) {
      toast.error(err instanceof Error ? err.message : '删除对话失败')
    } finally {
      setIsDeleting(false)
    }
  }

  const handleCreate = async () => {
    try {
      setChannelFilter('all')
      setSelectionMode(false)
      setSelectedIds([])
      await onCreateWebConversation()
      setConversationSheetOpen(false)
      toast.success('已新建网页对话')
    } catch (err) {
      toast.error(err instanceof Error ? err.message : '新建对话失败')
    }
  }

  const uploadPendingImage = async (
    convId: string,
    file: File,
    pendingId: string
  ) => {
    const isPending = () =>
      imagesRef.current[convId]?.some((item) => item.id === pendingId) ?? false
    try {
      const uploadedAt = Date.now()
      const attachment = await uploadDraftFile(file, isPending)
      if (!attachment) return
      const current = imagesRef.current[convId]
      if (!current || !current.some((item) => item.id === pendingId)) {
        // The draft that asked for this upload is gone; its preview was already revoked.
        return
      }
      commitImages({
        ...imagesRef.current,
        [convId]: current.map((item) =>
          item.id === pendingId
            ? { ...item, uploading: false, attachment, uploadedAt }
            : item
        ),
      })
    } catch (err) {
      if (!isPending()) return
      dropPendingImage(convId, pendingId)
      toast.error(err instanceof Error ? err.message : '图片上传失败')
    }
  }

  const addImageFiles = (files: File[]) => {
    const convId = activeConvId
    if (!convId) return
    const images = files.filter((file) => ACCEPTED_IMAGE_TYPES.includes(file.type))
    if (images.length === 0) {
      if (files.length > 0) toast.error('仅支持 PNG、JPEG、WebP、GIF 图片')
      return
    }
    const slots = MAX_PENDING_IMAGES - (imagesRef.current[convId] ?? []).length
    if (slots <= 0) {
      toast.error(`一条消息最多附带 ${MAX_PENDING_IMAGES} 张图片`)
      return
    }
    if (images.length > slots) {
      toast.error(`一条消息最多附带 ${MAX_PENDING_IMAGES} 张图片，多余的已忽略`)
    }
    const accepted = images.slice(0, slots)
    // Keep each file paired with its pending entry so a later index shift cannot
    // upload the wrong file.
    const uploads = accepted.map((file, idx) => {
      const entry: PendingImage = {
        id: `pending-${Date.now()}-${idx}-${Math.random().toString(36).slice(2, 8)}`,
        name: file.name || '粘贴的图片',
        file,
        previewUrl: URL.createObjectURL(file),
        uploading: true,
      }
      return { file, entry }
    })
    commitImages({
      ...imagesRef.current,
      [convId]: [
        ...(imagesRef.current[convId] ?? []),
        ...uploads.map((item) => item.entry),
      ],
    })
    for (const item of uploads) {
      void uploadPendingImage(convId, item.file, item.entry.id)
    }
  }

  const removePendingImage = (id: string) => {
    dropPendingImage(activeConvId, id)
  }

  const handleDragOver = (e: DragEvent<HTMLDivElement>) => {
    if (!e.dataTransfer.types.includes('Files')) return
    e.preventDefault()
    setIsDragOver(true)
  }

  const handleDragLeave = (e: DragEvent<HTMLDivElement>) => {
    if (e.currentTarget.contains(e.relatedTarget as Node | null)) return
    setIsDragOver(false)
  }

  const handleDrop = (e: DragEvent<HTMLDivElement>) => {
    if (!e.dataTransfer.types.includes('Files')) return
    e.preventDefault()
    setIsDragOver(false)
    addImageFiles(Array.from(e.dataTransfer.files))
  }

  const refreshing = refreshingFor === activeConvId && !!activeConvId
  const isUploadingImages = refreshing || pendingImages.some((item) => item.uploading)

  /**
   * Sends the active conversation's draft. The composer is cleared at once so typing can
   * continue; the snapshot comes back untouched when the server never confirmed the user
   * message, and is released as soon as the message is persisted.
   */
  const handleSend = async () => {
    const conversation = activeConversation
    if (!conversation) return
    const convId = conversation.id
    const content = draft.trim()
    const original = imagesRef.current[convId] ?? EMPTY_IMAGES
    if ((!content && !original.length) || isStreaming || isUploadingImages) return
    let readyImages = original
    const now = Date.now()
    const stale = (image: PendingImage) => !image.attachment || !image.uploadedAt ||
      now < image.uploadedAt || now - image.uploadedAt >= REFRESH_UPLOAD_MS
    if (original.some(stale)) {
      // A switch, removal or unmount invalidates this exact draft. Refresh only the files,
      // never automatically replay a message whose delivery might already have started.
      const current = () => imagesRef.current[convId] === original && activeConvIdRef.current === convId
      setRefreshingFor(convId)
      try {
        readyImages = await Promise.all(original.map(async (image) => {
          if (!stale(image)) return image
          const attachment = await uploadDraftFile(image.file, current)
          return { ...image, attachment, uploadedAt: now }
        }))
        if (!current()) return
      } catch (err) {
        if (current()) toast.error(err instanceof Error ? err.message : '图片重新上传失败，请重试')
        return
      } finally {
        setRefreshingFor((id) => id === convId ? '' : id)
      }
    }
    const readyAttachments = readyImages.map((item) => item.attachment)
      .filter((att): att is AttachmentDto => !!att)
    if (readyAttachments.length !== readyImages.length) return
    const replyToMessageId = quoteTarget?.id ?? null
    const snapshot: DraftSnapshot = {
      text: draft,
      mentions: draftMentions,
      images: readyImages,
      quote: quoteTarget,
    }
    // The previous POST may be finished while its history read is still pending.
    const superseded = inflightDraftsRef.current[convId]
    if (superseded) revokePreviewImages(superseded.images)
    inflightDraftsRef.current[convId] = snapshot

    setDraftsByConv((prev) => ({ ...prev, [convId]: { text: '', mentions: [] } }))
    commitImages({ ...imagesRef.current, [convId]: [] })
    setQuotesByConv((prev) => ({ ...prev, [convId]: null }))
    if (convId === activeConvIdRef.current) composerRef.current?.setValue('', [])

    const result = await onSendMessage(
      convId,
      content,
      readyAttachments,
      replyToMessageId,
      draftMentions
    )

    if (inflightDraftsRef.current[convId] !== snapshot) {
      // The conversation was deleted while sending: its snapshot was already released.
      return
    }
    delete inflightDraftsRef.current[convId]

    if (
      deletedConvIdsRef.current.has(convId) ||
      !shouldRestoreDraft(result.outcome, result.userMessagePersisted)
    ) {
      revokePreviewImages(snapshot.images)
      return
    }

    setDraftsByConv((prev) => ({
      ...prev,
      [convId]: { text: snapshot.text, mentions: snapshot.mentions },
    }))
    commitImages({ ...imagesRef.current, [convId]: snapshot.images })
    setQuotesByConv((prev) => ({ ...prev, [convId]: snapshot.quote }))
    if (convId === activeConvIdRef.current) {
      composerRef.current?.setValue(snapshot.text, snapshot.mentions)
      composerRef.current?.focus()
    }
  }

  const openContextMenu = useCallback(
    (
      e: ReactMouseEvent,
      type: ContextMenuState['type'],
      message: ChatMessageDto
    ) => {
      e.preventDefault()
      e.stopPropagation()
      setContextMenu({
        type,
        x: Math.max(8, Math.min(e.clientX, window.innerWidth - 190)),
        y: Math.max(8, Math.min(e.clientY, window.innerHeight - 120)),
        message,
      })
    },
    []
  )

  const handleMentionFromMenu = (message: ChatMessageDto) => {
    setContextMenu(null)
    const plan = planMention(message, {
      isPlatformChat,
      channel: activeConversation?.channel ?? null,
      participants: mentionParticipants,
    })
    if (plan.kind === 'skip') {
      toast.error(plan.reason)
      return
    }
    composerRef.current?.insertMention(plan.label, plan.handle ?? undefined)
  }

  const handleGotoPersonFromMenu = (message: ChatMessageDto) => {
    setContextMenu(null)
    const lookup = findPersonForSender(people, {
      name: message.senderName,
      handle: message.senderHandle,
      channel: activeConversation?.channel ?? null,
    })
    if (lookup.kind === 'matched') {
      onOpenPersonProfile?.(lookup.person.id)
      return
    }
    if (lookup.kind === 'ambiguous') {
      toast.error(
        `同名人物，无法确定「${message.senderName}」的档案（${lookup.candidates.length} 位同名），请到人物档案中确认`
      )
      return
    }
    toast.error(`未找到「${message.senderName}」的人物档案`)
  }

  const handleQuoteFromMenu = (message: ChatMessageDto) => {
    setContextMenu(null)
    const convId = activeConvId
    setQuotesByConv((prev) => ({ ...prev, [convId]: message }))
    composerRef.current?.focus()
  }

  const handleDraftChange = (text: string, mentions: ComposerMention[]) => {
    const convId = activeConvId
    setDraftsByConv((prev) => ({ ...prev, [convId]: { text, mentions } }))
  }

  const handleSelectConversation = (id: string) => {
    setConversationSheetOpen(false)
    if (id === activeConvId) return
    historyRequestRef.current?.abort()
    setContextMenu(null)
    onSelectConversation(id)
  }

  const deleteDialogTitle = useMemo(() => {
    if (!deleteTargetIds || deleteTargetIds.length === 0) return '删除对话'
    if (deleteTargetIds.length === 1) {
      const target = conversations.find((c) => c.id === deleteTargetIds[0])
      return target ? `删除对话「${target.title}」` : '删除对话'
    }
    return `删除选中的 ${deleteTargetIds.length} 个对话`
  }, [deleteTargetIds, conversations])

  const detailConvFallback = detailConvId
    ? conversations.find((c) => c.id === detailConvId) ?? null
    : null

  const conversationPane = (
      <div className="flex min-h-0 flex-1 flex-col">
        <div className="flex h-14 shrink-0 items-center justify-between px-4">
          <h1 className="text-sm font-medium tracking-tight text-foreground">
            对话
          </h1>
          <div className="flex items-center gap-0.5">
            <Button
              variant={selectionMode ? 'secondary' : 'ghost'}
              size="icon-sm"
              onClick={handleToggleSelectionMode}
              aria-label={selectionMode ? '退出批量选择' : '批量选择对话'}
              title={selectionMode ? '退出批量选择' : '批量选择'}
            >
              <ListChecks />
            </Button>
            <Button
              variant="ghost"
              size="icon-sm"
              onClick={handleCreate}
              aria-label="新建网页对话"
              title="新建网页对话"
            >
              <SquarePen />
            </Button>
          </div>
        </div>

        <div className="flex flex-col gap-2.5 px-3 pb-3">
          <div className="relative">
            <Search className="pointer-events-none absolute top-1/2 left-2.5 size-3.5 -translate-y-1/2 text-muted-foreground" />
            <Input
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              placeholder="搜索会话..."
              className="h-8 bg-background pl-8 text-xs"
            />
          </div>

          <div className="flex items-center gap-1">
            {CHANNEL_FILTERS.map((item) => {
              const active = channelFilter === item.value
              return (
                <button
                  key={item.value}
                  type="button"
                  onClick={() => setChannelFilter(item.value)}
                  className={cn(
                    'rounded-md px-2 py-1 text-[11px] transition-colors',
                    active
                      ? 'bg-accent font-medium text-foreground'
                      : 'text-muted-foreground hover:bg-accent/60 hover:text-foreground'
                  )}
                >
                  {item.label}
                </button>
              )
            })}
          </div>
        </div>

        {selectionMode && (
          <div className="flex items-center justify-between gap-2 border-t border-border bg-muted/40 px-3 py-2">
            <label className="flex cursor-pointer items-center gap-2 text-xs text-muted-foreground select-none">
              <Checkbox
                checked={allFilteredSelected}
                onCheckedChange={handleToggleSelectAllFiltered}
                disabled={filteredIds.length === 0}
                aria-label="全选当前列表"
              />
              <span>
                {validSelectedIds.length > 0
                  ? `已选 ${validSelectedIds.length} 项`
                  : '全选'}
              </span>
            </label>
            <div className="flex items-center gap-1">
              <Button
                variant="destructive"
                size="sm"
                className="h-7 px-2.5 text-xs"
                disabled={validSelectedIds.length === 0}
                onClick={() => openDeleteDialog(validSelectedIds)}
              >
                <Trash className="mr-1 size-3" />
                删除
              </Button>
              <Button
                variant="ghost"
                size="sm"
                className="h-7 px-2 text-xs"
                onClick={handleToggleSelectionMode}
              >
                取消
              </Button>
            </div>
          </div>
        )}

        <Separator />

        <div className="flex-1 overflow-y-auto p-2">
          {filteredConversations.length === 0 ? (
            <div className="px-3 py-8 text-center text-xs text-muted-foreground">
              没有匹配的会话
            </div>
          ) : (
            <div className="flex flex-col gap-0.5">
              {filteredConversations.map((conv) => {
                const selected = conv.id === activeConversation?.id
                const checked = validSelectedIds.includes(conv.id)
                return (
                  <div
                    key={conv.id}
                    role="button"
                    tabIndex={0}
                    onClick={() => {
                      if (selectionMode) {
                        handleToggleItemSelect(conv.id)
                      } else {
                        handleSelectConversation(conv.id)
                      }
                    }}
                    onKeyDown={(e) => {
                      if (e.key === 'Enter' || e.key === ' ') {
                        e.preventDefault()
                        if (selectionMode) {
                          handleToggleItemSelect(conv.id)
                        } else {
                          handleSelectConversation(conv.id)
                        }
                      }
                    }}
                    className={cn(
                      'group flex w-full cursor-pointer items-start gap-2 rounded-lg px-2.5 py-2.5 text-left transition-colors outline-none focus-visible:ring-2 focus-visible:ring-ring',
                      selectionMode && checked
                        ? 'bg-card text-foreground ring-1 ring-border'
                        : !selectionMode && selected
                          ? 'bg-card text-foreground ring-1 ring-border'
                          : 'text-muted-foreground hover:bg-accent/60 hover:text-foreground'
                    )}
                  >
                    {selectionMode && (
                      <div
                        className="pt-0.5"
                        onClick={(e) => e.stopPropagation()}
                      >
                        <Checkbox
                          checked={checked}
                          onCheckedChange={() => handleToggleItemSelect(conv.id)}
                          aria-label={`选择对话 ${conv.title}`}
                        />
                      </div>
                    )}

                    <div className="flex min-w-0 flex-1 flex-col gap-1">
                      <div className="flex items-center justify-between gap-2">
                        <div className="flex min-w-0 items-center gap-1.5">
                          <span className="truncate text-[13px] font-medium text-foreground">
                            {conv.title}
                          </span>
                          <ChannelTag
                            channel={conv.channel}
                            className="shrink-0"
                          />
                        </div>
                        <span className="shrink-0 font-mono text-[11px] tabular-nums text-muted-foreground">
                          {conv.updatedAt}
                        </span>
                      </div>

                      <div className="flex items-center justify-between gap-1.5">
                        <p className="min-w-0 flex-1 truncate text-xs text-muted-foreground">
                          {conv.lastMessagePreview || '暂无消息'}
                        </p>
                        <div className="flex shrink-0 items-center gap-0.5">
                          {!selectionMode && (
                            <>
                              <button
                                type="button"
                                onClick={(e) => {
                                  e.stopPropagation()
                                  handleOpenDetail(conv.id)
                                }}
                                aria-label={`查看「${conv.title}」详情`}
                                title="会话详情"
                                className="inline-flex size-6 items-center justify-center rounded-md text-muted-foreground/75 transition-colors hover:bg-muted hover:text-foreground"
                              >
                                <Info className="size-3.5" />
                              </button>
                              <button
                                type="button"
                                onClick={(e) => {
                                  e.stopPropagation()
                                  openDeleteDialog([conv.id])
                                }}
                                aria-label={`删除「${conv.title}」`}
                                title="删除对话"
                                className="inline-flex size-6 items-center justify-center rounded-md text-muted-foreground/60 transition-colors hover:bg-destructive/10 hover:text-destructive group-hover:text-muted-foreground"
                              >
                                <Trash className="size-3.5" />
                              </button>
                            </>
                          )}
                        </div>
                      </div>
                    </div>
                  </div>
                )
              })}
            </div>
          )}
        </div>
      </div>
  )

  return (
    <div className="flex h-full min-h-0 overflow-hidden bg-background">
      <section
        aria-label="会话列表"
        className="flex w-[296px] shrink-0 flex-col border-r border-border bg-sidebar/40 max-lg:w-[252px] max-sm:hidden"
      >
        {conversationPane}
      </section>

      <section className="flex min-w-0 flex-1 flex-col bg-background">
        <header className="flex h-14 shrink-0 items-center justify-between gap-2 border-b border-border px-3 sm:px-6">
          <div className="flex min-w-0 items-center gap-2.5">
            <Sheet open={conversationSheetOpen} onOpenChange={setConversationSheetOpen}>
              <SheetTrigger asChild>
                <Button variant="ghost" size="icon-sm" aria-label="打开会话列表" className="sm:hidden">
                  <Menu />
                </Button>
              </SheetTrigger>
              <SheetContent side="left" className="gap-0 pt-8" aria-describedby={undefined}>
                <SheetTitle className="sr-only">会话列表</SheetTitle>
                {conversationPane}
              </SheetContent>
            </Sheet>
            <h2 className="truncate text-sm font-medium text-foreground">
              {activeConversation?.title ?? '对话'}
            </h2>
            {activeConversation && <ChannelTag channel={activeConversation.channel} />}
          </div>

          <div className="flex shrink-0 items-center gap-1">
            {activeConversation && (
              <>
                <Button
                  variant="ghost"
                  size="icon-sm"
                  onClick={() => handleOpenDetail(activeConversation.id)}
                  aria-label="查看会话详情"
                  title="会话详情"
                >
                  <Info />
                </Button>
                <Button
                  variant="ghost"
                  size="icon-sm"
                  onClick={() => openDeleteDialog([activeConversation.id])}
                  aria-label="删除当前对话"
                  title="删除对话"
                  className="text-muted-foreground hover:text-destructive"
                >
                  <Trash />
                </Button>
              </>
            )}
            <Button variant="outline" size="sm" onClick={handleCreate} className="sm:hidden">
              新建
            </Button>
          </div>
        </header>

        {activeConversation ? (
          <>
            {/* Message stream */}
            <div ref={messageScrollRef} data-testid="message-scroll" className="min-h-0 flex-1 overflow-y-auto">
              {hasOlderMessages && (
                <div className="flex justify-center pt-4">
                  <Button
                    variant="outline"
                    size="sm"
                    disabled={historyLoadingFor === activeConvId}
                    onClick={() => void handleLoadOlderMessages()}
                  >
                    {historyLoadingFor === activeConvId ? '正在加载…' : '加载更早消息'}
                  </Button>
                </div>
              )}
              <MessageList
                conversation={activeConversation}
                messages={messages}
                streamingText={streamingText}
                activeTools={activeTools}
                isStreaming={isStreaming}
                liveReply={liveReply}
                onDismissLiveReply={onDismissLiveReply}
                botName={botName}
                endRef={endRef}
                contentRef={messageContentRef}
                onContextMenu={openContextMenu}
                onOpenMemoryTab={onOpenMemoryTab}
              />
            </div>

            {/* Composer */}
            <div className="shrink-0 border-t border-border bg-background px-6 py-4">
              <div className="mx-auto flex max-w-3xl flex-col gap-2">
                {!hasChatModel && !isPlatformChat && (
                  <div className="flex items-center justify-between gap-3 rounded-lg border border-border-subtle bg-card px-3.5 py-2 text-xs text-muted-foreground">
                    <span>尚未指派主聊天模型，配置后即可开始真实对话。</span>
                    {onGoConnections && (
                      <button
                        type="button"
                        onClick={onGoConnections}
                        className="shrink-0 font-medium text-foreground hover:underline"
                      >
                        前往连接配置
                      </button>
                    )}
                  </div>
                )}

                <div
                  className={cn(
                    'flex flex-col gap-2 rounded-xl border bg-card p-2 transition-colors focus-within:border-ring',
                    isDragOver ? 'border-ring bg-accent/40' : 'border-border'
                  )}
                  onDragOver={handleDragOver}
                  onDragLeave={handleDragLeave}
                  onDrop={handleDrop}
                >
                  {isStreaming && isPlatformChat && (
                    <div className="mx-1 mt-1 flex items-center gap-1.5 text-[11px] text-muted-foreground">
                      <LoaderCircle className="size-3 animate-spin" />
                      <span>正在发送到外部平台，可点击停止</span>
                    </div>
                  )}
                  {quoteTarget && (
                    <div className="mx-1 mt-1 flex items-center gap-2 rounded-md border border-border-subtle bg-muted/50 px-2.5 py-1.5 text-xs text-muted-foreground">
                      <span className="h-3.5 w-0.5 shrink-0 rounded-full bg-primary/70" />
                      <span className="min-w-0 flex-1 truncate">
                        <span className="font-medium text-foreground">
                          引用 {quoteTarget.senderName}：
                        </span>
                        {messageSnippet(quoteTarget)}
                      </span>
                      <button
                        type="button"
                        onClick={() =>
                          setQuotesByConv((prev) => ({ ...prev, [activeConvId]: null }))
                        }
                        aria-label="取消引用"
                        className="shrink-0 rounded p-0.5 transition-colors hover:bg-muted hover:text-foreground"
                      >
                        <X className="size-3" />
                      </button>
                    </div>
                  )}
                  {pendingImages.length > 0 && (
                    <div className="flex flex-wrap gap-2 px-1 pt-1">
                      {pendingImages.map((item) => (
                        <div
                          key={item.id}
                          className="relative size-16 overflow-hidden rounded-lg border border-border-subtle bg-background"
                        >
                          <img
                            src={item.previewUrl}
                            alt={item.name}
                            className="size-full object-cover"
                          />
                          {(item.uploading || refreshing) && (
                            <div className="absolute inset-0 flex items-center justify-center bg-black/40">
                              <LoaderCircle className="size-4 animate-spin text-white" />
                            </div>
                          )}
                          <button
                            type="button"
                            onClick={() => removePendingImage(item.id)}
                            aria-label="移除图片"
                            className="absolute top-0.5 right-0.5 flex size-5 items-center justify-center rounded-full bg-black/60 text-white transition-colors hover:bg-black/80"
                          >
                            <X className="size-3" />
                          </button>
                        </div>
                      ))}
                    </div>
                  )}
                  <div className="flex items-end gap-1.5">
                    <input
                      ref={fileInputRef}
                      type="file"
                      accept={ACCEPTED_IMAGE_TYPES.join(',')}
                      multiple
                      className="hidden"
                      onChange={(e) => {
                        const files = Array.from(e.target.files ?? [])
                        e.target.value = ''
                        addImageFiles(files)
                      }}
                    />
                    <Button
                      type="button"
                      variant="ghost"
                      size="icon"
                      onClick={() => fileInputRef.current?.click()}
                      disabled={isStreaming || refreshing}
                      aria-label="添加图片"
                      title="添加图片（也可直接粘贴或拖入图片）"
                      className="shrink-0"
                    >
                      <ImagePlus />
                    </Button>
                    <RichComposer
                      key={activeConvId}
                      ref={composerRef}
                      disabled={isStreaming || refreshing}
                      ariaLabel="消息输入框"
                      initialText={draft}
                      initialMentions={draftMentions}
                      onChange={handleDraftChange}
                      onEnter={() => void handleSend()}
                      onPasteImages={addImageFiles}
                      placeholder={
                        pendingImages.length > 0 && !draft
                          ? '给图片配句话（可选）…'
                          : isPlatformChat
                            ? `以 ${botName} 身份发送到「${activeConversation.title}」（${activeConversation.channel === 'qq' ? 'QQ' : 'Telegram'}）…`
                            : `发消息给 ${botName}…（Enter 发送，Shift+Enter 换行，可粘贴图片）`
                      }
                    />
                    {isStreaming ? (
                      <Button
                        type="button"
                        variant="outline"
                        size="icon"
                        onClick={() => onCancelStream?.()}
                        aria-label="停止生成"
                        title="停止接收回复"
                        className="shrink-0"
                      >
                        <span className="size-2.5 rounded-[2px] bg-current" />
                      </Button>
                    ) : (
                      <Button
                        type="button"
                        size="icon"
                        onClick={() => void handleSend()}
                        disabled={
                          isUploadingImages ||
                          (!draft.trim() && pendingImages.length === 0)
                        }
                        aria-label="发送消息"
                        className="shrink-0"
                      >
                        <ArrowUp />
                      </Button>
                    )}
                  </div>
                </div>
              </div>
            </div>
          </>
        ) : (
          <Empty className="m-auto border-none">
            <EmptyHeader>
              <EmptyTitle>选择一个会话</EmptyTitle>
              <EmptyDescription>
                从左侧切换私聊或群聊，或直接新建网页对话。
              </EmptyDescription>
            </EmptyHeader>
          </Empty>
        )}
      </section>

      {/* Delete conversation confirmation dialog */}
      <Dialog
        open={deleteTargetIds !== null}
        onOpenChange={(open) => {
          if (!open && !isDeleting) {
            setDeleteTargetIds(null)
          }
        }}
      >
        <DialogContent className="sm:max-w-md">
          <DialogHeader>
            <DialogTitle>{deleteDialogTitle}</DialogTitle>
            <DialogDescription>
              删除后将移除所选对话及全部聊天记录（同时移除该对话绑定的群聊策略与定时任务），操作无法撤销。
            </DialogDescription>
          </DialogHeader>

          <label
            htmlFor="delete-related-memory"
            className="flex cursor-pointer items-start gap-3 rounded-lg border border-border-subtle bg-muted/40 p-3 transition-colors hover:bg-muted/60"
          >
            <Checkbox
              id="delete-related-memory"
              checked={deleteRelatedMemory}
              onCheckedChange={(checked) =>
                setDeleteRelatedMemory(checked === true)
              }
              disabled={isDeleting}
              className="mt-0.5"
            />
            <div className="flex flex-col gap-1">
              <Label
                htmlFor="delete-related-memory"
                className="cursor-pointer text-xs font-medium text-foreground"
              >
                同时删除对话关联的人物、群梗与话题等数据
              </Label>
              <p className="text-[11px] leading-relaxed text-muted-foreground">
                默认保留记忆。勾选后只清理能确认仅属于所选对话的记忆。仅同名、被提及或归属不明确的人物不会被删除。
              </p>
            </div>
          </label>

          <DialogFooter>
            <Button
              variant="outline"
              onClick={() => setDeleteTargetIds(null)}
              disabled={isDeleting}
            >
              取消
            </Button>
            <Button
              variant="destructive"
              onClick={() => void handleConfirmDelete()}
              disabled={isDeleting}
            >
              {isDeleting && <LoaderCircle className="mr-1.5 size-3.5 animate-spin" />}
              确认删除
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      {/* Conversation detail dialog */}
      <Dialog
        open={detailConvId !== null}
        onOpenChange={(open) => {
          if (!open) handleCloseDetail()
        }}
      >
        <DialogContent className="sm:max-w-md">
          <DialogHeader>
            <div className="flex flex-wrap items-center gap-2 pr-6">
              <DialogTitle className="truncate">
                {detailData?.title ?? detailConvFallback?.title ?? '会话详情'}
              </DialogTitle>
              {(detailData?.channel ?? detailConvFallback?.channel) && (
                <ChannelTag
                  channel={
                    detailData?.channel ?? detailConvFallback!.channel
                  }
                />
              )}
              {detailData && (
                <Badge
                  variant="secondary"
                  className="h-5 rounded px-1.5 text-[10px] font-normal"
                >
                  {detailData.isGroup ? '群聊' : '私聊'}
                </Badge>
              )}
            </div>
            <DialogDescription>
              展示从所属渠道获取的会话信息与本地记录概览。
            </DialogDescription>
          </DialogHeader>

          {detailLoading ? (
            <div className="flex items-center justify-center gap-2 py-8 text-xs text-muted-foreground">
              <LoaderCircle className="size-4 animate-spin" />
              <span>正在从渠道读取会话信息…</span>
            </div>
          ) : detailError ? (
            <div className="rounded-lg border border-destructive/30 bg-destructive/5 px-3.5 py-3 text-xs text-destructive">
              {detailError}
            </div>
          ) : detailData ? (
            <div className="flex flex-col gap-4 text-xs">
              {/* Channel info section */}
              <div className="flex flex-col gap-2">
                <div className="flex items-center justify-between">
                  <span className="font-medium text-muted-foreground">
                    渠道信息 · {detailData.channelName}
                  </span>
                  <span
                    className={cn(
                      'text-[11px]',
                      detailData.channelStatus === 'connected'
                        ? 'text-status-ok'
                        : 'text-muted-foreground'
                    )}
                  >
                    {detailData.channelStatus === 'connected'
                      ? '渠道在线'
                      : '渠道离线'}
                  </span>
                </div>

                {detailData.channelFields.length > 0 ? (
                  <dl className="divide-y divide-border-subtle rounded-lg border border-border-subtle bg-card">
                    {detailData.channelFields.map((field, idx) => (
                      <div
                        key={`${field.label}-${idx}`}
                        className="flex items-start justify-between gap-4 px-3 py-2"
                      >
                        <dt className="shrink-0 text-muted-foreground">
                          {field.label}
                        </dt>
                        <dd className="min-w-0 text-right font-mono text-[11px] break-all text-foreground">
                          {field.value}
                        </dd>
                      </div>
                    ))}
                  </dl>
                ) : (
                  <div className="rounded-lg border border-border-subtle bg-muted/30 px-3 py-2.5 text-muted-foreground">
                    暂无额外的渠道字段信息
                  </div>
                )}

                {detailData.channelNote && (
                  <p className="rounded-md border border-border-subtle bg-muted/40 px-2.5 py-2 text-[11px] leading-relaxed text-muted-foreground">
                    {detailData.channelNote}
                  </p>
                )}
              </div>

              {/* Local overview section */}
              <div className="flex flex-col gap-2">
                <span className="font-medium text-muted-foreground">
                  本地记录概览
                </span>
                <div className="grid grid-cols-2 gap-2">
                  <div className="rounded-lg border border-border-subtle bg-card px-3 py-2">
                    <div className="text-[11px] text-muted-foreground">
                      消息总数
                    </div>
                    <div className="mt-0.5 font-mono text-sm font-medium tabular-nums text-foreground">
                      {detailData.messageCount}
                    </div>
                  </div>
                  <div className="rounded-lg border border-border-subtle bg-card px-3 py-2">
                    <div className="text-[11px] text-muted-foreground">
                      关联记忆（可随删清理）
                    </div>
                    <div className="mt-0.5 text-[11px] text-foreground">
                      人物 {detailData.relatedPeopleCount} · 群梗{' '}
                      {detailData.relatedLoreCount} · 话题{' '}
                      {detailData.relatedEpisodesCount}
                    </div>
                  </div>
                  <div className="rounded-lg border border-border-subtle bg-card px-3 py-2">
                    <div className="text-[11px] text-muted-foreground">
                      创建时间
                    </div>
                    <div className="mt-0.5 font-mono text-[11px] tabular-nums text-foreground">
                      {detailData.createdAt}
                    </div>
                  </div>
                  <div className="rounded-lg border border-border-subtle bg-card px-3 py-2">
                    <div className="text-[11px] text-muted-foreground">
                      最近活跃
                    </div>
                    <div className="mt-0.5 font-mono text-[11px] tabular-nums text-foreground">
                      {detailData.updatedAt}
                    </div>
                  </div>
                </div>

                {detailData.participants.length > 0 && (
                  <div className="flex flex-col gap-1.5 rounded-lg border border-border-subtle bg-card px-3 py-2">
                    <span className="text-[11px] text-muted-foreground">
                      近期参与者（{detailData.participants.length}）
                    </span>
                    <div className="flex flex-wrap gap-1.5">
                      {detailData.participants.map((name) => (
                        <Badge
                          key={name}
                          variant="secondary"
                          className="h-5 rounded px-1.5 text-[11px] font-normal"
                        >
                          {name}
                        </Badge>
                      ))}
                    </div>
                  </div>
                )}
              </div>
            </div>
          ) : null}

          <DialogFooter>
            {detailConvId && (
              <Button
                variant="outline"
                size="sm"
                onClick={() => void loadConversationDetail(detailConvId)}
                disabled={detailLoading}
              >
                <RotateCw
                  className={cn('mr-1.5 size-3.5', detailLoading && 'animate-spin')}
                />
                刷新渠道信息
              </Button>
            )}
            <Button size="sm" onClick={handleCloseDetail}>
              关闭
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      {/* Right-click context menu for avatars (group mentions / person profile) and messages (quote) */}
      {contextMenu && (
        <div
          role="menu"
          className="fixed z-50 min-w-44 overflow-hidden rounded-lg bg-popover p-1 text-popover-foreground shadow-md ring-1 ring-foreground/10"
          style={{ left: contextMenu.x, top: contextMenu.y }}
          onMouseDown={(e) => e.stopPropagation()}
          onContextMenu={(e) => e.preventDefault()}
        >
          {contextMenu.type === 'avatar' ? (
            <>
              <button
                type="button"
                role="menuitem"
                className="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-[13px] transition-colors hover:bg-accent hover:text-accent-foreground"
                onClick={() => handleMentionFromMenu(contextMenu.message)}
              >
                <AtSign className="size-3.5 text-muted-foreground" />
                at 该人
              </button>
              <button
                type="button"
                role="menuitem"
                className="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-[13px] transition-colors hover:bg-accent hover:text-accent-foreground"
                onClick={() => handleGotoPersonFromMenu(contextMenu.message)}
              >
                <UserRound className="size-3.5 text-muted-foreground" />
                跳转到人物档案
              </button>
            </>
          ) : (
            <button
              type="button"
              role="menuitem"
              className="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-[13px] transition-colors hover:bg-accent hover:text-accent-foreground"
              onClick={() => handleQuoteFromMenu(contextMenu.message)}
            >
              <Quote className="size-3.5 text-muted-foreground" />
              引用此消息
            </button>
          )}
        </div>
      )}
    </div>
  )
}
