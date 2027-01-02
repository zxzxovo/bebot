import { useState } from 'react'
import { toast } from 'sonner'
import { Clock, LoaderCircle, Plus, Sparkles } from '@/components/icons'
import { PageHeader, PageSubBar } from '@/components/layout/PageShell'
import { SoulBackfillDialog } from '@/components/soul/SoulBackfillDialog'
import { SoulCapabilitiesTab } from '@/components/soul/SoulCapabilitiesTab'
import { SoulChatPoliciesTab } from '@/components/soul/SoulChatPoliciesTab'
import { SoulMemoryDigestTab, type DigestNumberKey } from '@/components/soul/SoulMemoryDigestTab'
import { SoulPersonaTab } from '@/components/soul/SoulPersonaTab'
import { SoulPolicyDialog, type PolicyAdvancedForm } from '@/components/soul/SoulPolicyDialog'
import { SoulRoutineConfirmDialogs } from '@/components/soul/SoulRoutineConfirmDialogs'
import { SoulRoutineDialog, type RoutineHistory } from '@/components/soul/SoulRoutineDialog'
import { Button } from '@/components/ui/button'
import { Tabs, TabsList, TabsTrigger } from '@/components/ui/tabs'
import { errorMessage } from '@/lib/errors'
import { parseAllIntFields, parseIntField, type IntFieldBounds } from '@/lib/intInput'
import { buildRoutineScheduleSpec, defaultRoutineScheduleForm, routineScheduleFormFrom, type RoutineScheduleForm } from '@/lib/routineSchedule'
import { describeTrialFailure, describeTrialResult, trialMessageOf } from '@/lib/routineTrial'
import { SessionTokens } from '@/lib/sessionTokens'
import type * as T from '@/types/domain'

interface SoulPageProps {
  soul: T.SoulConfigDto | null
  chatPolicyOverview: T.ChatPolicyOverviewDto | null
  memoryDigestConfig: T.MemoryDigestConfigDto | null
  tools: T.ToolSettingDto[]
  routines: T.RoutineDto[]
  conversations: T.ConversationDto[]
  onSaveSoul: (req: T.UpdateSoulConfigRequest) => Promise<T.SoulConfigDto>
  onUpdateChatAccessConfig: (req: T.UpdateChatAccessConfigRequest) => Promise<T.ChatPolicyOverviewDto>
  onAddChatAccessEntry: (req: T.AddChatAccessEntryRequest) => Promise<T.ChatPolicyOverviewDto>
  onRemoveChatAccessEntry: (id: string) => Promise<T.ChatPolicyOverviewDto>
  onUpdateChatPolicy: (req: T.UpdateChatPolicyRequest) => Promise<T.ChatPolicyDto>
  onSaveMemoryDigestConfig: (req: T.MemoryDigestConfigDto) => Promise<T.MemoryDigestConfigDto>
  onTriggerMemoryDigestNow: () => Promise<T.TriggerMemoryDigestResponse>
  onBackfillMemoryDigest: (req: T.BackfillMemoryDigestRequest) => Promise<T.BackfillMemoryDigestResponse>
  onToggleTool: (name: string, enabled: boolean) => Promise<void>
  onUpdateToolConfig: (name: string, config: NonNullable<T.UpdateToolSettingRequest['config']>) => Promise<void>
  onCreateRoutine: (req: T.UpsertRoutineRequest) => Promise<T.RoutineDto>
  onUpdateRoutine: (id: string, req: T.UpsertRoutineRequest) => Promise<T.RoutineDto>
  onToggleRoutine: (id: string, enabled: boolean) => Promise<void>
  onDeleteRoutine: (id: string) => Promise<void>
  onRunRoutineNow: (id: string) => Promise<T.ChatMessageDto | void>
  onGoConnections?: () => void
  onOpenConversation?: (conversationId: string) => void
}

const DEFAULT_DIGEST: T.MemoryDigestConfigDto = {
  messageTriggerEnabled: true, messageTriggerCount: 50, contextEnabled: true, contextLimitMode: 'messages',
  contextMessageCount: 24, contextTokenLimit: 8, timerTriggerEnabled: false, timerIntervalValue: 6,
  timerIntervalUnit: 'hours', timerDailyTime: '03:00', timerDedupHours: 5,
  extractPeople: true, extractLore: true, extractEpisodes: true, maxMessagesPerDigest: 50,
}

