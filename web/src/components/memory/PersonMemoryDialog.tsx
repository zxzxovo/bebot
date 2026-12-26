import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { Field, FieldGroup, FieldLabel } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { Textarea } from '@/components/ui/textarea'
import type { PersonMemoryFormValues } from './types'

export function PersonMemoryDialog({ open, form, saving, onOpenChange, onFormChange, onSubmit }: {
  open: boolean; form: PersonMemoryFormValues; saving: boolean
  onOpenChange: (open: boolean) => void; onFormChange: (patch: Partial<PersonMemoryFormValues>) => void; onSubmit: () => void | Promise<void>
}) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-md">
        <DialogHeader>
          <DialogTitle>编辑人物记忆</DialogTitle>
          <DialogDescription>改日期后条目会挪到对应的日期位置，保存后下次对话检索即生效。</DialogDescription>
        </DialogHeader>
        <FieldGroup className="gap-4 py-1">
          <Field><FieldLabel htmlFor="memory-edit-date">日期</FieldLabel><Input id="memory-edit-date" type="date" value={form.eventDate} onChange={(e) => onFormChange({ eventDate: e.target.value })} /></Field>
          <Field><FieldLabel htmlFor="memory-edit-text">事件与记忆</FieldLabel><Textarea id="memory-edit-text" rows={4} value={form.eventText} onChange={(e) => onFormChange({ eventText: e.target.value })} placeholder="修正这条记忆的表述…" /></Field>
        </FieldGroup>
        <DialogFooter>
          <Button variant="outline" onClick={() => onOpenChange(false)}>取消</Button>
          <Button disabled={saving || !form.eventText.trim()} onClick={() => void onSubmit()}>{saving ? '保存中…' : '保存'}</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
