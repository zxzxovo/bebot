import { useState } from 'react'
import { Clock, LoaderCircle, Plus, Sparkles } from '@/components/icons'
import { toast } from 'sonner'
import { PageHeader, PageSubBar } from '@/components/layout/PageShell'
import { SoulBackfillDialog } from '@/components/soul/SoulBackfillDialog'
import { SoulCapabilitiesTab } from '@/components/soul/SoulCapabilitiesTab'
import { SoulChatPoliciesTab } from '@/components/soul/SoulChatPoliciesTab'
import { SoulMemoryDigestTab, type DigestNumberKey } from '@/components/soul/SoulMemoryDigestTab'
import { SoulPersonaTab } from '@/components/soul/SoulPersonaTab'
import { SoulPolicyDialog, type PolicyAdvancedForm } from '@/components/soul/SoulPolicyDialog'
import { SoulRoutineConfirmDialogs } from '@/components/soul/SoulRoutineConfirmDialogs'
import { SoulRoutineDialog } from '@/components/soul/SoulRoutineDialog'
import { Button } from '@/components/ui/button'
import { Tabs, TabsList, TabsTrigger } from '@/components/ui/tabs'
import {
  parseAllIntFields,
  parseIntField,
  type IntFieldBounds,
} from '@/lib/intInput'
import {
  buildRoutineScheduleSpec,
  defaultRoutineScheduleForm,
  routineScheduleFormFrom,
  type RoutineScheduleForm,
} from '@/lib/routineSchedule'
import {
  describeTrialFailure,
  describeTrialResult,
  trialMessageOf,
} from '@/lib/routineTrial'
import { SessionTokens } from '@/lib/sessionTokens'
import type {
  AddChatAccessEntryRequest,
  BackfillMemoryDigestRequest,
  BackfillMemoryDigestResponse,
  ChannelKind,
  ChatAccessMode,
  ChatListMode,
  ChatMessageDto,
  ChatPolicyDto,
  ChatPolicyOverviewDto,
  ChatReplyMode,
  ConversationDto,
  MemoryDigestConfigDto,
  RoutineDto,
  SoulConfigDto,
  ToolSettingDto,
  TriggerMemoryDigestResponse,
  UpdateChatAccessConfigRequest,
  UpdateChatPolicyRequest,
  UpdateSoulConfigRequest,
  UpsertRoutineRequest,
  UpdateToolSettingRequest,
} from '@/types/domain'

interface SoulPageProps {
  soul: SoulConfigDto | null
  chatPolicyOverview: ChatPolicyOverviewDto | null
  memoryDigestConfig: MemoryDigestConfigDto | null
  tools: ToolSettingDto[]
  routines: RoutineDto[]
  conversations: ConversationDto[]
  onSaveSoul: (req: UpdateSoulConfigRequest) => Promise<SoulConfigDto>
  onUpdateChatAccessConfig: (
    req: UpdateChatAccessConfigRequest
  ) => Promise<ChatPolicyOverviewDto>
  onAddChatAccessEntry: (
    req: AddChatAccessEntryRequest
  ) => Promise<ChatPolicyOverviewDto>
  onRemoveChatAccessEntry: (id: string) => Promise<ChatPolicyOverviewDto>
  onUpdateChatPolicy: (req: UpdateChatPolicyRequest) => Promise<ChatPolicyDto>
  onSaveMemoryDigestConfig: (
    req: MemoryDigestConfigDto
  ) => Promise<MemoryDigestConfigDto>
  onTriggerMemoryDigestNow: () => Promise<TriggerMemoryDigestResponse>
  onBackfillMemoryDigest: (
    req: BackfillMemoryDigestRequest
  ) => Promise<BackfillMemoryDigestResponse>
  onToggleTool: (name: string, enabled: boolean) => Promise<void>
  onUpdateToolConfig: (
    name: string,
    config: NonNullable<UpdateToolSettingRequest['config']>
  ) => Promise<void>
  onCreateRoutine: (req: UpsertRoutineRequest) => Promise<RoutineDto>
  onUpdateRoutine: (id: string, req: UpsertRoutineRequest) => Promise<RoutineDto>
  onToggleRoutine: (id: string, enabled: boolean) => Promise<void>
  onDeleteRoutine: (id: string) => Promise<void>
  // A trial returns the message it sent so the toast can report delivery.
  // Callers that resolve nothing still compile; the trial then reports
  // delivery as unconfirmed.
  onRunRoutineNow: (id: string) => Promise<ChatMessageDto | void>
  onGoConnections?: () => void
  onOpenConversation?: (conversationId: string) => void
}

const DEFAULT_DIGEST_CONFIG: MemoryDigestConfigDto = {
  messageTriggerEnabled: true,
  messageTriggerCount: 50,
  contextEnabled: true,
  contextLimitMode: 'messages',
  contextMessageCount: 24,
  contextTokenLimit: 8,
  timerTriggerEnabled: false,
  timerIntervalValue: 6,
  timerIntervalUnit: 'hours',
  timerDailyTime: '03:00',
  timerDedupHours: 5,
  extractPeople: true,
  extractLore: true,
  extractEpisodes: true,
  maxMessagesPerDigest: 50,
}

