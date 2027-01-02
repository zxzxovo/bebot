import { Button } from '@/components/ui/button'
import { Checkbox } from '@/components/ui/checkbox'
import { Dialog, DialogContent, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { Field, FieldDescription, FieldError, FieldGroup, FieldLabel } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { Select, SelectContent, SelectGroup, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import { Textarea } from '@/components/ui/textarea'
import { toggleWeekdaySelection, type RoutineScheduleForm } from '@/lib/routineSchedule'
import { cn } from '@/lib/utils'
import type { ConversationDto, RoutineDto, RoutineScheduleKind, UpsertRoutineRequest } from '@/types/domain'

export type RoutineHistory = Pick<UpsertRoutineRequest, 'historyYesterday' | 'historySources'>
const MAX_HISTORY_SOURCES = 10

const WEEKDAYS = [['MON', '一'], ['TUE', '二'], ['WED', '三'], ['THU', '四'], ['FRI', '五'], ['SAT', '六'], ['SUN', '日']] as const

interface SoulRoutineDialogProps {
  open: boolean; editingRoutine: RoutineDto | null; conversations: ConversationDto[]
  rtName: string; rtConvId: string; rtSchedule: RoutineScheduleForm; rtPrompt: string; savingRoutine: boolean
  history: RoutineHistory; onHistoryChange: (history: RoutineHistory) => void
  onNameChange: (v: string) => void; onConversationChange: (v: string) => void
  onScheduleChange: (s: RoutineScheduleForm) => void; onScheduleKindChange: (k: RoutineScheduleKind) => void
  onPromptChange: (v: string) => void; onClose: () => void; onSave: () => void
}

export function SoulRoutineDialog({
  open, editingRoutine, conversations, rtName, rtConvId, rtSchedule, rtPrompt, savingRoutine,
  history: { historyYesterday, historySources }, onHistoryChange,
  onNameChange, onConversationChange, onScheduleChange, onScheduleKindChange, onPromptChange, onClose, onSave,
}: SoulRoutineDialogProps) {
  const showSources = historyYesterday && conversations.some((c) => c.id === rtConvId && c.channel === 'web')
  const groups = showSources ? conversations.filter((c) => c.isGroup && c.channel !== 'web') : []
  const missingSource = historySources.some((id) => !groups.some((c) => c.id === id))
  return (
    <Dialog open={open} onOpenChange={(o) => { if (!o) onClose() }}>
      <DialogContent className="max-h-[calc(100dvh-2rem)] grid-cols-1 grid-rows-[auto_minmax(0,1fr)_auto] sm:max-w-lg">
        <DialogHeader><DialogTitle>{editingRoutine ? '编辑定时任务' : '新建定时任务'}</DialogTitle></DialogHeader>
        <FieldGroup className="-mx-1 w-auto gap-4 overflow-y-auto px-1 py-1">
          <Field><FieldLabel htmlFor="rt-name">任务名称</FieldLabel><Input id="rt-name" value={rtName} onChange={(e) => onNameChange(e.target.value)} placeholder="例如：早间 AI 简报、下午喝水提醒" className="bg-background" /></Field>
          <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
            <Field>
              <FieldLabel htmlFor="rt-target">触达会话</FieldLabel>
              <Select value={rtConvId} onValueChange={onConversationChange}>
                <SelectTrigger id="rt-target" className="min-w-0 bg-background [&>span]:truncate"><SelectValue placeholder="选择目标会话" /></SelectTrigger>
                <SelectContent><SelectGroup>{conversations.map((c) => <SelectItem key={c.id} value={c.id}>{c.title} ({c.channel.toUpperCase()})</SelectItem>)}</SelectGroup></SelectContent>
              </Select>
            </Field>
            <Field>
              <FieldLabel>触发频率</FieldLabel>
              <Select value={rtSchedule.kind} onValueChange={(v) => onScheduleKindChange(v as RoutineScheduleKind)}>
                <SelectTrigger className="bg-background"><SelectValue /></SelectTrigger>
                <SelectContent><SelectGroup><SelectItem value="daily">每天定时</SelectItem><SelectItem value="weekly">每周指定日</SelectItem><SelectItem value="interval">固定间隔</SelectItem><SelectItem value="once">单次提醒</SelectItem></SelectGroup></SelectContent>
              </Select>
            </Field>
          </div>
          {rtSchedule.kind === 'daily' && (
            <Field><FieldLabel htmlFor="rt-daily-time">每天触发时间</FieldLabel><Input id="rt-daily-time" type="time" value={rtSchedule.time} onChange={(e) => onScheduleChange({ ...rtSchedule, time: e.target.value })} className="w-36 bg-background font-mono text-xs" /></Field>
          )}
          {rtSchedule.kind === 'weekly' && (
            <div className="flex flex-col gap-3">
              <Field>
                <FieldLabel>选择星期</FieldLabel>
                <div className="flex flex-wrap gap-1.5">
                  {WEEKDAYS.map(([code, label]) => (
                    <button key={code} type="button" onClick={() => onScheduleChange({ ...rtSchedule, weekdays: toggleWeekdaySelection(rtSchedule.weekdays, code) })} className={cn('h-8 w-9 rounded-md border text-xs transition-colors', rtSchedule.weekdays.includes(code) ? 'border-foreground bg-foreground text-background font-medium' : 'border-border bg-background text-muted-foreground hover:text-foreground')}>周{label}</button>
                  ))}
                </div>
              </Field>
              <Field><FieldLabel htmlFor="rt-weekly-time">触发时间</FieldLabel><Input id="rt-weekly-time" type="time" value={rtSchedule.time} onChange={(e) => onScheduleChange({ ...rtSchedule, time: e.target.value })} className="w-36 bg-background font-mono text-xs" /></Field>
            </div>
          )}
          {rtSchedule.kind === 'interval' && (
            <Field><FieldLabel htmlFor="rt-interval">每隔多少分钟触发</FieldLabel><Input id="rt-interval" type="number" min={1} max={10080} value={rtSchedule.intervalMins} onChange={(e) => onScheduleChange({ ...rtSchedule, intervalMins: e.target.value })} className="w-36 bg-background font-mono text-xs" /></Field>
          )}
          {rtSchedule.kind === 'once' && (
            <Field><FieldLabel htmlFor="rt-once">触发时间（YYYY-MM-DD HH:MM 或 +15m）</FieldLabel><Input id="rt-once" value={rtSchedule.onceSpec} onChange={(e) => onScheduleChange({ ...rtSchedule, onceSpec: e.target.value })} placeholder="2026-12-09 20:30 或 +15m" className="bg-background font-mono text-xs" /></Field>
          )}
          <Field>
            <FieldLabel htmlFor="rt-history">聊天上下文</FieldLabel>
            <Select value={historyYesterday ? 'yesterday' : 'none'} onValueChange={(v) => onHistoryChange({ historyYesterday: v === 'yesterday', historySources: [] })}>
              <SelectTrigger id="rt-history" className="bg-background"><SelectValue /></SelectTrigger>
              <SelectContent><SelectGroup>
                <SelectItem value="none">不预载</SelectItem>
                <SelectItem value="yesterday">昨日全天 · 智能总结</SelectItem>
              </SelectGroup></SelectContent>
            </Select>
            {historyYesterday && (
              <FieldDescription className="text-xs">按服务端本地时间，从昨日零点到今日零点。{!showSources && '仅总结目标会话。'}</FieldDescription>
            )}
          </Field>
          {showSources && (
            <fieldset className="flex min-w-0 flex-col gap-2">
              <legend className="mb-1 text-sm font-medium">来源群（可选，已选 {historySources.length}/{MAX_HISTORY_SOURCES}）</legend>
              <FieldDescription className="text-xs">不选时仅总结当前会话。勾选后只总结所选群，结果仅发送至目标 Web 会话。</FieldDescription>
              {missingSource && (
                <FieldError>部分来源群已不可用，请<Button type="button" variant="link" size="sm" onClick={() => onHistoryChange({ historyYesterday, historySources: [] })}>清空后重选</Button></FieldError>
              )}
              {groups.length === 0 ? <FieldDescription className="text-xs">暂无可选群聊</FieldDescription> : (
                <FieldGroup className="max-h-36 gap-0 overflow-y-auto rounded-lg border bg-background p-1">
                  {groups.map((c) => {
                    const checked = historySources.includes(c.id)
                    const disabled = !checked && historySources.length >= MAX_HISTORY_SOURCES
                    return (
                      <Field key={c.id} orientation="horizontal" data-disabled={disabled} className="rounded-md px-2 hover:bg-muted">
                        <Checkbox id={`rt-source-${c.id}`} checked={checked} disabled={disabled} onCheckedChange={(next) => onHistoryChange({
                          historyYesterday, historySources: next === true ? [...historySources, c.id] : historySources.filter((id) => id !== c.id),
                        })} />
                        <FieldLabel htmlFor={`rt-source-${c.id}`} className="min-w-0 cursor-pointer py-2 text-xs font-normal">
                          <span className="wrap-anywhere">{c.title}</span><span className="shrink-0 text-muted-foreground">{c.channel.toUpperCase()}</span>
                        </FieldLabel>
                      </Field>
                    )
                  })}
                </FieldGroup>
              )}
            </fieldset>
          )}
          <Field><FieldLabel htmlFor="rt-prompt">到点后让 BeBot 做什么</FieldLabel><Textarea id="rt-prompt" value={rtPrompt} onChange={(e) => onPromptChange(e.target.value)} rows={3} placeholder="例如：联网搜一下今天科技圈最值得关注的三条新闻，用熟人聊天语气简短发给我。" className="bg-background leading-relaxed" /></Field>
        </FieldGroup>
        <DialogFooter>
          <Button variant="outline" onClick={onClose}>取消</Button>
          <Button disabled={savingRoutine || missingSource} onClick={onSave}>{savingRoutine ? '保存中…' : '保存'}</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
