import { useState } from 'react'
import { toast } from 'sonner'
import { Clock, LoaderCircle, Pencil, Play, Plus, Sliders, Trash, Wrench } from '@/components/icons'
import { ChannelTag } from '@/components/ChannelTag'
import { InfoTip } from '@/components/InfoTip'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import {
  Empty,
  EmptyContent,
  EmptyDescription,
  EmptyHeader,
  EmptyMedia,
  EmptyTitle,
} from '@/components/ui/empty'
import { Field, FieldGroup, FieldLabel } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import {
  Select,
  SelectContent,
  SelectGroup,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select'
import { Switch } from '@/components/ui/switch'
import { TabsContent } from '@/components/ui/tabs'
import { parseIntField } from '@/lib/intInput'
import { cn } from '@/lib/utils'
import type {
  ConversationDto,
  RoutineDto,
  ToolConfigFieldDto,
  ToolSettingDto,
  UpdateToolSettingRequest,
} from '@/types/domain'

interface SoulCapabilitiesTabProps {
  tools: ToolSettingDto[]
  routines: RoutineDto[]
  conversations: ConversationDto[]
  maxToolRounds: number
  onSaveMaxToolRounds: (rounds: number) => Promise<void>
  onGoConnections?: () => void
  onToggleTool: (name: string, enabled: boolean) => void
  onUpdateToolConfig: (
    name: string,
    config: NonNullable<UpdateToolSettingRequest['config']>
  ) => Promise<void>
  onCreateRoutine: () => void
  onToggleRoutine: (id: string, enabled: boolean) => void
  onRunRoutine: (routine: RoutineDto) => void
  runningRoutineId: string | null
  onEditRoutine: (routine: RoutineDto) => void
  onDeleteRoutine: (routine: RoutineDto) => void
}

interface ToolConfigPanelProps {
  tool: ToolSettingDto
  onUpdateToolConfig: (
    name: string,
    config: NonNullable<UpdateToolSettingRequest['config']>
  ) => Promise<void>
}

const searchFieldProviders: Record<string, string> = {
  tavily_api_key: 'tavily',
  brave_api_key: 'brave',
  endpoint: 'searxng',
}

function ToolConfigPanel({ tool, onUpdateToolConfig }: ToolConfigPanelProps) {
  const [drafts, setDrafts] = useState<Record<string, string>>({})
  const [saving, setSaving] = useState(false)
  const provider = tool.config.find((field) => field.key === 'provider')?.value
  const fields = tool.name === 'web_search'
    ? tool.config.filter(({ key }) => !searchFieldProviders[key] || searchFieldProviders[key] === provider)
    : tool.config

  const clearDraft = (key: string) => {
    setDrafts((prev) => {
      if (!(key in prev)) return prev
      const next = { ...prev }
      delete next[key]
      return next
    })
  }

  const save = async (key: string, value: string | null): Promise<boolean> => {
    setSaving(true)
    try {
      await onUpdateToolConfig(tool.name, { [key]: value })
      return true
    } catch {
      return false
    } finally {
      setSaving(false)
    }
  }

  const commitNumber = async (field: ToolConfigFieldDto) => {
    const raw = drafts[field.key]
    if (raw === undefined) return
    const parsed = parseIntField(raw, {
      min: field.min ?? 0,
      max: field.max ?? Number.MAX_SAFE_INTEGER,
      label: field.label,
    })
    if (!parsed.ok) {
      toast.error(parsed.message)
      clearDraft(field.key)
      return
    }
    const next = String(parsed.value)
    if (next === field.value) {
      clearDraft(field.key)
      return
    }
    if (await save(field.key, next)) {
      clearDraft(field.key)
    }
  }

  const renderField = (field: ToolConfigFieldDto) => {
    if (field.kind === 'toggle') {
      return (
        <div
          key={field.key}
          className="flex items-start justify-between gap-4 sm:col-span-2"
        >
          <div className="flex flex-col gap-0.5">
            <span className="text-sm font-medium text-foreground">{field.label}</span>
            <span className="text-xs leading-relaxed text-muted-foreground">{field.help}</span>
          </div>
          <Switch
            checked={field.value === 'true'}
            disabled={saving}
            onCheckedChange={(checked) => void save(field.key, checked ? 'true' : 'false')}
            aria-label={`${tool.label}：${field.label}`}
          />
        </div>
      )
    }
    if (field.kind === 'select') {
      return (
        <Field key={field.key}>
          <FieldLabel>{field.label}</FieldLabel>
          <Select
            value={field.value}
            disabled={saving}
            onValueChange={(value) => {
              if (tool.name === 'web_search' && field.key === 'provider') {
                for (const key of Object.keys(searchFieldProviders)) clearDraft(key)
              }
              void save(field.key, value)
            }}
          >
            <SelectTrigger className="h-8 w-full bg-background text-xs" aria-label={`${tool.label}：${field.label}`}>
              <SelectValue placeholder={tool.name === 'web_search' && field.key === 'provider' ? '请选择搜索源' : undefined} />
            </SelectTrigger>
            <SelectContent>
              <SelectGroup>
                {field.options.map((option) => (
                  <SelectItem key={option.value} value={option.value}>
                    {option.label}
                  </SelectItem>
                ))}
              </SelectGroup>
            </SelectContent>
          </Select>
          <p className="text-xs leading-relaxed text-muted-foreground">{field.help}</p>
        </Field>
      )
    }
    const inputId = `tool-config-${tool.name}-${field.key}`
    if (field.kind === 'secret' || field.kind === 'text') {
      const secret = field.kind === 'secret'
      const draft = drafts[field.key] ?? (secret ? '' : field.value)
      const value = draft.trim()
      const changed = secret ? value !== '' : value !== field.value
      const commit = async () => {
        if (saving || !changed) return
        if (secret) clearDraft(field.key)
        if (await save(field.key, value)) clearDraft(field.key)
      }
      return (
        <Field key={field.key}>
          <FieldLabel htmlFor={inputId}>{field.label}</FieldLabel>
          <div className="flex flex-wrap items-center gap-2">
            <Input
              id={inputId}
              type={secret ? 'password' : 'text'}
              autoComplete={secret ? 'new-password' : 'off'}
              placeholder={secret ? (field.isSet ? '已设置，留空保留' : '未设置') : undefined}
              value={draft}
              disabled={saving}
              onChange={(e) => {
                const value = e.target.value
                setDrafts((prev) => ({ ...prev, [field.key]: value }))
              }}
              onKeyDown={(e) => {
                if (e.key === 'Enter') void commit()
              }}
              className="h-8 min-w-28 flex-1"
            />
            <Button type="button" size="sm" variant="outline" disabled={saving || !changed} onClick={() => void commit()} aria-label={`保存${field.label}`}>
              保存
            </Button>
            {secret && field.isSet && (
              <Button type="button" size="sm" variant="ghost" disabled={saving} aria-label={`清除${field.label}`} onClick={() => {
                clearDraft(field.key)
                void save(field.key, null)
              }}>
                清除
              </Button>
            )}
          </div>
          <p className="text-xs leading-relaxed text-muted-foreground">{field.help}</p>
        </Field>
      )
    }
    return (
      <Field key={field.key}>
        <FieldLabel htmlFor={inputId}>{field.label}</FieldLabel>
        <div className="flex items-center gap-2">
          <Input
            id={inputId}
            type="number"
            min={field.min ?? undefined}
            max={field.max ?? undefined}
            value={drafts[field.key] ?? field.value}
            disabled={saving}
            onChange={(e) => {
              const value = e.target.value
              setDrafts((prev) => ({ ...prev, [field.key]: value }))
            }}
            onBlur={() => void commitNumber(field)}
            onKeyDown={(e) => {
              if (e.key === 'Enter') e.currentTarget.blur()
            }}
            className="h-8 w-24 bg-background font-mono text-xs"
          />
          {field.unit && <span className="text-xs text-muted-foreground">{field.unit}</span>}
        </div>
        <p className="text-xs leading-relaxed text-muted-foreground">{field.help}</p>
      </Field>
    )
  }

  return (
    <div className="border-t border-border-subtle bg-muted/25 px-5 py-4">
      <FieldGroup className="grid grid-cols-1 gap-x-6 gap-y-4 sm:grid-cols-2">
        {fields.map(renderField)}
      </FieldGroup>
      <p className="mt-4 text-xs leading-relaxed text-muted-foreground">
        {tool.name === 'web_search'
          ? '切换搜索源不会清除已保存的设置。聊天中可指定返回条数。'
          : '这些默认值会自动写进工具提示词；聊天中用户明确提出的新要求优先。'}
      </p>
    </div>
  )
}

export function SoulCapabilitiesTab({
  tools,
  routines,
  conversations,
  maxToolRounds,
  onSaveMaxToolRounds,
  onGoConnections,
  onToggleTool,
  onUpdateToolConfig,
  onCreateRoutine,
  onToggleRoutine,
  onRunRoutine,
  runningRoutineId,
  onEditRoutine,
  onDeleteRoutine,
}: SoulCapabilitiesTabProps) {
  const [expandedTools, setExpandedTools] = useState<Record<string, boolean>>({})
  const [roundsDraft, setRoundsDraft] = useState<string | null>(null)
  const [savingRounds, setSavingRounds] = useState(false)

  const toggleToolConfig = (name: string) => {
    setExpandedTools((prev) => ({ ...prev, [name]: !prev[name] }))
  }

  const commitMaxToolRounds = async () => {
    if (roundsDraft === null || savingRounds) return
    const parsed = parseIntField(roundsDraft, {
      min: 1,
      max: 20,
      label: '单次最大调用轮次',
    })
    if (!parsed.ok) {
      toast.error(parsed.message)
      setRoundsDraft(null)
      return
    }
    if (parsed.value === maxToolRounds) {
      setRoundsDraft(null)
      return
    }
    setSavingRounds(true)
    try {
      await onSaveMaxToolRounds(parsed.value)
      setRoundsDraft(null)
    } catch (err) {
      toast.error(err instanceof Error ? err.message : '保存工具调用轮次失败')
    } finally {
      setSavingRounds(false)
    }
  }

  return (
    <TabsContent
      value="capabilities"
      className="mt-0 min-h-0 flex-1 px-6 py-6 md:px-8"
    >
      <div className="mx-auto flex max-w-5xl flex-col gap-6 pb-4">
        <section className="flex flex-col gap-3">
          <div className="flex items-center gap-1.5">
            <Wrench className="size-3.5 text-muted-foreground" />
            <h2 className="text-xs font-medium tracking-wide text-muted-foreground">内置工具能力</h2>
          </div>

          <div className="flex flex-col divide-y divide-border-subtle rounded-xl border border-border bg-card">
            {tools.map((tool) => {
              const hasConfig = tool.config.length > 0
              const expanded = hasConfig && !!expandedTools[tool.name]
              const isSearch = tool.name === 'web_search'
              return (
                <div key={tool.name} className="flex flex-col">
                  <div className="flex items-center justify-between gap-4 px-5 py-3.5">
                    <div className="flex min-w-0 flex-wrap items-center gap-1.5">
                      <span className="text-sm font-medium text-foreground">{tool.label}</span>
                      <InfoTip content={tool.description} label={`${tool.label}说明`} />
                      {!tool.available && tool.hint && (
                        <span className="ml-1 inline-flex items-center gap-1.5 text-xs text-status-warn">
                          <span role={isSearch ? 'status' : undefined}>{isSearch ? `暂不可用：${tool.hint}` : tool.hint}</span>
                          {isSearch ? (
                            hasConfig && !expanded && (
                              <button type="button" onClick={() => toggleToolConfig(tool.name)} className="underline hover:text-foreground">补全搜索配置</button>
                            )
                          ) : onGoConnections && (
                            <button type="button" onClick={onGoConnections} className="underline hover:text-foreground">去配置</button>
                          )}
                        </span>
                      )}
                    </div>
                    <div className="flex shrink-0 items-center gap-1">
                      {hasConfig && (
                        <Button
                          variant="ghost"
                          size="icon-sm"
                          className={cn(expanded && 'bg-muted text-foreground')}
                          aria-expanded={expanded}
                          aria-label={`配置 ${tool.label}`}
                          title="默认配置"
                          onClick={() => toggleToolConfig(tool.name)}
                        >
                          <Sliders />
                        </Button>
                      )}
                      <Switch checked={tool.enabled} onCheckedChange={(checked) => onToggleTool(tool.name, checked)} aria-label={`开关 ${tool.label}`} />
                    </div>
                  </div>
                  {expanded && (
                    <ToolConfigPanel tool={tool} onUpdateToolConfig={onUpdateToolConfig} />
                  )}
                </div>
              )
            })}

            <div className="flex items-center justify-between gap-4 px-5 py-3.5">
              <div className="flex min-w-0 items-center gap-1.5">
                <label
                  htmlFor="soul-max-tool-rounds"
                  className="text-sm font-medium text-foreground"
                >
                  单次最大调用轮次
                </label>
                <InfoTip content="单次回复中允许连续调用工具的最大轮数（默认 8，范围 1–20）。达到上限后模型会直接汇总已有结果作答，避免陷入重试循环。" />
              </div>
              <div className="flex shrink-0 items-center gap-2">
                <Input
                  id="soul-max-tool-rounds"
                  type="number"
                  min={1}
                  max={20}
                  value={roundsDraft ?? String(maxToolRounds)}
                  disabled={savingRounds}
                  onChange={(e) => setRoundsDraft(e.target.value)}
                  onBlur={() => void commitMaxToolRounds()}
                  onKeyDown={(e) => {
                    if (e.key === 'Enter') e.currentTarget.blur()
                  }}
                  className="h-8 w-20 bg-background text-right font-mono text-xs tabular-nums"
                />
                <span className="text-xs text-muted-foreground">轮</span>
              </div>
            </div>
          </div>
        </section>

        <section className="flex flex-col gap-3">
          <div className="flex items-center gap-1.5">
            <Clock className="size-3.5 text-muted-foreground" />
            <h2 className="text-xs font-medium tracking-wide text-muted-foreground">定时任务与主动触达</h2>
            <InfoTip content="到点后 BeBot 会以自然口吻主动发消息；也可在对话中直接说「半小时后提醒我…」自动创建。立即试跑会真实发送到目标会话，不消耗一次性任务，也不改变下次运行时间。" />
          </div>

          {routines.length === 0 ? (
            <Empty className="rounded-xl border border-border bg-card py-12">
              <EmptyHeader>
                <EmptyMedia variant="icon"><Clock /></EmptyMedia>
                <EmptyTitle>还没有定时任务</EmptyTitle>
                <EmptyDescription>可以设置每日简报、周期提醒，或在对话中直接让 BeBot 记下提醒。</EmptyDescription>
              </EmptyHeader>
              <EmptyContent>
                <Button size="sm" variant="outline" onClick={onCreateRoutine} disabled={conversations.length === 0}>
                  <Plus data-icon="inline-start" />新建定时任务
                </Button>
              </EmptyContent>
            </Empty>
          ) : (
            <div className="flex flex-col divide-y divide-border-subtle rounded-xl border border-border bg-card">
              {routines.map((rt) => {
                const isRunning = runningRoutineId === rt.id
                return (
                  <div key={rt.id} className="flex flex-col gap-3 px-5 py-4 sm:flex-row sm:items-start sm:justify-between">
                    <div className="flex min-w-0 flex-1 flex-col gap-1.5">
                      <div className="flex flex-wrap items-center gap-2">
                        <span className={cn('text-sm font-medium', rt.enabled ? 'text-foreground' : 'text-muted-foreground line-through')}>{rt.name}</span>
                        <Badge variant="secondary" className="h-5 rounded px-1.5 font-mono text-[11px] font-normal">{rt.scheduleLabel}</Badge>
                        <ChannelTag channel={rt.channel} />
                        <span className="text-xs text-muted-foreground">{rt.conversationTitle}</span>
                      </div>
                      <p className="line-clamp-2 text-xs leading-relaxed text-muted-foreground">{rt.prompt}</p>
                      <div className="flex flex-wrap items-center gap-3 text-[11px] text-muted-foreground">
                        {rt.nextRunAt && <span>下次：{rt.nextRunAt}</span>}
                        {rt.lastRunAt && <span>上次：{rt.lastRunAt}</span>}
                        {rt.lastStatus === 'error' && rt.lastError && <span className="text-destructive">失败：{rt.lastError}</span>}
                      </div>
                    </div>

                    <div className="flex shrink-0 items-center gap-1.5">
                      <Switch checked={rt.enabled} onCheckedChange={(checked) => onToggleRoutine(rt.id, checked)} aria-label={`开关定时任务 ${rt.name}`} />
                      <Button variant="ghost" size="icon-sm" disabled={isRunning} onClick={() => onRunRoutine(rt)} aria-label="立即试跑" title="立即试跑一次（会真实发送到目标会话）">
                        {isRunning ? <LoaderCircle className="animate-spin" /> : <Play />}
                      </Button>
                      <Button variant="ghost" size="icon-sm" onClick={() => onEditRoutine(rt)} aria-label="编辑定时任务"><Pencil /></Button>
                      <Button variant="ghost" size="icon-sm" onClick={() => onDeleteRoutine(rt)} aria-label="删除定时任务"><Trash /></Button>
                    </div>
                  </div>
                )
              })}
            </div>
          )}
        </section>
      </div>
    </TabsContent>
  )
}