const DEFAULT_ADV: PolicyAdvancedForm = {
  triggerKeywords: '', contextHistoryLimit: '0', replyLength: 'global', customInstruction: '',
  allowTools: true, allowImageGen: true, allowRoutineTools: true, enableMemoryDigest: true, allowCrossChatMemory: true,
}

const COOLDOWN_BOUNDS: IntFieldBounds = { min: 0, max: 86400, label: '主动冷却（秒）' }
const DAILY_LIMIT_BOUNDS: IntFieldBounds = { min: 0, max: 500, label: '每日主动上限' }
const CONTEXT_HISTORY_BOUNDS: IntFieldBounds = {
  min: 0, max: 80, label: '上下文条数',
  reject: { from: 1, to: 3, message: '上下文条数填 0 表示沿用全局，或填 4–80 之间的整数' },
}
const DIGEST_BOUNDS: Record<DigestNumberKey, IntFieldBounds> = {
  messageTriggerCount: { min: 1, max: 500, label: '消息触发条数' },
  contextMessageCount: { min: 1, max: 200, label: '上下文消息条数' },
  contextTokenLimit: { min: 1, max: 200, label: '上下文 token 上限' },
  timerIntervalValue: { min: 1, max: 30, label: '定时运行周期' },
  timerDedupHours: { min: 0, max: 168, label: '近期已整理跳过窗口（小时）' },
  maxMessagesPerDigest: { min: 10, max: 200, label: '单批提炼消息上限' },
}
const DIGEST_NUM_KEYS = Object.keys(DIGEST_BOUNDS) as DigestNumberKey[]
const D = { policy: 'dialog:policy', routine: 'dialog:routine', backfill: 'dialog:backfill' } as const

