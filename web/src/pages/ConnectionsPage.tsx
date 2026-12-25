import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react'
import {
  Copy,
  Download,
  Globe,
  LoaderCircle,
  MessageCircle,
  Plus,
  RotateCw,
  Send,
  Sliders,
  Trash,
} from '@/components/icons'
import { toast } from 'sonner'
import { InfoTip } from '@/components/InfoTip'
import { PageShell } from '@/components/layout/PageShell'
import { ModelConfigModal } from '@/components/ModelConfigModal'
import { ModelRolesSection } from '@/components/connections/ModelRolesSection'
import { ProvidersSection } from '@/components/connections/ProvidersSection'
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
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import {
  Dialog,
  DialogContent,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import {
  Field,
  FieldDescription,
  FieldGroup,
  FieldLabel,
} from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import {
  Select,
  SelectContent,
  SelectGroup,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select'
import { Separator } from '@/components/ui/separator'
import { Switch } from '@/components/ui/switch'
import { api } from '@/lib/api'
import { errorMessage } from '@/lib/errors'
import {
  createProviderModelWrites,
  ProviderModelConflictError,
  type ProviderModelSnapshot,
} from '@/lib/providerModelWrites'
import type { RoleUpdate } from '@/lib/modelRolePolicy'
import { findInvalidatedRoleBindings } from '@/lib/modelRoleBindings'
import {
  createConservativeGpt56SolDefaults,
  PROTOCOL_OPTIONS,
  summarizeModelCapabilities,
} from '@/lib/modelPresets'
import { resolveProtocolMeta } from '@/lib/protocolMeta'
import {
  saveConclusion,
  type CreateOutcome,
  type RefreshOutcome,
  type WriteOutcome,
} from '@/lib/refreshOutcome'
import { cn } from '@/lib/utils'
import type {
  ChannelDto,
  ChannelKind,
  CreateChannelRequest,
  ModelConfigDto,
  ModelRoleDto,
  ProviderDto,
  ProviderProtocol,
} from '@/types/domain'
import type { ProviderTestResponse } from '@/types/generated/ProviderTestResponse'
import type { UpdateChannelRequest } from '@/types/generated/UpdateChannelRequest'
import type { UpsertProviderRequest } from '@/types/generated/UpsertProviderRequest'

interface ConnectionsPageProps {
  providers: ProviderDto[]
  modelRoles: ModelRoleDto[]
  channels: ChannelDto[]
  onCreateProvider: (
    req: UpsertProviderRequest
  ) => Promise<CreateOutcome<ProviderDto>>
  onUpdateProvider: (id: string, req: UpsertProviderRequest) => Promise<WriteOutcome>
  onDeleteProvider: (id: string) => Promise<WriteOutcome>
  onTestProvider: (
    id: string
  ) => Promise<{ result: ProviderTestResponse; refresh: RefreshOutcome }>
  onUpdateRole: (request: RoleUpdate) => Promise<void>
  onCreateChannel: (
    req: CreateChannelRequest
  ) => Promise<CreateOutcome<ChannelDto>>
  onUpdateChannel: (id: string, req: UpdateChannelRequest) => Promise<WriteOutcome>
  onDeleteChannel: (id: string) => Promise<WriteOutcome>
}

const DEFAULT_QQ_WS_URL = 'ws://127.0.0.1:3001'

type ModelEditorTarget = { scope: 'dialog' } | { scope: 'provider'; providerId: string }

type ModelEditorState =
  | { open: false }
  | {
      open: true
      target: ModelEditorTarget
      mode: 'create' | 'edit'
      model: ModelConfigDto
      /** Id before an edit, so a rename replaces the right entry. Null when creating. */
      originalId: string | null
    }

function notifySave(successText: string, refresh: RefreshOutcome) {
  const conclusion = saveConclusion(successText, refresh)
  if (conclusion.tone === 'success') toast.success(conclusion.text)
  else toast.warning(conclusion.text)
}

/**
 * The backend clears a role binding when its model was renamed ambiguously,
 * disabled or removed. Tell the user instead of leaving an empty select.
 */
function notifyInvalidatedRoleBindings(
  previousRoles: readonly ModelRoleDto[],
  refresh: RefreshOutcome
) {
  if (!refresh.refreshed || !refresh.roles) return
  const invalidated = findInvalidatedRoleBindings(previousRoles, refresh.roles)
  for (const binding of invalidated) {
    toast.warning(
      `「${binding.label}」原绑定的模型已失效（被禁用、删除或改名），请重新选择模型`
    )
  }
}

function findDuplicateModelId(models: readonly ModelConfigDto[]): string | null {
  const seen = new Set<string>()
  for (const model of models) {
    if (seen.has(model.id)) return model.id
    seen.add(model.id)
  }
  return null
}

const CHANNEL_ICON: Record<ChannelKind, typeof Globe> = {
  web: Globe,
  telegram: Send,
  qq: MessageCircle,
}

const DEFAULT_PROTOCOL_URLS = new Set(
  PROTOCOL_OPTIONS.map((p) => p.defaultBaseUrl)
)

export function ConnectionsPage({
  providers,
  modelRoles,
  channels,
  onCreateProvider,
  onUpdateProvider,
  onDeleteProvider,
  onTestProvider,
  onUpdateRole,
  onCreateChannel,
  onUpdateChannel,
  onDeleteChannel,
}: ConnectionsPageProps) {
  const [expandedProviders, setExpandedProviders] = useState<
    Record<string, boolean>
  >({})

  const [providerDialogOpen, setProviderDialogOpen] = useState(false)
  const [editingProvider, setEditingProvider] = useState<ProviderDto | null>(
    null
  )
  const [deletingProvider, setDeletingProvider] = useState<ProviderDto | null>(
    null
  )
  const [savingProvider, setSavingProvider] = useState(false)
  const [fetchingDialogModels, setFetchingDialogModels] = useState(false)
  const [fetchingCardProviders, setFetchingCardProviders] = useState<Record<string, boolean>>({})
  const cardFetchSeqRef = useRef(new Map<string, number>())
  const [testingProviderId, setTestingProviderId] = useState<string | null>(
    null
  )
  const [refreshingPreset, setRefreshingPreset] = useState(false)

  // A dialog session token invalidates in-flight results once the dialog closes
  // or reopens, so a late result cannot touch a later dialog's input.
  const providerDialogSessionRef = useRef(0)
  const accountDialogSessionRef = useRef(0)

  const mountedRef = useRef(true)
  const [, renderModelWrites] = useState(0)
  const [modelWrites] = useState(() => createProviderModelWrites({
    write: onUpdateProvider,
    changed: () => renderModelWrites((version) => version + 1),
  }))
  useLayoutEffect(() => {
    modelWrites.configure({
      write: async (id, request) => {
        const outcome = await onUpdateProvider(id, request)
        if (mountedRef.current) notifyInvalidatedRoleBindings(modelRoles, outcome.refresh)
        return outcome
      },
      changed: () => {
        if (mountedRef.current) renderModelWrites((version) => version + 1)
      },
    })
  }, [modelWrites, onUpdateProvider, modelRoles])
  useLayoutEffect(() => {
    modelWrites.sync(providers)
  }, [modelWrites, providers])
  useEffect(() => {
    mountedRef.current = true
    return () => {
      mountedRef.current = false
      providerDialogSessionRef.current += 1
    }
  }, [])
  const providerEditSnapshotRef = useRef<ProviderModelSnapshot | null>(null)
  const dialogFetchSeqRef = useRef(0)
  const providerSavingRef = useRef(false)

  const [providerForm, setProviderForm] = useState<{
    name: string
    protocol: ProviderProtocol
    baseUrl: string
    apiKey: string
    modelConfigs: ModelConfigDto[]
  }>({
    name: '',
    protocol: 'openai_completions',
    baseUrl: '',
    apiKey: '',
    modelConfigs: [],
  })

  const providerFormRef = useRef(providerForm)
  const providerFormVersionRef = useRef(0)
  const dialogRemovedModelsRef = useRef(new Map<string, number>())
  const updateProviderForm = (update: (previous: typeof providerForm) => typeof providerForm) => {
    if (providerSavingRef.current) return
    const previous = providerFormRef.current
    const next = update(previous)
    providerFormVersionRef.current += 1
    const ids = new Set(next.modelConfigs.map((model) => model.id))
    for (const model of previous.modelConfigs) {
      if (!ids.has(model.id)) dialogRemovedModelsRef.current.set(model.id, providerFormVersionRef.current)
    }
    if (previous.protocol !== next.protocol || previous.baseUrl !== next.baseUrl || previous.apiKey !== next.apiKey) {
      dialogFetchSeqRef.current += 1
      setFetchingDialogModels(false)
    }
    providerFormRef.current = next
    setProviderForm(next)
  }

  const [modelEditor, setModelEditor] = useState<ModelEditorState>({
    open: false,
  })

  // ── Multi-account channels state ──────────────────────────────────────────
  const [channelDialogOpen, setChannelDialogOpen] = useState(false)
  const [editingAccount, setEditingAccount] = useState<ChannelDto | null>(null)
  const [deletingAccount, setDeletingAccount] = useState<ChannelDto | null>(
    null
  )
  const [savingChannel, setSavingChannel] = useState(false)
  const [accountError, setAccountError] = useState<string | null>(null)
  /** Set only when the user asks to drop the legacy Telegram group whitelist. */
  const [clearLegacyGroups, setClearLegacyGroups] = useState(false)

  const [accountForm, setAccountForm] = useState<{
    kind: 'telegram' | 'qq'
    name: string
    endpointOrToken: string
    connectionMode: 'forward_ws' | 'reverse_ws'
    secondaryValue: string
    proxyUrl: string
    enabled: boolean
  }>({
    kind: 'telegram',
    name: '',
    endpointOrToken: '',
    connectionMode: 'forward_ws',
    secondaryValue: '',
    proxyUrl: '',
    enabled: true,
  })

  const webChannel = useMemo(
    () => channels.find((c) => c.kind === 'web') ?? null,
    [channels]
  )

  const externalAccounts = useMemo(
    () => channels.filter((c) => c.kind !== 'web'),
    [channels]
  )

  const openProviderDialog = (provider: ProviderDto | null) => {
    if (provider) {
      const current = modelWrites.provider(provider.id)
      if (!current) return
      provider = current
    }
    providerDialogSessionRef.current += 1
    dialogFetchSeqRef.current += 1
    providerSavingRef.current = false
    providerEditSnapshotRef.current = provider ? modelWrites.capture(provider.id) : null
    dialogRemovedModelsRef.current.clear()
    closeModelEditor()
    setEditingProvider(provider)
    setSavingProvider(false)
    setFetchingDialogModels(false)
    updateProviderForm(() => (
      provider
        ? {
            name: provider.name,
            protocol: provider.protocol,
            baseUrl: provider.baseUrl,
            apiKey: '',
            modelConfigs: provider.modelConfigs,
          }
        : {
            name: '',
            protocol: 'openai_completions',
            baseUrl: 'https://api.openai.com/v1',
            apiKey: '',
            modelConfigs: [],
          }
    ))
    setProviderDialogOpen(true)
  }

  const openCreateProvider = () => openProviderDialog(null)

  const openEditProvider = (p: ProviderDto) => openProviderDialog(p)

  const handleProviderDialogOpenChange = (open: boolean) => {
    if (!open) {
      // Closing invalidates results of requests started for this dialog session.
      providerDialogSessionRef.current += 1
      dialogFetchSeqRef.current += 1
      providerSavingRef.current = false
      if (modelEditor.open && modelEditor.target.scope === 'dialog') closeModelEditor()
      setSavingProvider(false)
      setFetchingDialogModels(false)
    }
    setProviderDialogOpen(open)
  }

  const handleProtocolChange = (nextProtocol: ProviderProtocol) => {
    const meta = resolveProtocolMeta(nextProtocol)
    updateProviderForm((prev) => {
      const shouldAutoSwitchUrl =
        !prev.baseUrl.trim() || DEFAULT_PROTOCOL_URLS.has(prev.baseUrl.trim())
      return {
        ...prev,
        protocol: nextProtocol,
        baseUrl: shouldAutoSwitchUrl ? meta.defaultBaseUrl : prev.baseUrl,
      }
    })
  }

  const handleFetchModelsInDialog = async () => {
    if (!providerForm.baseUrl.trim()) {
      toast.error('请先填写 Base URL')
      return
    }

    if (editingProvider && !modelWrites.provider(editingProvider.id)) {
      toast.error('提供商已不存在或正在移除，草稿已保留')
      return
    }
    const session = providerDialogSessionRef.current
    const seq = ++dialogFetchSeqRef.current
    const version = providerFormVersionRef.current
    const snapshot = editingProvider ? modelWrites.capture(editingProvider.id) : null
    const isCurrent = () => mountedRef.current && providerDialogSessionRef.current === session &&
      dialogFetchSeqRef.current === seq && (!snapshot || modelWrites.isCurrent(snapshot))
    setFetchingDialogModels(true)
    try {
      const res = await api.fetchProviderModels({
        providerId: editingProvider?.id ?? null,
        protocol: providerForm.protocol,
        baseUrl: providerForm.baseUrl.trim(),
        apiKey: providerForm.apiKey.trim() || null,
      })
      if (!isCurrent()) return

      updateProviderForm((prev) => {
        const existingMap = new Map(prev.modelConfigs.map((m) => [m.id, m]))
        for (const item of res.models) {
          if (!existingMap.has(item.id) && (dialogRemovedModelsRef.current.get(item.id) ?? -1) <= version) {
            existingMap.set(item.id, item)
          }
        }
        return {
          ...prev,
          modelConfigs: Array.from(existingMap.values()),
        }
      })

      toast.success(res.note)
    } catch (err) {
      if (!isCurrent()) return
      toast.error(errorMessage(err, '抓取 /models 失败'))
    } finally {
      if (mountedRef.current && providerDialogSessionRef.current === session && dialogFetchSeqRef.current === seq) {
        setFetchingDialogModels(false)
      }
    }
  }

  const providerModels = (provider: ProviderDto): ModelConfigDto[] =>
    modelWrites.provider(provider.id)?.modelConfigs ?? provider.modelConfigs

  const queueCardModelUpdate = async (
    provider: ProviderDto,
    models: ModelConfigDto[]
  ): Promise<void> => {
    const outcome = await modelWrites.updateModels(provider.id, models)
    if (mountedRef.current && !outcome.refresh.refreshed) notifySave('模型列表已保存', outcome.refresh)
  }

  const reportCardModelError = (err: unknown) => {
    if (mountedRef.current) toast.error(errorMessage(err, '保存模型列表失败'))
  }

  const handleFetchModelsOnCard = async (p: ProviderDto) => {
    const current = modelWrites.provider(p.id)
    if (!current) return
    const snapshot = modelWrites.capture(p.id)
    const seq = (cardFetchSeqRef.current.get(p.id) ?? 0) + 1
    cardFetchSeqRef.current.set(p.id, seq)
    const isCurrent = () => mountedRef.current && cardFetchSeqRef.current.get(p.id) === seq && modelWrites.isCurrent(snapshot)
    setFetchingCardProviders((prev) => ({ ...prev, [p.id]: true }))
    try {
      const res = await api.fetchProviderModels({
        providerId: current.id,
        protocol: current.protocol,
        baseUrl: current.baseUrl,
        apiKey: null,
      })
      if (!isCurrent()) return
      const write = modelWrites.mergeFetched(snapshot, res.models)
      if (!write) return
      const outcome = await write
      if (!isCurrent()) return
      setExpandedProviders((prev) => ({ ...prev, [p.id]: true }))
      notifySave(res.note, outcome.refresh)
    } catch (err) {
      if (isCurrent()) toast.error(errorMessage(err, '同步模型列表失败'))
    } finally {
      if (mountedRef.current && cardFetchSeqRef.current.get(p.id) === seq) {
        setFetchingCardProviders((prev) => ({ ...prev, [p.id]: false }))
      }
    }
  }

  const handleToggleCardModel = (
    provider: ProviderDto,
    modelId: string,
    checked: boolean
  ) => {
    const next = providerModels(provider).map((m) =>
      m.id === modelId ? { ...m, enabled: checked } : m
    )
    void queueCardModelUpdate(provider, next).catch(reportCardModelError)
  }

  const handleRemoveCardModel = (provider: ProviderDto, modelId: string) => {
    const current = providerModels(provider)
    if (current.length <= 1) {
      toast.error('每个提供商至少保留一个模型')
      return
    }
    const next = current.filter((m) => m.id !== modelId)
    void queueCardModelUpdate(provider, next).catch(reportCardModelError)
  }

  const openModelEditor = (
    target: ModelEditorTarget,
    mode: 'create' | 'edit',
    model: ModelConfigDto
  ) => {
    setModelEditor({
      open: true,
      target,
      mode,
      model,
      originalId: mode === 'edit' ? model.id : null,
    })
  }

  const closeModelEditor = () => setModelEditor({ open: false })

  const handleModelModalConfirm = async (savedModel: ModelConfigDto) => {
    if (!modelEditor.open) return
    const { target, mode, originalId } = modelEditor
    const successText =
      mode === 'create'
        ? `已添加模型 ${savedModel.id}`
        : `已更新模型 ${savedModel.id}`

    if (target.scope === 'dialog') {
      if (providerSavingRef.current) throw new Error('提供商正在保存，请稍后重试')
      if (originalId && !providerFormRef.current.modelConfigs.some((model) => model.id === originalId)) {
        throw new Error('该模型已移除，编辑草稿已保留')
      }
      // The provider dialog stages models locally until the provider itself is saved.
      if (
        providerFormRef.current.modelConfigs.some(
          (m) => m.id === savedModel.id && m.id !== originalId
        )
      ) {
        throw new Error(`模型 ID「${savedModel.id}」已存在，请使用唯一 ID`)
      }
      updateProviderForm((prev) => {
        const idx = prev.modelConfigs.findIndex(
          (m) => m.id === (originalId ?? savedModel.id)
        )
        const next = [...prev.modelConfigs]
        if (idx >= 0) {
          next[idx] = savedModel
        } else {
          next.push(savedModel)
        }
        return { ...prev, modelConfigs: next }
      })
      toast.success(`${successText}（保存提供商后生效）`)
      return
    }

    const provider = modelWrites.provider(target.providerId)
    if (!provider) throw new Error('提供商已不存在，请刷新页面后重试')
    const current = provider.modelConfigs
    if (originalId && !current.some((model) => model.id === originalId)) {
      throw new Error('该模型已移除，编辑草稿已保留')
    }
    if (current.some((m) => m.id === savedModel.id && m.id !== originalId)) {
      throw new Error(`模型 ID「${savedModel.id}」已存在，请使用唯一 ID`)
    }
    const idx = current.findIndex((m) => m.id === (originalId ?? savedModel.id))
    const nextModels = [...current]
    if (idx >= 0) {
      nextModels[idx] = savedModel
    } else {
      nextModels.push(savedModel)
    }
    try {
      await queueCardModelUpdate(provider, nextModels)
    } catch (error) {
      // A failed rename is still the card's draft. Retry replaces that draft id.
      if (modelWrites.provider(provider.id)?.modelConfigs.some((model) => model.id === savedModel.id)) {
        setModelEditor((previous) => previous === modelEditor
          ? { ...modelEditor, originalId: savedModel.id }
          : previous)
      }
      throw error
    }
    toast.success(successText)
  }

  const submitProvider = async () => {
    if (providerSavingRef.current) return
    if (!providerForm.name.trim() || !providerForm.baseUrl.trim()) {
      toast.error('请填写名称和接口地址')
      return
    }
    if (providerForm.modelConfigs.length === 0) {
      toast.error('请先抓取 /models 或手动添加一个可用模型')
      return
    }
    const duplicateId = findDuplicateModelId(providerForm.modelConfigs)
    if (duplicateId) {
      toast.error(`模型 ID「${duplicateId}」重复，请只保留一个`)
      return
    }

    const req: UpsertProviderRequest = {
      name: providerForm.name.trim(),
      protocol: providerForm.protocol,
      baseUrl: providerForm.baseUrl.trim(),
      apiKey: providerForm.apiKey.trim() || null,
      modelConfigs: providerForm.modelConfigs,
    }

    const session = providerDialogSessionRef.current
    providerSavingRef.current = true
    dialogFetchSeqRef.current += 1
    setFetchingDialogModels(false)
    setSavingProvider(true)
    try {
      if (editingProvider) {
        const snapshot = providerEditSnapshotRef.current
        if (!snapshot) throw new Error('提供商已不存在，请重新打开配置')
        const outcome = await modelWrites.save(snapshot, req)
        if (providerDialogSessionRef.current !== session) return
        providerEditSnapshotRef.current = modelWrites.capture(editingProvider.id)
        notifySave('提供商配置已更新', outcome.refresh)
      } else {
        const outcome = await onCreateProvider(req)
        if (providerDialogSessionRef.current !== session) return
        setExpandedProviders((prev) => ({ ...prev, [outcome.value.id]: true }))
        notifySave('已添加模型提供商', outcome.refresh)
      }
      handleProviderDialogOpenChange(false)
    } catch (err) {
      if (providerDialogSessionRef.current !== session) return
      if (editingProvider && !(err instanceof ProviderModelConflictError) && modelWrites.provider(editingProvider.id)) {
        providerEditSnapshotRef.current = modelWrites.capture(editingProvider.id)
      }
      toast.error(errorMessage(err, '保存失败'))
    } finally {
      if (providerDialogSessionRef.current === session) {
        providerSavingRef.current = false
        setSavingProvider(false)
      }
    }
  }

  const handleTest = async (provider: ProviderDto) => {
    setTestingProviderId(provider.id)
    try {
      const { result, refresh } = await onTestProvider(provider.id)
      const text = `${provider.name}：${result.message}${
        refresh.refreshed ? '' : `（状态刷新失败：${refresh.error}）`
      }`
      if (result.ok) {
        toast.success(text)
      } else {
        toast.error(text)
      }
    } catch (err) {
      toast.error(errorMessage(err, '连通测试失败'))
    } finally {
      setTestingProviderId(null)
    }
  }

  // ── Multi-account channel dialog helpers ──────────────────────────────────
  const openAccountDialog = (acc: ChannelDto | null) => {
    accountDialogSessionRef.current += 1
    setEditingAccount(acc)
    setSavingChannel(false)
    setAccountError(null)
    setClearLegacyGroups(false)
    if (acc) {
      const connectionMode: 'forward_ws' | 'reverse_ws' =
        acc.kind === 'qq' && !acc.endpointOrTokenMasked.trim()
          ? 'reverse_ws'
          : 'forward_ws'
      setAccountForm({
        kind: acc.kind === 'qq' ? 'qq' : 'telegram',
        name: acc.name,
        endpointOrToken:
          acc.kind === 'telegram' ? '' : acc.endpointOrTokenMasked,
        connectionMode,
        // Telegram's secondary value is a legacy whitelist, never form input.
        secondaryValue: acc.kind === 'qq' ? (acc.secondaryValue ?? '') : '',
        proxyUrl: acc.proxyUrl ?? '',
        enabled: acc.enabled,
      })
    } else {
      setAccountForm({
        kind: 'telegram',
        name: '',
        endpointOrToken: '',
        connectionMode: 'forward_ws',
        secondaryValue: '',
        proxyUrl: '',
        enabled: true,
      })
    }
    setChannelDialogOpen(true)
  }

  const openCreateAccount = () => openAccountDialog(null)

  const openEditAccount = (acc: ChannelDto) => {
    if (acc.kind === 'web') return
    openAccountDialog(acc)
  }

  const handleChannelDialogOpenChange = (open: boolean) => {
    if (!open) {
      // Closing invalidates results of requests started for this dialog session.
      accountDialogSessionRef.current += 1
      setSavingChannel(false)
      setAccountError(null)
      setClearLegacyGroups(false)
    }
    setChannelDialogOpen(open)
  }

  /**
   * Switching platform drops every field that belonged to the previous platform,
   * so a value typed for QQ cannot leak into a Telegram account or the reverse.
   */
  const switchAccountKind = (kind: 'telegram' | 'qq') => {
    setAccountError(null)
    setClearLegacyGroups(false)
    setAccountForm((prev) => {
      if (prev.kind === kind) return prev
      return {
        ...prev,
        kind,
        endpointOrToken: kind === 'qq' ? DEFAULT_QQ_WS_URL : '',
        connectionMode: 'forward_ws',
        secondaryValue: '',
        proxyUrl: '',
      }
    })
  }

  const submitAccount = async () => {
    if (savingChannel) return
    const cleanName = accountForm.name.trim()
    if (!cleanName) {
      toast.error('请填写账号名称，方便区分多个账号')
      return
    }
    const kind = accountForm.kind
    const endpointInput = accountForm.endpointOrToken.trim()
    const secondaryInput = accountForm.secondaryValue.trim()
    const proxyInput = accountForm.proxyUrl.trim()
    if (kind === 'telegram' && !editingAccount?.hasSecret && !endpointInput) {
      toast.error('请填写 Telegram Bot Token')
      return
    }
    if (
      kind === 'qq' &&
      accountForm.connectionMode === 'forward_ws' &&
      !endpointInput
    ) {
      toast.error('正向 WebSocket 模式请填写 OneBot 地址（如 ws://127.0.0.1:3001）')
      return
    }

    const isQqReverseWs =
      kind === 'qq' && accountForm.connectionMode === 'reverse_ws'
    // Only the fields that belong to the chosen platform are submitted.
    const endpointOrToken = isQqReverseWs
      ? null
      : endpointInput || null
    // Backend contract: null keeps the stored value, "" clears it. Telegram's
    // legacy group whitelist is cleared only on an explicit click, so saving
    // any other field keeps it; QQ still sends its access token, and Telegram
    // proxyUrl sends "" when cleared so an old proxy can be removed.
    const secondaryValue = kind === 'qq'
      ? secondaryInput
      : clearLegacyGroups
        ? ''
        : null
    const updateProxyUrl = kind === 'telegram' ? proxyInput : null
    const createProxyUrl = kind === 'telegram' ? proxyInput || null : null

    const session = accountDialogSessionRef.current
    setSavingChannel(true)
    setAccountError(null)
    try {
      if (editingAccount) {
        const outcome = await onUpdateChannel(editingAccount.id, {
          name: cleanName,
          enabled: accountForm.enabled,
          accountLabel: null,
          endpointOrToken,
          clearEndpoint: isQqReverseWs ? true : null,
          secondaryValue,
          proxyUrl: updateProxyUrl,
        })
        if (accountDialogSessionRef.current !== session) return
        notifySave(
          kind === 'telegram' && clearLegacyGroups
            ? `${cleanName} 配置已保存，旧群白名单已清空`
            : `${cleanName} 配置已保存`,
          outcome.refresh
        )
      } else {
        const outcome = await onCreateChannel({
          kind,
          name: cleanName,
          enabled: accountForm.enabled,
          endpointOrToken: isQqReverseWs ? '' : endpointOrToken,
          secondaryValue: kind === 'qq' ? secondaryInput || null : null,
          proxyUrl: createProxyUrl,
        })
        if (accountDialogSessionRef.current !== session) return
        if (isQqReverseWs) {
          const wsUrl = `ws://${window.location.host}/api/channels/qq/ws/${outcome.value.id}`
          const conclusion = saveConclusion(
            `已添加 ${cleanName}`,
            outcome.refresh
          )
          const options = {
            description: `反向 WS 地址：${wsUrl}`,
            action: {
              label: '复制地址',
              onClick: () => {
                void navigator.clipboard
                  .writeText(wsUrl)
                  .then(() => toast.success('已复制反向 WS 地址'))
              },
            },
          }
          if (conclusion.tone === 'success') {
            toast.success(conclusion.text, options)
          } else {
            toast.warning(conclusion.text, options)
          }
        } else {
          notifySave(`已添加渠道账号「${cleanName}」`, outcome.refresh)
        }
      }
      setChannelDialogOpen(false)
    } catch (err) {
      if (accountDialogSessionRef.current !== session) return
      const message = errorMessage(err, '保存账号配置失败')
      setAccountError(message)
      toast.error(message)
    } finally {
      if (accountDialogSessionRef.current === session) {
        setSavingChannel(false)
      }
    }
  }

  const handleToggleAccount = async (acc: ChannelDto, checked: boolean) => {
    if (acc.kind === 'web') return
    if (checked && acc.kind === 'telegram' && !acc.hasSecret) {
      toast.error('请先点击「配置」填入 Telegram Bot Token')
      openEditAccount(acc)
      return
    }
    try {
      const outcome = await onUpdateChannel(acc.id, {
        name: null,
        enabled: checked,
        accountLabel: null,
        endpointOrToken: null,
        clearEndpoint: null,
        secondaryValue: null,
        proxyUrl: null,
      })
      notifySave(
        checked ? `已启用 ${acc.name}` : `已停用 ${acc.name}`,
        outcome.refresh
      )
    } catch (err) {
      toast.error(errorMessage(err, '切换账号状态失败'))
    }
  }

  const handleConfirmDeleteAccount = async () => {
    if (!deletingAccount) return
    const account = deletingAccount
    try {
      const outcome = await onDeleteChannel(account.id)
      notifySave(`已移除账号「${account.name}」`, outcome.refresh)
    } catch (err) {
      toast.error(errorMessage(err, '移除渠道账号失败'))
    } finally {
      setDeletingAccount(null)
    }
  }

  const selectedProtocolMeta = resolveProtocolMeta(providerForm.protocol)
  const reverseWsUrl = editingAccount
    ? `ws://${window.location.host}/api/channels/qq/ws/${editingAccount.id}`
    : null

  return (
    <PageShell
      title="连接"
      tip="配置大模型协议与模型能力参数，按角色分配模型，并管理多个平台渠道账号。"
      actions={
        <>
          <Button
            variant="ghost"
            size="sm"
            disabled={refreshingPreset}
            onClick={async () => {
              setRefreshingPreset(true)
              try {
                const res = await api.refreshModelsDevPreset()
                toast.success(res.message)
              } catch (err) {
                toast.error(
                  err instanceof Error ? err.message : '更新 models.dev 预设失败'
                )
              } finally {
                setRefreshingPreset(false)
              }
            }}
          >
            <RotateCw
              className={cn(refreshingPreset && 'animate-spin')}
              data-icon="inline-start"
            />
            {refreshingPreset ? '更新预设中…' : '更新模型预设'}
          </Button>
          <Button size="sm" onClick={openCreateProvider}>
            <Plus data-icon="inline-start" />
            添加提供商
          </Button>
        </>
      }
    >
      <section className="flex flex-col gap-3">
        <ModelRolesSection
          providers={providers}
          modelRoles={modelRoles}
          onCreateProvider={openCreateProvider}
          onUpdateRole={onUpdateRole}
        />
        <ProvidersSection
          providers={providers}
          expandedProviders={expandedProviders}
          testingProviderId={testingProviderId}
          fetchingCardProviders={fetchingCardProviders}
          getProviderModels={providerModels}
          onToggleExpanded={(providerId) => {
            setExpandedProviders((previous) => ({
              ...previous,
              [providerId]: !previous[providerId],
            }))
          }}
          onTestProvider={(provider) => void handleTest(provider)}
          onEditProvider={openEditProvider}
          onDeleteProvider={setDeletingProvider}
          onFetchModels={(provider) => void handleFetchModelsOnCard(provider)}
          onCreateModel={(provider) => {
            openModelEditor(
              { scope: 'provider', providerId: provider.id },
              'create',
              createConservativeGpt56SolDefaults(
                provider.protocol === 'gemini' ? 'gemini-2.5-flash' : 'gpt-5.6-sol',
                'manual'
              )
            )
          }}
          onEditModel={(provider, model) =>
            openModelEditor({ scope: 'provider', providerId: provider.id }, 'edit', model)
          }
          onToggleModel={handleToggleCardModel}
          onRemoveModel={handleRemoveCardModel}
        />
      </section>


      {/* Section 2: Platform Channels (Multi-account Redesign) */}
      <section className="flex flex-col gap-3">
        <div className="flex items-center justify-between gap-4">
          <div className="flex items-center gap-1.5">
            <h2 className="text-xs font-medium tracking-wide text-muted-foreground">
              平台渠道与账号
            </h2>
            <InfoTip content="支持在同一台 BeBot 上接入多个 Telegram 或 QQ 账号；所有账号共用同一套大脑与记忆，并可在「灵魂与能力 → 聊天策略」统一管理接入名单。" />
          </div>
          <Button variant="outline" size="sm" onClick={openCreateAccount}>
            <Plus data-icon="inline-start" />
            添加渠道账号
          </Button>
        </div>

        <div className="flex flex-col divide-y divide-border-subtle rounded-xl border border-border bg-card">
          {/* Built-in Web channel */}
          {webChannel && (
            <div className="flex items-center justify-between gap-4 px-5 py-3.5">
              <div className="flex min-w-0 items-center gap-3.5">
                <div className="flex size-9 shrink-0 items-center justify-center rounded-lg border border-border-subtle bg-background text-muted-foreground">
                  <Globe className="size-4" />
                </div>
                <div className="flex min-w-0 flex-wrap items-center gap-2">
                  <span className="text-sm font-medium text-foreground">
                    {webChannel.name}
                  </span>
                  <Badge
                    variant="secondary"
                    className="h-4 rounded px-1.5 text-[10px] font-normal"
                  >
                    内置
                  </Badge>
                  <span className="inline-flex items-center gap-1.5 text-xs text-muted-foreground">
                    <span className="size-1.5 rounded-full bg-status-ok" />
                    在线
                  </span>
                </div>
              </div>
              <Switch checked disabled aria-label="Web 内置对话已启用" />
            </div>
          )}

          {/* External multi-account rows */}
          {externalAccounts.length === 0 ? (
            <div className="px-5 py-8 text-center text-xs text-muted-foreground">
              尚未添加外部平台账号，点击右上角「添加渠道账号」接入 Telegram 或 QQ。
            </div>
          ) : (
            externalAccounts.map((acc) => {
              const Icon = CHANNEL_ICON[acc.kind]
              const isConnected = acc.enabled && acc.status === 'connected'
              const isConnecting = acc.enabled && acc.status !== 'connected'

              return (
                <div
                  key={acc.id}
                  className="flex flex-col gap-3 px-5 py-3.5 sm:flex-row sm:items-center sm:justify-between"
                >
                  <div className="flex min-w-0 items-center gap-3.5">
                    <div className="flex size-9 shrink-0 items-center justify-center rounded-lg border border-border-subtle bg-background text-muted-foreground">
                      <Icon className="size-4" />
                    </div>
                    <div className="flex min-w-0 flex-col gap-0.5">
                      <div className="flex flex-wrap items-center gap-2">
                        <span className="truncate text-sm font-medium text-foreground">
                          {acc.name}
                        </span>
                        <Badge
                          variant="outline"
                          className="h-4 rounded px-1.5 text-[10px] font-normal text-muted-foreground"
                        >
                          {acc.kind === 'telegram' ? 'Telegram' : 'QQ'}
                        </Badge>
                        <span className="inline-flex items-center gap-1.5 text-xs text-muted-foreground">
                          <span
                            className={cn(
                              'size-1.5 rounded-full',
                              isConnected
                                ? 'bg-status-ok'
                                : isConnecting
                                  ? 'bg-status-warn'
                                  : 'bg-muted-foreground/40'
                            )}
                          />
                          {isConnected
                            ? '已连接'
                            : isConnecting
                              ? '连接中'
                              : '未启用'}
                        </span>
                        {acc.accountLabel &&
                          acc.accountLabel !== acc.name &&
                          acc.accountLabel !== '未连接' && (
                            <span className="truncate font-mono text-xs text-muted-foreground">
                              {acc.accountLabel}
                            </span>
                          )}
                      </div>

                      {acc.enabled && acc.lastError && (
                        <p className="truncate text-xs text-status-warn">
                          {acc.lastError}
                        </p>
                      )}
                    </div>
                  </div>

                  <div className="flex shrink-0 items-center justify-end gap-2">
                    <Button
                      variant="outline"
                      size="sm"
                      onClick={() => openEditAccount(acc)}
                    >
                      <Sliders data-icon="inline-start" />
                      配置
                    </Button>
                    <Button
                      variant="ghost"
                      size="icon-sm"
                      onClick={() => setDeletingAccount(acc)}
                      aria-label={`移除账号 ${acc.name}`}
                      className="text-muted-foreground hover:text-destructive"
                    >
                      <Trash />
                    </Button>
                    <Switch
                      checked={acc.enabled}
                      aria-label={`开关 ${acc.name}`}
                      onCheckedChange={(checked) =>
                        void handleToggleAccount(acc, checked)
                      }
                    />
                  </div>
                </div>
              )
            })
          )}
        </div>
      </section>


      {/* Add / Edit Provider Dialog */}
      <Dialog
        open={providerDialogOpen}
        onOpenChange={handleProviderDialogOpenChange}
      >
        <DialogContent className="flex max-h-[90vh] flex-col gap-0 overflow-hidden p-0 sm:max-w-2xl">
          <DialogHeader className="border-b border-border-subtle px-6 py-4">
            <DialogTitle>
              {editingProvider ? '编辑模型提供商' : '添加模型提供商'}
            </DialogTitle>
          </DialogHeader>

          <div className="flex-1 overflow-y-auto px-6 py-5">
            <FieldGroup className="gap-4">
              <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
                <Field>
                  <FieldLabel htmlFor="prov-name">显示名称</FieldLabel>
                  <Input
                    id="prov-name"
                    value={providerForm.name}
                    disabled={savingProvider}
                    onChange={(e) =>
                      updateProviderForm((f) => ({ ...f, name: e.target.value }))
                    }
                    placeholder="例如：OpenAI / Anthropic / Gemini"
                  />
                </Field>

                <Field>
                  <FieldLabel>接口协议</FieldLabel>
                  <Select
                    value={providerForm.protocol}
                    disabled={savingProvider}
                    onValueChange={(v) =>
                      handleProtocolChange(v as ProviderProtocol)
                    }
                  >
                    <SelectTrigger className="w-full">
                      <SelectValue />
                    </SelectTrigger>
                    <SelectContent>
                      <SelectGroup>
                        {PROTOCOL_OPTIONS.map((opt) => (
                          <SelectItem key={opt.value} value={opt.value}>
                            {opt.label}
                          </SelectItem>
                        ))}
                      </SelectGroup>
                    </SelectContent>
                  </Select>
                  <FieldDescription className="text-xs">
                    {selectedProtocolMeta.endpointHint}
                  </FieldDescription>
                </Field>
              </div>

              <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
                <Field>
                  <FieldLabel htmlFor="prov-url">Base URL</FieldLabel>
                  <Input
                    id="prov-url"
                    value={providerForm.baseUrl}
                    disabled={savingProvider}
                    onChange={(e) =>
                      updateProviderForm((f) => ({
                        ...f,
                        baseUrl: e.target.value,
                      }))
                    }
                    className="font-mono text-xs"
                    placeholder={selectedProtocolMeta.defaultBaseUrl}
                  />
                </Field>

                <Field>
                  <FieldLabel htmlFor="prov-key">API Key</FieldLabel>
                  <Input
                    id="prov-key"
                    type="password"
                    value={providerForm.apiKey}
                    disabled={savingProvider}
                    onChange={(e) =>
                      updateProviderForm((f) => ({ ...f, apiKey: e.target.value }))
                    }
                    placeholder={
                      editingProvider
                        ? `留空保持现有密钥 (${editingProvider.apiKeyMasked || '未设'})`
                        : providerForm.protocol === 'gemini'
                          ? 'AIza...'
                          : 'sk-...'
                    }
                  />
                </Field>
              </div>

              <Separator className="my-1 bg-border-subtle" />

              {/* Provider model list */}
              <div className="flex flex-col gap-3">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div className="flex items-center gap-1.5">
                    <span className="text-sm font-medium text-foreground">
                      可用模型（{providerForm.modelConfigs.length}）
                    </span>
                    <InfoTip content="抓取 /models 后自动匹配 models.dev 参数；Gemini 协议同时支持聊天与生图模型（Imagen / Gemini Image）。" />
                  </div>

                  <div className="flex items-center gap-2">
                    <Button
                      type="button"
                      variant="outline"
                      size="sm"
                      disabled={fetchingDialogModels}
                      onClick={() => void handleFetchModelsInDialog()}
                    >
                      {fetchingDialogModels ? (
                        <LoaderCircle
                          className="animate-spin"
                          data-icon="inline-start"
                        />
                      ) : (
                        <Download data-icon="inline-start" />
                      )}
                      {fetchingDialogModels ? '抓取中…' : '一键抓取 /models'}
                    </Button>
                    <Button
                      type="button"
                      variant="outline"
                      size="sm"
                      onClick={() =>
                        openModelEditor(
                          { scope: 'dialog' },
                          'create',
                          createConservativeGpt56SolDefaults(
                            providerForm.protocol === 'gemini'
                              ? 'gemini-2.5-flash'
                              : 'gpt-5.6-sol',
                            'manual'
                          )
                        )
                      }
                    >
                      <Plus data-icon="inline-start" />
                      添加模型
                    </Button>
                  </div>
                </div>

                <div className="flex max-h-64 flex-col divide-y divide-border-subtle overflow-y-auto rounded-lg border border-border bg-muted/20">
                  {providerForm.modelConfigs.length === 0 ? (
                    <div className="px-4 py-6 text-center text-xs text-muted-foreground">
                      暂无模型，请点击上方「一键抓取 /models」或「添加模型」
                    </div>
                  ) : (
                    providerForm.modelConfigs.map((model) => (
                      <div
                        key={model.id}
                        className="flex items-center justify-between gap-3 px-3.5 py-2.5"
                      >
                        <div className="flex min-w-0 items-center gap-3">
                          <Switch
                            checked={model.enabled}
                            aria-label={`启用模型 ${model.id}`}
                            onCheckedChange={(checked) =>
                              updateProviderForm((prev) => ({
                                ...prev,
                                modelConfigs: prev.modelConfigs.map((m) =>
                                  m.id === model.id
                                    ? { ...m, enabled: checked }
                                    : m
                                ),
                              }))
                            }
                          />
                          <div className="flex min-w-0 flex-col gap-0.5">
                            <div className="flex flex-wrap items-center gap-1.5">
                              <span
                                className={cn(
                                  'truncate text-xs font-medium',
                                  model.enabled
                                    ? 'text-foreground'
                                    : 'text-muted-foreground line-through'
                                )}
                              >
                                {model.displayName || model.id}
                              </span>
                              <span className="truncate font-mono text-[11px] text-muted-foreground">
                                {model.id}
                              </span>
                              <Badge
                                variant="secondary"
                                className="h-4 rounded px-1.5 text-[10px] font-normal"
                              >
                                {model.category === 'image' ? 'Image' : 'Chat'}
                              </Badge>
                            </div>
                            <span className="truncate text-[11px] text-muted-foreground">
                              {summarizeModelCapabilities(model)}
                            </span>
                          </div>
                        </div>

                        <div className="flex shrink-0 items-center gap-1">
                          <Button
                            type="button"
                            variant="ghost"
                            size="icon-xs"
                            aria-label={`编辑模型 ${model.id}`}
                            onClick={() =>
                              openModelEditor({ scope: 'dialog' }, 'edit', model)
                            }
                          >
                            <Sliders />
                          </Button>
                          <Button
                            type="button"
                            variant="ghost"
                            size="icon-xs"
                            aria-label={`删除模型 ${model.id}`}
                            onClick={() =>
                              updateProviderForm((prev) => ({
                                ...prev,
                                modelConfigs: prev.modelConfigs.filter(
                                  (m) => m.id !== model.id
                                ),
                              }))
                            }
                            className="text-muted-foreground hover:text-destructive"
                          >
                            <Trash />
                          </Button>
                        </div>
                      </div>
                    ))
                  )}
                </div>
              </div>
            </FieldGroup>
          </div>

          <DialogFooter className="mx-0 mb-0 shrink-0 border-t border-border-subtle px-6 py-3.5">
            <Button
              variant="outline"
              onClick={() => handleProviderDialogOpenChange(false)}
            >
              取消
            </Button>
            <Button
              disabled={savingProvider}
              onClick={() => void submitProvider()}
            >
              {savingProvider ? '保存中…' : '保存提供商'}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      {/* Detailed Model Config Modal */}
      <ModelConfigModal
        open={modelEditor.open}
        mode={modelEditor.open ? modelEditor.mode : 'create'}
        initialModel={modelEditor.open ? modelEditor.model : null}
        onOpenChange={(open) => {
          if (!open) closeModelEditor()
        }}
        onConfirm={handleModelModalConfirm}
      />

      {/* Unified Centered Dialog for Adding / Editing Channel Account */}
      <Dialog
        open={channelDialogOpen}
        onOpenChange={handleChannelDialogOpenChange}
      >
        <DialogContent className="flex max-h-[90vh] flex-col gap-0 overflow-hidden p-0 sm:max-w-lg">
          <DialogHeader className="border-b border-border-subtle px-6 py-4">
            <DialogTitle>
              {editingAccount ? `配置 ${editingAccount.name}` : '添加平台渠道账号'}
            </DialogTitle>
          </DialogHeader>

          <div className="flex-1 overflow-y-auto px-6 py-5">
            <FieldGroup className="gap-4">
              {/* Platform picker */}
              <Field>
                <FieldLabel>平台类型</FieldLabel>
                <div className="grid grid-cols-2 gap-2">
                  {(
                    [
                      { value: 'telegram', label: 'Telegram', icon: Send },
                      {
                        value: 'qq',
                        label: 'QQ（OneBot 11）',
                        icon: MessageCircle,
                      },
                    ] as const
                  ).map((item) => {
                    const Icon = item.icon
                    const active = accountForm.kind === item.value
                    const locked = !!editingAccount
                    return (
                      <button
                        key={item.value}
                        type="button"
                        disabled={locked}
                        onClick={() => switchAccountKind(item.value)}
                        className={cn(
                          'flex items-center gap-2 rounded-lg border px-3 py-2 text-xs transition-colors',
                          active
                            ? 'border-foreground bg-accent/60 font-medium text-foreground'
                            : 'border-border bg-background text-muted-foreground hover:text-foreground',
                          locked && 'cursor-not-allowed opacity-70'
                        )}
                      >
                        <Icon className="size-3.5 shrink-0" />
                        <span>{item.label}</span>
                      </button>
                    )
                  })}
                </div>
              </Field>

              <Field>
                <FieldLabel htmlFor="acc-name">账号备注名称</FieldLabel>
                <Input
                  id="acc-name"
                  value={accountForm.name}
                  onChange={(e) =>
                    setAccountForm((f) => ({ ...f, name: e.target.value }))
                  }
                  placeholder={
                    accountForm.kind === 'telegram'
                      ? '例如：Telegram 主号 / 私人助理 Bot'
                      : '例如：QQ 日常号 / 桌游群专用号'
                  }
                />
              </Field>

              {accountForm.kind === 'telegram' ? (
                <>
                  <Field>
                    <div className="flex items-center gap-1">
                      <FieldLabel htmlFor="acc-tg-token">Bot Token</FieldLabel>
                      <InfoTip content="从 @BotFather 获取；采用长轮询收发，无需公网域名，连上后自动读取 @username。" />
                    </div>
                    <Input
                      id="acc-tg-token"
                      type="password"
                      autoComplete="new-password"
                      value={accountForm.endpointOrToken}
                      onChange={(e) =>
                        setAccountForm((f) => ({
                          ...f,
                          endpointOrToken: e.target.value,
                        }))
                      }
                      placeholder={
                        editingAccount?.hasSecret
                          ? `留空保持现有 Token (${editingAccount.endpointOrTokenMasked})`
                          : '123456789:ABC-DEF...'
                      }
                      className="font-mono text-xs"
                    />
                    {editingAccount?.hasSecret && accountForm.endpointOrToken.trim() && (
                      <p className="text-xs text-muted-foreground">
                        更换 Token 会按新账号连接，即便是同一个 Bot。旧会话仍可查看，但不会转交给新连接。只改备注或代理时请留空。
                      </p>
                    )}
                  </Field>

                  <Field>
                    <div className="flex items-center gap-1">
                      <FieldLabel htmlFor="acc-tg-proxy">
                        代理地址（可选）
                      </FieldLabel>
                      <InfoTip content="留空则沿用系统环境变量 HTTPS_PROXY；可为不同 Telegram 账号单独指定代理。" />
                    </div>
                    <Input
                      id="acc-tg-proxy"
                      autoComplete="off"
                      value={accountForm.proxyUrl}
                      onChange={(e) =>
                        setAccountForm((f) => ({
                          ...f,
                          proxyUrl: e.target.value,
                        }))
                      }
                      placeholder="http://127.0.0.1:7890"
                      className="font-mono text-xs"
                    />
                  </Field>

                  {editingAccount?.kind === 'telegram' &&
                    editingAccount.secondaryValue && (
                      <Field>
                        <div className="flex items-center gap-1">
                          <FieldLabel htmlFor="acc-tg-legacy-groups">
                            历史账号级群白名单（仅对当前账号生效）
                          </FieldLabel>
                          <InfoTip content="旧版本为该账号单独保存的群名单，只限制这一个 Telegram 账号。清空后由「灵魂与能力 → 聊天策略」的全局名单接管。" />
                        </div>
                        {clearLegacyGroups ? (
                          <div className="flex items-center justify-between gap-2 rounded-lg border border-border-subtle bg-muted/25 px-3 py-2 text-xs text-muted-foreground">
                            <span>保存后清空该账号的旧群白名单，改由全局名单控制</span>
                            <Button
                              type="button"
                              variant="ghost"
                              size="sm"
                              onClick={() => setClearLegacyGroups(false)}
                            >
                              撤销
                            </Button>
                          </div>
                        ) : (
                          <>
                            <Input
                              id="acc-tg-legacy-groups"
                              readOnly
                              value={editingAccount.secondaryValue}
                              className="bg-muted/40 font-mono text-xs"
                            />
                            <div className="flex flex-wrap items-center justify-between gap-2">
                              <FieldDescription className="text-[11px]">
                                不点清空时，保存其他字段不会改动这份名单。
                              </FieldDescription>
                              <Button
                                type="button"
                                variant="outline"
                                size="sm"
                                onClick={() => setClearLegacyGroups(true)}
                              >
                                清空旧限制，交由全局名单控制
                              </Button>
                            </div>
                          </>
                        )}
                      </Field>
                    )}
                </>
              ) : (
                <>
                  <Field>
                    <FieldLabel>连接方式</FieldLabel>
                    <div className="inline-flex w-fit items-center gap-1 rounded-lg border border-border bg-background p-0.5 text-xs">
                      <button
                        type="button"
                        onClick={() =>
                          setAccountForm((f) => ({
                            ...f,
                            connectionMode: 'forward_ws',
                          }))
                        }
                        className={cn(
                          'rounded-md px-3 py-1 transition-colors',
                          accountForm.connectionMode === 'forward_ws'
                            ? 'bg-accent font-medium text-foreground'
                            : 'text-muted-foreground hover:text-foreground'
                        )}
                      >
                        正向 WebSocket
                      </button>
                      <button
                        type="button"
                        onClick={() =>
                          setAccountForm((f) => ({
                            ...f,
                            connectionMode: 'reverse_ws',
                          }))
                        }
                        className={cn(
                          'rounded-md px-3 py-1 transition-colors',
                          accountForm.connectionMode === 'reverse_ws'
                            ? 'bg-accent font-medium text-foreground'
                            : 'text-muted-foreground hover:text-foreground'
                        )}
                      >
                        反向 WebSocket
                      </button>
                    </div>
                  </Field>

                  {accountForm.connectionMode === 'forward_ws' ? (
                    <Field>
                      <FieldLabel htmlFor="acc-qq-ws">
                        OneBot WebSocket 地址
                      </FieldLabel>
                      <Input
                        id="acc-qq-ws"
                        value={accountForm.endpointOrToken}
                        onChange={(e) =>
                          setAccountForm((f) => ({
                            ...f,
                            endpointOrToken: e.target.value,
                          }))
                        }
                        placeholder="ws://127.0.0.1:3001"
                        className="font-mono text-xs"
                      />
                    </Field>
                  ) : (
                    <Field>
                      <div className="flex items-center gap-1">
                        <FieldLabel>专属反向 WS 接入地址</FieldLabel>
                        <InfoTip content="在 NapCat / OneBot 端填入此地址，每个 QQ 账号拥有独立路径互不冲突。" />
                      </div>
                      {reverseWsUrl ? (
                        <div className="flex items-center gap-1.5">
                          <Input
                            readOnly
                            value={reverseWsUrl}
                            className="bg-muted/40 font-mono text-xs"
                          />
                          <Button
                            type="button"
                            variant="outline"
                            size="icon-sm"
                            aria-label="复制接入地址"
                            onClick={() => {
                              void navigator.clipboard
                                .writeText(reverseWsUrl)
                                .then(() => toast.success('已复制反向 WS 地址'))
                            }}
                          >
                            <Copy />
                          </Button>
                        </div>
                      ) : (
                        <p className="rounded-lg border border-dashed border-border bg-muted/25 px-3 py-2 text-xs text-muted-foreground">
                          保存账号后将自动生成专属接入路径（
                          <span className="font-mono">
                            /api/channels/qq/ws/&lt;账号ID&gt;
                          </span>
                          ），并可直接一键复制。
                        </p>
                      )}
                    </Field>
                  )}

                  <Field>
                    <FieldLabel htmlFor="acc-qq-token">
                      Access Token（可选）
                    </FieldLabel>
                    <Input
                      id="acc-qq-token"
                      type="password"
                      value={accountForm.secondaryValue}
                      onChange={(e) =>
                        setAccountForm((f) => ({
                          ...f,
                          secondaryValue: e.target.value,
                        }))
                      }
                      placeholder="与 NapCat 配置保持一致，未设置可留空"
                      className="font-mono text-xs"
                    />
                  </Field>
                </>
              )}

              <Separator className="bg-border-subtle" />

              <div className="flex items-center justify-between gap-4">
                <span className="text-xs font-medium text-foreground">
                  保存后立即启用连接
                </span>
                <Switch
                  checked={accountForm.enabled}
                  onCheckedChange={(v) =>
                    setAccountForm((f) => ({ ...f, enabled: v }))
                  }
                />
              </div>

              {accountError && (
                <p
                  role="alert"
                  className="rounded-lg border border-destructive/40 bg-destructive/5 px-3 py-2 text-xs text-destructive"
                >
                  {accountError}。请调整账号名称或相关配置后重试。
                </p>
              )}
            </FieldGroup>
          </div>

          <DialogFooter className="mx-0 mb-0 shrink-0 border-t border-border-subtle px-6 py-3.5">
            <Button
              variant="outline"
              onClick={() => handleChannelDialogOpenChange(false)}
            >
              取消
            </Button>
            <Button
              disabled={savingChannel}
              onClick={() => void submitAccount()}
            >
              {savingChannel ? '保存中…' : '保存账号'}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      {/* Delete Provider Confirmation */}
      <AlertDialog
        open={!!deletingProvider}
        onOpenChange={(open) => !open && setDeletingProvider(null)}
      >
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>移除模型提供商？</AlertDialogTitle>
            <AlertDialogDescription>
              确认移除「{deletingProvider?.name}」？使用该提供商的模型角色将重置为未指定。
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel>取消</AlertDialogCancel>
            <AlertDialogAction
              onClick={async () => {
                const provider = deletingProvider
                if (!provider) return
                try {
                  const outcome = await modelWrites.remove(provider.id, () => onDeleteProvider(provider.id))
                  notifySave(`已移除 ${provider.name}`, outcome.refresh)
                } catch (err) {
                  toast.error(errorMessage(err, '移除失败'))
                } finally {
                  setDeletingProvider(null)
                }
              }}
            >
              确认移除
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>

      {/* Delete Channel Account Confirmation */}
      <AlertDialog
        open={!!deletingAccount}
        onOpenChange={(open) => !open && setDeletingAccount(null)}
      >
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>移除渠道账号？</AlertDialogTitle>
            <AlertDialogDescription>
              移除「{deletingAccount?.name}」将断开该账号的连接，已有历史聊天记录与记忆不会删除。
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel>取消</AlertDialogCancel>
            <AlertDialogAction
              onClick={() => void handleConfirmDeleteAccount()}
            >
              确认移除
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </PageShell>
  )
}
