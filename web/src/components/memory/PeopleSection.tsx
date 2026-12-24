import { UserRound, Plus } from '@/components/icons'
import { Avatar, AvatarFallback } from '@/components/ui/avatar'
import { Button } from '@/components/ui/button'
import {
  Empty,
  EmptyContent,
  EmptyDescription,
  EmptyHeader,
  EmptyMedia,
  EmptyTitle,
} from '@/components/ui/empty'
import { cn } from '@/lib/utils'
import type { MemoryEntryDraft } from '@/lib/memoryDrafts'
import type {
  ConversationDto,
  PersonDto,
  PersonMemoryDto,
} from '@/types/domain'
import { PersonDetailSection } from './PersonDetailSection'

interface PeopleSectionProps {
  query: string
  people: PersonDto[]
  selectedPerson: PersonDto | null
  memoryDraft: MemoryEntryDraft
  memories: PersonMemoryDto[]
  conversations: ConversationDto[]
  postingMemory: boolean
  onCreatePerson: () => void
  onSelectPerson: (personId: string) => void
  onEditPerson: (person: PersonDto) => void
  onForgetPerson: (person: PersonDto) => void
  onLinkIdentity: () => void
  onUnlinkIdentity: (personId: string, identityId: string) => Promise<PersonDto>
  onMemoryDraftChange: (patch: Partial<MemoryEntryDraft>) => void
  onAddMemory: () => void | Promise<void>
  onEditMemory: (entry: PersonMemoryDto) => void
  onDeleteMemory: (entry: PersonMemoryDto) => void
}

export function PeopleSection({
  query,
  people,
  selectedPerson,
  memoryDraft,
  memories,
  conversations,
  postingMemory,
  onCreatePerson,
  onSelectPerson,
  onEditPerson,
  onForgetPerson,
  onLinkIdentity,
  onUnlinkIdentity,
  onMemoryDraftChange,
  onAddMemory,
  onEditMemory,
  onDeleteMemory,
}: PeopleSectionProps) {
  return (
    <div className="mx-auto h-full min-h-0 max-w-5xl">
      {people.length === 0 ? (
        <Empty className="my-12">
          <EmptyHeader>
            <EmptyMedia variant="icon">
              <UserRound />
            </EmptyMedia>
            <EmptyTitle>还没有人物档案</EmptyTitle>
            <EmptyDescription>
              对话开展后后台会自动提炼人物印象，你也可以先手动建立档案并关联跨平台账号。
            </EmptyDescription>
          </EmptyHeader>
          {!query && (
            <EmptyContent>
              <Button size="sm" onClick={onCreatePerson}>
                <Plus data-icon="inline-start" />
                新建人物
              </Button>
            </EmptyContent>
          )}
        </Empty>
      ) : (
        <div className="grid grid-cols-1 gap-6 lg:h-full lg:min-h-0 lg:grid-cols-[260px_1fr]">
          <div className="flex min-h-0 flex-col gap-1 lg:overflow-y-auto lg:pr-1">
            {people.map((person) => {
              const active = person.id === selectedPerson?.id
              return (
                <button
                  key={person.id}
                  type="button"
                  onClick={() => onSelectPerson(person.id)}
                  className={cn(
                    'flex items-center gap-3 rounded-lg border px-3 py-2.5 text-left transition-colors',
                    active
                      ? 'border-border bg-card text-foreground'
                      : 'border-transparent hover:bg-accent/60'
                  )}
                >
                  <Avatar className="size-8 shrink-0 border border-border-subtle">
                    <AvatarFallback className="bg-secondary text-xs font-medium text-secondary-foreground">
                      {person.name.slice(0, 1)}
                    </AvatarFallback>
                  </Avatar>
                  <div className="min-w-0 flex-1">
                    <div className="flex items-center justify-between gap-2">
                      <span className="truncate text-sm font-medium text-foreground">
                        {person.name}
                      </span>
                      <span className="shrink-0 font-mono text-[11px] tabular-nums text-muted-foreground">
                        {person.lastSeenAt}
                      </span>
                    </div>
                    <p className="truncate text-xs text-muted-foreground">
                      {person.relationship}
                    </p>
                  </div>
                </button>
              )
            })}
          </div>

          {selectedPerson && (
            <PersonDetailSection
              person={selectedPerson}
              memoryDraft={memoryDraft}
              memories={memories}
              conversations={conversations}
              postingMemory={postingMemory}
              onEdit={onEditPerson}
              onForget={onForgetPerson}
              onLinkIdentity={onLinkIdentity}
              onUnlinkIdentity={onUnlinkIdentity}
              onMemoryDraftChange={onMemoryDraftChange}
              onAddMemory={onAddMemory}
              onEditMemory={onEditMemory}
              onDeleteMemory={onDeleteMemory}
            />
          )}
        </div>
      )}
    </div>
  )
}
