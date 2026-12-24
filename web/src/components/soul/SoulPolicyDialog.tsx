import { ChannelTag } from '@/components/ChannelTag'
import { InfoTip } from '@/components/InfoTip'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Checkbox } from '@/components/ui/checkbox'
import { Dialog, DialogContent, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { Field, FieldGroup, FieldLabel } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { Select, SelectContent, SelectGroup, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import { Separator } from '@/components/ui/separator'
import { Switch } from '@/components/ui/switch'
import { Textarea } from '@/components/ui/textarea'
import type { ChatPolicyDto, ChatReplyLengthPreference, ChatReplyMode } from '@/types/domain'

export interface PolicyAdvancedForm {
  triggerKeywords: string
  contextHistoryLimit: string
  replyLength: ChatReplyLengthPreference
  customInstruction: string
  allowTools: boolean
  allowImageGen: boolean
  allowRoutineTools: boolean
  enableMemoryDigest: boolean
  allowCrossChatMemory: boolean
}

const GROUP_REPLY_MODE_OPTIONS: Array<{ value: ChatReplyMode; label: string; hint: string }> = [
  { value: 'mention_only', label: '仅 @ 或回复', hint: '克制不插话，仅在被点名或回复时发言' },
  { value: 'smart', label: '智能插话', hint: '提到名字、关键词、群梗或开放提问时酌情参与，受冷却约束' },
  { value: 'active', label: '积极参与', hint: '跟随群聊自然搭话，仍遵守冷却、上限与免打扰时段' },
  { value: 'muted', label: '静默旁听', hint: '只记录对话与记忆，不主动发言（包括被 @）' },
]

const PRIVATE_REPLY_MODE_OPTIONS: Array<{ value: ChatReplyMode; label: string; hint: string }> = [
  { value: 'active', label: '正常回复', hint: '收到私聊消息时正常回复' },
  { value: 'muted', label: '静默旁听', hint: '只记录消息，不自动回复' },
]

interface SoulPolicyDialogProps {
  editingPolicy: ChatPolicyDto | null
  policyMode: ChatReplyMode
  policyCooldown: string
  policyDailyLimit: string
  policyQuietEnabled: boolean
  policyQuietStart: string
  policyQuietEnd: string
  policyAdv: PolicyAdvancedForm
  savingPolicy: boolean
  onPolicyModeChange: (mode: ChatReplyMode) => void
  onPolicyCooldownChange: (value: string) => void
  onPolicyDailyLimitChange: (value: string) => void
  onPolicyQuietEnabledChange: (enabled: boolean) => void
  onPolicyQuietStartChange: (value: string) => void
  onPolicyQuietEndChange: (value: string) => void
  onPolicyAdvChange: (patch: Partial<PolicyAdvancedForm>) => void
  onClose: () => void
  onSave: () => void
}

export function SoulPolicyDialog({
  editingPolicy,
  policyMode,
  policyCooldown,
  policyDailyLimit,
  policyQuietEnabled,
  policyQuietStart,
  policyQuietEnd,
  policyAdv,
  savingPolicy,
  onPolicyModeChange,
  onPolicyCooldownChange,
  onPolicyDailyLimitChange,
  onPolicyQuietEnabledChange,
  onPolicyQuietStartChange,
  onPolicyQuietEndChange,
  onPolicyAdvChange,
  onClose,
  onSave,
}: SoulPolicyDialogProps) {
  const modeOptions = editingPolicy?.isGroup ? GROUP_REPLY_MODE_OPTIONS : PRIVATE_REPLY_MODE_OPTIONS

  return (
    <Dialog open={!!editingPolicy} onOpenChange={(open) => { if (!open) onClose() }}>
      <DialogContent className="flex max-h-[88vh] flex-col gap-0 overflow-hidden p-0 sm:max-w-lg">
        <DialogHeader className="border-b border-border-subtle px-6 py-4">
          <div className="flex flex-wrap items-center gap-2 pr-6">
            <DialogTitle>{editingPolicy?.title ?? '聊天策略设置'}</DialogTitle>
            {editingPolicy && (
              <>
                <ChannelTag channel={editingPolicy.channel} />
                <Badge variant="secondary" className="h-4 rounded px-1.5 text-[10px] font-normal">{editingPolicy.isGroup ? '群聊' : '私聊'}</Badge>
              </>
            )}
          </div>
        </DialogHeader>

        <div className="flex-1 overflow-y-auto px-6 py-5">
          <FieldGroup className="gap-5">
            <div className="flex flex-col gap-3.5">
              <span className="text-xs font-medium text-muted-foreground">回复与节奏</span>
              <Field>
                <FieldLabel>参与模式</FieldLabel>
                <Select value={policyMode} onValueChange={(v) => onPolicyModeChange(v as ChatReplyMode)}>
                  <SelectTrigger className="bg-background"><SelectValue /></SelectTrigger>
                  <SelectContent><SelectGroup>{modeOptions.map((opt) => <SelectItem key={opt.value} value={opt.value}>{opt.label}</SelectItem>)}</SelectGroup></SelectContent>
                </Select>
                <p className="text-xs text-muted-foreground">{modeOptions.find((o) => o.value === policyMode)?.hint}</p>
              </Field>

              {editingPolicy?.isGroup && (
                <>
                  <div className="grid grid-cols-2 gap-3">
                    <Field>
                      <FieldLabel htmlFor="cp-cooldown">主动冷却（秒）</FieldLabel>
                      <Input id="cp-cooldown" type="number" min={0} max={86400} value={policyCooldown} onChange={(e) => onPolicyCooldownChange(e.target.value)} className="bg-background font-mono text-xs" />
                    </Field>
                    <Field>
                      <FieldLabel htmlFor="cp-limit">每日主动上限</FieldLabel>
                      <Input id="cp-limit" type="number" min={0} max={500} value={policyDailyLimit} onChange={(e) => onPolicyDailyLimitChange(e.target.value)} className="bg-background font-mono text-xs" />
                    </Field>
                  </div>
                  <Field>
                    <div className="flex items-center gap-1"><FieldLabel htmlFor="cp-keywords">触发关键词（可选）</FieldLabel><InfoTip content="在「智能插话」模式下，群消息命中这些词时会提高搭话意愿，多个关键词用逗号分隔。" /></div>
                    <Input id="cp-keywords" value={policyAdv.triggerKeywords} onChange={(e) => onPolicyAdvChange({ triggerKeywords: e.target.value })} placeholder="例如：聚餐, 报错, 推荐, 帮我看下" className="bg-background text-xs" />
                  </Field>
                </>
              )}

              <div className="flex flex-col gap-2.5">
                <div className="flex items-center justify-between"><span className="text-xs font-medium text-foreground">专属免打扰时段</span><Switch checked={policyQuietEnabled} onCheckedChange={onPolicyQuietEnabledChange} /></div>
                {policyQuietEnabled && (
                  <div className="flex items-center gap-2">
                    <Input type="time" value={policyQuietStart} onChange={(e) => onPolicyQuietStartChange(e.target.value)} className="h-8 bg-background font-mono text-xs" />
                    <span className="text-xs text-muted-foreground">至</span>
                    <Input type="time" value={policyQuietEnd} onChange={(e) => onPolicyQuietEndChange(e.target.value)} className="h-8 bg-background font-mono text-xs" />
                  </div>
                )}
              </div>
            </div>

            <Separator className="bg-border-subtle" />

            <div className="flex flex-col gap-3.5">
              <span className="text-xs font-medium text-muted-foreground">上下文与表达</span>
              <div className="grid grid-cols-2 gap-3">
                <Field>
                  <div className="flex items-center justify-between gap-2">
                    <div className="flex items-center gap-1"><FieldLabel htmlFor="cp-history">上下文条数</FieldLabel><InfoTip content="0 表示沿用全局的「消息上下文控制」，填 4–80 则本会话只用这个条数。" /></div>
                    <Button
                      variant="ghost"
                      size="xs"
                      className="text-muted-foreground"
                      disabled={policyAdv.contextHistoryLimit === '0'}
                      onClick={() => onPolicyAdvChange({ contextHistoryLimit: '0' })}
                    >
                      沿用全局
                    </Button>
                  </div>
                  <Input id="cp-history" type="number" min={0} max={80} value={policyAdv.contextHistoryLimit} onChange={(e) => onPolicyAdvChange({ contextHistoryLimit: e.target.value })} className="bg-background font-mono text-xs" />
                  <p className="text-xs text-muted-foreground">{policyAdv.contextHistoryLimit === '0' ? '跟随全局设置' : '本会话独立覆盖'}</p>
                </Field>
                <Field>
                  <FieldLabel>回复篇幅偏好</FieldLabel>
                  <Select value={policyAdv.replyLength} onValueChange={(v) => onPolicyAdvChange({ replyLength: v as ChatReplyLengthPreference })}>
                    <SelectTrigger className="bg-background text-xs"><SelectValue /></SelectTrigger>
                    <SelectContent><SelectGroup><SelectItem value="global">沿用全局风格</SelectItem><SelectItem value="concise">更简短利落</SelectItem><SelectItem value="detailed">更充分详细</SelectItem></SelectGroup></SelectContent>
                  </Select>
                </Field>
              </div>
              <Field>
                <div className="flex items-center gap-1"><FieldLabel htmlFor="cp-instruction">会话专属补充指令（可选）</FieldLabel><InfoTip content="只在此会话生效的性格或场景补充，例如「这是技术群，少卖萌多给结论」或「对长辈说话礼貌稳重」。" /></div>
                <Textarea id="cp-instruction" rows={2} value={policyAdv.customInstruction} onChange={(e) => onPolicyAdvChange({ customInstruction: e.target.value })} placeholder="留空则完全沿用全局人设…" className="bg-background text-xs leading-relaxed" />
              </Field>
            </div>

            <Separator className="bg-border-subtle" />

            <div className="flex flex-col gap-3">
              <span className="text-xs font-medium text-muted-foreground">工具与记忆权限</span>
              <div className="flex flex-col divide-y divide-border-subtle rounded-lg border border-border-subtle bg-muted/20">
                <div className="flex items-center justify-between gap-3 px-3.5 py-2.5">
                  <div className="flex items-center gap-1.5"><span className="text-xs font-medium text-foreground">允许调用工具</span><InfoTip content="关闭后在此会话中只进行纯对话，不调用搜索、生图、定时任务等任何工具。" /></div>
                  <Switch checked={policyAdv.allowTools} onCheckedChange={(v) => onPolicyAdvChange({ allowTools: v })} />
                </div>
                {policyAdv.allowTools && (
                  <div className="flex flex-wrap items-center gap-4 px-3.5 py-2.5 text-xs text-muted-foreground">
                    <label className="flex cursor-pointer items-center gap-2 text-foreground"><Checkbox checked={policyAdv.allowImageGen} onCheckedChange={(v) => onPolicyAdvChange({ allowImageGen: v === true })} /><span>允许生图</span></label>
                    <label className="flex cursor-pointer items-center gap-2 text-foreground"><Checkbox checked={policyAdv.allowRoutineTools} onCheckedChange={(v) => onPolicyAdvChange({ allowRoutineTools: v === true })} /><span>允许创建定时任务</span></label>
                  </div>
                )}
                <div className="flex items-center justify-between gap-3 px-3.5 py-2.5">
                  <div className="flex items-center gap-1.5"><span className="text-xs font-medium text-foreground">参与记忆提炼</span><InfoTip content="关闭后这个会话不再被提炼记忆：按消息数触发、定时触发、一键「立即提炼」都会跳过它，已经在排队的重试也会中止，手动补提炼会直接报错。适合通知群或临时测试群。" /></div>
                  <Switch checked={policyAdv.enableMemoryDigest} onCheckedChange={(v) => onPolicyAdvChange({ enableMemoryDigest: v })} />
                </div>
                <div className="flex items-center justify-between gap-3 px-3.5 py-2.5">
                  <div className="flex items-center gap-1.5"><span className="text-xs font-medium text-foreground">允许读取跨会话记忆</span><InfoTip content="关闭后此会话只能看到属于自己的记忆：回复时不再引用其他群聊或私聊的人物、群梗与话题，后台提炼本会话时也不会带入别的会话的记忆，「检索记忆」工具同样受限，避免隐私串群。" /></div>
                  <Switch checked={policyAdv.allowCrossChatMemory} onCheckedChange={(v) => onPolicyAdvChange({ allowCrossChatMemory: v })} />
                </div>
              </div>
            </div>
          </FieldGroup>
        </div>

        <DialogFooter className="mx-0 mb-0 shrink-0 border-t border-border-subtle px-6 py-3.5">
          <Button variant="outline" onClick={onClose}>取消</Button>
          <Button disabled={savingPolicy} onClick={onSave}>{savingPolicy ? '保存中…' : '保存'}</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
