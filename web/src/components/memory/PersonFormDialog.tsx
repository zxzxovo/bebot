import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { Field, FieldGroup, FieldLabel } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { Textarea } from '@/components/ui/textarea'
import type { PersonDto } from '@/types/domain'
import type { PersonFormValues } from './types'

export function PersonFormDialog({ open, editingPerson, form, saving, onOpenChange, onFormChange, onSubmit }: {
  open: boolean; editingPerson: PersonDto | null; form: PersonFormValues; saving: boolean
  onOpenChange: (open: boolean) => void; onFormChange: (patch: Partial<PersonFormValues>) => void; onSubmit: () => void | Promise<void>
}) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-md">
        <DialogHeader>
          <DialogTitle>{editingPerson ? '编辑人物档案' : '新建人物档案'}</DialogTitle>
          <DialogDescription>修改后的印象会在下次对话检索时立即生效。</DialogDescription>
        </DialogHeader>
        <FieldGroup className="gap-4 py-1">
          <div className="grid grid-cols-2 gap-3">
            <Field><FieldLabel htmlFor="person-name">称呼</FieldLabel><Input id="person-name" value={form.name} onChange={(e) => onFormChange({ name: e.target.value })} placeholder="例如：阿哲" /></Field>
            <Field><FieldLabel htmlFor="person-nickname">外号（可选）</FieldLabel><Input id="person-nickname" value={form.nickname} onChange={(e) => onFormChange({ nickname: e.target.value })} placeholder="例如：熬夜冠军" /></Field>
          </div>
          <Field><FieldLabel htmlFor="person-rel">关系定位</FieldLabel><Input id="person-rel" value={form.relationship} onChange={(e) => onFormChange({ relationship: e.target.value })} placeholder="例如：常驻群友 · 技术搭子" /></Field>
          <Field><FieldLabel htmlFor="person-summary">记忆印象</FieldLabel><Textarea id="person-summary" rows={3} value={form.summary} onChange={(e) => onFormChange({ summary: e.target.value })} placeholder="简要描述性格、习惯与近期状态…" /></Field>
          <Field><FieldLabel htmlFor="person-traits">偏好标签（逗号分隔）</FieldLabel><Input id="person-traits" value={form.traitsText} onChange={(e) => onFormChange({ traitsText: e.target.value })} placeholder="浅烘手冲，夜猫子，客制化键盘" /></Field>
        </FieldGroup>
        <DialogFooter>
          <Button variant="outline" onClick={() => onOpenChange(false)}>取消</Button>
          <Button disabled={saving} onClick={() => void onSubmit()}>{saving ? '保存中…' : '保存'}</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
