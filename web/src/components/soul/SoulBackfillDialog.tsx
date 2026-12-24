import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { Field, FieldGroup, FieldLabel } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { Select, SelectContent, SelectGroup, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import type { ConversationDto } from '@/types/domain'

interface SoulBackfillDialogProps {
  open: boolean
  conversations: ConversationDto[]
  conversationId: string
  from: string
  to: string
  backfilling: boolean
  onConversationChange: (value: string) => void
  onFromChange: (value: string) => void
  onToChange: (value: string) => void
  onClose: () => void
  onSubmit: () => void
}

export function SoulBackfillDialog({
  open,
  conversations,
  conversationId,
  from,
  to,
  backfilling,
  onConversationChange,
  onFromChange,
  onToChange,
  onClose,
  onSubmit,
}: SoulBackfillDialogProps) {
  return (
    <Dialog open={open} onOpenChange={(nextOpen) => { if (!nextOpen) onClose() }}>
      <DialogContent className="sm:max-w-md">
        <DialogHeader><DialogTitle>按时间范围补提炼</DialogTitle></DialogHeader>
        <FieldGroup className="gap-4">
          <Field>
            <FieldLabel>会话</FieldLabel>
            <Select value={conversationId} onValueChange={onConversationChange}>
              <SelectTrigger className="bg-background text-xs"><SelectValue placeholder="选择会话" /></SelectTrigger>
              <SelectContent><SelectGroup>{conversations.map((c) => <SelectItem key={c.id} value={c.id}>{c.title}</SelectItem>)}</SelectGroup></SelectContent>
            </Select>
          </Field>
          <Field>
            <FieldLabel htmlFor="bf-from">起始时间（含）</FieldLabel>
            <Input id="bf-from" type="datetime-local" value={from} onChange={(e) => onFromChange(e.target.value)} className="bg-background text-xs" />
          </Field>
          <Field>
            <FieldLabel htmlFor="bf-to">结束时间（含，可留空到最新）</FieldLabel>
            <Input id="bf-to" type="datetime-local" value={to} onChange={(e) => onToChange(e.target.value)} className="bg-background text-xs" />
          </Field>
          <p className="text-xs leading-relaxed text-muted-foreground">只重读所选会话在该时间段内的历史消息，按「单批提炼消息上限」分批，不影响后续自动整理进度；人物事件、群梗与话题按既有规则去重或就地更新，重复执行不会产生重复记录。已在会话策略里关闭「参与记忆提炼」的会话会被拒绝。</p>
        </FieldGroup>
        <DialogFooter>
          <Button variant="outline" onClick={onClose}>取消</Button>
          <Button disabled={backfilling} onClick={onSubmit}>{backfilling ? '补提炼中…' : '开始补提炼'}</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
