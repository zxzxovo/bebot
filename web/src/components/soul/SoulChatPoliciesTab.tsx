import { LoaderCircle, Plus, Shield, Sliders, Users, X } from '@/components/icons'
import { ChannelTag } from '@/components/ChannelTag'
import { InfoTip } from '@/components/InfoTip'
import type {
  ChatAccessEntryDto,
  ChatAccessMode,
  ChatListMode,
  ChatPolicyDto,
  ChatPolicyOverviewDto,
  ChatReplyMode,
  ChannelKind,
} from '@/types/domain'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import {
  Empty,
  EmptyDescription,
  EmptyHeader,
  EmptyMedia,
  EmptyTitle,
} from '@/components/ui/empty'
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
import { TabsContent } from '@/components/ui/tabs'
import { cn } from '@/lib/utils'

interface SoulChatPoliciesTabProps {
  accessMode: ChatAccessMode
  manualListMode: ChatListMode
  chatPolicyOverview: ChatPolicyOverviewDto | null
  chatPolicies: ChatPolicyDto[]
  activeAccessEntries: ChatAccessEntryDto[]
  updatingAccess: boolean
  entryChannel: ChannelKind
  entryIsGroup: boolean
  entryExternalId: string
  entryLabel: string
  addingEntry: boolean
  onChangeAccessMode: (mode: ChatAccessMode) => void
  onChangeManualListMode: (mode: ChatListMode) => void
  onEntryChannelChange: (channel: ChannelKind) => void
  onEntryIsGroupChange: (isGroup: boolean) => void
  onEntryExternalIdChange: (value: string) => void
  onEntryLabelChange: (value: string) => void
  onAddAccessEntry: () => void
  onRemoveAccessEntry: (id: string) => void
  onOpenPolicyDialog: (policy: ChatPolicyDto) => void
  onQuickModeChange: (policy: ChatPolicyDto, mode: ChatReplyMode) => void
}