const DEFAULT_ADVANCED_POLICY: PolicyAdvancedForm = {
  triggerKeywords: '',
  contextHistoryLimit: '0',
  replyLength: 'global',
  customInstruction: '',
  allowTools: true,
  allowImageGen: true,
  allowRoutineTools: true,
  enableMemoryDigest: true,
  allowCrossChatMemory: true,
}

// Ranges mirror the clamps in `src/db/soul.rs`.
const COOLDOWN_BOUNDS: IntFieldBounds = {
  min: 0,
  max: 86400,
  label: '主动冷却（秒）',
}
const DAILY_LIMIT_BOUNDS: IntFieldBounds = {
  min: 0,
  max: 500,
  label: '每日主动上限',
}
const CONTEXT_HISTORY_BOUNDS: IntFieldBounds = {
  min: 0,
  max: 80,
  label: '上下文条数',
  reject: {
    from: 1,
    to: 3,
    message: '上下文条数填 0 表示沿用全局，或填 4–80 之间的整数',
  },
}

const DIGEST_NUMBER_BOUNDS: Record<DigestNumberKey, IntFieldBounds> = {
  messageTriggerCount: { min: 1, max: 500, label: '消息触发条数' },
  contextMessageCount: { min: 1, max: 200, label: '上下文消息条数' },
  contextTokenLimit: { min: 1, max: 200, label: '上下文 token 上限' },
  timerIntervalValue: { min: 1, max: 30, label: '定时运行周期' },
  timerDedupHours: { min: 0, max: 168, label: '近期已整理跳过窗口（小时）' },
  maxMessagesPerDigest: { min: 10, max: 200, label: '单批提炼消息上限' },
}

const POLICY_DIALOG = 'dialog:policy'
const ROUTINE_DIALOG = 'dialog:routine'
const BACKFILL_DIALOG = 'dialog:backfill'

