import {
  useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState,
  type DragEvent, type MouseEvent as ReactMouseEvent,
} from 'react'
import { toast } from 'sonner'
import { ChannelTag } from '@/components/ChannelTag'
import { MessageList } from '@/components/chat/MessageList'
import {
  ArrowUp, AtSign, ImagePlus, Info, ListChecks, LoaderCircle, Menu,
  Quote, RotateCw, Search, SquarePen, Trash, UserRound, X,
} from '@/components/icons'
import { RichComposer, type ComposerMention, type RichComposerHandle } from '@/components/RichComposer'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Checkbox } from '@/components/ui/checkbox'
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { Empty, EmptyDescription, EmptyHeader, EmptyTitle } from '@/components/ui/empty'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { Separator } from '@/components/ui/separator'
import { Sheet, SheetContent, SheetTitle, SheetTrigger } from '@/components/ui/sheet'
import type { LiveReplyState } from '@/controllers/types'
import { api } from '@/lib/api'
import { messageSnippet } from '@/lib/chat'
import { errorMessage } from '@/lib/errors'
import { isOptimisticMessageId } from '@/lib/messageMerge'
import { collectMentionParticipants, findPersonForSender, planMention } from '@/lib/personMatch'
import { shouldRestoreDraft, type SendResult } from '@/lib/sendOutcome'
import { cn } from '@/lib/utils'
import type {
  AttachmentDto, ChannelKind, ChatMessageDto, ConversationDetailDto,
  ConversationDto, DeleteConversationsResponse, PersonDto, StreamToolEvent,
} from '@/types/domain'

interface ChatPageProps {
  conversations: ConversationDto[]
  selectedConversationId: string
  onSelectConversation: (id: string) => void
  messages: ChatMessageDto[]
  hasOlderMessages: boolean
  onLoadOlderMessages: (conversationId: string, beforeId: string, signal: AbortSignal, onPrepend: () => void) => Promise<void>
  streamingText: string | null
  activeTools: StreamToolEvent[]
  isStreaming: boolean
  liveReply?: LiveReplyState | null
  onDismissLiveReply?: () => void
  onCancelStream?: () => void
  hasChatModel: boolean
  botName?: string
  people?: PersonDto[]
  onOpenPersonProfile?: (personId: string) => void
  onSendMessage: (
    conversationId: string, content: string, attachments?: AttachmentDto[],
    replyToMessageId?: string | null, mentions?: ComposerMention[]
  ) => Promise<SendResult>
  onCreateWebConversation: () => Promise<void>
  onDeleteConversations: (ids: string[], deleteRelatedMemory: boolean) => Promise<DeleteConversationsResponse>
  onOpenMemoryTab?: (kind: 'person' | 'lore' | 'episode') => void
  onGoConnections?: () => void
}

const CHANNEL_FILTERS: Array<{ value: 'all' | ChannelKind; label: string }> = [
  { value: 'all', label: '全部' }, { value: 'web', label: 'Web' },
  { value: 'telegram', label: 'Telegram' }, { value: 'qq', label: 'QQ' },
]
const MAX_PENDING_IMAGES = 4
const ACCEPTED_IMAGE_TYPES = ['image/png', 'image/jpeg', 'image/webp', 'image/gif']
const REFRESH_UPLOAD_MS = 55 * 60_000

interface PendingImage {
  id: string; file: File; name: string; previewUrl: string; uploading: boolean
  uploadedAt?: number; attachment?: AttachmentDto
}
interface DraftValue { text: string; mentions: ComposerMention[] }
interface DraftSnapshot extends DraftValue { images: PendingImage[]; quote: ChatMessageDto | null }
interface ContextMenuState { type: 'avatar' | 'message'; x: number; y: number; message: ChatMessageDto }

const EMPTY_MENTIONS: ComposerMention[] = []
const EMPTY_IMAGES: PendingImage[] = []

function revokePreviews(images: readonly PendingImage[]) {
  for (const img of images) URL.revokeObjectURL(img.previewUrl)
}
function omitKeys<T>(record: Record<string, T>, ids: readonly string[]) {
  const next = { ...record }
  for (const id of ids) delete next[id]
  return next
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
  return api.uploadImage({ filename: file.name || 'image', mimeType: file.type, dataBase64: dataUrl.slice(dataUrl.indexOf(',') + 1) })
}