export function SoulChatPoliciesTab({
  accessMode,
  manualListMode,
  chatPolicyOverview,
  chatPolicies,
  activeAccessEntries,
  updatingAccess,
  entryChannel,
  entryIsGroup,
  entryExternalId,
  entryLabel,
  addingEntry,
  onChangeAccessMode,
  onChangeManualListMode,
  onEntryChannelChange,
  onEntryIsGroupChange,
  onEntryExternalIdChange,
  onEntryLabelChange,
  onAddAccessEntry,
  onRemoveAccessEntry,
  onOpenPolicyDialog,
  onQuickModeChange,
}: SoulChatPoliciesTabProps) {
  return (
    <TabsContent
      value="chat_policies"
      className="mt-0 min-h-0 flex-1 px-6 py-6 md:px-8"
    >
      <div className="mx-auto flex max-w-5xl flex-col gap-6 pb-4">
        <section className="flex flex-col gap-3">
          <div className="flex items-center gap-1.5">
            <Shield className="size-3.5 text-muted-foreground" />
            <h2 className="text-xs font-medium tracking-wide text-muted-foreground">
              总策略与接入控制
            </h2>
            <InfoTip content="自动接入：收到平台消息后自动接入并出现在对话页。手动名单：通过白名单或黑名单控制允许接入的聊天；从自动接入切换为手动名单时，当前所有平台聊天会自动加入白名单。" />
          </div>

          <div className="flex flex-col gap-4 rounded-xl border border-border bg-card p-5">
            <div className="flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between">
              <div className="flex items-center gap-2">
                <span className="text-sm font-medium text-foreground">接入方式</span>
                <Badge variant="secondary" className="h-5 rounded px-1.5 text-[11px] font-normal">
                  {accessMode === 'auto'
                    ? '自动接入'
                    : manualListMode === 'whitelist'
                      ? '手动 · 白名单'
                      : '手动 · 黑名单'}
                </Badge>
              </div>

              <div className="inline-flex w-fit items-center gap-1 rounded-lg border border-border bg-background p-0.5 text-xs">
                <button
                  type="button"
                  disabled={updatingAccess}
                  onClick={() => onChangeAccessMode('auto')}
                  className={cn(
                    'rounded-md px-3 py-1 transition-colors',
                    accessMode === 'auto'
                      ? 'bg-accent font-medium text-foreground'
                      : 'text-muted-foreground hover:text-foreground'
                  )}
                >
                  自动接入
                </button>
                <button
                  type="button"
                  disabled={updatingAccess}
                  onClick={() => onChangeAccessMode('manual')}
                  className={cn(
                    'rounded-md px-3 py-1 transition-colors',
                    accessMode === 'manual'
                      ? 'bg-accent font-medium text-foreground'
                      : 'text-muted-foreground hover:text-foreground'
                  )}
                >
                  手动名单
                </button>
              </div>
            </div>

            {accessMode === 'manual' && (
              <>
                <Separator className="bg-border-subtle" />

                <div className="rounded-lg border border-border-subtle bg-muted/20 p-4">
                  <div className="flex flex-col gap-3 sm:flex-row sm:items-start sm:justify-between">
                    <div className="flex min-w-0 flex-col gap-1">
                      <div className="flex items-center gap-1.5">
                        <span className="text-sm font-medium text-foreground">名单控制</span>
                        <InfoTip content="白名单仅接入列出的聊天；黑名单会拦截列出的聊天。切换模式不会删除另一份名单。" />
                      </div>
                      <p className="max-w-xl text-xs leading-relaxed text-muted-foreground">
                        先选择名单模式，再在下方添加需要控制的聊天。
                      </p>
                    </div>

                    <div className="inline-flex w-fit shrink-0 items-center gap-1 rounded-lg border border-border bg-background p-0.5 text-xs">
                      <button
                        type="button"
                        disabled={updatingAccess}
                        onClick={() => onChangeManualListMode('whitelist')}
                        className={cn(
                          'rounded-md px-2.5 py-1 transition-colors',
                          manualListMode === 'whitelist'
                            ? 'bg-accent font-medium text-foreground'
                            : 'text-muted-foreground hover:text-foreground'
                        )}
                      >
                        白名单 ({chatPolicyOverview?.whitelist.length ?? 0})
                      </button>
                      <button
                        type="button"
                        disabled={updatingAccess}
                        onClick={() => onChangeManualListMode('blacklist')}
                        className={cn(
                          'rounded-md px-2.5 py-1 transition-colors',
                          manualListMode === 'blacklist'
                            ? 'bg-accent font-medium text-foreground'
                            : 'text-muted-foreground hover:text-foreground'
                        )}
                      >
                        黑名单 ({chatPolicyOverview?.blacklist.length ?? 0})
                      </button>
                    </div>
                  </div>

                  <Separator className="my-4 bg-border-subtle" />

                  <div className="flex flex-col gap-2.5">
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <span className="text-xs font-medium text-foreground">添加聊天</span>
                      <span className="text-[11px] text-muted-foreground">支持 Telegram 和 QQ</span>
                    </div>

                    <div className="grid grid-cols-1 gap-2 sm:grid-cols-[120px_96px_1fr_156px_auto]">
                      <Select value={entryChannel} onValueChange={(v) => onEntryChannelChange(v as ChannelKind)}>
                        <SelectTrigger className="h-8 bg-background text-xs">
                          <SelectValue />
                        </SelectTrigger>
                        <SelectContent>
                          <SelectGroup>
                            <SelectItem value="telegram">Telegram</SelectItem>
                            <SelectItem value="qq">QQ</SelectItem>
                          </SelectGroup>
                        </SelectContent>
                      </Select>

                      <Select
                        value={entryIsGroup ? 'group' : 'private'}
                        onValueChange={(v) => onEntryIsGroupChange(v === 'group')}
                      >
                        <SelectTrigger className="h-8 bg-background text-xs">
                          <SelectValue />
                        </SelectTrigger>
                        <SelectContent>
                          <SelectGroup>
                            <SelectItem value="group">群聊</SelectItem>
                            <SelectItem value="private">私聊</SelectItem>
                          </SelectGroup>
                        </SelectContent>
                      </Select>

                      <Input
                        value={entryExternalId}
                        onChange={(e) => onEntryExternalIdChange(e.target.value)}
                        onKeyDown={(e) => {
                          if (e.key === 'Enter') {
                            e.preventDefault()
                            onAddAccessEntry()
                          }
                        }}
                        placeholder={
                          entryChannel === 'qq'
                            ? entryIsGroup
                              ? '群号或 group:123456'
                              : 'QQ 号或 private:123456'
                            : entryIsGroup
                              ? 'Telegram 群 Chat ID（如 -100...）'
                              : 'Telegram 用户 Chat ID'
                        }
                        className="h-8 bg-background font-mono text-xs"
                      />

                      <Input
                        value={entryLabel}
                        onChange={(e) => onEntryLabelChange(e.target.value)}
                        onKeyDown={(e) => {
                          if (e.key === 'Enter') {
                            e.preventDefault()
                            onAddAccessEntry()
                          }
                        }}
                        placeholder="备注名称（可选）"
                        className="h-8 bg-background text-xs"
                      />

                      <Button
                        size="sm"
                        variant="outline"
                        disabled={addingEntry || !entryExternalId.trim()}
                        onClick={onAddAccessEntry}
                        className="h-8"
                      >
                        {addingEntry ? (
                          <LoaderCircle className="size-3.5 animate-spin" />
                        ) : (
                          <Plus data-icon="inline-start" />
                        )}
                        添加
                      </Button>
                    </div>

                    <Separator className="my-4 bg-border-subtle" />

                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <span className="text-xs font-medium text-foreground">当前名单</span>
                      <span className="text-[11px] text-muted-foreground">{activeAccessEntries.length} 个聊天</span>
                    </div>

                    {activeAccessEntries.length === 0 ? (
                      <div className="rounded-lg border border-dashed border-border px-4 py-4 text-center text-xs text-muted-foreground">
                        当前{manualListMode === 'whitelist' ? '白名单' : '黑名单'}为空，可在上方输入平台聊天标识添加。
                      </div>
                    ) : (
                      <div className="flex flex-wrap gap-2">
                        {activeAccessEntries.map((entry) => (
                          <div
                            key={entry.id}
                            className="inline-flex max-w-full items-center gap-1.5 rounded-lg border border-border-subtle bg-background px-2.5 py-1.5 text-xs"
                          >
                            <ChannelTag channel={entry.channel} />
                            <span className="text-[11px] text-muted-foreground">{entry.isGroup ? '群' : '私'}</span>
                            <span className="max-w-36 truncate font-medium text-foreground">{entry.label}</span>
                            {entry.label !== entry.externalId && (
                              <span className="max-w-36 truncate font-mono text-[11px] text-muted-foreground">
                                {entry.externalId}
                              </span>
                            )}
                            <button
                              type="button"
                              onClick={() => onRemoveAccessEntry(entry.id)}
                              aria-label={`移除 ${entry.label}`}
                              className="ml-0.5 inline-flex size-4 items-center justify-center rounded text-muted-foreground/70 transition-colors hover:bg-muted hover:text-destructive"
                            >
                              <X className="size-3" />
                            </button>
                          </div>
                        ))}
                      </div>
                    )}
                  </div>
                </div>
              </>
            )}
          </div>
        </section>

        <section className="flex flex-col gap-3">
          <div className="flex items-center gap-1.5">
            <Users className="size-3.5 text-muted-foreground" />
            <h2 className="text-xs font-medium tracking-wide text-muted-foreground">
              {accessMode === 'manual' && manualListMode === 'whitelist' ? '白名单聊天策略' : '聊天回复策略'}
            </h2>
            <InfoTip content="按具体聊天配置回复分寸、触发关键词、上下文窗口、工具权限与记忆隔离。处于「静默旁听」时只记录消息不自动发言。" />
          </div>

          {chatPolicies.length === 0 ? (
            <Empty className="rounded-xl border border-border bg-card py-12">
              <EmptyHeader>
                <EmptyMedia variant="icon"><Users /></EmptyMedia>
                <EmptyTitle>
                  {accessMode === 'manual' && manualListMode === 'whitelist' ? '白名单中还没有聊天' : '还没有接入中的平台聊天'}
                </EmptyTitle>
                <EmptyDescription>
                  {accessMode === 'manual' && manualListMode === 'whitelist'
                    ? '在上方添加白名单聊天标识后，即可在这里预先配置其参与策略。'
                    : '在 Telegram 或 QQ 收到第一条消息后，可在这里按会话调整回复分寸与能力边界。'}
                </EmptyDescription>
              </EmptyHeader>
            </Empty>
          ) : (
            <div className="flex flex-col divide-y divide-border-subtle rounded-xl border border-border bg-card">
              {chatPolicies.map((p) => {
                const quietLabel = p.quietHoursStart && p.quietHoursEnd
                  ? `静音 ${p.quietHoursStart}-${p.quietHoursEnd}`
                  : '沿用全局静音'
                const contextLabel = p.contextHistoryLimit === 0
                  ? '上下文沿用全局'
                  : `上下文 ${p.contextHistoryLimit} 条`
                const modeOptions: Array<[ChatReplyMode, string]> = p.isGroup
                  ? [
                      ['mention_only', '仅 @ 或回复'],
                      ['smart', '智能插话'],
                      ['active', '积极参与'],
                      ['muted', '静默旁听'],
                    ]
                  : [['active', '正常回复'], ['muted', '静默旁听']]
                const effectiveMode: ChatReplyMode = p.isGroup
                  ? p.replyMode
                  : p.replyMode === 'muted' ? 'muted' : 'active'
                const customTags: string[] = []
                if (!p.enableMemoryDigest) customTags.push('不总结记忆')
                if (!p.allowCrossChatMemory) customTags.push('记忆隔离')
                if (!p.allowTools) customTags.push('禁用工具')
                else if (!p.allowImageGen) customTags.push('禁用生图')
                if (p.customInstruction.trim()) customTags.push('含专属指令')

                return (
                  <div key={p.id} className="flex flex-col gap-3 px-5 py-3.5 sm:flex-row sm:items-center sm:justify-between">
                    <div className="flex min-w-0 flex-col gap-1">
                      <div className="flex flex-wrap items-center gap-2">
                        <span className="truncate text-sm font-medium text-foreground">{p.title}</span>
                        <ChannelTag channel={p.channel} />
                        <Badge variant="secondary" className="h-4 rounded px-1.5 text-[10px] font-normal">{p.isGroup ? '群聊' : '私聊'}</Badge>
                        {!p.conversationId && <Badge variant="outline" className="h-4 rounded px-1.5 text-[10px] font-normal text-muted-foreground">待接入</Badge>}
                        {customTags.map((tag) => <Badge key={tag} variant="outline" className="h-4 rounded px-1.5 text-[10px] font-normal text-muted-foreground">{tag}</Badge>)}
                      </div>
                      <div className="flex flex-wrap items-center gap-x-2.5 gap-y-0.5 text-xs text-muted-foreground">
                        <span className="font-mono text-[11px]">{p.externalId}</span>
                        {p.isGroup ? <span>冷却 {p.cooldownSeconds}s · 每日上限 {p.dailyProactiveLimit} 条 · {quietLabel}</span> : <span>{contextLabel} · {quietLabel}</span>}
                      </div>
                    </div>

                    <div className="flex shrink-0 items-center justify-end gap-2">
                      <Button variant="ghost" size="icon-sm" onClick={() => onOpenPolicyDialog(p)} aria-label={`编辑「${p.title}」详细策略`} title="详细策略配置">
                        <Sliders />
                      </Button>
                      <Select value={effectiveMode} onValueChange={(v) => onQuickModeChange(p, v as ChatReplyMode)}>
                        <SelectTrigger className="h-8 w-36 bg-background text-xs"><SelectValue /></SelectTrigger>
                        <SelectContent><SelectGroup>{modeOptions.map(([value, label]) => <SelectItem key={value} value={value}>{label}</SelectItem>)}</SelectGroup></SelectContent>
                      </Select>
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
