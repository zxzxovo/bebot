import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { Plus, Search } from '@/components/icons'
import { toast } from 'sonner'
import { PageHeader, PageSubBar } from '@/components/layout/PageShell'
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from '@/components/ui/alert-dialog'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Tabs, TabsContent, TabsList, TabsTrigger } from '@/components/ui/tabs'
import { api } from '@/lib/api'
import {
  clearSubmittedMemoryDraft,
  insertMemoryEntry,
  patchMemoryEntryDraft,
  readMemoryEntryDraft,
  removeMemoryEntry,
  replaceMemoryEntry,
  type MemoryDraftMap,
  type MemoryEntryDraft,
} from '@/lib/memoryDrafts'
import {
  initialMemoryView,
  resolveMemoryView,
  selectMemoryPerson,
  setMemoryQuery,
  type MemoryFocusRequest,
  type MemoryViewState,
} from '@/lib/memoryFocus'
import { SessionTokens } from '@/lib/sessionTokens'
import { PersonFormDialog } from '@/components/memory/PersonFormDialog'
import { PersonMemoryDialog } from '@/components/memory/PersonMemoryDialog'
import { PeopleSection } from '@/components/memory/PeopleSection'
import { IdentityBindingDialog } from '@/components/memory/IdentityBindingDialog'
import { PersonMergeDialog } from '@/components/memory/PersonMergeDialog'
import { LoreSection } from '@/components/memory/LoreSection'
import { LoreDialog } from '@/components/memory/LoreDialog'
import { EpisodeSection } from '@/components/memory/EpisodeSection'
import { EpisodeDialog } from '@/components/memory/EpisodeDialog'
import type {
  EpisodeFormValues,
  IdentityFormValues,
  LoreFormValues,
  PersonFormValues,
  PersonMemoryFormValues,
} from '@/components/memory/types'
import type {
  EpisodeDto,
  GroupLoreDto,
  LinkIdentityRequest,
  PersonDto,
  PersonMemoryDto,
  UpsertEpisodeRequest,
  UpsertGroupLoreRequest,
  UpsertPersonRequest,
  ConversationDto,
} from '@/types/domain'

export type MemoryTab = 'people' | 'lore' | 'episodes'

// Async owner keys: one per dialog session, one per person's memory timeline.
const DIALOG_PERSON = 'dialog:person'
const DIALOG_LINK = 'dialog:link'
const DIALOG_MERGE = 'dialog:merge'
const DIALOG_LORE = 'dialog:lore'
const DIALOG_EPISODE = 'dialog:episode'
const DIALOG_MEMORY = 'dialog:memory'
const DIALOG_KEYS = [
  DIALOG_PERSON,
  DIALOG_LINK,
  DIALOG_MERGE,
  DIALOG_LORE,
  DIALOG_EPISODE,
  DIALOG_MEMORY,
]
const memoriesKey = (personId: string) => `memories:${personId}`

/** The entry being corrected, tied to the person whose timeline holds it. */
interface EditingMemory extends PersonMemoryFormValues {
  personId: string
  memoryId: string
}

/** What a delete confirmation names and removes. */
type DeleteTarget =
  | { kind: 'person' | 'lore' | 'episode'; id: string; label: string }
  | { kind: 'memory'; personId: string; memoryId: string; label: string }

const today = () => {
  const date = new Date()
  const localDate = new Date(date.getTime() - date.getTimezoneOffset() * 60_000)
  return localDate.toISOString().slice(0, 10)
}

interface MemoryPageProps {
  activeTab: MemoryTab
  onTabChange: (tab: MemoryTab) => void
  focusPerson?: MemoryFocusRequest | null
  people: PersonDto[]
  lore: GroupLoreDto[]
  episodes: EpisodeDto[]
  conversations: ConversationDto[]
  onCreatePerson: (req: UpsertPersonRequest) => Promise<PersonDto>
  onUpdatePerson: (id: string, req: UpsertPersonRequest) => Promise<PersonDto>
  onDeletePerson: (id: string) => Promise<void>
  onLinkIdentity: (
    personId: string,
    req: LinkIdentityRequest
  ) => Promise<PersonDto>
  onMergePeople: (targetId: string, sourceId: string) => Promise<PersonDto>
  onUnlinkIdentity: (personId: string, identityId: string) => Promise<PersonDto>
  onCreateLore: (req: UpsertGroupLoreRequest) => Promise<void>
  onUpdateLore: (id: string, req: UpsertGroupLoreRequest) => Promise<void>
  onDeleteLore: (id: string) => Promise<void>
  onCreateEpisode: (req: UpsertEpisodeRequest) => Promise<void>
  onUpdateEpisode: (id: string, req: UpsertEpisodeRequest) => Promise<void>
  onDeleteEpisode: (id: string) => Promise<void>
  onToggleEpisodeStatus: (item: EpisodeDto) => Promise<void>
}

