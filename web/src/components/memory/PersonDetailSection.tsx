import { Pencil, Trash } from '@/components/icons'
import { Avatar, AvatarFallback } from '@/components/ui/avatar'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Separator } from '@/components/ui/separator'
import type { ConversationDto, PersonDto, PersonMemoryDto } from '@/types/domain'
import type { MemoryEntryDraft } from '@/lib/memoryDrafts'
import { PersonIdentitySection } from './PersonIdentitySection'
import { PersonMemorySection } from './PersonMemorySection'

interface PersonDetailSectionProps {
  person: PersonDto
  memoryDraft: MemoryEntryDraft
  memories: PersonMemoryDto[]
  conversations: ConversationDto[]
  postingMemory: boolean
  onEdit: (person: PersonDto) => void
  onForget: (person: PersonDto) => void
  onLinkIdentity: () => void
  onUnlinkIdentity: (personId: string, identityId: string) => Promise<PersonDto>
  onMemoryDraftChange: (patch: Partial<MemoryEntryDraft>) => void
  onAddMemory: () => void | Promise<void>
  onEditMemory: (entry: PersonMemoryDto) => void
  onDeleteMemory: (entry: PersonMemoryDto) => void
}

export function PersonDetailSection({
  person,
  memoryDraft,
  memories,
  conversations,
  postingMemory,
  onEdit,
  onForget,
  onLinkIdentity,
  onUnlinkIdentity,
  onMemoryDraftChange,
  onAddMemory,
  onEditMemory,
  onDeleteMemory,
}: PersonDetailSectionProps) {
  return (
    <div className="flex min-h-0 flex-col gap-6 overflow-y-auto rounded-xl border border-border bg-card p-6 lg:h-full">
      <div className="flex flex-wrap items-start justify-between gap-4">
        <div className="flex items-center gap-3.5">
          <Avatar className="size-11 border border-border">
            <AvatarFallback className="bg-secondary text-sm font-medium text-secondary-foreground">
              {person.name.slice(0, 1)}
            </AvatarFallback>
          </Avatar>
          <div className="flex flex-col gap-0.5">
            <div className="flex items-center gap-2">
              <h2 className="text-base font-medium text-foreground">
                {person.name}
              </h2>
              {person.nickname && (
                <span className="text-xs text-muted-foreground">
                  / {person.nickname}
                </span>
              )}
            </div>
            <p className="text-xs text-muted-foreground">
              {person.relationship} · 最近互动：{person.lastSeenAt}
            </p>
          </div>
        </div>

        <div className="flex items-center gap-2">
          <Button variant="outline" size="sm" onClick={() => onEdit(person)}>
            <Pencil data-icon="inline-start" />
            编辑档案
          </Button>
          <Button
            variant="ghost"
            size="sm"
            onClick={() => onForget(person)}
            className="text-muted-foreground hover:text-destructive"
          >
            <Trash data-icon="inline-start" />
            遗忘
          </Button>
        </div>
      </div>

      <Separator />

      <div className="flex flex-col gap-2">
        <h3 className="text-xs font-medium text-muted-foreground">记忆印象</h3>
        <p className="text-sm leading-relaxed text-foreground">
          {person.summary || '暂无摘要，可在编辑中补充。'}
        </p>
      </div>

      <div className="flex flex-col gap-2">
        <h3 className="text-xs font-medium text-muted-foreground">特点与偏好</h3>
        <div className="flex flex-wrap gap-1.5">
          {person.traits.length > 0 ? (
            person.traits.map((trait) => (
              <Badge key={trait} variant="secondary" className="font-normal">
                {trait}
              </Badge>
            ))
          ) : (
            <span className="text-xs text-muted-foreground">暂无标签</span>
          )}
        </div>
      </div>

      <Separator />
      <PersonMemorySection
        draft={memoryDraft}
        memories={memories}
        conversations={conversations}
        posting={postingMemory}
        onDraftChange={onMemoryDraftChange}
        onAdd={onAddMemory}
        onEdit={onEditMemory}
        onDelete={onDeleteMemory}
      />

      <Separator />
      <PersonIdentitySection
        person={person}
        onLink={onLinkIdentity}
        onUnlink={onUnlinkIdentity}
      />
    </div>
  )
}
