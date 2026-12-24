import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { Field, FieldGroup, FieldLabel } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { Select, SelectContent, SelectGroup, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import { Textarea } from '@/components/ui/textarea'
import { cn } from '@/lib/utils'
import { toggleWeekdaySelection, type RoutineScheduleForm } from '@/lib/routineSchedule'
import type { ConversationDto, RoutineDto, RoutineScheduleKind } from '@/types/domain'

const WEEKDAY_BUTTONS = [
  { code: 'MON', label: '一' },
  { code: 'TUE', label: '二' },
  { code: 'WED', label: '三' },
  { code: 'THU', label: '四' },
  { code: 'FRI', label: '五' },
  { code: 'SAT', label: '六' },
  { code: 'SUN', label: '日' },
]

interface SoulRoutineDialogProps {
  open: boolean
  editingRoutine: RoutineDto | null
  conversations: ConversationDto[]
  rtName: string
  rtConvId: string
  rtSchedule: RoutineScheduleForm
  rtPrompt: string
  savingRoutine: boolean
  onNameChange: (value: string) => void
  onConversationChange: (value: string) => void
  onScheduleChange: (schedule: RoutineScheduleForm) => void
  onScheduleKindChange: (kind: RoutineScheduleKind) => void
  onPromptChange: (value: string) => void
  onClose: () => void
  onSave: () => void
}

export function SoulRoutineDialog({
  open,
  editingRoutine,
  conversations,
  rtName,
  rtConvId,
  rtSchedule,
  rtPrompt,
  savingRoutine,
  onNameChange,
  onConversationChange,
  onScheduleChange,
  onScheduleKindChange,
  onPromptChange,
  onClose,
  onSave,
}: SoulRoutineDialogProps) {
  const rtKind = rtSchedule.kind

  return (
    <Dialog open={open} onOpenChange={(nextOpen) => { if (!nextOpen) onClose() }}>
      <DialogContent className="sm:max-w-lg">
        <DialogHeader><DialogTitle>{editingRoutine ? '编辑定时任务' : '新建定时任务'}</DialogTitle></DialogHeader>

        <FieldGroup className="gap-4">
          <Field>
            <FieldLabel htmlFor="rt-name">任务名称</FieldLabel>
            <Input id="rt-name" value={rtName} onChange={(e) => onNameChange(e.target.value)} placeholder="例如：早间 AI 简报、下午喝水提醒" className="bg-background" />
          </Field>

          <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
            <Field>
              <FieldLabel>触达会话</FieldLabel>
              <Select value={rtConvId} onValueChange={onConversationChange}>
                <SelectTrigger className="bg-background"><SelectValue placeholder="选择目标会话" /></SelectTrigger>
                <SelectContent><SelectGroup>{conversations.map((c) => <SelectItem key={c.id} value={c.id}>{c.title} ({c.channel.toUpperCase()})</SelectItem>)}</SelectGroup></SelectContent>
              </Select>
            </Field>
            <Field>
              <FieldLabel>触发频率</FieldLabel>
              <Select value={rtKind} onValueChange={(v) => onScheduleKindChange(v as RoutineScheduleKind)}>
                <SelectTrigger className="bg-background"><SelectValue /></SelectTrigger>
                <SelectContent><SelectGroup><SelectItem value="daily">每天定时</SelectItem><SelectItem value="weekly">每周指定日</SelectItem><SelectItem value="interval">固定间隔</SelectItem><SelectItem value="once">单次提醒</SelectItem></SelectGroup></SelectContent>
              </Select>
            </Field>
          </div>

          {rtKind === 'daily' && (
            <Field>
              <FieldLabel htmlFor="rt-daily-time">每天触发时间</FieldLabel>
              <Input id="rt-daily-time" type="time" value={rtSchedule.time} onChange={(e) => onScheduleChange({ ...rtSchedule, time: e.target.value })} className="w-36 bg-background font-mono text-xs" />
            </Field>
          )}

          {rtKind === 'weekly' && (
            <div className="flex flex-col gap-3">
              <Field>
                <FieldLabel>选择星期</FieldLabel>
                <div className="flex flex-wrap gap-1.5">
                  {WEEKDAY_BUTTONS.map((d) => {
                    const active = rtSchedule.weekdays.includes(d.code)
                    return (
                      <button
                        key={d.code}
                        type="button"
                        onClick={() => onScheduleChange({ ...rtSchedule, weekdays: toggleWeekdaySelection(rtSchedule.weekdays, d.code) })}
                        className={cn('h-8 w-9 rounded-md border text-xs transition-colors', active ? 'border-foreground bg-foreground text-background font-medium' : 'border-border bg-background text-muted-foreground hover:text-foreground')}
                      >周{d.label}</button>
                    )
                  })}
                </div>
              </Field>
              <Field>
                <FieldLabel htmlFor="rt-weekly-time">触发时间</FieldLabel>
                <Input id="rt-weekly-time" type="time" value={rtSchedule.time} onChange={(e) => onScheduleChange({ ...rtSchedule, time: e.target.value })} className="w-36 bg-background font-mono text-xs" />
              </Field>
            </div>
          )}

          {rtKind === 'interval' && (
            <Field>
              <FieldLabel htmlFor="rt-interval">每隔多少分钟触发</FieldLabel>
              <Input id="rt-interval" type="number" min={1} max={10080} value={rtSchedule.intervalMins} onChange={(e) => onScheduleChange({ ...rtSchedule, intervalMins: e.target.value })} className="w-36 bg-background font-mono text-xs" />
            </Field>
          )}

          {rtKind === 'once' && (
            <Field>
              <FieldLabel htmlFor="rt-once">触发时间（YYYY-MM-DD HH:MM 或 +15m）</FieldLabel>
              <Input id="rt-once" value={rtSchedule.onceSpec} onChange={(e) => onScheduleChange({ ...rtSchedule, onceSpec: e.target.value })} placeholder="2026-12-09 20:30 或 +15m" className="bg-background font-mono text-xs" />
            </Field>
          )}

          <Field>
            <FieldLabel htmlFor="rt-prompt">到点后让 BeBot 做什么</FieldLabel>
            <Textarea id="rt-prompt" value={rtPrompt} onChange={(e) => onPromptChange(e.target.value)} rows={3} placeholder="例如：联网搜一下今天科技圈最值得关注的三条新闻，用熟人聊天语气简短发给我。" className="bg-background leading-relaxed" />
          </Field>
        </FieldGroup>

        <DialogFooter>
          <Button variant="outline" onClick={onClose}>取消</Button>
          <Button disabled={savingRoutine} onClick={onSave}>{savingRoutine ? '保存中…' : '保存'}</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