export function ChatPage({
  conversations, selectedConversationId, onSelectConversation, messages, hasOlderMessages, onLoadOlderMessages,
  streamingText, activeTools, isStreaming, liveReply = null, onDismissLiveReply, onCancelStream,
  hasChatModel, botName = 'BeBot', people = [], onOpenPersonProfile, onSendMessage,
  onCreateWebConversation, onDeleteConversations, onOpenMemoryTab, onGoConnections,
}: ChatPageProps) {
  const [channelFilter, setChannelFilter] = useState<'all' | ChannelKind>('all')
  const [query, setQuery] = useState('')
  const [conversationSheetOpen, setConversationSheetOpen] = useState(false)
  const [historyLoadingFor, setHistoryLoadingFor] = useState('')
  const [draftsByConv, setDraftsByConv] = useState<Record<string, DraftValue>>({})
  const [imagesByConv, setImagesByConv] = useState<Record<string, PendingImage[]>>({})
  const [quotesByConv, setQuotesByConv] = useState<Record<string, ChatMessageDto | null>>({})
  const [refreshingFor, setRefreshingFor] = useState('')
  const [isDragOver, setIsDragOver] = useState(false)
  const [contextMenu, setContextMenu] = useState<ContextMenuState | null>(null)
  const [selectionMode, setSelectionMode] = useState(false)
  const [selectedIds, setSelectedIds] = useState<string[]>([])
  const [deleteTargetIds, setDeleteTargetIds] = useState<string[] | null>(null)
  const [deleteRelatedMemory, setDeleteRelatedMemory] = useState(false)
  const [isDeleting, setIsDeleting] = useState(false)
  const [detail, setDetail] = useState<{ convId: string | null; data: ConversationDetailDto | null; loading: boolean; error: string | null }>({
    convId: null, data: null, loading: false, error: null,
  })

  const historyRequestRef = useRef<AbortController | null>(null)
  const prependAnchorRef = useRef<{ row: HTMLElement; top: number } | null>(null)
  const endRef = useRef<HTMLDivElement>(null)
  const messageScrollRef = useRef<HTMLDivElement>(null)
  const messageContentRef = useRef<HTMLDivElement>(null)
  const stickToBottomRef = useRef(true)
  const lastScrollTopRef = useRef(0)
  const fileInputRef = useRef<HTMLInputElement>(null)
  const composerRef = useRef<RichComposerHandle>(null)
  const imagesRef = useRef<Record<string, PendingImage[]>>({})
  const inflightDraftsRef = useRef<Record<string, DraftSnapshot>>({})
  const deletedConvIdsRef = useRef(new Set<string>())
  const activeConvIdRef = useRef('')
  const detailRequestRef = useRef(0)

  const filteredConversations = useMemo(() => {
    const q = query.trim().toLowerCase()
    return conversations.filter((c) =>
      (channelFilter === 'all' || c.channel === channelFilter) &&
      (!q || c.title.toLowerCase().includes(q) || c.lastMessagePreview.toLowerCase().includes(q))
    )
  }, [conversations, channelFilter, query])

  const activeConversation = conversations.find((c) => c.id === selectedConversationId) ?? conversations[0]
  const isPlatformChat = !!activeConversation && activeConversation.channel !== 'web'
  const activeConvId = activeConversation?.id ?? ''
  const draft = draftsByConv[activeConvId]?.text ?? ''
  const draftMentions = draftsByConv[activeConvId]?.mentions ?? EMPTY_MENTIONS
  const pendingImages = imagesByConv[activeConvId] ?? EMPTY_IMAGES
  const quoteTarget = quotesByConv[activeConvId] ?? null
  const mentionParticipants = useMemo(() => collectMentionParticipants(messages), [messages])

  const commitImages = (next: Record<string, PendingImage[]>) => { imagesRef.current = next; setImagesByConv(next) }
  const dropPendingImage = (convId: string, pendingId: string) => {
    const cur = imagesRef.current[convId]
    const target = cur?.find((x) => x.id === pendingId)
    if (!cur || !target) return
    URL.revokeObjectURL(target.previewUrl)
    commitImages({ ...imagesRef.current, [convId]: cur.filter((x) => x.id !== pendingId) })
  }

  const validSelectedIds = useMemo(() => {
    const existing = new Set(conversations.map((c) => c.id))
    return selectedIds.filter((id) => existing.has(id))
  }, [conversations, selectedIds])
  const filteredIds = useMemo(() => filteredConversations.map((c) => c.id), [filteredConversations])
  const allFilteredSelected = filteredIds.length > 0 && filteredIds.every((id) => validSelectedIds.includes(id))

  useLayoutEffect(() => {
    stickToBottomRef.current = true
    endRef.current?.scrollIntoView({ block: 'end' })
    return () => { historyRequestRef.current?.abort(); prependAnchorRef.current = null }
  }, [activeConvId])

  useLayoutEffect(() => {
    const anchor = prependAnchorRef.current
    const scroller = messageScrollRef.current
    if (!anchor || !scroller) return
    prependAnchorRef.current = null
    if (anchor.row.isConnected) scroller.scrollTop += anchor.row.getBoundingClientRect().top - anchor.top
  }, [messages, hasOlderMessages])

  const handleLoadOlderMessages = async () => {
    if (historyRequestRef.current && !historyRequestRef.current.signal.aborted) return
    const beforeId = messages.find((m) => !isOptimisticMessageId(m.id))?.id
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
    } catch (error) { if (!controller.signal.aborted) toast.error(errorMessage(error, '加载历史消息失败')) }
    finally { if (historyRequestRef.current === controller) { historyRequestRef.current = null; setHistoryLoadingFor('') } }
  }

  const lastMessageId = messages.at(-1)?.id ?? ''

  useEffect(() => {
    const scroller = messageScrollRef.current
    const content = messageContentRef.current
    if (!scroller || !content) return
    const stick = () => { if (!stickToBottomRef.current) return; scroller.scrollTop = scroller.scrollHeight; lastScrollTopRef.current = scroller.scrollTop }
    const onScroll = () => {
      const remaining = scroller.scrollHeight - scroller.clientHeight - scroller.scrollTop
      const loadingOlder = !!historyRequestRef.current && !historyRequestRef.current.signal.aborted
      if (!loadingOlder) {
        if (remaining <= 48) stickToBottomRef.current = true
        else if (scroller.scrollTop < lastScrollTopRef.current - 2) stickToBottomRef.current = false
      }
      lastScrollTopRef.current = scroller.scrollTop
    }
    const observer = new ResizeObserver(stick)
    observer.observe(content)
    scroller.addEventListener('scroll', onScroll, { passive: true })
    stick()
    return () => { observer.disconnect(); scroller.removeEventListener('scroll', onScroll) }
  }, [activeConversation?.id])

  useEffect(() => {
    const scroller = messageScrollRef.current
    if (scroller && stickToBottomRef.current) { scroller.scrollTop = scroller.scrollHeight; lastScrollTopRef.current = scroller.scrollTop }
  }, [lastMessageId, messages.length, isStreaming, streamingText, activeTools.length, liveReply?.runId, liveReply?.phase, liveReply?.text, liveReply?.tools.length, liveReply?.error])

  useLayoutEffect(() => {
    const prevId = activeConvIdRef.current
    activeConvIdRef.current = activeConvId
    if (!prevId || prevId === activeConvId) return
    const prevImgs = imagesRef.current[prevId] ?? EMPTY_IMAGES
    revokePreviews(prevImgs.filter((x) => x.uploading))
    commitImages({ ...imagesRef.current, [prevId]: prevImgs.filter((x) => !x.uploading) })
  }, [activeConvId])

  useEffect(() => () => {
    detailRequestRef.current += 1
    revokePreviews(Object.values(imagesRef.current).flat())
    revokePreviews(Object.values(inflightDraftsRef.current).flatMap((s) => s.images))
    imagesRef.current = {}
    inflightDraftsRef.current = {}
  }, [])

  useEffect(() => {
    if (!contextMenu) return
    const close = () => setContextMenu(null)
    const onKey = (e: globalThis.KeyboardEvent) => { if (e.key === 'Escape') close() }
    window.addEventListener('mousedown', close)
    window.addEventListener('scroll', close, true)
    window.addEventListener('resize', close)
    window.addEventListener('keydown', onKey)
    return () => {
      window.removeEventListener('mousedown', close)
      window.removeEventListener('scroll', close, true)
      window.removeEventListener('resize', close)
      window.removeEventListener('keydown', onKey)
    }
  }, [contextMenu])

  const loadConversationDetail = async (convId: string) => {
    const seq = ++detailRequestRef.current
    setDetail((d) => ({ ...d, convId, loading: true, error: null }))
    try {
      const data = await api.getConversationDetail(convId)
      if (detailRequestRef.current === seq) setDetail((d) => ({ ...d, data, loading: false }))
    } catch (err) {
      if (detailRequestRef.current === seq) setDetail((d) => ({ ...d, error: errorMessage(err, '加载对话详情失败'), loading: false }))
    }
  }
  const handleOpenDetail = (convId: string) => { setDetail({ convId, data: null, loading: true, error: null }); void loadConversationDetail(convId) }
  const handleCloseDetail = () => { detailRequestRef.current += 1; setDetail({ convId: null, data: null, loading: false, error: null }) }

  const handleToggleItemSelect = (id: string) =>
    setSelectedIds((p) => (p.includes(id) ? p.filter((x) => x !== id) : [...p, id]))

  const handleConfirmDelete = async () => {
    if (!deleteTargetIds?.length || isDeleting) return
    setIsDeleting(true)
    try {
      const res = await onDeleteConversations(deleteTargetIds, deleteRelatedMemory)
      const memParts = [
        res.deletedPeople > 0 && `${res.deletedPeople} 位人物`,
        res.deletedLore > 0 && `${res.deletedLore} 条群梗`,
        res.deletedEpisodes > 0 && `${res.deletedEpisodes} 条话题`,
      ].filter(Boolean)
      toast.success(`已删除 ${res.deletedConversations} 个对话${deleteRelatedMemory && memParts.length ? `，并清理 ${memParts.join('、')}` : ''}`)
      const deletedSet = new Set(deleteTargetIds)
      for (const id of deleteTargetIds) {
        deletedConvIdsRef.current.add(id)
        const snap = inflightDraftsRef.current[id]
        if (snap) { revokePreviews(snap.images); delete inflightDraftsRef.current[id] }
      }
      revokePreviews(deleteTargetIds.flatMap((id) => imagesRef.current[id] ?? []))
      commitImages(omitKeys(imagesRef.current, deleteTargetIds))
      setDraftsByConv((p) => omitKeys(p, deleteTargetIds))
      setQuotesByConv((p) => omitKeys(p, deleteTargetIds))
      setContextMenu(null)
      setSelectedIds((p) => p.filter((id) => !deletedSet.has(id)))
      if (selectionMode && deleteTargetIds.length >= validSelectedIds.length) setSelectionMode(false)
      if (detail.convId && deletedSet.has(detail.convId)) handleCloseDetail()
      setDeleteTargetIds(null)
    } catch (err) { toast.error(errorMessage(err, '删除对话失败')) }
    finally { setIsDeleting(false) }
  }

  const handleCreate = async () => {
    try {
      setChannelFilter('all'); setSelectionMode(false); setSelectedIds([])
      await onCreateWebConversation()
      setConversationSheetOpen(false)
      toast.success('已新建网页对话')
    } catch (err) { toast.error(errorMessage(err, '新建对话失败')) }
  }

  const addImageFiles = (files: File[]) => {
    const convId = activeConvId
    if (!convId) return
    const images = files.filter((f) => ACCEPTED_IMAGE_TYPES.includes(f.type))
    if (!images.length) { if (files.length) toast.error('仅支持 PNG、JPEG、WebP、GIF 图片'); return }
    const slots = MAX_PENDING_IMAGES - (imagesRef.current[convId] ?? []).length
    if (slots <= 0) { toast.error(`一条消息最多附带 ${MAX_PENDING_IMAGES} 张图片`); return }
    if (images.length > slots) toast.error(`一条消息最多附带 ${MAX_PENDING_IMAGES} 张图片，多余的已忽略`)
    const uploads = images.slice(0, slots).map((file, idx) => ({
      file,
      entry: {
        id: `pending-${Date.now()}-${idx}-${Math.random().toString(36).slice(2, 8)}`,
        name: file.name || '粘贴的图片', file, previewUrl: URL.createObjectURL(file), uploading: true,
      } satisfies PendingImage,
    }))
    commitImages({ ...imagesRef.current, [convId]: [...(imagesRef.current[convId] ?? []), ...uploads.map((u) => u.entry)] })
    for (const { file, entry } of uploads) {
      const isPending = () => imagesRef.current[convId]?.some((x) => x.id === entry.id) ?? false
      void (async () => {
        try {
          const uploadedAt = Date.now()
          const attachment = await uploadDraftFile(file, isPending)
          const cur = imagesRef.current[convId]
          if (!attachment || !cur?.some((x) => x.id === entry.id)) return
          commitImages({ ...imagesRef.current, [convId]: cur.map((x) => (x.id === entry.id ? { ...x, uploading: false, attachment, uploadedAt } : x)) })
        } catch (err) {
          if (!isPending()) return
          dropPendingImage(convId, entry.id)
          toast.error(errorMessage(err, '图片上传失败'))
        }
      })()
    }
  }

  const refreshing = refreshingFor === activeConvId && !!activeConvId
  const isUploadingImages = refreshing || pendingImages.some((x) => x.uploading)

  const handleSend = async () => {
    if (!activeConversation) return
    const convId = activeConversation.id
    const content = draft.trim()
    const original = imagesRef.current[convId] ?? EMPTY_IMAGES
    if ((!content && !original.length) || isStreaming || isUploadingImages) return
    let readyImages = original
    const now = Date.now()
    const stale = (img: PendingImage) => !img.attachment || !img.uploadedAt || now < img.uploadedAt || now - img.uploadedAt >= REFRESH_UPLOAD_MS
    if (original.some(stale)) {
      const current = () => imagesRef.current[convId] === original && activeConvIdRef.current === convId
      setRefreshingFor(convId)
      try {
        readyImages = await Promise.all(original.map(async (img) => !stale(img) ? img : { ...img, attachment: await uploadDraftFile(img.file, current), uploadedAt: now }))
        if (!current()) return
      } catch (err) { if (current()) toast.error(errorMessage(err, '图片重新上传失败，请重试')); return }
      finally { setRefreshingFor((id) => (id === convId ? '' : id)) }
    }
    const readyAttachments = readyImages.map((x) => x.attachment).filter((a): a is AttachmentDto => !!a)
    if (readyAttachments.length !== readyImages.length) return
    const snapshot: DraftSnapshot = { text: draft, mentions: draftMentions, images: readyImages, quote: quoteTarget }
    const superseded = inflightDraftsRef.current[convId]
    if (superseded) revokePreviews(superseded.images)
    inflightDraftsRef.current[convId] = snapshot

    setDraftsByConv((p) => ({ ...p, [convId]: { text: '', mentions: [] } }))
    commitImages({ ...imagesRef.current, [convId]: [] })
    setQuotesByConv((p) => ({ ...p, [convId]: null }))
    if (convId === activeConvIdRef.current) composerRef.current?.setValue('', [])

    const result = await onSendMessage(convId, content, readyAttachments, quoteTarget?.id ?? null, draftMentions)
    if (inflightDraftsRef.current[convId] !== snapshot) return
    delete inflightDraftsRef.current[convId]

    if (deletedConvIdsRef.current.has(convId) || !shouldRestoreDraft(result.outcome, result.userMessagePersisted)) {
      revokePreviews(snapshot.images)
      return
    }
    setDraftsByConv((p) => ({ ...p, [convId]: { text: snapshot.text, mentions: snapshot.mentions } }))
    commitImages({ ...imagesRef.current, [convId]: snapshot.images })
    setQuotesByConv((p) => ({ ...p, [convId]: snapshot.quote }))
    if (convId === activeConvIdRef.current) {
      composerRef.current?.setValue(snapshot.text, snapshot.mentions)
      composerRef.current?.focus()
    }
  }

  const openContextMenu = useCallback((e: ReactMouseEvent, type: ContextMenuState['type'], message: ChatMessageDto) => {
    e.preventDefault(); e.stopPropagation()
    setContextMenu({ type, x: Math.max(8, Math.min(e.clientX, window.innerWidth - 190)), y: Math.max(8, Math.min(e.clientY, window.innerHeight - 120)), message })
  }, [])

  const handleSelectConversation = (id: string) => {
    setConversationSheetOpen(false)
    if (id === activeConvId) return
    historyRequestRef.current?.abort()
    setContextMenu(null)
    onSelectConversation(id)
  }

  const deleteDialogTitle = useMemo(() => {
    if (!deleteTargetIds?.length) return '删除对话'
    if (deleteTargetIds.length === 1) {
      const target = conversations.find((c) => c.id === deleteTargetIds[0])
      return target ? `删除对话「${target.title}」` : '删除对话'
    }
    return `删除选中的 ${deleteTargetIds.length} 个对话`
  }, [deleteTargetIds, conversations])

  const detailConvFallback = detail.convId ? conversations.find((c) => c.id === detail.convId) ?? null : null
  const openDeleteDialog = (ids: string[]) => { if (!ids.length) return; setDeleteRelatedMemory(false); setDeleteTargetIds(ids) }

  const conversationPane = (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className="flex h-14 shrink-0 items-center justify-between px-4">
        <h1 className="text-sm font-medium tracking-tight text-foreground">对话</h1>
        <div className="flex items-center gap-0.5">
          <Button variant={selectionMode ? 'secondary' : 'ghost'} size="icon-sm" onClick={() => { if (selectionMode) setSelectedIds([]); setSelectionMode(!selectionMode) }} aria-label={selectionMode ? '退出批量选择' : '批量选择对话'} title={selectionMode ? '退出批量选择' : '批量选择'}><ListChecks /></Button>
          <Button variant="ghost" size="icon-sm" onClick={handleCreate} aria-label="新建网页对话" title="新建网页对话"><SquarePen /></Button>
        </div>
      </div>

      <div className="flex flex-col gap-2.5 px-3 pb-3">
        <div className="relative">
          <Search className="pointer-events-none absolute top-1/2 left-2.5 size-3.5 -translate-y-1/2 text-muted-foreground" />
          <Input value={query} onChange={(e) => setQuery(e.target.value)} placeholder="搜索会话..." className="h-8 bg-background pl-8 text-xs" />
        </div>
        <div className="flex items-center gap-1">
          {CHANNEL_FILTERS.map((item) => (
            <button key={item.value} type="button" onClick={() => setChannelFilter(item.value)} className={cn('rounded-md px-2 py-1 text-[11px] transition-colors', channelFilter === item.value ? 'bg-accent font-medium text-foreground' : 'text-muted-foreground hover:bg-accent/60 hover:text-foreground')}>
              {item.label}
            </button>
          ))}
        </div>
      </div>

      {selectionMode && (
        <div className="flex items-center justify-between gap-2 border-t border-border bg-muted/40 px-3 py-2">
          <label className="flex cursor-pointer items-center gap-2 text-xs text-muted-foreground select-none">
            <Checkbox
              checked={allFilteredSelected} disabled={filteredIds.length === 0} aria-label="全选当前列表"
              onCheckedChange={() => setSelectedIds((p) => allFilteredSelected ? p.filter((id) => !filteredIds.includes(id)) : Array.from(new Set([...p, ...filteredIds])))}
            />
            <span>{validSelectedIds.length > 0 ? `已选 ${validSelectedIds.length} 项` : '全选'}</span>
          </label>
          <div className="flex items-center gap-1">
            <Button variant="destructive" size="sm" className="h-7 px-2.5 text-xs" disabled={validSelectedIds.length === 0} onClick={() => openDeleteDialog(validSelectedIds)}><Trash className="mr-1 size-3" />删除</Button>
            <Button variant="ghost" size="sm" className="h-7 px-2 text-xs" onClick={() => { setSelectedIds([]); setSelectionMode(false) }}>取消</Button>
          </div>
        </div>
      )}

      <Separator />

      <div className="flex-1 overflow-y-auto p-2">
        {filteredConversations.length === 0 ? (
          <div className="px-3 py-8 text-center text-xs text-muted-foreground">没有匹配的会话</div>
        ) : (
          <div className="flex flex-col gap-0.5">
            {filteredConversations.map((conv) => {
              const selected = conv.id === activeConversation?.id
              const checked = validSelectedIds.includes(conv.id)
              const activate = () => selectionMode ? handleToggleItemSelect(conv.id) : handleSelectConversation(conv.id)
              return (
                <div
                  key={conv.id} role="button" tabIndex={0} onClick={activate}
                  onKeyDown={(e) => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); activate() } }}
                  className={cn('group flex w-full cursor-pointer items-start gap-2 rounded-lg px-2.5 py-2.5 text-left transition-colors outline-none focus-visible:ring-2 focus-visible:ring-ring', (selectionMode ? checked : selected) ? 'bg-card text-foreground ring-1 ring-border' : 'text-muted-foreground hover:bg-accent/60 hover:text-foreground')}
                >
                  {selectionMode && (
                    <div className="pt-0.5" onClick={(e) => e.stopPropagation()}>
                      <Checkbox checked={checked} onCheckedChange={() => handleToggleItemSelect(conv.id)} aria-label={`选择对话 ${conv.title}`} />
                    </div>
                  )}
                  <div className="flex min-w-0 flex-1 flex-col gap-1">
                    <div className="flex items-center justify-between gap-2">
                      <div className="flex min-w-0 items-center gap-1.5">
                        <span className="truncate text-[13px] font-medium text-foreground">{conv.title}</span>
                        <ChannelTag channel={conv.channel} className="shrink-0" />
                      </div>
                      <span className="shrink-0 font-mono text-[11px] tabular-nums text-muted-foreground">{conv.updatedAt}</span>
                    </div>
                    <div className="flex items-center justify-between gap-1.5">
                      <p className="min-w-0 flex-1 truncate text-xs text-muted-foreground">{conv.lastMessagePreview || '暂无消息'}</p>
                      {!selectionMode && (
                        <div className="flex shrink-0 items-center gap-0.5">
                          <button type="button" onClick={(e) => { e.stopPropagation(); handleOpenDetail(conv.id) }} aria-label={`查看「${conv.title}」详情`} title="会话详情" className="inline-flex size-6 items-center justify-center rounded-md text-muted-foreground/75 transition-colors hover:bg-muted hover:text-foreground"><Info className="size-3.5" /></button>
                          <button type="button" onClick={(e) => { e.stopPropagation(); openDeleteDialog([conv.id]) }} aria-label={`删除「${conv.title}」`} title="删除对话" className="inline-flex size-6 items-center justify-center rounded-md text-muted-foreground/60 transition-colors hover:bg-destructive/10 hover:text-destructive group-hover:text-muted-foreground"><Trash className="size-3.5" /></button>
                        </div>
                      )}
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
      <section aria-label="会话列表" className="flex w-[296px] shrink-0 flex-col border-r border-border bg-sidebar/40 max-lg:w-[252px] max-sm:hidden">{conversationPane}</section>

      <section className="flex min-w-0 flex-1 flex-col bg-background">
        <header className="flex h-14 shrink-0 items-center justify-between gap-2 border-b border-border px-3 sm:px-6">
          <div className="flex min-w-0 items-center gap-2.5">
            <Sheet open={conversationSheetOpen} onOpenChange={setConversationSheetOpen}>
              <SheetTrigger asChild><Button variant="ghost" size="icon-sm" aria-label="打开会话列表" className="sm:hidden"><Menu /></Button></SheetTrigger>
              <SheetContent side="left" className="gap-0 pt-8" aria-describedby={undefined}><SheetTitle className="sr-only">会话列表</SheetTitle>{conversationPane}</SheetContent>
            </Sheet>
            <h2 className="truncate text-sm font-medium text-foreground">{activeConversation?.title ?? '对话'}</h2>
            {activeConversation && <ChannelTag channel={activeConversation.channel} />}
          </div>
          <div className="flex shrink-0 items-center gap-1">
            {activeConversation && (
              <>
                <Button variant="ghost" size="icon-sm" onClick={() => handleOpenDetail(activeConversation.id)} aria-label="查看会话详情" title="会话详情"><Info /></Button>
                <Button variant="ghost" size="icon-sm" onClick={() => openDeleteDialog([activeConversation.id])} aria-label="删除当前对话" title="删除对话" className="text-muted-foreground hover:text-destructive"><Trash /></Button>
              </>
            )}
            <Button variant="outline" size="sm" onClick={handleCreate} className="sm:hidden">新建</Button>
          </div>
        </header>

        {activeConversation ? (
          <>
            <div ref={messageScrollRef} data-testid="message-scroll" className="min-h-0 flex-1 overflow-y-auto">
              {hasOlderMessages && (
                <div className="flex justify-center pt-4">
                  <Button variant="outline" size="sm" disabled={historyLoadingFor === activeConvId} onClick={() => void handleLoadOlderMessages()}>
                    {historyLoadingFor === activeConvId ? '正在加载…' : '加载更早消息'}
                  </Button>
                </div>
              )}
              <MessageList
                conversation={activeConversation} messages={messages} streamingText={streamingText}
                activeTools={activeTools} isStreaming={isStreaming} liveReply={liveReply}
                onDismissLiveReply={onDismissLiveReply} botName={botName} endRef={endRef}
                contentRef={messageContentRef} onContextMenu={openContextMenu} onOpenMemoryTab={onOpenMemoryTab}
              />
            </div>

            <div className="shrink-0 border-t border-border bg-background px-6 py-4">
              <div className="mx-auto flex max-w-3xl flex-col gap-2">
                {!hasChatModel && !isPlatformChat && (
                  <div className="flex items-center justify-between gap-3 rounded-lg border border-border-subtle bg-card px-3.5 py-2 text-xs text-muted-foreground">
                    <span>尚未指派主聊天模型，配置后即可开始真实对话。</span>
                    {onGoConnections && <button type="button" onClick={onGoConnections} className="shrink-0 font-medium text-foreground hover:underline">前往连接配置</button>}
                  </div>
                )}

                <div
                  className={cn('flex flex-col gap-2 rounded-xl border bg-card p-2 transition-colors focus-within:border-ring', isDragOver ? 'border-ring bg-accent/40' : 'border-border')}
                  onDragOver={(e: DragEvent<HTMLDivElement>) => { if (e.dataTransfer.types.includes('Files')) { e.preventDefault(); setIsDragOver(true) } }}
                  onDragLeave={(e: DragEvent<HTMLDivElement>) => { if (!e.currentTarget.contains(e.relatedTarget as Node | null)) setIsDragOver(false) }}
                  onDrop={(e: DragEvent<HTMLDivElement>) => { if (!e.dataTransfer.types.includes('Files')) return; e.preventDefault(); setIsDragOver(false); addImageFiles(Array.from(e.dataTransfer.files)) }}
                >
                  {isStreaming && isPlatformChat && (
                    <div className="mx-1 mt-1 flex items-center gap-1.5 text-[11px] text-muted-foreground">
                      <LoaderCircle className="size-3 animate-spin" /><span>正在发送到外部平台，可点击停止</span>
                    </div>
                  )}
                  {quoteTarget && (
                    <div className="mx-1 mt-1 flex items-center gap-2 rounded-md border border-border-subtle bg-muted/50 px-2.5 py-1.5 text-xs text-muted-foreground">
                      <span className="h-3.5 w-0.5 shrink-0 rounded-full bg-primary/70" />
                      <span className="min-w-0 flex-1 truncate"><span className="font-medium text-foreground">引用 {quoteTarget.senderName}：</span>{messageSnippet(quoteTarget)}</span>
                      <button type="button" onClick={() => setQuotesByConv((p) => ({ ...p, [activeConvId]: null }))} aria-label="取消引用" className="shrink-0 rounded p-0.5 transition-colors hover:bg-muted hover:text-foreground"><X className="size-3" /></button>
                    </div>
                  )}
                  {pendingImages.length > 0 && (
                    <div className="flex flex-wrap gap-2 px-1 pt-1">
                      {pendingImages.map((item) => (
                        <div key={item.id} className="relative size-16 overflow-hidden rounded-lg border border-border-subtle bg-background">
                          <img src={item.previewUrl} alt={item.name} className="size-full object-cover" />
                          {(item.uploading || refreshing) && <div className="absolute inset-0 flex items-center justify-center bg-black/40"><LoaderCircle className="size-4 animate-spin text-white" /></div>}
                          <button type="button" onClick={() => dropPendingImage(activeConvId, item.id)} aria-label="移除图片" className="absolute top-0.5 right-0.5 flex size-5 items-center justify-center rounded-full bg-black/60 text-white transition-colors hover:bg-black/80"><X className="size-3" /></button>
                        </div>
                      ))}
                    </div>
                  )}
                  <div className="flex items-end gap-1.5">
                    <input ref={fileInputRef} type="file" accept={ACCEPTED_IMAGE_TYPES.join(',')} multiple className="hidden" onChange={(e) => { const f = Array.from(e.target.files ?? []); e.target.value = ''; addImageFiles(f) }} />
                    <Button type="button" variant="ghost" size="icon" onClick={() => fileInputRef.current?.click()} disabled={isStreaming || refreshing} aria-label="添加图片" title="添加图片（也可直接粘贴或拖入图片）" className="shrink-0"><ImagePlus /></Button>
                    <RichComposer
                      key={activeConvId} ref={composerRef} disabled={isStreaming || refreshing} ariaLabel="消息输入框"
                      initialText={draft} initialMentions={draftMentions}
                      onChange={(text, mentions) => setDraftsByConv((p) => ({ ...p, [activeConvId]: { text, mentions } }))}
                      onEnter={() => void handleSend()} onPasteImages={addImageFiles}
                      placeholder={
                        pendingImages.length > 0 && !draft ? '给图片配句话（可选）…'
                          : isPlatformChat ? `以 ${botName} 身份发送到「${activeConversation.title}」（${activeConversation.channel === 'qq' ? 'QQ' : 'Telegram'}）…`
                            : `发消息给 ${botName}…（Enter 发送，Shift+Enter 换行，可粘贴图片）`
                      }
                    />
                    {isStreaming ? (
                      <Button type="button" variant="outline" size="icon" onClick={() => onCancelStream?.()} aria-label="停止生成" title="停止接收回复" className="shrink-0"><span className="size-2.5 rounded-[2px] bg-current" /></Button>
                    ) : (
                      <Button type="button" size="icon" onClick={() => void handleSend()} disabled={isUploadingImages || (!draft.trim() && pendingImages.length === 0)} aria-label="发送消息" className="shrink-0"><ArrowUp /></Button>
                    )}
                  </div>
                </div>
              </div>
            </div>
          </>
        ) : (
          <Empty className="m-auto border-none">
            <EmptyHeader><EmptyTitle>选择一个会话</EmptyTitle><EmptyDescription>从左侧切换私聊或群聊，或直接新建网页对话。</EmptyDescription></EmptyHeader>
          </Empty>
        )}
      </section>

      <Dialog open={deleteTargetIds !== null} onOpenChange={(o) => { if (!o && !isDeleting) setDeleteTargetIds(null) }}>
        <DialogContent className="sm:max-w-md">
          <DialogHeader>
            <DialogTitle>{deleteDialogTitle}</DialogTitle>
            <DialogDescription>删除后将移除所选对话及全部聊天记录（同时移除该对话绑定的群聊策略与定时任务），操作无法撤销。</DialogDescription>
          </DialogHeader>
          <label htmlFor="delete-related-memory" className="flex cursor-pointer items-start gap-3 rounded-lg border border-border-subtle bg-muted/40 p-3 transition-colors hover:bg-muted/60">
            <Checkbox id="delete-related-memory" checked={deleteRelatedMemory} onCheckedChange={(c) => setDeleteRelatedMemory(c === true)} disabled={isDeleting} className="mt-0.5" />
            <div className="flex flex-col gap-1">
              <Label htmlFor="delete-related-memory" className="cursor-pointer text-xs font-medium text-foreground">同时删除对话关联的人物、群梗与话题等数据</Label>
              <p className="text-[11px] leading-relaxed text-muted-foreground">默认保留记忆。勾选后只清理能确认仅属于所选对话的记忆。仅同名、被提及或归属不明确的人物不会被删除。</p>
            </div>
          </label>
          <DialogFooter>
            <Button variant="outline" onClick={() => setDeleteTargetIds(null)} disabled={isDeleting}>取消</Button>
            <Button variant="destructive" onClick={() => void handleConfirmDelete()} disabled={isDeleting}>
              {isDeleting && <LoaderCircle className="mr-1.5 size-3.5 animate-spin" />}确认删除
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      <Dialog open={detail.convId !== null} onOpenChange={(o) => { if (!o) handleCloseDetail() }}>
        <DialogContent className="sm:max-w-md">
          <DialogHeader>
            <div className="flex flex-wrap items-center gap-2 pr-6">
              <DialogTitle className="truncate">{detail.data?.title ?? detailConvFallback?.title ?? '会话详情'}</DialogTitle>
              {(detail.data?.channel ?? detailConvFallback?.channel) && <ChannelTag channel={detail.data?.channel ?? detailConvFallback!.channel} />}
              {detail.data && <Badge variant="secondary" className="h-5 rounded px-1.5 text-[10px] font-normal">{detail.data.isGroup ? '群聊' : '私聊'}</Badge>}
            </div>
            <DialogDescription>展示从所属渠道获取的会话信息与本地记录概览。</DialogDescription>
          </DialogHeader>

          {detail.loading ? (
            <div className="flex items-center justify-center gap-2 py-8 text-xs text-muted-foreground"><LoaderCircle className="size-4 animate-spin" /><span>正在从渠道读取会话信息…</span></div>
          ) : detail.error ? (
            <div className="rounded-lg border border-destructive/30 bg-destructive/5 px-3.5 py-3 text-xs text-destructive">{detail.error}</div>
          ) : detail.data ? (
            <div className="flex flex-col gap-4 text-xs">
              <div className="flex flex-col gap-2">
                <div className="flex items-center justify-between">
                  <span className="font-medium text-muted-foreground">渠道信息 · {detail.data.channelName}</span>
                  <span className={cn('text-[11px]', detail.data.channelStatus === 'connected' ? 'text-status-ok' : 'text-muted-foreground')}>
                    {detail.data.channelStatus === 'connected' ? '渠道在线' : '渠道离线'}
                  </span>
                </div>
                {detail.data.channelFields.length > 0 ? (
                  <dl className="divide-y divide-border-subtle rounded-lg border border-border-subtle bg-card">
                    {detail.data.channelFields.map((f, idx) => (
                      <div key={`${f.label}-${idx}`} className="flex items-start justify-between gap-4 px-3 py-2">
                        <dt className="shrink-0 text-muted-foreground">{f.label}</dt>
                        <dd className="min-w-0 text-right font-mono text-[11px] break-all text-foreground">{f.value}</dd>
                      </div>
                    ))}
                  </dl>
                ) : <div className="rounded-lg border border-border-subtle bg-muted/30 px-3 py-2.5 text-muted-foreground">暂无额外的渠道字段信息</div>}
                {detail.data.channelNote && <p className="rounded-md border border-border-subtle bg-muted/40 px-2.5 py-2 text-[11px] leading-relaxed text-muted-foreground">{detail.data.channelNote}</p>}
              </div>

              <div className="flex flex-col gap-2">
                <span className="font-medium text-muted-foreground">本地记录概览</span>
                <div className="grid grid-cols-2 gap-2">
                  {(
                    [
                      ['消息总数', 'mt-0.5 font-mono text-sm font-medium tabular-nums text-foreground', String(detail.data.messageCount)],
                      ['关联记忆（可随删清理）', 'mt-0.5 text-[11px] text-foreground', `人物 ${detail.data.relatedPeopleCount} · 群梗 ${detail.data.relatedLoreCount} · 话题 ${detail.data.relatedEpisodesCount}`],
                      ['创建时间', 'mt-0.5 font-mono text-[11px] tabular-nums text-foreground', detail.data.createdAt],
                      ['最近活跃', 'mt-0.5 font-mono text-[11px] tabular-nums text-foreground', detail.data.updatedAt],
                    ] as const
                  ).map(([label, cls, value]) => (
                    <div key={label} className="rounded-lg border border-border-subtle bg-card px-3 py-2">
                      <div className="text-[11px] text-muted-foreground">{label}</div>
                      <div className={cls}>{value}</div>
                    </div>
                  ))}
                </div>
                {detail.data.participants.length > 0 && (
                  <div className="flex flex-col gap-1.5 rounded-lg border border-border-subtle bg-card px-3 py-2">
                    <span className="text-[11px] text-muted-foreground">近期参与者（{detail.data.participants.length}）</span>
                    <div className="flex flex-wrap gap-1.5">
                      {detail.data.participants.map((n) => <Badge key={n} variant="secondary" className="h-5 rounded px-1.5 text-[11px] font-normal">{n}</Badge>)}
                    </div>
                  </div>
                )}
              </div>
            </div>
          ) : null}

          <DialogFooter>
            {detail.convId && (
              <Button variant="outline" size="sm" onClick={() => void loadConversationDetail(detail.convId!)} disabled={detail.loading}>
                <RotateCw className={cn('mr-1.5 size-3.5', detail.loading && 'animate-spin')} />刷新渠道信息
              </Button>
            )}
            <Button size="sm" onClick={handleCloseDetail}>关闭</Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      {contextMenu && (
        <div
          role="menu"
          className="fixed z-50 min-w-44 overflow-hidden rounded-lg bg-popover p-1 text-popover-foreground shadow-md ring-1 ring-foreground/10"
          style={{ left: contextMenu.x, top: contextMenu.y }}
          onMouseDown={(e) => e.stopPropagation()} onContextMenu={(e) => e.preventDefault()}
        >
          {contextMenu.type === 'avatar' ? (
            <>
              <button
                type="button" role="menuitem"
                className="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-[13px] transition-colors hover:bg-accent hover:text-accent-foreground"
                onClick={() => {
                  const msg = contextMenu.message; setContextMenu(null)
                  const plan = planMention(msg, { isPlatformChat, channel: activeConversation?.channel ?? null, participants: mentionParticipants })
                  if (plan.kind === 'skip') toast.error(plan.reason)
                  else composerRef.current?.insertMention(plan.label, plan.handle ?? undefined)
                }}
              >
                <AtSign className="size-3.5 text-muted-foreground" />at 该人
              </button>
              <button
                type="button" role="menuitem"
                className="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-[13px] transition-colors hover:bg-accent hover:text-accent-foreground"
                onClick={() => {
                  const msg = contextMenu.message; setContextMenu(null)
                  const lookup = findPersonForSender(people, { name: msg.senderName, handle: msg.senderHandle, channel: activeConversation?.channel ?? null })
                  if (lookup.kind === 'matched') onOpenPersonProfile?.(lookup.person.id)
                  else if (lookup.kind === 'ambiguous') toast.error(`同名人物，无法确定「${msg.senderName}」的档案（${lookup.candidates.length} 位同名），请到人物档案中确认`)
                  else toast.error(`未找到「${msg.senderName}」的人物档案`)
                }}
              >
                <UserRound className="size-3.5 text-muted-foreground" />跳转到人物档案
              </button>
            </>
          ) : (
            <button
              type="button" role="menuitem"
              className="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-[13px] transition-colors hover:bg-accent hover:text-accent-foreground"
              onClick={() => {
                const msg = contextMenu.message; setContextMenu(null)
                setQuotesByConv((p) => ({ ...p, [activeConvId]: msg }))
                composerRef.current?.focus()
              }}
            >
              <Quote className="size-3.5 text-muted-foreground" />引用此消息
            </button>
          )}
        </div>
      )}
    </div>
  )
}
