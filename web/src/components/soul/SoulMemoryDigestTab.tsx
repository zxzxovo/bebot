import { Brain } from '@/components/icons'
import { InfoTip } from '@/components/InfoTip'
import { Badge } from '@/components/ui/badge'
import { Checkbox } from '@/components/ui/checkbox'
import { Field, FieldLabel } from '@/components/ui/field'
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
import type { MemoryDigestConfigDto, MemoryDigestTimerUnit } from '@/types/domain'

export type DigestNumberKey =
  | 'messageTriggerCount'
  | 'contextMessageCount'
  | 'contextTokenLimit'
  | 'timerIntervalValue'
  | 'timerDedupHours'
  | 'maxMessagesPerDigest'

interface SoulMemoryDigestTabProps {
  digestConfig: MemoryDigestConfigDto
  digestNumbers: Record<DigestNumberKey, string>
  onUpdateDigestField: <K extends keyof MemoryDigestConfigDto>(
    key: K,
    value: MemoryDigestConfigDto[K]
  ) => void
  onSetDigestNumber: (key: DigestNumberKey, value: string) => void
}

export function SoulMemoryDigestTab({
  digestConfig,
  digestNumbers,
  onUpdateDigestField,
  onSetDigestNumber,
}: SoulMemoryDigestTabProps) {
  return (
    <TabsContent
      value="memory_digest"
      className="mt-0 min-h-0 flex-1 px-6 py-6 md:px-8"
    >
      <div className="mx-auto flex max-w-5xl flex-col gap-6 pb-4">
        <section className="flex flex-col gap-3">
          <div className="flex items-center gap-1.5">
            <Brain className="size-3.5 text-muted-foreground" />
            <h2 className="text-xs font-medium tracking-wide text-muted-foreground">消息上下文控制</h2>
            <InfoTip content="只控制回复时附带多少条历史消息；当前这条消息始终单独发送，不占额度。" />
          </div>
          <div className="flex flex-col gap-4 rounded-xl border border-border bg-card p-5">
            <div className="flex items-center justify-between gap-4">
              <span className="text-sm font-medium text-foreground">回复时附带历史聊天记录</span>
              <Switch
                checked={digestConfig.contextEnabled}
                onCheckedChange={(v) => onUpdateDigestField('contextEnabled', v)}
              />
            </div>
            {digestConfig.contextEnabled && (
              <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
                <Field>
                  <FieldLabel>限制方式</FieldLabel>
                  <Select
                    value={digestConfig.contextLimitMode}
                    onValueChange={(v) => onUpdateDigestField('contextLimitMode', v as MemoryDigestConfigDto['contextLimitMode'])}
                  >
                    <SelectTrigger className="h-8 bg-background text-xs"><SelectValue /></SelectTrigger>
                    <SelectContent>
                      <SelectGroup>
                        <SelectItem value="messages">按消息条数</SelectItem>
                        <SelectItem value="tokens">按估算 token</SelectItem>
                      </SelectGroup>
                    </SelectContent>
                  </Select>
                </Field>
                {digestConfig.contextLimitMode === 'tokens' ? (
                  <Field>
                    <FieldLabel htmlFor="ctx-tokens">上限</FieldLabel>
                    <div className="flex items-center gap-2">
                      <Input
                        id="ctx-tokens"
                        type="number"
                        min={1}
                        max={200}
                        value={digestNumbers.contextTokenLimit}
                        onChange={(e) => onSetDigestNumber('contextTokenLimit', e.target.value)}
                        className="h-8 w-24 bg-background font-mono text-xs"
                      />
                      <span className="text-xs text-muted-foreground">k token</span>
                    </div>
                  </Field>
                ) : (
                  <Field>
                    <FieldLabel htmlFor="ctx-count">最多附带</FieldLabel>
                    <div className="flex items-center gap-2">
                      <Input
                        id="ctx-count"
                        type="number"
                        min={1}
                        max={200}
                        value={digestNumbers.contextMessageCount}
                        onChange={(e) => onSetDigestNumber('contextMessageCount', e.target.value)}
                        className="h-8 w-24 bg-background font-mono text-xs"
                      />
                      <span className="text-xs text-muted-foreground">条历史消息（不含当前消息）</span>
                    </div>
                  </Field>
                )}
              </div>
            )}
          </div>
        </section>

        <section className="flex flex-col gap-3">
          <div className="flex items-center gap-1.5">
            <Brain className="size-3.5 text-muted-foreground" />
            <h2 className="text-xs font-medium tracking-wide text-muted-foreground">触发策略与防重复机制</h2>
            <InfoTip content="对所有已接入（含白名单中正在进行的）聊天，即使机器人处于「仅 @」或「静默旁听」模式未回复，也会按以下规则定期整理未总结消息，批量提取不同发言人的人物档案、群梗与话题。在会话策略里关闭「参与记忆提炼」的会话不参与任何触发。后台使用「连接 → 后台记忆整理」指定的模型。" />
          </div>

          <div className="flex flex-col divide-y divide-border-subtle rounded-xl border border-border bg-card">
            <div className="flex flex-col gap-4 p-5">
              <div className="flex items-center justify-between gap-4">
                <div className="flex items-center gap-1.5">
                  <span className="text-sm font-medium text-foreground">按新消息数自动整理</span>
                  <Badge variant="secondary" className="h-4 rounded px-1.5 text-[10px] font-normal">默认开启</Badge>
                  <InfoTip content="只统计他人发送的新消息，不计入机器人自己的回复。达到阈值后在后台异步回顾本段群聊/私聊，一次性提取多位发言人与群梗。" />
                </div>
                <Switch
                  checked={digestConfig.messageTriggerEnabled}
                  onCheckedChange={(v) => onUpdateDigestField('messageTriggerEnabled', v)}
                  aria-label="开启按消息数触发记忆总结"
                />
              </div>

              {digestConfig.messageTriggerEnabled && (
                <div className="grid grid-cols-1 gap-4 rounded-lg border border-border-subtle bg-muted/25 p-4 sm:grid-cols-2">
                  <Field>
                    <FieldLabel htmlFor="dg-msg-count">每累计多少条他人消息触发一次</FieldLabel>
                    <div className="flex items-center gap-2">
                      <Input
                        id="dg-msg-count"
                        type="number"
                        min={1}
                        max={500}
                        value={digestNumbers.messageTriggerCount}
                        onChange={(e) => onSetDigestNumber('messageTriggerCount', e.target.value)}
                        className="h-8 w-28 bg-background font-mono text-xs"
                      />
                      <span className="text-xs text-muted-foreground">条（不含机器人消息）</span>
                    </div>
                  </Field>
                  <p className="text-xs leading-relaxed text-muted-foreground sm:col-span-2">每个会话各自计数，只统计新的他人消息，累计到这个数就整理一次。</p>
                </div>
              )}
            </div>

            <div className="flex flex-col gap-4 p-5">
              <div className="flex items-center justify-between gap-4">
                <div className="flex items-center gap-1.5">
                  <span className="text-sm font-medium text-foreground">定时自动总结</span>
                  <InfoTip content="按固定周期自动巡检存在未总结消息的活跃聊天，适合低频群聊兜底整理。" />
                </div>
                <Switch
                  checked={digestConfig.timerTriggerEnabled}
                  onCheckedChange={(v) => onUpdateDigestField('timerTriggerEnabled', v)}
                  aria-label="开启定时记忆总结"
                />
              </div>

              {digestConfig.timerTriggerEnabled && (
                <div className="grid grid-cols-1 gap-4 rounded-lg border border-border-subtle bg-muted/25 p-4 sm:grid-cols-2">
                  <Field>
                    <FieldLabel>运行周期</FieldLabel>
                    <div className="flex flex-wrap items-center gap-2">
                      <span className="text-xs text-muted-foreground">每</span>
                      <Input
                        type="number"
                        min={1}
                        max={30}
                        value={digestNumbers.timerIntervalValue}
                        onChange={(e) => onSetDigestNumber('timerIntervalValue', e.target.value)}
                        className="h-8 w-20 bg-background font-mono text-xs"
                      />
                      <Select
                        value={digestConfig.timerIntervalUnit}
                        onValueChange={(v) => onUpdateDigestField('timerIntervalUnit', v as MemoryDigestTimerUnit)}
                      >
                        <SelectTrigger className="h-8 w-24 bg-background text-xs"><SelectValue /></SelectTrigger>
                        <SelectContent>
                          <SelectGroup>
                            <SelectItem value="hours">小时</SelectItem>
                            <SelectItem value="days">天</SelectItem>
                          </SelectGroup>
                        </SelectContent>
                      </Select>
                      {digestConfig.timerIntervalUnit === 'days' && (
                        <Input
                          type="time"
                          value={digestConfig.timerDailyTime}
                          onChange={(e) => onUpdateDigestField('timerDailyTime', e.target.value)}
                          className="h-8 w-28 bg-background font-mono text-xs"
                        />
                      )}
                    </div>
                  </Field>
                  <Field>
                    <div className="flex items-center gap-1">
                      <FieldLabel htmlFor="dg-timer-dedup">近期已整理则跳过</FieldLabel>
                      <InfoTip content="只作用于定时触发：定时检查前先看该会话是否在最近 X 小时内已总结过（含按消息数触发的总结），若有则跳过本次定时总结。填 0 表示不检查。按消息数触发、手动「立即提炼」都不受这个窗口影响。" />
                    </div>
                    <div className="flex items-center gap-2">
                      <Input
                        id="dg-timer-dedup"
                        type="number"
                        min={0}
                        max={168}
                        value={digestNumbers.timerDedupHours}
                        onChange={(e) => onSetDigestNumber('timerDedupHours', e.target.value)}
                        className="h-8 w-24 bg-background font-mono text-xs"
                      />
                      <span className="text-xs text-muted-foreground">小时内已整理则跳过</span>
                    </div>
                  </Field>
                </div>
              )}
            </div>

            <div className="flex flex-col gap-4 p-5">
              <div className="flex flex-col gap-2">
                <span className="text-sm font-medium text-foreground">提取范围</span>
                <div className="flex flex-wrap items-center gap-4 text-xs text-foreground">
                  <label className="flex cursor-pointer items-center gap-2"><Checkbox checked={digestConfig.extractPeople} onCheckedChange={(v) => onUpdateDigestField('extractPeople', v === true)} /><span>人物档案（按发言人分别提炼）</span></label>
                  <label className="flex cursor-pointer items-center gap-2"><Checkbox checked={digestConfig.extractLore} onCheckedChange={(v) => onUpdateDigestField('extractLore', v === true)} /><span>群梗库</span></label>
                  <label className="flex cursor-pointer items-center gap-2"><Checkbox checked={digestConfig.extractEpisodes} onCheckedChange={(v) => onUpdateDigestField('extractEpisodes', v === true)} /><span>话题线索</span></label>
                </div>
              </div>

              <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
                <Field>
                  <div className="flex items-center gap-1">
                    <FieldLabel htmlFor="dg-batch-limit">单批提炼消息上限</FieldLabel>
                    <InfoTip content="每次调用提炼模型最多带上多少条新消息。积累的消息超过这个数时会自动分多批依次提炼，每批一次模型调用；手动补提炼所选时间范围也按这个数分批。" />
                  </div>
                  <div className="flex items-center gap-2">
                    <Input
                      id="dg-batch-limit"
                      type="number"
                      min={10}
                      max={200}
                      value={digestNumbers.maxMessagesPerDigest}
                      onChange={(e) => onSetDigestNumber('maxMessagesPerDigest', e.target.value)}
                      className="h-8 w-24 bg-background font-mono text-xs"
                    />
                    <span className="text-xs text-muted-foreground">条 / 批（10-200）</span>
                  </div>
                </Field>
              </div>

              <p className="max-w-xl text-xs leading-relaxed text-muted-foreground">开启人物档案后，首次提炼到有账号的发言人时会自动建档，有了可靠信息再补充印象。开启群梗库后，每批还会参考同群此前最多 20 条文字，补提炼时只回看所选时段。重复提炼会按事件文本、群梗词和话题标题去重。</p>
            </div>
          </div>
        </section>
      </div>
    </TabsContent>
  )
}
