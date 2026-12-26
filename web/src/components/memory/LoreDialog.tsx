import { Unlink } from '@/components/icons'
import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { Field, FieldGroup, FieldLabel } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { Select, SelectContent, SelectGroup, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import { Textarea } from '@/components/ui/textarea'
import type { ChannelKind, ConversationDto, GroupLoreDto } from '@/types/domain'
import type { LoreFormValues } from './types'

interface LoreDialogProps {
  open: boolean; editingLore: GroupLoreDto | null; form: LoreFormValues; conversationSelection: string
  conversations: ConversationDto[]; saving: boolean; onOpenChange: (open: boolean) => void
  onFormChange: (patch: Partial<LoreFormValues>) => void; onConversationSelectionChange: (value: string) => void
  onClearConversation: () => void; onSubmit: () => void | Promise<void>
}

export function LoreDialog({
  open, editingLore, form, conversationSelection, conversations, saving,
  onOpenChange, onFormChange, onConversationSelectionChange, onClearConversation, onSubmit,
}: LoreDialogProps) {
  const orphanId = editingLore?.conversationId && !conversations.some((x) => x.id === editingLore.conversationId) ? editingLore.conversationId : null

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-md">
        <DialogHeader>
          <DialogTitle>{editingLore ? '编辑群梗' : '新增群梗'}</DialogTitle>
          <DialogDescription>记录群里的黑话、典故与接梗分寸。来源会话按 ID 关联；旧记录保持未关联。</DialogDescription>
        </DialogHeader>
        <FieldGroup className="gap-4 py-1">
          <Field>
            <FieldLabel htmlFor="lore-phrase">梗词 / 称呼</FieldLabel>
            <Input id="lore-phrase" value={form.phrase} onChange={(e) => onFormChange({ phrase: e.target.value })} placeholder="例如：阿哲早睡 Flag" />
          </Field>
          <Field>
            <FieldLabel>选择现有群聊会话</FieldLabel>
            <Select value={conversationSelection || 'manual'} onValueChange={(value) => {
              if (value === 'manual') { onConversationSelectionChange('manual'); return }
              const c = conversations.find((x) => x.id === value)
              if (c) { onConversationSelectionChange(c.id); onFormChange({ groupName: c.title, channel: c.channel }) }
            }}>
              <SelectTrigger className="w-full"><SelectValue placeholder="选择群聊或手动填写" /></SelectTrigger>
              <SelectContent><SelectGroup>
                <SelectItem value="manual">手动填写</SelectItem>
                {orphanId && <SelectItem value={orphanId} disabled>来源会话已删除 · {orphanId}</SelectItem>}
                {conversations.filter((c) => c.isGroup).map((c) => <SelectItem key={c.id} value={c.id}>{c.title} · {c.channel.toUpperCase()}</SelectItem>)}
              </SelectGroup></SelectContent>
            </Select>
            {conversationSelection !== 'manual' && (
              <div className="flex items-center justify-between gap-2 text-xs text-muted-foreground">
                <span>来源会话已关联，修改群名或渠道不会解除关联。</span>
                <Button type="button" variant="ghost" size="sm" className="h-6 shrink-0 px-2 text-xs" onClick={onClearConversation}><Unlink data-icon="inline-start" />取消关联</Button>
              </div>
            )}
            {orphanId && <p className="text-xs leading-relaxed text-status-warn">来源会话已删除（ID：{orphanId}）。保存时会保留这个 orphan ID；选择“手动填写”或点“取消关联”后保存才会清除关联。</p>}
          </Field>
          <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
            <Field><FieldLabel htmlFor="lore-group">所属群组</FieldLabel><Input id="lore-group" value={form.groupName} onChange={(e) => onFormChange({ groupName: e.target.value })} placeholder="例如：周五下班喝一杯" /></Field>
            <Field>
              <FieldLabel>渠道</FieldLabel>
              <Select value={form.channel} onValueChange={(v) => onFormChange({ channel: v as ChannelKind })}>
                <SelectTrigger className="w-full"><SelectValue /></SelectTrigger>
                <SelectContent><SelectGroup><SelectItem value="telegram">Telegram</SelectItem><SelectItem value="qq">QQ</SelectItem><SelectItem value="web">Web</SelectItem></SelectGroup></SelectContent>
              </Select>
            </Field>
          </div>
          <Field><FieldLabel htmlFor="lore-meaning">含义与用法</FieldLabel><Textarea id="lore-meaning" rows={3} value={form.meaning} onChange={(e) => onFormChange({ meaning: e.target.value })} placeholder="说明含义以及适合怎么自然接梗…" /></Field>
          <Field><FieldLabel htmlFor="lore-origin">出处（可选）</FieldLabel><Input id="lore-origin" value={form.origin} onChange={(e) => onFormChange({ origin: e.target.value })} placeholder="简单记录由哪次聊天产生" /></Field>
        </FieldGroup>
        <DialogFooter>
          <Button variant="outline" onClick={() => onOpenChange(false)}>取消</Button>
          <Button disabled={saving} onClick={() => void onSubmit()}>{saving ? '保存中…' : '保存'}</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
