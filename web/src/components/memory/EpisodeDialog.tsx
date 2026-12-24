import { Unlink } from '@/components/icons'
import { Button } from '@/components/ui/button'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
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
import { Textarea } from '@/components/ui/textarea'
import type {
  ChannelKind,
  ConversationDto,
  EpisodeDto,
  PersonDto,
} from '@/types/domain'
import type { EpisodeFormValues } from './types'

interface EpisodeDialogProps {
  open: boolean
  editingEpisode: EpisodeDto | null
  form: EpisodeFormValues
  sourceSelection: string
  conversations: ConversationDto[]
  people: PersonDto[]
  saving: boolean
  onOpenChange: (open: boolean) => void
  onFormChange: (patch: Partial<EpisodeFormValues>) => void
  onSourceSelectionChange: (value: string) => void
  onClearSource: () => void
  onSubmit: () => void | Promise<void>
}

export function EpisodeDialog({
  open,
  editingEpisode,
  form,
  sourceSelection,
  conversations,
  people,
  saving,
  onOpenChange,
  onFormChange,
  onSourceSelectionChange,
  onClearSource,
  onSubmit,
}: EpisodeDialogProps) {
  const sourceConversationExists = editingEpisode?.conversationId
    ? conversations.some((item) => item.id === editingEpisode.conversationId)
    : true

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-md">
        <DialogHeader>
          <DialogTitle>
            {editingEpisode ? '编辑话题线索' : '新增话题线索'}
          </DialogTitle>
          <DialogDescription>
            用于跟进跨天未完的约定或事项。来源会话按 ID 关联；旧记录保持未关联。
          </DialogDescription>
        </DialogHeader>
        <FieldGroup className="gap-4 py-1">
          <Field>
            <FieldLabel htmlFor="ep-title">话题标题</FieldLabel>
            <Input
              id="ep-title"
              value={form.title}
              onChange={(event) => onFormChange({ title: event.target.value })}
              placeholder="例如：周六 21:00 怪猎发车"
            />
          </Field>
          <Field>
            <FieldLabel>关联现有会话或人物</FieldLabel>
            <Select
              value={sourceSelection || 'manual'}
              onValueChange={(value) => {
                onSourceSelectionChange(value)
                if (value === 'manual') return
                if (value.startsWith('conversation:')) {
                  const conversation = conversations.find(
                    (item) => `conversation:${item.id}` === value
                  )
                  if (!conversation) return
                  onFormChange({
                    scopeLabel: conversation.title,
                    channel: conversation.channel,
                  })
                } else if (value.startsWith('person:')) {
                  const person = people.find(
                    (item) => `person:${item.id}` === value
                  )
                  if (!person) return
                  onFormChange({
                    scopeLabel: person.name,
                    channel: person.identities[0]?.channel ?? 'web',
                  })
                }
              }}
            >
              <SelectTrigger className="w-full">
                <SelectValue placeholder="选择会话、人物或手动填写" />
              </SelectTrigger>
              <SelectContent>
                <SelectGroup>
                  <SelectItem value="manual">手动填写</SelectItem>
                  {editingEpisode &&
                    editingEpisode.conversationId &&
                    !sourceConversationExists && (
                      <SelectItem
                        value={`conversation:${editingEpisode.conversationId}`}
                        disabled
                      >
                        来源会话已删除 · {editingEpisode.conversationId}
                      </SelectItem>
                    )}
                  {conversations.map((conversation) => (
                    <SelectItem
                      key={`conversation:${conversation.id}`}
                      value={`conversation:${conversation.id}`}
                    >
                      会话：{conversation.title} ·{' '}
                      {conversation.channel.toUpperCase()}
                    </SelectItem>
                  ))}
                  {people.map((person) => (
                    <SelectItem
                      key={`person:${person.id}`}
                      value={`person:${person.id}`}
                    >
                      人物：{person.name}
                      {person.identities.map(({ channel, handle }) =>
                        ` · ${channel.toUpperCase()} ${handle}`
                      ).join('')}
                    </SelectItem>
                  ))}
                </SelectGroup>
              </SelectContent>
            </Select>
            {sourceSelection.startsWith('conversation:') && (
              <div className="flex items-center justify-between gap-2 text-xs text-muted-foreground">
                <span>来源会话已关联，修改显示范围或渠道不会解除关联。</span>
                <Button
                  type="button"
                  variant="ghost"
                  size="sm"
                  className="h-6 shrink-0 px-2 text-xs"
                  onClick={onClearSource}
                >
                  <Unlink data-icon="inline-start" />
                  取消关联
                </Button>
              </div>
            )}
            {editingEpisode &&
              editingEpisode.conversationId &&
              !sourceConversationExists && (
                <p className="text-xs leading-relaxed text-status-warn">
                  来源会话已删除（ID：{editingEpisode.conversationId}）。保存时会保留这个 orphan ID；选择“手动填写”或点“取消关联”后保存才会清除关联。
                </p>
              )}
          </Field>
          <p className="text-xs leading-relaxed text-muted-foreground">
            会话来源按稳定 ID 保存。选择人物时，仅关联其唯一可验证的私聊；没有唯一私聊时，请直接选择会话或手动填写。
          </p>
          <Field>
            <FieldLabel htmlFor="ep-scope">关联对象 / 群组</FieldLabel>
            <Input
              id="ep-scope"
              value={form.scopeLabel}
              onChange={(event) =>
                onFormChange({ scopeLabel: event.target.value })
              }
              placeholder="例如：林澄 或 群名"
            />
          </Field>
          <Field>
            <FieldLabel>渠道</FieldLabel>
            <Select
              value={form.channel}
              onValueChange={(value) =>
                onFormChange({ channel: value as ChannelKind })
              }
            >
              <SelectTrigger className="w-full">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                <SelectGroup>
                  <SelectItem value="web">Web</SelectItem>
                  <SelectItem value="telegram">Telegram</SelectItem>
                  <SelectItem value="qq">QQ</SelectItem>
                </SelectGroup>
              </SelectContent>
            </Select>
          </Field>
          <Field>
            <FieldLabel htmlFor="ep-summary">当前进展</FieldLabel>
            <Textarea
              id="ep-summary"
              rows={3}
              value={form.summary}
              onChange={(event) => onFormChange({ summary: event.target.value })}
              placeholder="记录时间、细节或后续待办…"
            />
          </Field>
        </FieldGroup>
        <DialogFooter>
          <Button variant="outline" onClick={() => onOpenChange(false)}>
            取消
          </Button>
          <Button disabled={saving} onClick={() => void onSubmit()}>
            {saving ? '保存中…' : '保存'}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
