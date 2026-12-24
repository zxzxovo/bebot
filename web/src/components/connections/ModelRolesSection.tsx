import { useState } from 'react'
import { toast } from 'sonner'
import { InfoTip } from '@/components/InfoTip'
import { ChevronDown, Plug, Plus } from '@/components/icons'
import { Button } from '@/components/ui/button'
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from '@/components/ui/collapsible'
import {
  Empty,
  EmptyContent,
  EmptyDescription,
  EmptyHeader,
  EmptyMedia,
  EmptyTitle,
} from '@/components/ui/empty'
import {
  Select,
  SelectContent,
  SelectGroup,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select'
import { pickDefaultRoleModel, roleEligibleModels } from '@/lib/modelRoleBindings'
import {
  effectivePrimary,
  fallbackChain,
  roleTargets,
  targetKey,
  type RoleUpdate,
} from '@/lib/modelRolePolicy'
import type { ModelRole, ModelRoleDto, ProviderDto } from '@/types/domain'
import { ModelRolePolicyEditor } from './ModelRolePolicyEditor'

const UNASSIGNED = '__none__'

interface ModelRolesSectionProps {
  providers: readonly ProviderDto[]
  modelRoles: readonly ModelRoleDto[]
  onCreateProvider: () => void
  onUpdateRole: (request: RoleUpdate) => Promise<void>
}

interface RoleRowProps {
  providers: readonly ProviderDto[]
  assignment: ModelRoleDto
  chat?: ModelRoleDto
  saving: ModelRole | null
  onSave: (request: RoleUpdate, label: string) => Promise<boolean>
}

function RoleRow({ providers, assignment, chat, saving, onSave }: RoleRowProps) {
  const { role, label } = assignment
  const [open, setOpen] = useState(false)
  const [draft, setDraft] = useState<Partial<RoleUpdate> | null>(null)
  const request: RoleUpdate = {
    role, providerId: assignment.providerId, model: assignment.model, policy: assignment.policy,
    ...draft,
  }
  const { providerId, model, policy } = request
  const currentProvider = providers.find((p) => p.id === providerId) ?? null
  const eligibleModels = roleEligibleModels(role, currentProvider)
  const bindingInvalid = !!model && !eligibleModels.some((item) => item.id === model)
  const primary = effectivePrimary(request, chat)
  const targets = roleTargets(role, providers)
  const chain = fallbackChain(targets, primary, policy.fallbacks)
  const vision = role === 'image' ? new Map() : roleTargets('vision', providers)
  const invalidTargets = chain.entries.some((item) => item.invalid) ||
    (!!policy.visionModel && !vision.has(targetKey(policy.visionModel)))
  const inherit = role === 'memory' && !model

  const changePrimary = (providerId: string | null, model: string | null) => {
    const next = { ...request, providerId, model }
    const primary = effectivePrimary(next, chat)
    // A promoted fallback cannot also remain in the chain. Let the user review the change.
    const fallbacks = policy.fallbacks.filter((item) => !primary || targetKey(item) !== targetKey(primary))
    const promoted = fallbacks.length !== policy.fallbacks.length
    if (draft || invalidTargets || promoted) {
      setDraft({ providerId, model, policy: { ...policy, fallbacks } })
      setOpen(true)
      if (promoted) toast.info('新主模型已从回退列表移除，请确认并保存配置')
      return
    }
    void onSave(next, label)
  }

  return (
    <Collapsible open={open} onOpenChange={setOpen} className="min-w-0 px-5 py-3">
      <div className="grid grid-cols-1 items-center gap-2 md:grid-cols-[minmax(0,1fr)_minmax(0,196px)_minmax(0,240px)_auto]">
        <div className="flex min-w-0 flex-col gap-0.5">
          <div className="flex items-center gap-1.5">
            <span className="text-sm font-medium text-foreground">{label}</span>
            <InfoTip content={assignment.hint} label={`${label}说明`} />
          </div>
          {bindingInvalid && <span className="text-xs break-all text-status-warn">{model} 已不可用，请重新选择</span>}
          {invalidTargets && <span className="text-xs text-status-warn">高级配置中有失效或重复模型</span>}
          {inherit && <span className="text-xs text-muted-foreground">沿用主聊天模型，策略独立</span>}
        </div>
        <Select
          value={providerId ?? UNASSIGNED}
          disabled={!!saving || (!providerId && providers.length === 0)}
          onValueChange={(id) => {
            if (id === UNASSIGNED) return changePrimary(null, null)
            const provider = providers.find((item) => item.id === id) ?? null
            const first = pickDefaultRoleModel(role, provider)
            if (first) changePrimary(id, first)
          }}
        >
          <SelectTrigger aria-label={`${label}提供商`} className="w-full min-w-0"><SelectValue placeholder="未指定提供商" /></SelectTrigger>
          <SelectContent><SelectGroup>
            <SelectItem value={UNASSIGNED}>{role === 'memory' ? '沿用主聊天' : '暂不启用'}</SelectItem>
            {providers.map((provider) => (
              <SelectItem key={provider.id} value={provider.id} disabled={!pickDefaultRoleModel(role, provider)}>{provider.name}</SelectItem>
            ))}
          </SelectGroup></SelectContent>
        </Select>
        <Select
          value={model ?? UNASSIGNED}
          disabled={!!saving || !currentProvider || (!model && !eligibleModels.length)}
          onValueChange={(id) => {
            if (id === UNASSIGNED) return changePrimary(null, null)
            if (currentProvider && eligibleModels.some((item) => item.id === id)) changePrimary(currentProvider.id, id)
          }}
        >
          <SelectTrigger aria-label={`${label}主模型`} className="w-full min-w-0"><SelectValue placeholder="未指定模型" /></SelectTrigger>
          <SelectContent><SelectGroup>
            <SelectItem value={UNASSIGNED}>{inherit ? chat?.model ?? '主聊天未绑定' : '未指定'}</SelectItem>
            {eligibleModels.map((item) => (
              <SelectItem key={item.id} value={item.id} className="font-mono text-xs">
                {item.displayName && item.displayName !== item.id ? `${item.displayName} (${item.id})` : item.id}
              </SelectItem>
            ))}
          </SelectGroup></SelectContent>
        </Select>
        <CollapsibleTrigger asChild>
          <Button variant="ghost" size="sm" aria-label={`${label}高级配置`} className="group justify-self-end">
            {saving === role ? '保存中…' : draft ? '未保存' : '高级配置'}
            <ChevronDown data-icon="inline-end" className="group-data-[state=open]:rotate-180" />
          </Button>
        </CollapsibleTrigger>
      </div>
      <CollapsibleContent>
        <ModelRolePolicyEditor
          role={role}
          policy={policy}
          chain={chain}
          vision={vision}
          dirty={!!draft}
          disabled={!!saving}
          invalid={bindingInvalid || invalidTargets}
          onChange={(policy) => setDraft({ ...draft, policy })}
          onCancel={() => setDraft(null)}
          onSave={async () => {
            if (await onSave(request, label)) setDraft(null)
          }}
        />
      </CollapsibleContent>
    </Collapsible>
  )
}

export function ModelRolesSection({ providers, modelRoles, onCreateProvider, onUpdateRole }: ModelRolesSectionProps) {
  // Each response replaces all roles. Avoid overlapping writes returning out of order.
  const [saving, setSaving] = useState<ModelRole | null>(null)
  const chat = modelRoles.find((item) => item.role === 'chat')
  const save = async (request: RoleUpdate, label: string) => {
    if (saving) return false
    setSaving(request.role)
    try {
      await onUpdateRole(request)
      toast.success(`已保存「${label}」配置`)
      return true
    } catch {
      // Provider errors can contain credentials. Never display raw response text here.
      toast.error(`「${label}」保存失败，请检查模型是否可用和网络连接后重试`)
      return false
    } finally {
      setSaving(null)
    }
  }

  return (
    <>
      <div className="flex items-center gap-1.5">
        <h2 className="text-xs font-medium tracking-wide text-muted-foreground">
          模型角色与提供商
        </h2>
        <InfoTip content="支持 OpenAI Completions / Responses、Anthropic 与 Google Gemini 四种协议，可按角色分工并精细配置聊天、推理与生图模型参数。" />
      </div>
      <div className="flex flex-col divide-y divide-border-subtle rounded-xl border border-border bg-card">
        {modelRoles.map((assignment) => (
          <RoleRow key={assignment.role} assignment={assignment} providers={providers} chat={chat} saving={saving} onSave={save} />
        ))}
      </div>
      {providers.length === 0 && (
        <Empty className="rounded-xl border border-dashed border-border bg-card/50 py-10">
          <EmptyHeader><EmptyMedia variant="icon"><Plug /></EmptyMedia><EmptyTitle>还没有配置大模型提供商</EmptyTitle><EmptyDescription>支持 OpenAI、Anthropic 与 Google Gemini 接口，支持一键抓取模型列表并自动匹配参数。</EmptyDescription></EmptyHeader>
          <EmptyContent><Button size="sm" onClick={onCreateProvider}><Plus data-icon="inline-start" />添加提供商</Button></EmptyContent>
        </Empty>
      )}
    </>
  )
}