function defaultLocalOnceSpec(): string {
  const d = new Date(Date.now() + 30 * 60_000)
  const p = (n: number) => String(n).padStart(2, '0')
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}`
}

export function SoulPage({
  soul, chatPolicyOverview, memoryDigestConfig, tools, routines, conversations,
  onSaveSoul, onUpdateChatAccessConfig, onAddChatAccessEntry, onRemoveChatAccessEntry, onUpdateChatPolicy,
  onSaveMemoryDigestConfig, onTriggerMemoryDigestNow, onBackfillMemoryDigest,
  onToggleTool, onUpdateToolConfig, onCreateRoutine, onUpdateRoutine, onToggleRoutine, onDeleteRoutine, onRunRoutineNow,
  onGoConnections, onOpenConversation,
}: SoulPageProps) {
  const [tab, setTab] = useState<'persona' | 'chat_policies' | 'memory_digest' | 'capabilities'>('persona')
  const [tokens] = useState(() => new SessionTokens())

  const accessMode: T.ChatAccessMode = chatPolicyOverview?.accessMode ?? 'auto'
  const manualListMode: T.ChatListMode = chatPolicyOverview?.manualListMode ?? 'whitelist'
  const chatPolicies = chatPolicyOverview?.policies ?? []
  const activeAccessEntries = manualListMode === 'whitelist' ? (chatPolicyOverview?.whitelist ?? []) : (chatPolicyOverview?.blacklist ?? [])

  // Persona
  const [soulDraft, setSoulDraft] = useState<{
    botName: string; persona: string; speakingStyle: string; boundaries: string
    quietEnabled: boolean; quietStart: string; quietEnd: string
  } | null>(null)
  const [savingSoul, setSavingSoul] = useState(false)
  const currentSoulForm = soulDraft ?? {
    botName: soul?.botName ?? 'BeBot', persona: soul?.persona ?? '', speakingStyle: soul?.speakingStyle ?? '',
    boundaries: soul?.boundaries ?? '', quietEnabled: Boolean(soul?.quietHoursStart && soul?.quietHoursEnd),
    quietStart: soul?.quietHoursStart ?? '23:00', quietEnd: soul?.quietHoursEnd ?? '08:00',
  }
  const updateSoulField = <K extends keyof typeof currentSoulForm>(key: K, value: (typeof currentSoulForm)[K]) =>
    setSoulDraft((prev) => ({ ...(prev ?? currentSoulForm), [key]: value }))

  const soulDirty = !!soul && !!soulDraft && (
    soulDraft.botName.trim() !== soul.botName || soulDraft.persona.trim() !== soul.persona ||
    soulDraft.speakingStyle.trim() !== soul.speakingStyle || soulDraft.boundaries.trim() !== soul.boundaries ||
    (soulDraft.quietEnabled ? soulDraft.quietStart : null) !== (soul.quietHoursStart ?? null) ||
    (soulDraft.quietEnabled ? soulDraft.quietEnd : null) !== (soul.quietHoursEnd ?? null)
  )

  const handleSaveSoul = async () => {
    setSavingSoul(true)
    try {
      await onSaveSoul({
        botName: currentSoulForm.botName.trim(), persona: currentSoulForm.persona.trim(),
        speakingStyle: currentSoulForm.speakingStyle.trim(), boundaries: currentSoulForm.boundaries.trim(),
        quietHoursStart: currentSoulForm.quietEnabled ? currentSoulForm.quietStart.trim() : null,
        quietHoursEnd: currentSoulForm.quietEnabled ? currentSoulForm.quietEnd.trim() : null,
        maxToolRounds: null,
      })
      setSoulDraft(null)
      toast.success('人设与风格已保存')
    } catch (err) { toast.error(errorMessage(err, '保存人设失败')) }
    finally { setSavingSoul(false) }
  }

  const handleSaveMaxToolRounds = async (rounds: number) => {
    if (!soul) return
    await onSaveSoul({
      botName: soul.botName, persona: soul.persona, speakingStyle: soul.speakingStyle, boundaries: soul.boundaries,
      quietHoursStart: soul.quietHoursStart, quietHoursEnd: soul.quietHoursEnd, maxToolRounds: rounds,
    })
    toast.success(`单次最大工具调用轮次已保存为 ${rounds} 轮`)
  }

  // Memory Digest
  const [digestDraft, setDigestDraft] = useState<T.MemoryDigestConfigDto | null>(null)
  const [digestNumOverrides, setDigestNumOverrides] = useState<Partial<Record<DigestNumberKey, string>>>({})
  const [savingDigest, setSavingDigest] = useState(false)
  const [triggeringDigest, setTriggeringDigest] = useState(false)
  const [backfill, setBackfill] = useState({ open: false, convId: '', from: '', to: '', busy: false })

  const baseDigest = memoryDigestConfig ?? DEFAULT_DIGEST
  const digestConfig = digestDraft ?? baseDigest
  const digestNumbers = Object.fromEntries(
    DIGEST_NUM_KEYS.map((k) => [k, digestNumOverrides[k] ?? String(baseDigest[k])])
  ) as Record<DigestNumberKey, string>

  const updateDigestField = <K extends keyof T.MemoryDigestConfigDto>(key: K, value: T.MemoryDigestConfigDto[K]) =>
    setDigestDraft((prev) => ({ ...(prev ?? baseDigest), [key]: value }))
  const setDigestNumber = (key: DigestNumberKey, value: string) =>
    setDigestNumOverrides((c) => ({ ...c, [key]: value }))

  const digestDirty =
    (!!digestDraft && (['messageTriggerEnabled', 'contextEnabled', 'contextLimitMode', 'timerTriggerEnabled', 'timerIntervalUnit', 'timerDailyTime', 'extractPeople', 'extractLore', 'extractEpisodes'] as const).some((k) => digestDraft[k] !== baseDigest[k])) ||
    DIGEST_NUM_KEYS.some((k) => digestNumbers[k] !== String(baseDigest[k]))

  const handleSaveDigestConfig = async () => {
    const parsed = parseAllIntFields(Object.fromEntries(
      DIGEST_NUM_KEYS.map((k) => [k, { ...DIGEST_BOUNDS[k], raw: digestNumbers[k] }])
    ) as Record<DigestNumberKey, IntFieldBounds & { raw: string }>)
    if (!parsed.ok) { toast.error(parsed.message); return }
    setSavingDigest(true)
    try {
      await onSaveMemoryDigestConfig({ ...digestConfig, ...parsed.values })
      setDigestNumOverrides({}); setDigestDraft(null)
      toast.success('记忆与上下文设置已保存')
    } catch (err) { toast.error(errorMessage(err, '保存记忆总结设置失败')) }
    finally { setSavingDigest(false) }
  }

  const handleTriggerDigestNow = async () => {
    setTriggeringDigest(true)
    try {
      const res = await onTriggerMemoryDigestNow()
      toast[res.queued > 0 ? 'success' : 'info'](res.message)
    } catch (err) { toast.error(errorMessage(err, '触发记忆总结失败')) }
    finally { setTriggeringDigest(false) }
  }

  const openBackfillDialog = () => {
    tokens.begin(D.backfill)
    setBackfill({ open: true, convId: conversations[0]?.id ?? '', from: '', to: '', busy: false })
  }
  const closeBackfillDialog = () => {
    tokens.invalidate(D.backfill)
    setBackfill((b) => ({ ...b, open: false, busy: false }))
  }
  const handleBackfillDigest = async () => {
    if (!backfill.convId) { toast.error('请选择要补提炼的会话'); return }
    const fromDate = backfill.from ? new Date(backfill.from) : null
    if (!fromDate || Number.isNaN(fromDate.getTime())) { toast.error('请填写有效的起始时间'); return }
    const toDate = backfill.to ? new Date(backfill.to) : null
    if (toDate && Number.isNaN(toDate.getTime())) { toast.error('请填写有效的结束时间'); return }
    if (toDate && toDate < fromDate) { toast.error('结束时间不能早于起始时间'); return }
    const session = tokens.current(D.backfill)
    setBackfill((b) => ({ ...b, busy: true }))
    try {
      const res = await onBackfillMemoryDigest({ conversationId: backfill.convId, from: fromDate.toISOString(), to: toDate ? toDate.toISOString() : null })
      toast.success(res.message)
      if (tokens.isCurrent(D.backfill, session)) setBackfill((b) => ({ ...b, open: false }))
    } catch (err) { toast.error(errorMessage(err, '补提炼失败')) }
    finally { if (tokens.isCurrent(D.backfill, session)) setBackfill((b) => ({ ...b, busy: false })) }
  }

  // Chat access & policy
  const [updatingAccess, setUpdatingAccess] = useState(false)
  const [entry, setEntry] = useState<{ channel: T.ChannelKind; isGroup: boolean; externalId: string; label: string; adding: boolean }>({
    channel: 'telegram', isGroup: true, externalId: '', label: '', adding: false,
  })
  const [policyDlg, setPolicyDlg] = useState<{
    editing: T.ChatPolicyDto | null; mode: T.ChatReplyMode; cooldown: string; dailyLimit: string
    quietEnabled: boolean; quietStart: string; quietEnd: string; adv: PolicyAdvancedForm; saving: boolean
  }>({
    editing: null, mode: 'mention_only', cooldown: '120', dailyLimit: '20',
    quietEnabled: false, quietStart: '23:00', quietEnd: '08:00', adv: DEFAULT_ADV, saving: false,
  })

  const handleChangeAccessMode = async (nextAccessMode: T.ChatAccessMode) => {
    if (nextAccessMode === accessMode || updatingAccess) return
    setUpdatingAccess(true)
    try {
      const updated = await onUpdateChatAccessConfig({ accessMode: nextAccessMode, manualListMode })
      toast.success(accessMode === 'auto' && nextAccessMode === 'manual'
        ? `已切换为手动名单，当前 ${updated.whitelist.length} 个平台聊天已默认加入白名单`
        : '已切换为自动接入模式')
    } catch (err) { toast.error(errorMessage(err, '切换接入策略失败')) }
    finally { setUpdatingAccess(false) }
  }

  const handleChangeManualListMode = async (nextListMode: T.ChatListMode) => {
    if (nextListMode === manualListMode || updatingAccess) return
    setUpdatingAccess(true)
    try {
      await onUpdateChatAccessConfig({ accessMode: 'manual', manualListMode: nextListMode })
      toast.success(nextListMode === 'whitelist' ? '已切换为白名单模式' : '已切换为黑名单模式')
    } catch (err) { toast.error(errorMessage(err, '切换名单模式失败')) }
    finally { setUpdatingAccess(false) }
  }

  const handleAddAccessEntry = async () => {
    const rawId = entry.externalId.trim()
    if (!rawId) { toast.error('请输入平台聊天标识'); return }
    setEntry((e) => ({ ...e, adding: true }))
    try {
      await onAddChatAccessEntry({ listMode: manualListMode, channel: entry.channel, externalId: rawId, isGroup: entry.isGroup, label: entry.label.trim() || null })
      setEntry((e) => ({ ...e, externalId: '', label: '' }))
      toast.success(manualListMode === 'whitelist' ? '已加入白名单' : '已加入黑名单')
    } catch (err) { toast.error(errorMessage(err, '添加名单失败')) }
    finally { setEntry((e) => ({ ...e, adding: false })) }
  }

  const openPolicyDialog = (p: T.ChatPolicyDto) => {
    tokens.begin(D.policy)
    setPolicyDlg({
      editing: p,
      mode: p.isGroup ? p.replyMode : p.replyMode === 'muted' ? 'muted' : 'active',
      cooldown: String(p.cooldownSeconds), dailyLimit: String(p.dailyProactiveLimit),
      quietEnabled: Boolean(p.quietHoursStart && p.quietHoursEnd),
      quietStart: p.quietHoursStart ?? '23:00', quietEnd: p.quietHoursEnd ?? '08:00',
      adv: {
        triggerKeywords: p.triggerKeywords, contextHistoryLimit: String(p.contextHistoryLimit),
        replyLength: p.replyLength, customInstruction: p.customInstruction, allowTools: p.allowTools,
        allowImageGen: p.allowImageGen, allowRoutineTools: p.allowRoutineTools,
        enableMemoryDigest: p.enableMemoryDigest, allowCrossChatMemory: p.allowCrossChatMemory,
      },
      saving: false,
    })
  }
  const closePolicyDialog = () => { tokens.invalidate(D.policy); setPolicyDlg((d) => ({ ...d, editing: null, saving: false })) }

  const handleQuickModeChange = async (p: T.ChatPolicyDto, nextMode: T.ChatReplyMode) => {
    try {
      await onUpdateChatPolicy({
        channel: p.channel, externalId: p.externalId, isGroup: p.isGroup, replyMode: nextMode,
        cooldownSeconds: p.cooldownSeconds, dailyProactiveLimit: p.dailyProactiveLimit,
        quietHoursStart: p.quietHoursStart, quietHoursEnd: p.quietHoursEnd,
        triggerKeywords: null, contextHistoryLimit: null, replyLength: null, customInstruction: null,
        allowTools: null, allowImageGen: null, allowRoutineTools: null, enableMemoryDigest: null, allowCrossChatMemory: null,
      })
      toast.success(`已调整「${p.title}」的聊天策略`)
    } catch (err) { toast.error(errorMessage(err, '更新聊天策略失败')) }
  }

  const handleSavePolicyDialog = async () => {
    const policy = policyDlg.editing
    if (!policy) return
    const cooldown = parseIntField(policyDlg.cooldown, COOLDOWN_BOUNDS)
    if (!cooldown.ok) { toast.error(cooldown.message); return }
    const dailyLimit = parseIntField(policyDlg.dailyLimit, DAILY_LIMIT_BOUNDS)
    if (!dailyLimit.ok) { toast.error(dailyLimit.message); return }
    const historyLimit = parseIntField(policyDlg.adv.contextHistoryLimit, CONTEXT_HISTORY_BOUNDS)
    if (!historyLimit.ok) { toast.error(historyLimit.message); return }
    const session = tokens.current(D.policy)
    setPolicyDlg((d) => ({ ...d, saving: true }))
    try {
      await onUpdateChatPolicy({
        channel: policy.channel, externalId: policy.externalId, isGroup: policy.isGroup, replyMode: policyDlg.mode,
        cooldownSeconds: cooldown.value, dailyProactiveLimit: dailyLimit.value,
        quietHoursStart: policyDlg.quietEnabled ? policyDlg.quietStart.trim() : null,
        quietHoursEnd: policyDlg.quietEnabled ? policyDlg.quietEnd.trim() : null,
        triggerKeywords: policyDlg.adv.triggerKeywords.trim(), contextHistoryLimit: historyLimit.value,
        replyLength: policyDlg.adv.replyLength, customInstruction: policyDlg.adv.customInstruction.trim(),
        allowTools: policyDlg.adv.allowTools, allowImageGen: policyDlg.adv.allowImageGen,
        allowRoutineTools: policyDlg.adv.allowRoutineTools, enableMemoryDigest: policyDlg.adv.enableMemoryDigest,
        allowCrossChatMemory: policyDlg.adv.allowCrossChatMemory,
      })
      if (tokens.isCurrent(D.policy, session)) setPolicyDlg((d) => ({ ...d, editing: null }))
      toast.success('聊天策略已保存')
    } catch (err) { toast.error(errorMessage(err, '保存聊天策略失败')) }
    finally { if (tokens.isCurrent(D.policy, session)) setPolicyDlg((d) => ({ ...d, saving: false })) }
  }

  // Routines
  const [rtDlg, setRtDlg] = useState<{
    open: boolean; editing: T.RoutineDto | null; name: string; convId: string
    schedule: RoutineScheduleForm; prompt: string; saving: boolean
    history: RoutineHistory
  }>(() => ({
    open: false, editing: null, name: '', convId: '', history: { historyYesterday: false, historySources: [] },
    schedule: defaultRoutineScheduleForm('daily', defaultLocalOnceSpec()), prompt: '', saving: false,
  }))
  const [deletingRoutine, setDeletingRoutine] = useState<T.RoutineDto | null>(null)
  const [trialTarget, setTrialTarget] = useState<T.RoutineDto | null>(null)
  const [runningRoutineId, setRunningRoutineId] = useState<string | null>(null)

  const openRoutineDialog = (r: T.RoutineDto | null) => {
    tokens.begin(D.routine)
    setRtDlg({
      open: true, editing: r, name: r?.name ?? '', convId: r?.conversationId ?? (conversations[0]?.id ?? ''),
      schedule: r ? routineScheduleFormFrom(r, defaultLocalOnceSpec()) : defaultRoutineScheduleForm('daily', defaultLocalOnceSpec()),
      history: {
        historyYesterday: r?.historyYesterday ?? false,
        historySources: r?.historyYesterday && r.channel === 'web' ? r.historySources ?? [] : [],
      },
      prompt: r?.prompt ?? '', saving: false,
    })
  }
  const closeRoutineDialog = () => { tokens.invalidate(D.routine); setRtDlg((d) => ({ ...d, open: false, saving: false })) }

  const handleSaveRoutine = async () => {
    if (!rtDlg.name.trim() || !rtDlg.convId || !rtDlg.prompt.trim()) { toast.error('请补全任务名称、目标会话和执行内容'); return }
    const schedule = buildRoutineScheduleSpec(rtDlg.schedule)
    if (!schedule.ok) { toast.error(schedule.message); return }
    const editing = rtDlg.editing
    const req: T.UpsertRoutineRequest = {
      name: rtDlg.name.trim(), conversationId: rtDlg.convId,
      scheduleKind: rtDlg.schedule.kind, scheduleSpec: schedule.spec,
      prompt: rtDlg.prompt.trim(), enabled: editing ? editing.enabled : true,
      ...rtDlg.history,
    }
    const session = tokens.current(D.routine)
    setRtDlg((d) => ({ ...d, saving: true }))
    try {
      if (editing) { await onUpdateRoutine(editing.id, req); toast.success('定时任务已更新') }
      else { await onCreateRoutine(req); toast.success('定时任务已创建') }
      if (tokens.isCurrent(D.routine, session)) setRtDlg((d) => ({ ...d, open: false }))
    } catch (err) { toast.error(errorMessage(err, '保存定时任务失败')) }
    finally { if (tokens.isCurrent(D.routine, session)) setRtDlg((d) => ({ ...d, saving: false })) }
  }

  const handleRunNow = async (r: T.RoutineDto) => {
    if (runningRoutineId) return
    setRunningRoutineId(r.id)
    const action = onOpenConversation ? { label: '去查看', onClick: () => onOpenConversation(r.conversationId) } : undefined
    try {
      const result = describeTrialResult(r.conversationTitle, trialMessageOf(await onRunRoutineNow(r.id)))
      toast[result.severity](result.title, { description: result.description, action })
    } catch (err) {
      const f = describeTrialFailure(err)
      toast.error(f.title, { description: f.description })
    } finally { setRunningRoutineId(null) }
  }

  const headerActions =
    tab === 'persona' ? (
      <Button size="sm" disabled={!soulDirty || savingSoul} onClick={() => void handleSaveSoul()}>{savingSoul ? '保存中…' : '保存设定'}</Button>
    ) : tab === 'memory_digest' ? (
      <>
        <Button variant="outline" size="sm" disabled={conversations.length === 0} onClick={openBackfillDialog}>
          <Clock data-icon="inline-start" />按时间补提炼
        </Button>
        <Button variant="outline" size="sm" disabled={triggeringDigest} onClick={() => void handleTriggerDigestNow()}>
          {triggeringDigest ? <LoaderCircle className="animate-spin" data-icon="inline-start" /> : <Sparkles data-icon="inline-start" />}
          {triggeringDigest ? '触发中…' : '立即总结一次'}
        </Button>
        <Button size="sm" disabled={!digestDirty || savingDigest} onClick={() => void handleSaveDigestConfig()}>{savingDigest ? '保存中…' : '保存设置'}</Button>
      </>
    ) : tab === 'capabilities' ? (
      <Button size="sm" onClick={() => openRoutineDialog(null)} disabled={conversations.length === 0}>
        <Plus data-icon="inline-start" />新建定时任务
      </Button>
    ) : undefined

  return (
    <div className="flex h-full flex-col overflow-hidden bg-background">
      <PageHeader title="灵魂与能力" tip="定义 BeBot 的性格表达、聊天接入与回复策略、后台记忆总结节奏，以及工具与定时任务。" actions={headerActions} />

      <Tabs value={tab} onValueChange={(v) => setTab(v as typeof tab)} className="flex min-h-0 flex-1 flex-col gap-0">
        <PageSubBar>
          <TabsList>
            <TabsTrigger value="persona">人设与风格</TabsTrigger>
            <TabsTrigger value="chat_policies">
              聊天策略{chatPolicies.length > 0 && <span className="ml-1 font-mono text-[11px] text-muted-foreground">{chatPolicies.length}</span>}
            </TabsTrigger>
            <TabsTrigger value="memory_digest">记忆与上下文</TabsTrigger>
            <TabsTrigger value="capabilities">
              工具与定时{routines.length > 0 && <span className="ml-1 font-mono text-[11px] text-muted-foreground">{routines.length}</span>}
            </TabsTrigger>
          </TabsList>
        </PageSubBar>

        <div className="min-h-0 flex-1 overflow-y-auto">
          <SoulPersonaTab currentSoulForm={currentSoulForm} updateSoulField={(k, v) => updateSoulField(k as keyof typeof currentSoulForm, v as never)} />
          <SoulChatPoliciesTab
            accessMode={accessMode} manualListMode={manualListMode} chatPolicyOverview={chatPolicyOverview}
            chatPolicies={chatPolicies} activeAccessEntries={activeAccessEntries} updatingAccess={updatingAccess}
            entryChannel={entry.channel} entryIsGroup={entry.isGroup} entryExternalId={entry.externalId} entryLabel={entry.label} addingEntry={entry.adding}
            onChangeAccessMode={(m) => void handleChangeAccessMode(m)} onChangeManualListMode={(m) => void handleChangeManualListMode(m)}
            onEntryChannelChange={(channel) => setEntry((e) => ({ ...e, channel }))}
            onEntryIsGroupChange={(isGroup) => setEntry((e) => ({ ...e, isGroup }))}
            onEntryExternalIdChange={(externalId) => setEntry((e) => ({ ...e, externalId }))}
            onEntryLabelChange={(label) => setEntry((e) => ({ ...e, label }))}
            onAddAccessEntry={() => void handleAddAccessEntry()}
            onRemoveAccessEntry={(id) => void onRemoveChatAccessEntry(id).then(() => toast.success('已从名单移除'), (err) => toast.error(errorMessage(err, '移除失败')))}
            onOpenPolicyDialog={openPolicyDialog} onQuickModeChange={(p, m) => void handleQuickModeChange(p, m)}
          />
          <SoulMemoryDigestTab digestConfig={digestConfig} digestNumbers={digestNumbers} onUpdateDigestField={updateDigestField} onSetDigestNumber={setDigestNumber} />
          <SoulCapabilitiesTab
            tools={tools} routines={routines} conversations={conversations} maxToolRounds={soul?.maxToolRounds ?? 8}
            onSaveMaxToolRounds={handleSaveMaxToolRounds} onGoConnections={onGoConnections}
            onToggleTool={(n, en) => void onToggleTool(n, en).catch((err) => toast.error(errorMessage(err, '更新工具开关失败')))}
            onUpdateToolConfig={async (name, config) => {
              try { await onUpdateToolConfig(name, config) }
              catch (err) { toast.error(name === 'web_search' ? '保存搜索配置失败，请检查输入后重试' : errorMessage(err, '保存工具配置失败')); throw err }
            }}
            onCreateRoutine={() => openRoutineDialog(null)}
            onToggleRoutine={(id, en) => void onToggleRoutine(id, en).catch((err) => toast.error(errorMessage(err, '切换任务状态失败')))}
            onRunRoutine={setTrialTarget} runningRoutineId={runningRoutineId} onEditRoutine={(r) => openRoutineDialog(r)} onDeleteRoutine={setDeletingRoutine}
          />
        </div>
      </Tabs>

      <SoulPolicyDialog
        editingPolicy={policyDlg.editing} policyMode={policyDlg.mode} policyCooldown={policyDlg.cooldown}
        policyDailyLimit={policyDlg.dailyLimit} policyQuietEnabled={policyDlg.quietEnabled}
        policyQuietStart={policyDlg.quietStart} policyQuietEnd={policyDlg.quietEnd}
        policyAdv={policyDlg.adv} savingPolicy={policyDlg.saving}
        onPolicyModeChange={(mode) => setPolicyDlg((d) => ({ ...d, mode }))}
        onPolicyCooldownChange={(cooldown) => setPolicyDlg((d) => ({ ...d, cooldown }))}
        onPolicyDailyLimitChange={(dailyLimit) => setPolicyDlg((d) => ({ ...d, dailyLimit }))}
        onPolicyQuietEnabledChange={(quietEnabled) => setPolicyDlg((d) => ({ ...d, quietEnabled }))}
        onPolicyQuietStartChange={(quietStart) => setPolicyDlg((d) => ({ ...d, quietStart }))}
        onPolicyQuietEndChange={(quietEnd) => setPolicyDlg((d) => ({ ...d, quietEnd }))}
        onPolicyAdvChange={(patch) => setPolicyDlg((d) => ({ ...d, adv: { ...d.adv, ...patch } }))}
        onClose={closePolicyDialog} onSave={() => void handleSavePolicyDialog()}
      />

      <SoulRoutineDialog
        open={rtDlg.open} editingRoutine={rtDlg.editing} conversations={conversations}
        rtName={rtDlg.name} rtConvId={rtDlg.convId} rtSchedule={rtDlg.schedule} rtPrompt={rtDlg.prompt} savingRoutine={rtDlg.saving}
        onNameChange={(name) => setRtDlg((d) => ({ ...d, name }))}
        onConversationChange={(convId) => setRtDlg((d) => ({ ...d, convId, history: { ...d.history, historySources: [] } }))}
        history={rtDlg.history} onHistoryChange={(history) => setRtDlg((d) => ({ ...d, history }))}
        onScheduleChange={(schedule) => setRtDlg((d) => ({ ...d, schedule }))}
        onScheduleKindChange={(kind) => setRtDlg((d) => ({ ...d, schedule: defaultRoutineScheduleForm(kind, defaultLocalOnceSpec()) }))}
        onPromptChange={(prompt) => setRtDlg((d) => ({ ...d, prompt }))}
        onClose={closeRoutineDialog} onSave={() => void handleSaveRoutine()}
      />

      <SoulRoutineConfirmDialogs
        trialTarget={trialTarget} deletingRoutine={deletingRoutine}
        onCancelTrial={() => setTrialTarget(null)}
        onConfirmTrial={() => { const r = trialTarget; setTrialTarget(null); if (r) void handleRunNow(r) }}
        onCancelDelete={() => setDeletingRoutine(null)}
        onConfirmDelete={() => {
          if (!deletingRoutine) return
          void onDeleteRoutine(deletingRoutine.id).then(() => toast.success('已删除定时任务'), (err) => toast.error(errorMessage(err, '删除定时任务失败'))).finally(() => setDeletingRoutine(null))
        }}
      />

      <SoulBackfillDialog
        open={backfill.open} conversations={conversations} conversationId={backfill.convId}
        from={backfill.from} to={backfill.to} backfilling={backfill.busy}
        onConversationChange={(convId) => setBackfill((b) => ({ ...b, convId }))}
        onFromChange={(from) => setBackfill((b) => ({ ...b, from }))}
        onToChange={(to) => setBackfill((b) => ({ ...b, to }))}
        onClose={closeBackfillDialog} onSubmit={() => void handleBackfillDigest()}
      />
    </div>
  )
}
