import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { toast } from 'sonner'
import { ConfirmDialog } from '@/components/ConfirmDialog'
import { Plus, Search } from '@/components/icons'
import { PageHeader, PageSubBar } from '@/components/layout/PageShell'
import { EpisodeDialog } from '@/components/memory/EpisodeDialog'
import { EpisodeSection } from '@/components/memory/EpisodeSection'
import { IdentityBindingDialog } from '@/components/memory/IdentityBindingDialog'
import { LoreDialog } from '@/components/memory/LoreDialog'
import { LoreSection } from '@/components/memory/LoreSection'
import { PeopleSection } from '@/components/memory/PeopleSection'
import { PersonFormDialog } from '@/components/memory/PersonFormDialog'
import { PersonMemoryDialog } from '@/components/memory/PersonMemoryDialog'
import { PersonMergeDialog } from '@/components/memory/PersonMergeDialog'
import type { EpisodeFormValues, IdentityFormValues, LoreFormValues, PersonFormValues, PersonMemoryFormValues } from '@/components/memory/types'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Tabs, TabsContent, TabsList, TabsTrigger } from '@/components/ui/tabs'
import { api } from '@/lib/api'
import { errorMessage } from '@/lib/errors'
import {
  clearSubmittedMemoryDraft, insertMemoryEntry, patchMemoryEntryDraft,
  readMemoryEntryDraft, removeMemoryEntry, replaceMemoryEntry,
  type MemoryDraftMap, type MemoryEntryDraft,
} from '@/lib/memoryDrafts'
import { initialMemoryView, resolveMemoryView, selectMemoryPerson, setMemoryQuery, type MemoryFocusRequest, type MemoryViewState } from '@/lib/memoryFocus'
import { SessionTokens } from '@/lib/sessionTokens'
import type {
  ConversationDto, EpisodeDto, GroupLoreDto, LinkIdentityRequest, PersonDto,
  PersonMemoryDto, UpsertEpisodeRequest, UpsertGroupLoreRequest, UpsertPersonRequest,
} from '@/types/domain'

export type MemoryTab = 'people' | 'lore' | 'episodes'

const D = { person: 'dialog:person', link: 'dialog:link', merge: 'dialog:merge', lore: 'dialog:lore', episode: 'dialog:episode', memory: 'dialog:memory' } as const
const DIALOG_KEYS = Object.values(D)
const memoriesKey = (personId: string) => `memories:${personId}`

interface EditingMemory extends PersonMemoryFormValues { personId: string; memoryId: string }
type DeleteTarget =
  | { kind: 'person' | 'lore' | 'episode'; id: string; label: string }
  | { kind: 'memory'; personId: string; memoryId: string; label: string }