export function MemoryPage({
  activeTab,
  onTabChange,
  focusPerson,
  people,
  lore,
  episodes,
  conversations,
  onCreatePerson,
  onUpdatePerson,
  onDeletePerson,
  onLinkIdentity,
  onMergePeople,
  onUnlinkIdentity,
  onCreateLore,
  onUpdateLore,
  onDeleteLore,
  onCreateEpisode,
  onUpdateEpisode,
  onDeleteEpisode,
  onToggleEpisodeStatus,
}: MemoryPageProps) {
  // The filter and the selected person, plus a chat jump from App. The jump is
  // resolved while rendering, so no effect writes state behind the user.
  const [memoryView, setMemoryView] = useState<MemoryViewState>(() =>
    initialMemoryView(people, focusPerson ?? null)
  )
  const { query, personId: selectedPersonId } = resolveMemoryView(
    memoryView,
    focusPerson ?? null
  )
  const setQuery = (next: string) => {
    setMemoryView((current) =>
      setMemoryQuery(current, focusPerson ?? null, next)
    )
  }
  const setSelectedPersonId = (next: string) => {
    setMemoryView((current) =>
      selectMemoryPerson(current, focusPerson ?? null, next)
    )
  }
  const [saving, setSaving] = useState(false)
  // One token per async owner: a dialog session or a person's memory timeline.
  const [tokens] = useState(() => new SessionTokens())
  const memoriesLoadedRef = useRef(new Set<string>())
  const pendingMemorySubmitRef = useRef(new Set<string>())
  const pendingDialogSubmitRef = useRef<Record<string, boolean>>({})

  // Guards each dialog against a second submit while its request is in flight.
  const beginDialogSubmit = (key: string): boolean => {
    if (pendingDialogSubmitRef.current[key]) return false
    pendingDialogSubmitRef.current[key] = true
    setSaving(true)
    return true
  }

  const endDialogSubmit = (key: string): void => {
    pendingDialogSubmitRef.current[key] = false
    setSaving(Object.values(pendingDialogSubmitRef.current).some(Boolean))
  }

  // Dialog states
  const [editingPerson, setEditingPerson] = useState<PersonDto | null>(null)
  const [personDialogOpen, setPersonDialogOpen] = useState(false)
  const [linkDialogOpen, setLinkDialogOpen] = useState(false)
  const [identityCandidate, setIdentityCandidate] = useState('manual')
  const [mergePreviewOpen, setMergePreviewOpen] = useState(false)
  const [loreConversationSelection, setLoreConversationSelection] = useState('')
  const [episodeSourceSelection, setEpisodeSourceSelection] = useState('')
  const [personMemories, setPersonMemories] = useState<Record<string, PersonMemoryDto[]>>({})
  // Entry drafts belong to the person they were typed for, so switching person
  // never hands one person's draft to another.
  const [memoryDrafts, setMemoryDrafts] = useState<MemoryDraftMap>({})
  const [postingMemoryIds, setPostingMemoryIds] = useState<string[]>([])
  const [editingMemory, setEditingMemory] = useState<EditingMemory | null>(null)
  const [memoryDialogOpen, setMemoryDialogOpen] = useState(false)

  const [editingLore, setEditingLore] = useState<GroupLoreDto | null>(null)
  const [loreDialogOpen, setLoreDialogOpen] = useState(false)

  const [editingEpisode, setEditingEpisode] = useState<EpisodeDto | null>(null)
  const [episodeDialogOpen, setEpisodeDialogOpen] = useState(false)

  const [deleteTarget, setDeleteTarget] = useState<DeleteTarget | null>(null)

  // Form drafts
  const [personForm, setPersonForm] = useState<PersonFormValues>({
    name: '',
    nickname: '',
    relationship: '',
    summary: '',
    traitsText: '',
  })
  const [identityForm, setIdentityForm] = useState<IdentityFormValues>({
    channel: 'telegram',
    handle: '',
    displayName: '',
  })
  const [loreForm, setLoreForm] = useState<LoreFormValues>({
    phrase: '',
    groupName: '',
    channel: 'telegram',
    meaning: '',
    origin: '',
  })
  const [episodeForm, setEpisodeForm] = useState<EpisodeFormValues>({
    title: '',
    scopeLabel: '',
    channel: 'web',
    summary: '',
  })

  const q = query.trim().toLowerCase()

  const filteredPeople = useMemo(() => {
    if (!q) return people
    return people.filter(
      (p) =>
        p.name.toLowerCase().includes(q) ||
        p.relationship.toLowerCase().includes(q) ||
        p.summary.toLowerCase().includes(q) ||
        p.traits.some((t) => t.toLowerCase().includes(q)) ||
        p.identities.some((id) => id.handle.toLowerCase().includes(q))
    )
  }, [people, q])

  // The person actually shown in the detail panel: filtering can hide
  // `selectedPersonId`, so candidates, drafts and requests all read this one.
  const selectedPerson =
    filteredPeople.find((p) => p.id === selectedPersonId) ??
    filteredPeople[0] ??
    null
  const displayedPersonId = selectedPerson?.id ?? ''

  const identityCandidates = people.flatMap((person) =>
    person.id === displayedPersonId
      ? []
      : person.identities
          .filter((identity) => identity.channel === identityForm.channel)
          .map((identity) => ({ person, identity }))
  )
  const identityOwner = people
    .filter((person) => person.id !== displayedPersonId)
    .find((person) =>
      person.identities.some(
        (identity) =>
          identity.channel === identityForm.channel &&
          identity.handle.trim().toLowerCase() ===
            identityForm.handle.trim().toLowerCase()
      )
    )

  const memoryDraft = readMemoryEntryDraft(
    memoryDrafts,
    displayedPersonId,
    today()
  )
  const selectedMemories = personMemories[displayedPersonId] ?? []
  const postingMemoryEntry = postingMemoryIds.includes(displayedPersonId)

  const filteredLore = useMemo(() => {
    if (!q) return lore
    return lore.filter(
      (l) =>
        l.phrase.toLowerCase().includes(q) ||
        l.meaning.toLowerCase().includes(q) ||
        l.groupName.toLowerCase().includes(q)
    )
  }, [lore, q])

  const filteredEpisodes = useMemo(() => {
    if (!q) return episodes
    return episodes.filter(
      (ep) =>
        ep.title.toLowerCase().includes(q) ||
        ep.summary.toLowerCase().includes(q) ||
        ep.scopeLabel.toLowerCase().includes(q) ||
        (ep.status === 'open'
          ? '进行中'
          : ep.status === 'stale'
            ? '沉寂待确认'
            : '已完结'
        ).includes(q)
    )
  }, [episodes, q])

  // Open dialogs
  const openCreatePerson = () => {
    tokens.begin(DIALOG_PERSON)
    setEditingPerson(null)
    setPersonForm({
      name: '',
      nickname: '',
      relationship: '',
      summary: '',
      traitsText: '',
    })
    setPersonDialogOpen(true)
  }

  const openEditPerson = (person: PersonDto) => {
    tokens.begin(DIALOG_PERSON)
    setEditingPerson(person)
    setPersonForm({
      name: person.name,
      nickname: person.nickname ?? '',
      relationship: person.relationship,
      summary: person.summary,
      traitsText: person.traits.join('，'),
    })
    setPersonDialogOpen(true)
  }

  const submitPerson = async () => {
    if (!personForm.name.trim()) {
      toast.error('请填写称呼或姓名')
      return
    }
    const traits = personForm.traitsText
      .split(/[,，、\n]/)
      .map((s) => s.trim())
      .filter(Boolean)

    const req: UpsertPersonRequest = {
      name: personForm.name.trim(),
      nickname: personForm.nickname.trim() || null,
      relationship: personForm.relationship.trim() || '常驻群友',
      summary: personForm.summary.trim(),
      traits,
    }

    const editing = editingPerson
    const session = tokens.current(DIALOG_PERSON)
    if (!beginDialogSubmit(DIALOG_PERSON)) return
    try {
      const saved = editing
        ? await onUpdatePerson(editing.id, req)
        : await onCreatePerson(req)
      // The dialog may have been cancelled and reopened while the save was in
      // flight; a late result must not close or retarget the new session.
      if (tokens.isCurrent(DIALOG_PERSON, session)) {
        setSelectedPersonId(saved.id)
        setPersonDialogOpen(false)
      }
      toast.success(editing ? '人物档案已更新' : '已添加人物档案')
    } catch (err) {
      toast.error(err instanceof Error ? err.message : '保存失败')
    } finally {
      endDialogSubmit(DIALOG_PERSON)
    }
  }

  const openLinkDialog = () => {
    tokens.begin(DIALOG_LINK)
    setIdentityCandidate('manual')
    setIdentityForm({ channel: 'telegram', handle: '', displayName: '' })
    setLinkDialogOpen(true)
  }

  const submitIdentity = async () => {
    if (!selectedPerson || !identityForm.handle.trim()) {
      toast.error('请填写平台账号或 ID')
      return
    }
    if (identityOwner) {
      toast.error('这个账号已属于其他人物，请确认合并档案')
      setMergePreviewOpen(true)
      return
    }
    const person = selectedPerson
    const session = tokens.current(DIALOG_LINK)
    if (!beginDialogSubmit(DIALOG_LINK)) return
    try {
      await onLinkIdentity(person.id, {
        channel: identityForm.channel,
        handle: identityForm.handle.trim(),
        displayName: identityForm.displayName.trim() || null,
      })
      if (tokens.isCurrent(DIALOG_LINK, session)) {
        setIdentityForm({ channel: 'telegram', handle: '', displayName: '' })
        setIdentityCandidate('manual')
        setLinkDialogOpen(false)
      }
      toast.success('已关联跨平台身份')
    } catch (err) {
      toast.error(err instanceof Error ? err.message : '关联失败')
    } finally {
      endDialogSubmit(DIALOG_LINK)
    }
  }

  const confirmMerge = async () => {
    if (!selectedPerson || !identityOwner) return
    const target = selectedPerson
    const source = identityOwner
    const session = tokens.current(DIALOG_MERGE)
    if (!beginDialogSubmit(DIALOG_MERGE)) return
    try {
      const merged = await onMergePeople(target.id, source.id)
      // Drop both cached lists instead of stitching them locally: the server is the source
      // of truth, and re-reading it makes any lost event visible immediately.
      tokens.invalidate(memoriesKey(source.id))
      tokens.invalidate(memoriesKey(target.id))
      memoriesLoadedRef.current.delete(source.id)
      memoriesLoadedRef.current.delete(target.id)
      setPersonMemories((current) => {
        const next = { ...current }
        delete next[source.id]
        delete next[target.id]
        return next
      })
      setIdentityCandidate('manual')
      setIdentityForm({ channel: 'telegram', handle: '', displayName: '' })
      if (tokens.isCurrent(DIALOG_MERGE, session)) {
        setSelectedPersonId(merged.id)
        setMergePreviewOpen(false)
        setLinkDialogOpen(false)
      }
      try {
        await loadPersonMemories(merged.id)
        toast.success(`已将「${source.name}」合并到「${target.name}」`)
      } catch (err) {
        toast.error(
          `已合并，但重新读取目标记忆失败：${err instanceof Error ? err.message : '未知错误'}`
        )
      }
    } catch (err) {
      toast.error(err instanceof Error ? err.message : '合并失败')
    } finally {
      endDialogSubmit(DIALOG_MERGE)
    }
  }

  const openCreateLore = () => {
    tokens.begin(DIALOG_LORE)
    setEditingLore(null)
    setLoreConversationSelection('manual')
    setLoreForm({
      phrase: '',
      groupName: '',
      channel: 'telegram',
      meaning: '',
      origin: '',
    })
    setLoreDialogOpen(true)
  }

  const openEditLore = (item: GroupLoreDto) => {
    tokens.begin(DIALOG_LORE)
    setEditingLore(item)
    setLoreConversationSelection(item.conversationId || 'manual')
    setLoreForm({
      phrase: item.phrase,
      groupName: item.groupName,
      channel: item.channel,
      meaning: item.meaning,
      origin: item.origin ?? '',
    })
    setLoreDialogOpen(true)
  }

  const submitLore = async () => {
    if (!loreForm.phrase.trim() || !loreForm.meaning.trim()) {
      toast.error('请填写梗词和含义说明')
      return
    }
    const req: UpsertGroupLoreRequest = {
      phrase: loreForm.phrase.trim(),
      groupName: loreForm.groupName.trim() || '未分组群聊',
      channel: loreForm.channel,
      conversationId: loreConversationSelection !== 'manual' ? loreConversationSelection : null,
      meaning: loreForm.meaning.trim(),
      origin: loreForm.origin.trim() || null,
    }
    const editing = editingLore
    const session = tokens.current(DIALOG_LORE)
    if (!beginDialogSubmit(DIALOG_LORE)) return
    try {
      if (editing) {
        await onUpdateLore(editing.id, req)
        toast.success('群梗已更新')
      } else {
        await onCreateLore(req)
        toast.success('已收录新群梗')
      }
      if (tokens.isCurrent(DIALOG_LORE, session)) setLoreDialogOpen(false)
    } catch (err) {
      toast.error(err instanceof Error ? err.message : '保存失败')
    } finally {
      endDialogSubmit(DIALOG_LORE)
    }
  }

  const openCreateEpisode = () => {
    tokens.begin(DIALOG_EPISODE)
    setEditingEpisode(null)
    setEpisodeSourceSelection('manual')
    setEpisodeForm({
      title: '',
      scopeLabel: '',
      channel: 'web',
      summary: '',
    })
    setEpisodeDialogOpen(true)
  }

  const openEditEpisode = (item: EpisodeDto) => {
    tokens.begin(DIALOG_EPISODE)
    setEditingEpisode(item)
    setEpisodeSourceSelection(
      item.conversationId ? `conversation:${item.conversationId}` : 'manual'
    )
    setEpisodeForm({
      title: item.title,
      scopeLabel: item.scopeLabel,
      channel: item.channel,
      summary: item.summary,
    })
    setEpisodeDialogOpen(true)
  }

  const submitEpisode = async () => {
    if (!episodeForm.title.trim()) {
      toast.error('请填写话题标题')
      return
    }
    const editing = editingEpisode
    const req: UpsertEpisodeRequest = {
      title: episodeForm.title.trim(),
      scopeLabel: episodeForm.scopeLabel.trim() || '私聊',
      channel: episodeForm.channel,
      conversationId: episodeSourceSelection.startsWith('conversation:')
        ? episodeSourceSelection.slice('conversation:'.length)
        : null,
      personId: episodeSourceSelection.startsWith('person:')
        ? episodeSourceSelection.slice('person:'.length)
        : undefined,
      status: editing ? editing.status : 'open',
      summary: episodeForm.summary.trim(),
    }
    const session = tokens.current(DIALOG_EPISODE)
    if (!beginDialogSubmit(DIALOG_EPISODE)) return
    try {
      if (editing) {
        await onUpdateEpisode(editing.id, req)
        toast.success('话题线索已更新')
      } else {
        await onCreateEpisode(req)
        toast.success('已添加话题线索')
      }
      if (tokens.isCurrent(DIALOG_EPISODE, session)) setEpisodeDialogOpen(false)
    } catch (err) {
      toast.error(err instanceof Error ? err.message : '保存失败')
    } finally {
      endDialogSubmit(DIALOG_EPISODE)
    }
  }

  // Reading a person's timeline always takes ownership of that person's token,
  // so a slower response from an earlier request can be dropped.
  const loadPersonMemories = useCallback(
    async (personId: string): Promise<void> => {
      const key = memoriesKey(personId)
      const token = tokens.begin(key)
      try {
        const entries = await api.listPersonMemories(personId)
        if (!tokens.isCurrent(key, token)) return
        memoriesLoadedRef.current.add(personId)
        setPersonMemories((current) => ({ ...current, [personId]: entries }))
      } catch (err) {
        if (!tokens.isCurrent(key, token)) return
        throw err
      }
    },
    [tokens, setPersonMemories]
  )

  useEffect(() => {
    if (!displayedPersonId) return
    const personId = displayedPersonId
    void loadPersonMemories(personId).catch(() => {})
    return () => {
      // Switching person or leaving the page makes the pending read stale.
      tokens.invalidate(memoriesKey(personId))
    }
  }, [displayedPersonId, loadPersonMemories, tokens])

  useEffect(
    () => () => {
      // Leaving the page closes every dialog session, so a save that lands
      // afterwards is dropped instead of writing state nobody sees.
      for (const key of DIALOG_KEYS) tokens.invalidate(key)
    },
    [tokens]
  )

  const updateMemoryDraft = (patch: Partial<MemoryEntryDraft>) => {
    if (!displayedPersonId) return
    const personId = displayedPersonId
    setMemoryDrafts((current) =>
      patchMemoryEntryDraft(current, personId, patch, today())
    )
  }

  const setMemoryPosting = (personId: string, posting: boolean) => {
    if (posting) pendingMemorySubmitRef.current.add(personId)
    else pendingMemorySubmitRef.current.delete(personId)
    setPostingMemoryIds((current) =>
      posting
        ? [...current.filter((id) => id !== personId), personId]
        : current.filter((id) => id !== personId)
    )
  }

  const addLocalMemoryEntry = async () => {
    const person = selectedPerson
    if (!person || pendingMemorySubmitRef.current.has(person.id)) return
    const submitted = readMemoryEntryDraft(memoryDrafts, person.id, today())
    const eventText = submitted.eventText.trim()
    if (!eventText) return
    if (!submitted.eventDate.trim()) {
      toast.error('请选择事件日期')
      return
    }
    const selectedConversation = conversations.find(
      (conversation) => conversation.id === submitted.source
    )
    setMemoryPosting(person.id, true)
    try {
      const created = await api.createPersonMemory(person.id, {
        eventDate: submitted.eventDate,
        eventText,
        sourceLabel: selectedConversation
          ? `${selectedConversation.title} · ${selectedConversation.channel.toUpperCase()}`
          : null,
        conversationId: selectedConversation?.id ?? null,
      })
      // Any read that started before this create would drop the new entry.
      tokens.invalidate(memoriesKey(person.id))
      setPersonMemories((current) => ({
        ...current,
        [person.id]: insertMemoryEntry(current[person.id] ?? [], created),
      }))
      if (!memoriesLoadedRef.current.has(person.id)) {
        void loadPersonMemories(person.id).catch(() => {})
      }
      // Only the version that was submitted is cleared; later edits survive.
      setMemoryDrafts((current) =>
        clearSubmittedMemoryDraft(current, person.id, submitted)
      )
      toast.success('人物记忆已追加')
    } catch (err) {
      toast.error(err instanceof Error ? err.message : '追加人物记忆失败')
    } finally {
      setMemoryPosting(person.id, false)
    }
  }

  const openEditMemory = (entry: PersonMemoryDto) => {
    tokens.begin(DIALOG_MEMORY)
    setEditingMemory({
      personId: entry.personId,
      memoryId: entry.id,
      eventDate: entry.eventDate,
      eventText: entry.eventText,
    })
    setMemoryDialogOpen(true)
  }

  const submitMemoryEdit = async () => {
    if (!editingMemory) return
    const eventText = editingMemory.eventText.trim()
    if (!eventText) {
      toast.error('请填写人物记忆')
      return
    }
    const { personId, memoryId, eventDate } = editingMemory
    const key = memoriesKey(personId)
    const dialogSession = tokens.current(DIALOG_MEMORY)
    if (!beginDialogSubmit(DIALOG_MEMORY)) return
    // Mutations own an entry, not the shared timeline read token. Invalidate
    // reads both before and after the write so an older GET cannot replace a
    // successful local patch, while concurrent writes to other entries remain
    // independently applicable.
    tokens.invalidate(key)
    try {
      const saved = await api.updatePersonMemory(personId, memoryId, {
        eventDate,
        eventText,
      })
      tokens.invalidate(key)
      setPersonMemories((current) => ({
        ...current,
        [personId]: replaceMemoryEntry(current[personId] ?? [], saved),
      }))
      if (tokens.isCurrent(DIALOG_MEMORY, dialogSession)) {
        setMemoryDialogOpen(false)
      }
      toast.success('人物记忆已更新')
    } catch (err) {
      toast.error(err instanceof Error ? err.message : '更新人物记忆失败')
    } finally {
      endDialogSubmit(DIALOG_MEMORY)
    }
  }

  const deleteMemoryEntry = async (personId: string, memoryId: string) => {
    const key = memoriesKey(personId)
    // As with edits, deletion is independent of reads and mutations for other
    // entries in this person's timeline.
    tokens.invalidate(key)
    try {
      await api.deletePersonMemory(personId, memoryId)
      tokens.invalidate(key)
      setPersonMemories((current) => ({
        ...current,
        [personId]: removeMemoryEntry(current[personId] ?? [], memoryId),
      }))
      toast.success('已删除这条人物记忆')
    } catch (err) {
      toast.error(err instanceof Error ? err.message : '删除人物记忆失败')
    }
  }

  const confirmDelete = async () => {
    if (!deleteTarget) return
    try {
      if (deleteTarget.kind === 'memory') {
        await deleteMemoryEntry(deleteTarget.personId, deleteTarget.memoryId)
      } else if (deleteTarget.kind === 'person') {
        await onDeletePerson(deleteTarget.id)
        toast.success(`已遗忘「${deleteTarget.label}」的档案`)
      } else if (deleteTarget.kind === 'lore') {
        await onDeleteLore(deleteTarget.id)
        toast.success(`已删除群梗「${deleteTarget.label}」`)
      } else {
        await onDeleteEpisode(deleteTarget.id)
        toast.success(`已删除话题「${deleteTarget.label}」`)
      }
    } catch (err) {
      toast.error(err instanceof Error ? err.message : '删除失败')
    } finally {
      setDeleteTarget(null)
    }
  }

  const primaryActionLabel =
    activeTab === 'people'
      ? '新建人物'
      : activeTab === 'lore'
        ? '新增群梗'
        : '新增话题'

  const handlePrimaryAction = () => {
    if (activeTab === 'people') openCreatePerson()
    else if (activeTab === 'lore') openCreateLore()
    else openCreateEpisode()
  }

  return (
    <div className="flex h-full flex-col overflow-hidden bg-background">
      <PageHeader
        title="记忆与人"
        tip="浏览、修正或遗忘 BeBot 在对话中沉淀的人物档案、群梗与近期话题。"
        actions={
          <Button size="sm" onClick={handlePrimaryAction}>
            <Plus data-icon="inline-start" />
            {primaryActionLabel}
          </Button>
        }
      />

      {/* Single-level tabs + search toolbar */}
      <Tabs
        value={activeTab}
        onValueChange={(v) => onTabChange(v as MemoryTab)}
        className="flex min-h-0 flex-1 flex-col gap-0"
      >
        <PageSubBar>
          <TabsList>
            <TabsTrigger value="people">
              人物档案 ({people.length})
            </TabsTrigger>
            <TabsTrigger value="lore">群梗库 ({lore.length})</TabsTrigger>
            <TabsTrigger value="episodes">
              近期话题 ({episodes.length})
            </TabsTrigger>
          </TabsList>

          <div className="relative w-full sm:w-64">
            <Search className="pointer-events-none absolute top-1/2 left-2.5 size-3.5 -translate-y-1/2 text-muted-foreground" />
            <Input
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              placeholder="筛选名字、群梗或关键词…"
              className="h-8 bg-card pl-8 text-xs"
            />
          </div>
        </PageSubBar>

        <TabsContent
          value="people"
          className="mt-0 min-h-0 flex-1 overflow-y-auto px-6 py-6 md:px-8 lg:overflow-hidden"
        >
          <PeopleSection
            query={q}
            people={filteredPeople}
            selectedPerson={selectedPerson}
            memoryDraft={memoryDraft}
            memories={selectedMemories}
            conversations={conversations}
            postingMemory={postingMemoryEntry}
            onCreatePerson={openCreatePerson}
            onSelectPerson={setSelectedPersonId}
            onEditPerson={openEditPerson}
            onForgetPerson={(person) =>
              setDeleteTarget({
                kind: 'person',
                id: person.id,
                label: person.name,
              })
            }
            onLinkIdentity={openLinkDialog}
            onUnlinkIdentity={onUnlinkIdentity}
            onMemoryDraftChange={updateMemoryDraft}
            onAddMemory={addLocalMemoryEntry}
            onEditMemory={openEditMemory}
            onDeleteMemory={(entry) =>
              setDeleteTarget({
                kind: 'memory',
                personId: entry.personId,
                memoryId: entry.id,
                label: entry.eventText,
              })
            }
          />
        </TabsContent>

        <TabsContent
          value="lore"
          className="mt-0 min-h-0 flex-1 overflow-y-auto px-6 py-6 md:px-8"
        >
          <LoreSection
            query={q}
            lore={filteredLore}
            onCreate={openCreateLore}
            onEdit={openEditLore}
            onDelete={(item) =>
              setDeleteTarget({
                kind: 'lore',
                id: item.id,
                label: item.phrase,
              })
            }
          />
        </TabsContent>

        <TabsContent
          value="episodes"
          className="mt-0 min-h-0 flex-1 overflow-y-auto px-6 py-6 md:px-8"
        >
          <EpisodeSection
            query={q}
            episodes={filteredEpisodes}
            onCreate={openCreateEpisode}
            onEdit={openEditEpisode}
            onDelete={(item) =>
              setDeleteTarget({
                kind: 'episode',
                id: item.id,
                label: item.title,
              })
            }
            onToggleStatus={async (item) => {
              const nextStatus =
                item.status === 'open'
                  ? 'stale'
                  : item.status === 'stale'
                    ? 'resolved'
                    : 'open'
              try {
                await onToggleEpisodeStatus(item)
                toast.success(
                  nextStatus === 'open'
                    ? '已重新打开话题'
                    : nextStatus === 'stale'
                      ? '已标记为沉寂待确认'
                      : '已标记为完结'
                )
              } catch (err) {
                toast.error(err instanceof Error ? err.message : '操作失败')
              }
            }}
          />
        </TabsContent>
      </Tabs>

      <PersonFormDialog
        open={personDialogOpen}
        editingPerson={editingPerson}
        form={personForm}
        saving={saving}
        onOpenChange={(open) => {
          if (!open) tokens.invalidate(DIALOG_PERSON)
          setPersonDialogOpen(open)
        }}
        onFormChange={(patch) =>
          setPersonForm((current) => ({ ...current, ...patch }))
        }
        onSubmit={submitPerson}
      />

      <PersonMemoryDialog
        open={memoryDialogOpen}
        form={{
          eventDate: editingMemory?.eventDate ?? '',
          eventText: editingMemory?.eventText ?? '',
        }}
        saving={saving}
        onOpenChange={(open) => {
          setMemoryDialogOpen(open)
          if (!open) tokens.invalidate(DIALOG_MEMORY)
        }}
        onFormChange={(patch) =>
          setEditingMemory((current) =>
            current ? { ...current, ...patch } : current
          )
        }
        onSubmit={submitMemoryEdit}
      />

      <IdentityBindingDialog
        open={linkDialogOpen}
        selectedPersonName={selectedPerson?.name}
        identityForm={identityForm}
        identityCandidate={identityCandidate}
        identityCandidates={identityCandidates}
        identityOwner={identityOwner}
        saving={saving}
        onOpenChange={(open) => {
          setLinkDialogOpen(open)
          if (!open) {
            tokens.invalidate(DIALOG_LINK)
            setMergePreviewOpen(false)
          }
        }}
        onChannelChange={(channel) => {
          setIdentityCandidate('manual')
          setIdentityForm({ channel, handle: '', displayName: '' })
        }}
        onCandidateChange={(value) => {
          setIdentityCandidate(value)
          if (value === 'manual') return
          const candidate = identityCandidates.find(
            ({ person, identity }) => `${person.id}:${identity.id}` === value
          )
          if (!candidate) return
          setIdentityForm((form) => ({
            ...form,
            handle: candidate.identity.handle,
            displayName: candidate.identity.displayName,
          }))
        }}
        onHandleChange={(handle) => {
          setIdentityCandidate('manual')
          setIdentityForm((form) => ({ ...form, handle }))
        }}
        onDisplayNameChange={(displayName) => {
          setIdentityForm((form) => ({ ...form, displayName }))
        }}
        onMergePreview={() => setMergePreviewOpen(true)}
        onSubmit={submitIdentity}
      />

      <PersonMergeDialog
        open={mergePreviewOpen}
        selectedPerson={selectedPerson}
        identityOwner={identityOwner}
        saving={saving}
        onOpenChange={(open) => {
          if (!open) tokens.invalidate(DIALOG_MERGE)
          setMergePreviewOpen(open)
        }}
        onConfirm={confirmMerge}
      />

      <LoreDialog
        open={loreDialogOpen}
        editingLore={editingLore}
        form={loreForm}
        conversationSelection={loreConversationSelection}
        conversations={conversations}
        saving={saving}
        onOpenChange={(open) => {
          if (!open) tokens.invalidate(DIALOG_LORE)
          setLoreDialogOpen(open)
        }}
        onFormChange={(patch) =>
          setLoreForm((current) => ({ ...current, ...patch }))
        }
        onConversationSelectionChange={setLoreConversationSelection}
        onClearConversation={() => setLoreConversationSelection('manual')}
        onSubmit={submitLore}
      />

      <EpisodeDialog
        open={episodeDialogOpen}
        editingEpisode={editingEpisode}
        form={episodeForm}
        sourceSelection={episodeSourceSelection}
        conversations={conversations}
        people={people}
        saving={saving}
        onOpenChange={(open) => {
          if (!open) tokens.invalidate(DIALOG_EPISODE)
          setEpisodeDialogOpen(open)
        }}
        onFormChange={(patch) =>
          setEpisodeForm((current) => ({ ...current, ...patch }))
        }
        onSourceSelectionChange={setEpisodeSourceSelection}
        onClearSource={() => setEpisodeSourceSelection('manual')}
        onSubmit={submitEpisode}
      />

      <AlertDialog
        open={!!deleteTarget}
        onOpenChange={(open) => !open && setDeleteTarget(null)}
      >
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>
              {deleteTarget?.kind === 'memory'
                ? '确认删除这条人物记忆？'
                : '确认删除这条记忆？'}
            </AlertDialogTitle>
            <AlertDialogDescription>
              {deleteTarget?.kind === 'memory'
                ? `将永久移除「${deleteTarget.label}」，删除后它不再作为当前有效记忆参与检索。已经发出的历史消息里的记忆快照不会被改动，手动回填历史时仍可能重新提炼出这段内容。`
                : `将永久移除「${deleteTarget?.label}」，之后 BeBot 不会再在对话中主动提起它。`}
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel>取消</AlertDialogCancel>
            <AlertDialogAction onClick={() => void confirmDelete()}>
              确认删除
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </div>
  )
}