function defaultLocalOnceSpec(): string {
  const d = new Date(Date.now() + 30 * 60 * 1000)
  const pad = (n: number) => String(n).padStart(2, '0')
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`
}

export function SoulPage({
  soul,
  chatPolicyOverview,
  memoryDigestConfig,
  tools,
  routines,
  conversations,
  onSaveSoul,
  onUpdateChatAccessConfig,
  onAddChatAccessEntry,
  onRemoveChatAccessEntry,
  onUpdateChatPolicy,
  onSaveMemoryDigestConfig,
  onTriggerMemoryDigestNow,
  onBackfillMemoryDigest,
  onToggleTool,
  onUpdateToolConfig,
  onCreateRoutine,
  onUpdateRoutine,
  onToggleRoutine,
  onDeleteRoutine,
  onRunRoutineNow,
  onGoConnections,
  onOpenConversation,
}: SoulPageProps) {
  const [tab, setTab] = useState<
    'persona' | 'chat_policies' | 'memory_digest' | 'capabilities'
  >('persona')
  // One token per dialog session, so a closed dialog's late result is dropped.
  const [tokens] = useState(() => new SessionTokens())

  const accessMode: ChatAccessMode = chatPolicyOverview?.accessMode ?? 'auto'
  const manualListMode: ChatListMode =
    chatPolicyOverview?.manualListMode ?? 'whitelist'
  const chatPolicies = chatPolicyOverview?.policies ?? []
  const activeAccessEntries =
    manualListMode === 'whitelist'
      ? (chatPolicyOverview?.whitelist ?? [])
      : (chatPolicyOverview?.blacklist ?? [])

  // ── Persona state ──────────────────────────────────────────────────────────
  const [soulDraft, setSoulDraft] = useState<{
    botName: string
    persona: string
    speakingStyle: string
    boundaries: string
    quietEnabled: boolean
    quietStart: string
    quietEnd: string
  } | null>(null)
  const [savingSoul, setSavingSoul] = useState(false)

  const currentSoulForm = soulDraft ?? {
    botName: soul?.botName ?? 'BeBot',
    persona: soul?.persona ?? '',
    speakingStyle: soul?.speakingStyle ?? '',
    boundaries: soul?.boundaries ?? '',
    quietEnabled: Boolean(soul?.quietHoursStart && soul?.quietHoursEnd),
    quietStart: soul?.quietHoursStart ?? '23:00',
    quietEnd: soul?.quietHoursEnd ?? '08:00',
  }

  const updateSoulField = <K extends keyof typeof currentSoulForm>(
    key: K,
    value: (typeof currentSoulForm)[K]
  ) => {
    setSoulDraft((prev) => ({
      ...(prev ?? currentSoulForm),
      [key]: value,
    }))
  }

  const soulDirty =
    !!soul &&
    !!soulDraft &&
    (soulDraft.botName.trim() !== soul.botName ||
      soulDraft.persona.trim() !== soul.persona ||
      soulDraft.speakingStyle.trim() !== soul.speakingStyle ||
      soulDraft.boundaries.trim() !== soul.boundaries ||
      (soulDraft.quietEnabled ? soulDraft.quietStart : null) !==
        (soul.quietHoursStart ?? null) ||
      (soulDraft.quietEnabled ? soulDraft.quietEnd : null) !==
        (soul.quietHoursEnd ?? null))

  const handleSaveSoul = async () => {
    setSavingSoul(true)
    try {
      await onSaveSoul({
        botName: currentSoulForm.botName.trim(),
        persona: currentSoulForm.persona.trim(),
        speakingStyle: currentSoulForm.speakingStyle.trim(),
        boundaries: currentSoulForm.boundaries.trim(),
        quietHoursStart: currentSoulForm.quietEnabled
          ? currentSoulForm.quietStart.trim()
          : null,
        quietHoursEnd: currentSoulForm.quietEnabled
          ? currentSoulForm.quietEnd.trim()
          : null,
        maxToolRounds: null,
      })
      setSoulDraft(null)
      toast.success('人设与风格已保存')
    } catch (err) {
      toast.error(err instanceof Error ? err.message : '保存人设失败')
    } finally {
      setSavingSoul(false)
    }
  }

  const handleSaveMaxToolRounds = async (rounds: number) => {
    if (!soul) return
    await onSaveSoul({
      botName: soul.botName,
      persona: soul.persona,
      speakingStyle: soul.speakingStyle,
      boundaries: soul.boundaries,
      quietHoursStart: soul.quietHoursStart,
      quietHoursEnd: soul.quietHoursEnd,
      maxToolRounds: rounds,
    })
    toast.success(`单次最大工具调用轮次已保存为 ${rounds} 轮`)
  }

  // ── Memory Digest Schedule state ───────────────────────────────────────────
  const [digestDraft, setDigestDraft] = useState<MemoryDigestConfigDto | null>(
    null
  )
  const [savingDigest, setSavingDigest] = useState(false)
  const [triggeringDigest, setTriggeringDigest] = useState(false)
  const [backfillOpen, setBackfillOpen] = useState(false)
  const [backfillConvId, setBackfillConvId] = useState('')
  const [backfillFrom, setBackfillFrom] = useState('')
  const [backfillTo, setBackfillTo] = useState('')
  const [backfilling, setBackfilling] = useState(false)

  const [digestNumberOverrides, setDigestNumberOverrides] = useState<
    Partial<Record<DigestNumberKey, string>>
  >({})
  const savedDigestNumbers = {
    messageTriggerCount: String(memoryDigestConfig?.messageTriggerCount ?? 50),
    contextMessageCount: String(memoryDigestConfig?.contextMessageCount ?? 24),
    contextTokenLimit: String(memoryDigestConfig?.contextTokenLimit ?? 8),
    timerIntervalValue: String(memoryDigestConfig?.timerIntervalValue ?? 6),
    timerDedupHours: String(memoryDigestConfig?.timerDedupHours ?? 5),
    maxMessagesPerDigest: String(memoryDigestConfig?.maxMessagesPerDigest ?? 50),
  }
  const digestNumbers = {
    ...savedDigestNumbers,
    ...digestNumberOverrides,
  }
  const setDigestNumber = (
    key: DigestNumberKey,
    value: string
  ) => {
    // Keep whatever was typed, including an empty string, and validate on save
    // so a legal 0 or an accidental decimal is reported instead of swallowed.
    setDigestNumberOverrides((current) => ({ ...current, [key]: value }))
  }

  const digestConfig: MemoryDigestConfigDto =
    digestDraft ?? memoryDigestConfig ?? DEFAULT_DIGEST_CONFIG

  const updateDigestField = <K extends keyof MemoryDigestConfigDto>(
    key: K,
    value: MemoryDigestConfigDto[K]
  ) => {
    setDigestDraft((prev) => ({
      ...(prev ?? memoryDigestConfig ?? DEFAULT_DIGEST_CONFIG),
      [key]: value,
    }))
  }

  const baseDigest = memoryDigestConfig ?? DEFAULT_DIGEST_CONFIG
  const numberDirty = (value: string, saved: number) => value !== String(saved)
  const digestDirty =
    (!!digestDraft &&
      (digestDraft.messageTriggerEnabled !== baseDigest.messageTriggerEnabled ||
        digestDraft.contextEnabled !== baseDigest.contextEnabled ||
        digestDraft.contextLimitMode !== baseDigest.contextLimitMode ||
        digestDraft.timerTriggerEnabled !== baseDigest.timerTriggerEnabled ||
        digestDraft.timerIntervalUnit !== baseDigest.timerIntervalUnit ||
        digestDraft.timerDailyTime !== baseDigest.timerDailyTime ||
        digestDraft.extractPeople !== baseDigest.extractPeople ||
        digestDraft.extractLore !== baseDigest.extractLore ||
        digestDraft.extractEpisodes !== baseDigest.extractEpisodes)) ||
    numberDirty(digestNumbers.messageTriggerCount, baseDigest.messageTriggerCount) ||
    numberDirty(digestNumbers.contextMessageCount, baseDigest.contextMessageCount) ||
    numberDirty(digestNumbers.contextTokenLimit, baseDigest.contextTokenLimit) ||
    numberDirty(digestNumbers.timerIntervalValue, baseDigest.timerIntervalValue) ||
    numberDirty(digestNumbers.timerDedupHours, baseDigest.timerDedupHours) ||
    numberDirty(digestNumbers.maxMessagesPerDigest, baseDigest.maxMessagesPerDigest)

  const handleSaveDigestConfig = async () => {
    const parsed = parseAllIntFields({
      messageTriggerCount: {
        ...DIGEST_NUMBER_BOUNDS.messageTriggerCount,
        raw: digestNumbers.messageTriggerCount,
      },
      contextMessageCount: {
        ...DIGEST_NUMBER_BOUNDS.contextMessageCount,
        raw: digestNumbers.contextMessageCount,
      },
      contextTokenLimit: {
        ...DIGEST_NUMBER_BOUNDS.contextTokenLimit,
        raw: digestNumbers.contextTokenLimit,
      },
      timerIntervalValue: {
        ...DIGEST_NUMBER_BOUNDS.timerIntervalValue,
        raw: digestNumbers.timerIntervalValue,
      },
      timerDedupHours: {
        ...DIGEST_NUMBER_BOUNDS.timerDedupHours,
        raw: digestNumbers.timerDedupHours,
      },
      maxMessagesPerDigest: {
        ...DIGEST_NUMBER_BOUNDS.maxMessagesPerDigest,
        raw: digestNumbers.maxMessagesPerDigest,
      },
    })
    if (!parsed.ok) {
      toast.error(parsed.message)
      return
    }
    setSavingDigest(true)
    try {
      await onSaveMemoryDigestConfig({ ...digestConfig, ...parsed.values })
      setDigestNumberOverrides({})
      setDigestDraft(null)
      toast.success('记忆与上下文设置已保存')
    } catch (err) {
      toast.error(err instanceof Error ? err.message : '保存记忆总结设置失败')
    } finally {
      setSavingDigest(false)
    }
  }

  const handleTriggerDigestNow = async () => {
    setTriggeringDigest(true)
    try {
      const res = await onTriggerMemoryDigestNow()
      if (res.queued > 0) {
        toast.success(res.message)
      } else {
        toast.info(res.message)
      }
    } catch (err) {
      toast.error(err instanceof Error ? err.message : '触发记忆总结失败')
    } finally {
      setTriggeringDigest(false)
    }
  }

  const openBackfillDialog = () => {
    tokens.begin(BACKFILL_DIALOG)
    setBackfillConvId(conversations[0]?.id ?? '')
    setBackfillFrom('')
    setBackfillTo('')
    setBackfillOpen(true)
  }

  const closeBackfillDialog = () => {
    tokens.invalidate(BACKFILL_DIALOG)
    setBackfilling(false)
    setBackfillOpen(false)
  }

  const handleBackfillDigest = async () => {
    if (!backfillConvId) {
      toast.error('请选择要补提炼的会话')
      return
    }
    const fromDate = backfillFrom ? new Date(backfillFrom) : null
    if (!fromDate || Number.isNaN(fromDate.getTime())) {
      toast.error('请填写有效的起始时间')
      return
    }
    const toDate = backfillTo ? new Date(backfillTo) : null
    if (toDate && Number.isNaN(toDate.getTime())) {
      toast.error('请填写有效的结束时间')
      return
    }
    if (toDate && toDate < fromDate) {
      toast.error('结束时间不能早于起始时间')
      return
    }
    const session = tokens.current(BACKFILL_DIALOG)
    setBackfilling(true)
    try {
      const res = await onBackfillMemoryDigest({
        conversationId: backfillConvId,
        from: fromDate.toISOString(),
        to: toDate ? toDate.toISOString() : null,
      })
      toast.success(res.message)
      if (tokens.isCurrent(BACKFILL_DIALOG, session)) setBackfillOpen(false)
    } catch (err) {
      toast.error(err instanceof Error ? err.message : '补提炼失败')
    } finally {
      if (tokens.isCurrent(BACKFILL_DIALOG, session)) setBackfilling(false)
    }
  }

  // ── Chat access & policy state ─────────────────────────────────────────────
  const [updatingAccess, setUpdatingAccess] = useState(false)
  const [entryChannel, setEntryChannel] = useState<ChannelKind>('telegram')
  const [entryIsGroup, setEntryIsGroup] = useState(true)
  const [entryExternalId, setEntryExternalId] = useState('')
  const [entryLabel, setEntryLabel] = useState('')
  const [addingEntry, setAddingEntry] = useState(false)

  const [editingPolicy, setEditingPolicy] = useState<ChatPolicyDto | null>(null)
  const [policyMode, setPolicyMode] = useState<ChatReplyMode>('mention_only')
  const [policyCooldown, setPolicyCooldown] = useState('120')
  const [policyDailyLimit, setPolicyDailyLimit] = useState('20')
  const [policyQuietEnabled, setPolicyQuietEnabled] = useState(false)
  const [policyQuietStart, setPolicyQuietStart] = useState('23:00')
  const [policyQuietEnd, setPolicyQuietEnd] = useState('08:00')
  const [policyAdv, setPolicyAdv] = useState<PolicyAdvancedForm>(
    DEFAULT_ADVANCED_POLICY
  )
  const [savingPolicy, setSavingPolicy] = useState(false)

  const handleChangeAccessMode = async (nextAccessMode: ChatAccessMode) => {
    if (nextAccessMode === accessMode || updatingAccess) return
    setUpdatingAccess(true)
    try {
      const updated = await onUpdateChatAccessConfig({
        accessMode: nextAccessMode,
        manualListMode,
      })
      if (accessMode === 'auto' && nextAccessMode === 'manual') {
        toast.success(
          `已切换为手动名单，当前 ${updated.whitelist.length} 个平台聊天已默认加入白名单`
        )
      } else {
        toast.success('已切换为自动接入模式')
      }
    } catch (err) {
      toast.error(err instanceof Error ? err.message : '切换接入策略失败')
    } finally {
      setUpdatingAccess(false)
    }
  }

  const handleChangeManualListMode = async (nextListMode: ChatListMode) => {
    if (nextListMode === manualListMode || updatingAccess) return
    setUpdatingAccess(true)
    try {
      await onUpdateChatAccessConfig({
        accessMode: 'manual',
        manualListMode: nextListMode,
      })
      toast.success(
        nextListMode === 'whitelist' ? '已切换为白名单模式' : '已切换为黑名单模式'
      )
    } catch (err) {
      toast.error(err instanceof Error ? err.message : '切换名单模式失败')
    } finally {
      setUpdatingAccess(false)
    }
  }

  const handleAddAccessEntry = async () => {
    const rawId = entryExternalId.trim()
    if (!rawId) {
      toast.error('请输入平台聊天标识')
      return
    }
    setAddingEntry(true)
    try {
      await onAddChatAccessEntry({
        listMode: manualListMode,
        channel: entryChannel,
        externalId: rawId,
        isGroup: entryIsGroup,
        label: entryLabel.trim() || null,
      })
      setEntryExternalId('')
      setEntryLabel('')
      toast.success(
        manualListMode === 'whitelist' ? '已加入白名单' : '已加入黑名单'
      )
    } catch (err) {
      toast.error(err instanceof Error ? err.message : '添加名单失败')
    } finally {
      setAddingEntry(false)
    }
  }

  const handleRemoveAccessEntry = async (id: string) => {
    try {
      await onRemoveChatAccessEntry(id)
      toast.success('已从名单移除')
    } catch (err) {
      toast.error(err instanceof Error ? err.message : '移除失败')
    }
  }

  const openPolicyDialog = (p: ChatPolicyDto) => {
    tokens.begin(POLICY_DIALOG)
    setEditingPolicy(p)
    setPolicyMode(
      p.isGroup ? p.replyMode : p.replyMode === 'muted' ? 'muted' : 'active'
    )
    setPolicyCooldown(String(p.cooldownSeconds))
    setPolicyDailyLimit(String(p.dailyProactiveLimit))
    setPolicyQuietEnabled(Boolean(p.quietHoursStart && p.quietHoursEnd))
    setPolicyQuietStart(p.quietHoursStart ?? '23:00')
    setPolicyQuietEnd(p.quietHoursEnd ?? '08:00')
    setPolicyAdv({
      triggerKeywords: p.triggerKeywords,
      contextHistoryLimit: String(p.contextHistoryLimit),
      replyLength: p.replyLength,
      customInstruction: p.customInstruction,
      allowTools: p.allowTools,
      allowImageGen: p.allowImageGen,
      allowRoutineTools: p.allowRoutineTools,
      enableMemoryDigest: p.enableMemoryDigest,
      allowCrossChatMemory: p.allowCrossChatMemory,
    })
  }

  const closePolicyDialog = () => {
    tokens.invalidate(POLICY_DIALOG)
    setSavingPolicy(false)
    setEditingPolicy(null)
  }

  const handleQuickModeChange = async (
    p: ChatPolicyDto,
    nextMode: ChatReplyMode
  ) => {
    try {
      await onUpdateChatPolicy({
        channel: p.channel,
        externalId: p.externalId,
        isGroup: p.isGroup,
        replyMode: nextMode,
        cooldownSeconds: p.cooldownSeconds,
        dailyProactiveLimit: p.dailyProactiveLimit,
        quietHoursStart: p.quietHoursStart,
        quietHoursEnd: p.quietHoursEnd,
        triggerKeywords: null,
        contextHistoryLimit: null,
        replyLength: null,
        customInstruction: null,
        allowTools: null,
        allowImageGen: null,
        allowRoutineTools: null,
        enableMemoryDigest: null,
        allowCrossChatMemory: null,
      })
      toast.success(`已调整「${p.title}」的聊天策略`)
    } catch (err) {
      toast.error(err instanceof Error ? err.message : '更新聊天策略失败')
    }
  }

  const handleSavePolicyDialog = async () => {
    if (!editingPolicy) return
    // Every numeric field is a whole number in the server's clamp range; a
    // legal 0 stays 0 instead of falling back to the default.
    const cooldown = parseIntField(policyCooldown, COOLDOWN_BOUNDS)
    if (!cooldown.ok) {
      toast.error(cooldown.message)
      return
    }
    const dailyLimit = parseIntField(policyDailyLimit, DAILY_LIMIT_BOUNDS)
    if (!dailyLimit.ok) {
      toast.error(dailyLimit.message)
      return
    }
    const historyLimit = parseIntField(
      policyAdv.contextHistoryLimit,
      CONTEXT_HISTORY_BOUNDS
    )
    if (!historyLimit.ok) {
      toast.error(historyLimit.message)
      return
    }
    const policy = editingPolicy
    const session = tokens.current(POLICY_DIALOG)
    setSavingPolicy(true)
    try {
      await onUpdateChatPolicy({
        channel: policy.channel,
        externalId: policy.externalId,
        isGroup: policy.isGroup,
        replyMode: policyMode,
        cooldownSeconds: cooldown.value,
        dailyProactiveLimit: dailyLimit.value,
        quietHoursStart: policyQuietEnabled ? policyQuietStart.trim() : null,
        quietHoursEnd: policyQuietEnabled ? policyQuietEnd.trim() : null,
        triggerKeywords: policyAdv.triggerKeywords.trim(),
        contextHistoryLimit: historyLimit.value,
        replyLength: policyAdv.replyLength,
        customInstruction: policyAdv.customInstruction.trim(),
        allowTools: policyAdv.allowTools,
        allowImageGen: policyAdv.allowImageGen,
        allowRoutineTools: policyAdv.allowRoutineTools,
        enableMemoryDigest: policyAdv.enableMemoryDigest,
        allowCrossChatMemory: policyAdv.allowCrossChatMemory,
      })
      if (tokens.isCurrent(POLICY_DIALOG, session)) setEditingPolicy(null)
      toast.success('聊天策略已保存')
    } catch (err) {
      toast.error(err instanceof Error ? err.message : '保存聊天策略失败')
    } finally {
      if (tokens.isCurrent(POLICY_DIALOG, session)) setSavingPolicy(false)
    }
  }

  // ── Routine dialog & actions state ─────────────────────────────────────────
  const [routineDialogOpen, setRoutineDialogOpen] = useState(false)
  const [editingRoutine, setEditingRoutine] = useState<RoutineDto | null>(null)
  const [rtName, setRtName] = useState('')
  const [rtConvId, setRtConvId] = useState('')
  // Every schedule kind's parameters live in one object, so opening or switching
  // kind can only ever submit the parameters of the selected kind.
  const [rtSchedule, setRtSchedule] = useState<RoutineScheduleForm>(() =>
    defaultRoutineScheduleForm('daily', defaultLocalOnceSpec())
  )
  const rtKind = rtSchedule.kind
  const [rtPrompt, setRtPrompt] = useState('')
  const [savingRoutine, setSavingRoutine] = useState(false)

  const [deletingRoutine, setDeletingRoutine] = useState<RoutineDto | null>(null)
  // The routine a trial was requested for, waiting on the send confirmation.
  const [trialTarget, setTrialTarget] = useState<RoutineDto | null>(null)
  const [runningRoutineId, setRunningRoutineId] = useState<string | null>(null)

  const openCreateRoutine = () => {
    tokens.begin(ROUTINE_DIALOG)
    setEditingRoutine(null)
    setRtName('')
    setRtConvId(conversations[0]?.id ?? '')
    setRtSchedule(defaultRoutineScheduleForm('daily', defaultLocalOnceSpec()))
    setRtPrompt('')
    setRoutineDialogOpen(true)
  }

  const openEditRoutine = (r: RoutineDto) => {
    tokens.begin(ROUTINE_DIALOG)
    setEditingRoutine(r)
    setRtName(r.name)
    setRtConvId(r.conversationId)
    setRtPrompt(r.prompt)
    // A complete form for every kind; the kinds this routine does not use keep
    // their clean defaults instead of a previously edited routine's values.
    setRtSchedule(routineScheduleFormFrom(r, defaultLocalOnceSpec()))
    setRoutineDialogOpen(true)
  }

  const closeRoutineDialog = () => {
    tokens.invalidate(ROUTINE_DIALOG)
    setSavingRoutine(false)
    setRoutineDialogOpen(false)
  }

  const handleSaveRoutine = async () => {
    if (!rtName.trim() || !rtConvId || !rtPrompt.trim()) {
      toast.error('请补全任务名称、目标会话和执行内容')
      return
    }
    // Only the selected kind's parameters are built into the request spec.
    const schedule = buildRoutineScheduleSpec(rtSchedule)
    if (!schedule.ok) {
      toast.error(schedule.message)
      return
    }

    const editing = editingRoutine
    const req: UpsertRoutineRequest = {
      name: rtName.trim(),
      conversationId: rtConvId,
      scheduleKind: rtKind,
      scheduleSpec: schedule.spec,
      prompt: rtPrompt.trim(),
      enabled: editing ? editing.enabled : true,
    }

    const session = tokens.current(ROUTINE_DIALOG)
    setSavingRoutine(true)
    try {
      if (editing) {
        await onUpdateRoutine(editing.id, req)
        toast.success('定时任务已更新')
      } else {
        await onCreateRoutine(req)
        toast.success('定时任务已创建')
      }
      if (tokens.isCurrent(ROUTINE_DIALOG, session)) setRoutineDialogOpen(false)
    } catch (err) {
      toast.error(err instanceof Error ? err.message : '保存定时任务失败')
    } finally {
      if (tokens.isCurrent(ROUTINE_DIALOG, session)) setSavingRoutine(false)
    }
  }

  const handleRunNow = async (r: RoutineDto) => {
    if (runningRoutineId) return
    setRunningRoutineId(r.id)
    const viewConversation = onOpenConversation
      ? {
          label: '去查看',
          onClick: () => onOpenConversation(r.conversationId),
        }
      : undefined
    try {
      const sent = await onRunRoutineNow(r.id)
      const result = describeTrialResult(
        r.conversationTitle,
        trialMessageOf(sent)
      )
      toast[result.severity](result.title, {
        description: result.description,
        action: viewConversation,
      })
    } catch (err) {
      const failure = describeTrialFailure(err)
      toast.error(failure.title, { description: failure.description })
    } finally {
      setRunningRoutineId(null)
    }
  }

  // A trial really sends to the target conversation, so it is confirmed first.
  const handleConfirmTrial = async () => {
    const routine = trialTarget
    setTrialTarget(null)
    if (!routine) return
    await handleRunNow(routine)
  }

  const handleConfirmDeleteRoutine = async () => {
    if (!deletingRoutine) return
    try {
      await onDeleteRoutine(deletingRoutine.id)
      toast.success('已删除定时任务')
    } catch (err) {
      toast.error(err instanceof Error ? err.message : '删除定时任务失败')
    } finally {
      setDeletingRoutine(null)
    }
  }

  const headerActions =
    tab === 'persona' ? (
      <Button
        size="sm"
        disabled={!soulDirty || savingSoul}
        onClick={() => void handleSaveSoul()}
      >
        {savingSoul ? '保存中…' : '保存设定'}
      </Button>
    ) : tab === 'memory_digest' ? (
      <>
        <Button
          variant="outline"
          size="sm"
          disabled={conversations.length === 0}
          onClick={openBackfillDialog}
        >
          <Clock data-icon="inline-start" />
          按时间补提炼
        </Button>
        <Button
          variant="outline"
          size="sm"
          disabled={triggeringDigest}
          onClick={() => void handleTriggerDigestNow()}
        >
          {triggeringDigest ? (
            <LoaderCircle className="animate-spin" data-icon="inline-start" />
          ) : (
            <Sparkles data-icon="inline-start" />
          )}
          {triggeringDigest ? '触发中…' : '立即总结一次'}
        </Button>
        <Button
          size="sm"
          disabled={!digestDirty || savingDigest}
          onClick={() => void handleSaveDigestConfig()}
        >
          {savingDigest ? '保存中…' : '保存设置'}
        </Button>
      </>
    ) : tab === 'capabilities' ? (
      <Button
        size="sm"
        onClick={openCreateRoutine}
        disabled={conversations.length === 0}
      >
        <Plus data-icon="inline-start" />
        新建定时任务
      </Button>

    ) : undefined

  return (
    <div className="flex h-full flex-col overflow-hidden bg-background">
      <PageHeader
        title="灵魂与能力"
        tip="定义 BeBot 的性格表达、聊天接入与回复策略、后台记忆总结节奏，以及工具与定时任务。"
        actions={headerActions}
      />

      <Tabs
        value={tab}
        onValueChange={(v) =>
          setTab(
            v as 'persona' | 'chat_policies' | 'memory_digest' | 'capabilities'
          )
        }
        className="flex min-h-0 flex-1 flex-col gap-0"
      >
        <PageSubBar>
          <TabsList>
            <TabsTrigger value="persona">人设与风格</TabsTrigger>
            <TabsTrigger value="chat_policies">
              聊天策略
              {chatPolicies.length > 0 && (
                <span className="ml-1 font-mono text-[11px] text-muted-foreground">
                  {chatPolicies.length}
                </span>
              )}
            </TabsTrigger>
            <TabsTrigger value="memory_digest">记忆与上下文</TabsTrigger>
            <TabsTrigger value="capabilities">
              工具与定时
              {routines.length > 0 && (
                <span className="ml-1 font-mono text-[11px] text-muted-foreground">
                  {routines.length}
                </span>
              )}
            </TabsTrigger>
          </TabsList>
        </PageSubBar>

        {/* ── Tab 1: Persona & Style ──────────────────────────────────── */}
        <div className="min-h-0 flex-1 overflow-y-auto">
          <SoulPersonaTab
          currentSoulForm={currentSoulForm}
          updateSoulField={(key, value) => updateSoulField(key as keyof typeof currentSoulForm, value as never)}
        />
        <SoulChatPoliciesTab
          accessMode={accessMode}
          manualListMode={manualListMode}
          chatPolicyOverview={chatPolicyOverview}
          chatPolicies={chatPolicies}
          activeAccessEntries={activeAccessEntries}
          updatingAccess={updatingAccess}
          entryChannel={entryChannel}
          entryIsGroup={entryIsGroup}
          entryExternalId={entryExternalId}
          entryLabel={entryLabel}
          addingEntry={addingEntry}
          onChangeAccessMode={(mode) => void handleChangeAccessMode(mode)}
          onChangeManualListMode={(mode) => void handleChangeManualListMode(mode)}
          onEntryChannelChange={setEntryChannel}
          onEntryIsGroupChange={setEntryIsGroup}
          onEntryExternalIdChange={setEntryExternalId}
          onEntryLabelChange={setEntryLabel}
          onAddAccessEntry={() => void handleAddAccessEntry()}
          onRemoveAccessEntry={(id) => void handleRemoveAccessEntry(id)}
          onOpenPolicyDialog={openPolicyDialog}
          onQuickModeChange={(policy, mode) => void handleQuickModeChange(policy, mode)}
        />
        <SoulMemoryDigestTab
          digestConfig={digestConfig}
          digestNumbers={digestNumbers}
          onUpdateDigestField={updateDigestField}
          onSetDigestNumber={setDigestNumber}
        />
        <SoulCapabilitiesTab
          tools={tools}
          routines={routines}
          conversations={conversations}
          maxToolRounds={soul?.maxToolRounds ?? 8}
          onSaveMaxToolRounds={handleSaveMaxToolRounds}
          onGoConnections={onGoConnections}
          onToggleTool={(name, enabled) => {
            void onToggleTool(name, enabled).catch((err) =>
              toast.error(err instanceof Error ? err.message : '更新工具开关失败')
            )
          }}
          onUpdateToolConfig={async (name, config) => {
            try {
              await onUpdateToolConfig(name, config)
            } catch (err) {
              toast.error(name === 'web_search'
                ? '保存搜索配置失败，请检查输入后重试'
                : err instanceof Error ? err.message : '保存工具配置失败')
              throw err
            }
          }}
          onCreateRoutine={openCreateRoutine}
          onToggleRoutine={(id, enabled) => {
            void onToggleRoutine(id, enabled).catch((err) =>
              toast.error(err instanceof Error ? err.message : '切换任务状态失败')
            )
          }}
          onRunRoutine={(routine) => setTrialTarget(routine)}
          runningRoutineId={runningRoutineId}
          onEditRoutine={openEditRoutine}
          onDeleteRoutine={setDeletingRoutine}
          />
        </div>
      </Tabs>

      <SoulPolicyDialog
        editingPolicy={editingPolicy}
        policyMode={policyMode}
        policyCooldown={policyCooldown}
        policyDailyLimit={policyDailyLimit}
        policyQuietEnabled={policyQuietEnabled}
        policyQuietStart={policyQuietStart}
        policyQuietEnd={policyQuietEnd}
        policyAdv={policyAdv}
        savingPolicy={savingPolicy}
        onPolicyModeChange={setPolicyMode}
        onPolicyCooldownChange={setPolicyCooldown}
        onPolicyDailyLimitChange={setPolicyDailyLimit}
        onPolicyQuietEnabledChange={setPolicyQuietEnabled}
        onPolicyQuietStartChange={setPolicyQuietStart}
        onPolicyQuietEndChange={setPolicyQuietEnd}
        onPolicyAdvChange={(patch) => setPolicyAdv((prev) => ({ ...prev, ...patch }))}
        onClose={closePolicyDialog}
        onSave={() => void handleSavePolicyDialog()}
      />

      <SoulRoutineDialog
        open={routineDialogOpen}
        editingRoutine={editingRoutine}
        conversations={conversations}
        rtName={rtName}
        rtConvId={rtConvId}
        rtSchedule={rtSchedule}
        rtPrompt={rtPrompt}
        savingRoutine={savingRoutine}
        onNameChange={setRtName}
        onConversationChange={setRtConvId}
        onScheduleChange={setRtSchedule}
        onScheduleKindChange={(kind) => setRtSchedule(defaultRoutineScheduleForm(kind, defaultLocalOnceSpec()))}
        onPromptChange={setRtPrompt}
        onClose={closeRoutineDialog}
        onSave={() => void handleSaveRoutine()}
      />

      <SoulRoutineConfirmDialogs
        trialTarget={trialTarget}
        deletingRoutine={deletingRoutine}
        onCancelTrial={() => setTrialTarget(null)}
        onConfirmTrial={() => void handleConfirmTrial()}
        onCancelDelete={() => setDeletingRoutine(null)}
        onConfirmDelete={() => void handleConfirmDeleteRoutine()}
      />

      <SoulBackfillDialog
        open={backfillOpen}
        conversations={conversations}
        conversationId={backfillConvId}
        from={backfillFrom}
        to={backfillTo}
        backfilling={backfilling}
        onConversationChange={setBackfillConvId}
        onFromChange={setBackfillFrom}
        onToChange={setBackfillTo}
        onClose={closeBackfillDialog}
        onSubmit={() => void handleBackfillDigest()}
      />
    </div>
  )
}