const today = () => {
  const d = new Date()
  return new Date(d.getTime() - d.getTimezoneOffset() * 60_000).toISOString().slice(0, 10)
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
  onLinkIdentity: (personId: string, req: LinkIdentityRequest) => Promise<PersonDto>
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
  activeTab, onTabChange, focusPerson, people, lore, episodes, conversations,
  onCreatePerson, onUpdatePerson, onDeletePerson, onLinkIdentity, onMergePeople, onUnlinkIdentity,
  onCreateLore, onUpdateLore, onDeleteLore, onCreateEpisode, onUpdateEpisode, onDeleteEpisode, onToggleEpisodeStatus,
}: MemoryPageProps) {
  const [memoryView, setMemoryView] = useState<MemoryViewState>(() => initialMemoryView(people, focusPerson ?? null))
  const { query, personId: selectedPersonId } = resolveMemoryView(memoryView, focusPerson ?? null)
  const setQuery = (next: string) => setMemoryView((c) => setMemoryQuery(c, focusPerson ?? null, next))
  const setSelectedPersonId = (next: string) => setMemoryView((c) => selectMemoryPerson(c, focusPerson ?? null, next))

  const [saving, setSaving] = useState(false)
  const [tokens] = useState(() => new SessionTokens())
  const memoriesLoadedRef = useRef(new Set<string>())
  const pendingMemorySubmitRef = useRef(new Set<string>())
  const pendingDialogSubmitRef = useRef<Record<string, boolean>>({})

  const runDialog = async (key: string, work: (session: number) => Promise<void>, fallbackErr: string) => {
    if (pendingDialogSubmitRef.current[key]) return
    pendingDialogSubmitRef.current[key] = true
    setSaving(true)
    const session = tokens.current(key)
    try { await work(session) }
    catch (err) { toast.error(errorMessage(err, fallbackErr)) }
    finally {
      pendingDialogSubmitRef.current[key] = false
      setSaving(Object.values(pendingDialogSubmitRef.current).some(Boolean))
    }
  }

  const [editingPerson, setEditingPerson] = useState<PersonDto | null>(null)
  const [personDialogOpen, setPersonDialogOpen] = useState(false)
  const [linkDialogOpen, setLinkDialogOpen] = useState(false)
  const [identityCandidate, setIdentityCandidate] = useState('manual')
  const [mergePreviewOpen, setMergePreviewOpen] = useState(false)
  const [loreConvSel, setLoreConvSel] = useState('')
  const [episodeSrcSel, setEpisodeSrcSel] = useState('')
  const [personMemories, setPersonMemories] = useState<Record<string, PersonMemoryDto[]>>({})
  const [memoryDrafts, setMemoryDrafts] = useState<MemoryDraftMap>({})
  const [postingMemoryIds, setPostingMemoryIds] = useState<string[]>([])
  const [editingMemory, setEditingMemory] = useState<EditingMemory | null>(null)
  const [memoryDialogOpen, setMemoryDialogOpen] = useState(false)
  const [editingLore, setEditingLore] = useState<GroupLoreDto | null>(null)
  const [loreDialogOpen, setLoreDialogOpen] = useState(false)
  const [editingEpisode, setEditingEpisode] = useState<EpisodeDto | null>(null)
  const [episodeDialogOpen, setEpisodeDialogOpen] = useState(false)
  const [deleteTarget, setDeleteTarget] = useState<DeleteTarget | null>(null)

  const [personForm, setPersonForm] = useState<PersonFormValues>({ name: '', nickname: '', relationship: '', summary: '', traitsText: '' })
  const [identityForm, setIdentityForm] = useState<IdentityFormValues>({ channel: 'telegram', handle: '', displayName: '' })
  const [loreForm, setLoreForm] = useState<LoreFormValues>({ phrase: '', groupName: '', channel: 'telegram', meaning: '', origin: '' })
  const [episodeForm, setEpisodeForm] = useState<EpisodeFormValues>({ title: '', scopeLabel: '', channel: 'web', summary: '' })

  const q = query.trim().toLowerCase()
  const filteredPeople = useMemo(() => !q ? people : people.filter((p) =>
    p.name.toLowerCase().includes(q) || p.relationship.toLowerCase().includes(q) || p.summary.toLowerCase().includes(q) ||
    p.traits.some((t) => t.toLowerCase().includes(q)) || p.identities.some((id) => id.handle.toLowerCase().includes(q))
  ), [people, q])

  const selectedPerson = filteredPeople.find((p) => p.id === selectedPersonId) ?? filteredPeople[0] ?? null
  const displayedPersonId = selectedPerson?.id ?? ''

  const identityCandidates = people.flatMap((person) =>
    person.id === displayedPersonId ? [] : person.identities.filter((id) => id.channel === identityForm.channel).map((identity) => ({ person, identity }))
  )
  const identityOwner = people
    .filter((person) => person.id !== displayedPersonId)
    .find((person) => person.identities.some((id) => id.channel === identityForm.channel && id.handle.trim().toLowerCase() === identityForm.handle.trim().toLowerCase()))

  const memoryDraft = readMemoryEntryDraft(memoryDrafts, displayedPersonId, today())
  const selectedMemories = personMemories[displayedPersonId] ?? []
  const postingMemoryEntry = postingMemoryIds.includes(displayedPersonId)

  const filteredLore = useMemo(() => !q ? lore : lore.filter((l) =>
    l.phrase.toLowerCase().includes(q) || l.meaning.toLowerCase().includes(q) || l.groupName.toLowerCase().includes(q)
  ), [lore, q])

  const filteredEpisodes = useMemo(() => !q ? episodes : episodes.filter((ep) =>
    ep.title.toLowerCase().includes(q) || ep.summary.toLowerCase().includes(q) || ep.scopeLabel.toLowerCase().includes(q) ||
    (ep.status === 'open' ? '进行中' : ep.status === 'stale' ? '沉寂待确认' : '已完结').includes(q)
  ), [episodes, q])

  const loadPersonMemories = useCallback(async (personId: string): Promise<void> => {
    const key = memoriesKey(personId)
    const token = tokens.begin(key)
    try {
      const entries = await api.listPersonMemories(personId)
      if (!tokens.isCurrent(key, token)) return
      memoriesLoadedRef.current.add(personId)
      setPersonMemories((c) => ({ ...c, [personId]: entries }))
    } catch (err) {
      if (!tokens.isCurrent(key, token)) return
      throw err
    }
  }, [tokens, setPersonMemories])

  useEffect(() => {
    if (!displayedPersonId) return
    const personId = displayedPersonId
    const key = memoriesKey(personId)
    const token = tokens.begin(key)
    void api.listPersonMemories(personId).then(
      (entries) => {
        if (!tokens.isCurrent(key, token)) return
        memoriesLoadedRef.current.add(personId)
        setPersonMemories((c) => ({ ...c, [personId]: entries }))
      },
      () => {}
    )
    return () => { tokens.invalidate(key) }
  }, [displayedPersonId, tokens])

  useEffect(() => () => { for (const key of DIALOG_KEYS) tokens.invalidate(key) }, [tokens])

  const openPersonDialog = (person: PersonDto | null) => {
    tokens.begin(D.person)
    setEditingPerson(person)
    setPersonForm(person
      ? { name: person.name, nickname: person.nickname ?? '', relationship: person.relationship, summary: person.summary, traitsText: person.traits.join('，') }
      : { name: '', nickname: '', relationship: '', summary: '', traitsText: '' })
    setPersonDialogOpen(true)
  }

  const submitPerson = async () => {
    if (!personForm.name.trim()) { toast.error('请填写称呼或姓名'); return }
    const req: UpsertPersonRequest = {
      name: personForm.name.trim(),
      nickname: personForm.nickname.trim() || null,
      relationship: personForm.relationship.trim() || '常驻群友',
      summary: personForm.summary.trim(),
      traits: personForm.traitsText.split(/[,，、\n]/).map((s) => s.trim()).filter(Boolean),
    }
    const editing = editingPerson
    await runDialog(D.person, async (session) => {
      const saved = editing ? await onUpdatePerson(editing.id, req) : await onCreatePerson(req)
      if (tokens.isCurrent(D.person, session)) { setSelectedPersonId(saved.id); setPersonDialogOpen(false) }
      toast.success(editing ? '人物档案已更新' : '已添加人物档案')
    }, '保存失败')
  }

  const openLinkDialog = () => {
    tokens.begin(D.link)
    setIdentityCandidate('manual')
    setIdentityForm({ channel: 'telegram', handle: '', displayName: '' })
    setLinkDialogOpen(true)
  }

  const submitIdentity = async () => {
    if (!selectedPerson || !identityForm.handle.trim()) { toast.error('请填写平台账号或 ID'); return }
    if (identityOwner) { toast.error('这个账号已属于其他人物，请确认合并档案'); setMergePreviewOpen(true); return }
    const person = selectedPerson
    await runDialog(D.link, async (session) => {
      await onLinkIdentity(person.id, { channel: identityForm.channel, handle: identityForm.handle.trim(), displayName: identityForm.displayName.trim() || null })
      if (tokens.isCurrent(D.link, session)) {
        setIdentityForm({ channel: 'telegram', handle: '', displayName: '' })
        setIdentityCandidate('manual')
        setLinkDialogOpen(false)
      }
      toast.success('已关联跨平台身份')
    }, '关联失败')
  }

  const confirmMerge = async () => {
    if (!selectedPerson || !identityOwner) return
    const target = selectedPerson
    const source = identityOwner
    await runDialog(D.merge, async (session) => {
      const merged = await onMergePeople(target.id, source.id)
      for (const id of [source.id, target.id]) { tokens.invalidate(memoriesKey(id)); memoriesLoadedRef.current.delete(id) }
      setPersonMemories((c) => { const n = { ...c }; delete n[source.id]; delete n[target.id]; return n })
      setIdentityCandidate('manual')
      setIdentityForm({ channel: 'telegram', handle: '', displayName: '' })
      if (tokens.isCurrent(D.merge, session)) { setSelectedPersonId(merged.id); setMergePreviewOpen(false); setLinkDialogOpen(false) }
      try {
        await loadPersonMemories(merged.id)
        toast.success(`已将「${source.name}」合并到「${target.name}」`)
      } catch (err) {
        toast.error(`已合并，但重新读取目标记忆失败：${errorMessage(err, '未知错误')}`)
      }
    }, '合并失败')
  }

  const openLoreDialog = (item: GroupLoreDto | null) => {
    tokens.begin(D.lore)
    setEditingLore(item)
    setLoreConvSel(item?.conversationId || 'manual')
    setLoreForm(item
      ? { phrase: item.phrase, groupName: item.groupName, channel: item.channel, meaning: item.meaning, origin: item.origin ?? '' }
      : { phrase: '', groupName: '', channel: 'telegram', meaning: '', origin: '' })
    setLoreDialogOpen(true)
  }

  const submitLore = async () => {
    if (!loreForm.phrase.trim() || !loreForm.meaning.trim()) { toast.error('请填写梗词和含义说明'); return }
    const req: UpsertGroupLoreRequest = {
      phrase: loreForm.phrase.trim(),
      groupName: loreForm.groupName.trim() || '未分组群聊',
      channel: loreForm.channel,
      conversationId: loreConvSel !== 'manual' ? loreConvSel : null,
      meaning: loreForm.meaning.trim(),
      origin: loreForm.origin.trim() || null,
    }
    const editing = editingLore
    await runDialog(D.lore, async (session) => {
      if (editing) { await onUpdateLore(editing.id, req); toast.success('群梗已更新') }
      else { await onCreateLore(req); toast.success('已收录新群梗') }
      if (tokens.isCurrent(D.lore, session)) setLoreDialogOpen(false)
    }, '保存失败')
  }

  const openEpisodeDialog = (item: EpisodeDto | null) => {
    tokens.begin(D.episode)
    setEditingEpisode(item)
    setEpisodeSrcSel(item?.conversationId ? `conversation:${item.conversationId}` : 'manual')
    setEpisodeForm(item
      ? { title: item.title, scopeLabel: item.scopeLabel, channel: item.channel, summary: item.summary }
      : { title: '', scopeLabel: '', channel: 'web', summary: '' })
    setEpisodeDialogOpen(true)
  }

  const submitEpisode = async () => {
    if (!episodeForm.title.trim()) { toast.error('请填写话题标题'); return }
    const editing = editingEpisode
    const req: UpsertEpisodeRequest = {
      title: episodeForm.title.trim(),
      scopeLabel: episodeForm.scopeLabel.trim() || '私聊',
      channel: episodeForm.channel,
      conversationId: episodeSrcSel.startsWith('conversation:') ? episodeSrcSel.slice('conversation:'.length) : null,
      personId: episodeSrcSel.startsWith('person:') ? episodeSrcSel.slice('person:'.length) : undefined,
      status: editing ? editing.status : 'open',
      summary: episodeForm.summary.trim(),
    }
    await runDialog(D.episode, async (session) => {
      if (editing) { await onUpdateEpisode(editing.id, req); toast.success('话题线索已更新') }
      else { await onCreateEpisode(req); toast.success('已添加话题线索') }
      if (tokens.isCurrent(D.episode, session)) setEpisodeDialogOpen(false)
    }, '保存失败')
  }

  const setMemoryPosting = (personId: string, posting: boolean) => {
    if (posting) pendingMemorySubmitRef.current.add(personId)
    else pendingMemorySubmitRef.current.delete(personId)
    setPostingMemoryIds((c) => posting ? [...c.filter((id) => id !== personId), personId] : c.filter((id) => id !== personId))
  }

  const addLocalMemoryEntry = async () => {
    const person = selectedPerson
    if (!person || pendingMemorySubmitRef.current.has(person.id)) return
    const submitted = readMemoryEntryDraft(memoryDrafts, person.id, today())
    const eventText = submitted.eventText.trim()
    if (!eventText) return
    if (!submitted.eventDate.trim()) { toast.error('请选择事件日期'); return }
    const conv = conversations.find((c) => c.id === submitted.source)
    setMemoryPosting(person.id, true)
    try {
      const created = await api.createPersonMemory(person.id, {
        eventDate: submitted.eventDate,
        eventText,
        sourceLabel: conv ? `${conv.title} · ${conv.channel.toUpperCase()}` : null,
        conversationId: conv?.id ?? null,
      })
      tokens.invalidate(memoriesKey(person.id))
      setPersonMemories((c) => ({ ...c, [person.id]: insertMemoryEntry(c[person.id] ?? [], created) }))
      if (!memoriesLoadedRef.current.has(person.id)) void loadPersonMemories(person.id).catch(() => {})
      setMemoryDrafts((c) => clearSubmittedMemoryDraft(c, person.id, submitted))
      toast.success('人物记忆已追加')
    } catch (err) {
      toast.error(errorMessage(err, '追加人物记忆失败'))
    } finally {
      setMemoryPosting(person.id, false)
    }
  }

  const openEditMemory = (entry: PersonMemoryDto) => {
    tokens.begin(D.memory)
    setEditingMemory({ personId: entry.personId, memoryId: entry.id, eventDate: entry.eventDate, eventText: entry.eventText })
    setMemoryDialogOpen(true)
  }

  const submitMemoryEdit = async () => {
    if (!editingMemory) return
    const eventText = editingMemory.eventText.trim()
    if (!eventText) { toast.error('请填写人物记忆'); return }
    const { personId, memoryId, eventDate } = editingMemory
    const key = memoriesKey(personId)
    await runDialog(D.memory, async (session) => {
      tokens.invalidate(key)
      const saved = await api.updatePersonMemory(personId, memoryId, { eventDate, eventText })
      tokens.invalidate(key)
      setPersonMemories((c) => ({ ...c, [personId]: replaceMemoryEntry(c[personId] ?? [], saved) }))
      if (tokens.isCurrent(D.memory, session)) setMemoryDialogOpen(false)
      toast.success('人物记忆已更新')
    }, '更新人物记忆失败')
  }

  const confirmDelete = async () => {
    if (!deleteTarget) return
    try {
      if (deleteTarget.kind === 'memory') {
        const key = memoriesKey(deleteTarget.personId)
        tokens.invalidate(key)
        await api.deletePersonMemory(deleteTarget.personId, deleteTarget.memoryId)
        tokens.invalidate(key)
        setPersonMemories((c) => ({ ...c, [deleteTarget.personId]: removeMemoryEntry(c[deleteTarget.personId] ?? [], deleteTarget.memoryId) }))
        toast.success('已删除这条人物记忆')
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
      toast.error(errorMessage(err, deleteTarget.kind === 'memory' ? '删除人物记忆失败' : '删除失败'))
    } finally {
      setDeleteTarget(null)
    }
  }

  const primaryActionLabel = activeTab === 'people' ? '新建人物' : activeTab === 'lore' ? '新增群梗' : '新增话题'

  return (
    <div className="flex h-full flex-col overflow-hidden bg-background">
      <PageHeader
        title="记忆与人"
        tip="浏览、修正或遗忘 BeBot 在对话中沉淀的人物档案、群梗与近期话题。"
        actions={
          <Button size="sm" onClick={() => activeTab === 'people' ? openPersonDialog(null) : activeTab === 'lore' ? openLoreDialog(null) : openEpisodeDialog(null)}>
            <Plus data-icon="inline-start" />{primaryActionLabel}
          </Button>
        }
      />

      <Tabs value={activeTab} onValueChange={(v) => onTabChange(v as MemoryTab)} className="flex min-h-0 flex-1 flex-col gap-0">
        <PageSubBar>
          <TabsList>
            <TabsTrigger value="people">人物档案 ({people.length})</TabsTrigger>
            <TabsTrigger value="lore">群梗库 ({lore.length})</TabsTrigger>
            <TabsTrigger value="episodes">近期话题 ({episodes.length})</TabsTrigger>
          </TabsList>
          <div className="relative w-full sm:w-64">
            <Search className="pointer-events-none absolute top-1/2 left-2.5 size-3.5 -translate-y-1/2 text-muted-foreground" />
            <Input value={query} onChange={(e) => setQuery(e.target.value)} placeholder="筛选名字、群梗或关键词…" className="h-8 bg-card pl-8 text-xs" />
          </div>
        </PageSubBar>

        <TabsContent value="people" className="mt-0 min-h-0 flex-1 overflow-y-auto px-6 py-6 md:px-8 lg:overflow-hidden">
          <PeopleSection
            query={q} people={filteredPeople} selectedPerson={selectedPerson} memoryDraft={memoryDraft}
            memories={selectedMemories} conversations={conversations} postingMemory={postingMemoryEntry}
            onCreatePerson={() => openPersonDialog(null)} onSelectPerson={setSelectedPersonId}
            onEditPerson={(p) => openPersonDialog(p)}
            onForgetPerson={(p) => setDeleteTarget({ kind: 'person', id: p.id, label: p.name })}
            onLinkIdentity={openLinkDialog} onUnlinkIdentity={onUnlinkIdentity}
            onMemoryDraftChange={(patch: Partial<MemoryEntryDraft>) => displayedPersonId && setMemoryDrafts((c) => patchMemoryEntryDraft(c, displayedPersonId, patch, today()))}
            onAddMemory={addLocalMemoryEntry} onEditMemory={openEditMemory}
            onDeleteMemory={(e) => setDeleteTarget({ kind: 'memory', personId: e.personId, memoryId: e.id, label: e.eventText })}
          />
        </TabsContent>

        <TabsContent value="lore" className="mt-0 min-h-0 flex-1 overflow-y-auto px-6 py-6 md:px-8">
          <LoreSection
            query={q} lore={filteredLore}
            onCreate={() => openLoreDialog(null)} onEdit={(item) => openLoreDialog(item)}
            onDelete={(item) => setDeleteTarget({ kind: 'lore', id: item.id, label: item.phrase })}
          />
        </TabsContent>

        <TabsContent value="episodes" className="mt-0 min-h-0 flex-1 overflow-y-auto px-6 py-6 md:px-8">
          <EpisodeSection
            query={q} episodes={filteredEpisodes}
            onCreate={() => openEpisodeDialog(null)} onEdit={(item) => openEpisodeDialog(item)}
            onDelete={(item) => setDeleteTarget({ kind: 'episode', id: item.id, label: item.title })}
            onToggleStatus={async (item) => {
              const next = item.status === 'open' ? 'stale' : item.status === 'stale' ? 'resolved' : 'open'
              try {
                await onToggleEpisodeStatus(item)
                toast.success(next === 'open' ? '已重新打开话题' : next === 'stale' ? '已标记为沉寂待确认' : '已标记为完结')
              } catch (err) { toast.error(errorMessage(err, '操作失败')) }
            }}
          />
        </TabsContent>
      </Tabs>

      <PersonFormDialog
        open={personDialogOpen} editingPerson={editingPerson} form={personForm} saving={saving}
        onOpenChange={(open) => { if (!open) tokens.invalidate(D.person); setPersonDialogOpen(open) }}
        onFormChange={(patch) => setPersonForm((c) => ({ ...c, ...patch }))} onSubmit={submitPerson}
      />

      <PersonMemoryDialog
        open={memoryDialogOpen} saving={saving}
        form={{ eventDate: editingMemory?.eventDate ?? '', eventText: editingMemory?.eventText ?? '' }}
        onOpenChange={(open) => { setMemoryDialogOpen(open); if (!open) tokens.invalidate(D.memory) }}
        onFormChange={(patch) => setEditingMemory((c) => (c ? { ...c, ...patch } : c))} onSubmit={submitMemoryEdit}
      />

      <IdentityBindingDialog
        open={linkDialogOpen} selectedPersonName={selectedPerson?.name} identityForm={identityForm}
        identityCandidate={identityCandidate} identityCandidates={identityCandidates} identityOwner={identityOwner} saving={saving}
        onOpenChange={(open) => { setLinkDialogOpen(open); if (!open) { tokens.invalidate(D.link); setMergePreviewOpen(false) } }}
        onChannelChange={(channel) => { setIdentityCandidate('manual'); setIdentityForm({ channel, handle: '', displayName: '' }) }}
        onCandidateChange={(value) => {
          setIdentityCandidate(value)
          if (value === 'manual') return
          const match = identityCandidates.find(({ person, identity }) => `${person.id}:${identity.id}` === value)
          if (match) setIdentityForm((f) => ({ ...f, handle: match.identity.handle, displayName: match.identity.displayName }))
        }}
        onHandleChange={(handle) => { setIdentityCandidate('manual'); setIdentityForm((f) => ({ ...f, handle })) }}
        onDisplayNameChange={(displayName) => setIdentityForm((f) => ({ ...f, displayName }))}
        onMergePreview={() => setMergePreviewOpen(true)} onSubmit={submitIdentity}
      />

      <PersonMergeDialog
        open={mergePreviewOpen} selectedPerson={selectedPerson} identityOwner={identityOwner} saving={saving}
        onOpenChange={(open) => { if (!open) tokens.invalidate(D.merge); setMergePreviewOpen(open) }} onConfirm={confirmMerge}
      />

      <LoreDialog
        open={loreDialogOpen} editingLore={editingLore} form={loreForm} conversationSelection={loreConvSel}
        conversations={conversations} saving={saving}
        onOpenChange={(open) => { if (!open) tokens.invalidate(D.lore); setLoreDialogOpen(open) }}
        onFormChange={(patch) => setLoreForm((c) => ({ ...c, ...patch }))}
        onConversationSelectionChange={setLoreConvSel} onClearConversation={() => setLoreConvSel('manual')} onSubmit={submitLore}
      />

      <EpisodeDialog
        open={episodeDialogOpen} editingEpisode={editingEpisode} form={episodeForm} sourceSelection={episodeSrcSel}
        conversations={conversations} people={people} saving={saving}
        onOpenChange={(open) => { if (!open) tokens.invalidate(D.episode); setEpisodeDialogOpen(open) }}
        onFormChange={(patch) => setEpisodeForm((c) => ({ ...c, ...patch }))}
        onSourceSelectionChange={setEpisodeSrcSel} onClearSource={() => setEpisodeSrcSel('manual')} onSubmit={submitEpisode}
      />

      <ConfirmDialog
        open={!!deleteTarget}
        onOpenChange={(open) => !open && setDeleteTarget(null)}
        title={deleteTarget?.kind === 'memory' ? '确认删除这条人物记忆？' : '确认删除这条记忆？'}
        description={
          deleteTarget?.kind === 'memory'
            ? `将永久移除「${deleteTarget.label}」，删除后它不再作为当前有效记忆参与检索。已经发出的历史消息里的记忆快照不会被改动，手动回填历史时仍可能重新提炼出这段内容。`
            : `将永久移除「${deleteTarget?.label ?? ''}」，之后 BeBot 不会再在对话中主动提起它。`
        }
        confirmLabel="确认删除"
        onConfirm={() => void confirmDelete()}
      />
    </div>
  )
}
