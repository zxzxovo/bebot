import { Pencil, Plus, Trash } from '@/components/icons'
import { Button } from '@/components/ui/button'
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
import { Textarea } from '@/components/ui/textarea'
import type { ConversationDto, PersonMemoryDto } from '@/types/domain'
import type { MemoryEntryDraft } from '@/lib/memoryDrafts'

export interface PersonMemorySectionProps {
  draft: MemoryEntryDraft
  memories: PersonMemoryDto[]
  conversations: ConversationDto[]
  posting: boolean
  onDraftChange: (patch: Partial<MemoryEntryDraft>) => void
  onAdd: () => void | Promise<void>
  onEdit: (entry: PersonMemoryDto) => void
  onDelete: (entry: PersonMemoryDto) => void
}

export function PersonMemorySection({
  draft,
  memories,
  conversations,
  posting,
  onDraftChange,
  onAdd,
  onEdit,
  onDelete,
}: PersonMemorySectionProps) {
  return (
    <section className="flex flex-col gap-4">
      <div className="flex flex-col gap-1">
        <h3 className="text-sm font-medium text-foreground">人物记忆</h3>
        <p className="text-xs leading-relaxed text-muted-foreground">
          按日期追加事件，形成可回看的长文档。自动总结和手动总结发现新事件时也会追加到这里，已记录的条目可以逐条修正或删除。
        </p>
      </div>
      <div className="flex flex-col gap-3 rounded-lg border border-border-subtle bg-background/60 p-4">
        <div className="grid grid-cols-1 gap-3 sm:grid-cols-[150px_1fr]">
          <Field>
            <FieldLabel htmlFor="memory-entry-date">日期</FieldLabel>
            <Input
              id="memory-entry-date"
              type="date"
              value={draft.eventDate}
              onChange={(event) => onDraftChange({ eventDate: event.target.value })}
            />
          </Field>
          <Field>
            <FieldLabel>来源会话（可选）</FieldLabel>
            <Select
              value={draft.source}
              onValueChange={(value) => onDraftChange({ source: value })}
            >
              <SelectTrigger className="w-full">
                <SelectValue placeholder="手动记录" />
              </SelectTrigger>
              <SelectContent>
                <SelectGroup>
                  <SelectItem value="manual">手动记录</SelectItem>
                  {conversations.map((conversation) => (
                    <SelectItem key={conversation.id} value={conversation.id}>
                      {conversation.title} · {conversation.channel.toUpperCase()}
                    </SelectItem>
                  ))}
                </SelectGroup>
              </SelectContent>
            </Select>
          </Field>
        </div>
        <Field>
          <FieldLabel htmlFor="memory-entry-event">事件与记忆</FieldLabel>
          <Textarea
            id="memory-entry-event"
            rows={3}
            value={draft.eventText}
            onChange={(event) => onDraftChange({ eventText: event.target.value })}
            placeholder="写下值得记住的经历、偏好变化或后续线索…"
          />
        </Field>
        <div className="flex justify-end">
          <Button
            size="sm"
            variant="outline"
            disabled={posting || !draft.eventText.trim()}
            onClick={() => void onAdd()}
          >
            <Plus data-icon="inline-start" />
            {posting ? '追加中…' : '追加条目'}
          </Button>
        </div>
      </div>
      {memories.length === 0 ? (
        <div className="rounded-lg border border-dashed border-border px-4 py-6 text-center text-xs text-muted-foreground">
          还没有人物记忆条目。可以手动追加，总结到新事件时也会自动加到这里。
        </div>
      ) : (
        <ol className="flex flex-col gap-0 border-l border-border-subtle pl-4 sm:pl-5">
          {memories.map((entry) => (
            <li key={entry.id} className="relative pb-5 last:pb-0">
              <span className="absolute top-1 -left-[21px] size-2 rounded-full border border-border bg-background sm:-left-[25px]" />
              <div className="flex items-start justify-between gap-2">
                <div className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1">
                  <time className="font-mono text-xs tabular-nums text-muted-foreground">
                    {entry.eventDate}
                  </time>
                  {entry.sourceLabel && (
                    <span className="text-xs text-muted-foreground">
                      来源：{entry.sourceLabel}
                    </span>
                  )}
                </div>
                <div className="flex shrink-0 items-center gap-0.5">
                  <Button
                    variant="ghost"
                    size="icon-sm"
                    aria-label={`编辑记忆 ${entry.eventDate}`}
                    className="text-muted-foreground"
                    onClick={() => onEdit(entry)}
                  >
                    <Pencil />
                  </Button>
                  <Button
                    variant="ghost"
                    size="icon-sm"
                    aria-label={`删除记忆 ${entry.eventDate}`}
                    className="text-muted-foreground hover:text-destructive"
                    onClick={() => onDelete(entry)}
                  >
                    <Trash />
                  </Button>
                </div>
              </div>
              <p className="mt-1.5 whitespace-pre-wrap text-sm leading-relaxed text-foreground">
                {entry.eventText}
              </p>
            </li>
          ))}
        </ol>
      )}
    </section>
  )
}
