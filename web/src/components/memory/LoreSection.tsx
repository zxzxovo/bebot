import { Pencil, Plus, Trash } from '@/components/icons'
import { ChannelTag } from '@/components/ChannelTag'
import { Button } from '@/components/ui/button'
import {
  Empty,
  EmptyContent,
  EmptyDescription,
  EmptyHeader,
  EmptyTitle,
} from '@/components/ui/empty'
import type { GroupLoreDto } from '@/types/domain'

interface LoreSectionProps {
  query: string
  lore: GroupLoreDto[]
  onCreate: () => void
  onEdit: (item: GroupLoreDto) => void
  onDelete: (item: GroupLoreDto) => void
}

export function LoreSection({
  query,
  lore,
  onCreate,
  onEdit,
  onDelete,
}: LoreSectionProps) {
  return (
    <div className="mx-auto max-w-5xl">
      {lore.length === 0 ? (
        <Empty className="my-12">
          <EmptyHeader>
            <EmptyTitle>还没有收录群梗</EmptyTitle>
            <EmptyDescription>
              后台整理会自动提炼群里反复出现的黑话与典故，也可手动新增。
            </EmptyDescription>
          </EmptyHeader>
          {!query && (
            <EmptyContent>
              <Button size="sm" onClick={onCreate}>
                <Plus data-icon="inline-start" />
                新增群梗
              </Button>
            </EmptyContent>
          )}
        </Empty>
      ) : (
        <div className="flex flex-col divide-y divide-border-subtle rounded-xl border border-border bg-card">
          {lore.map((item) => (
            <div
              key={item.id}
              className="flex flex-col gap-2 px-5 py-4 sm:flex-row sm:items-start sm:justify-between"
            >
              <div className="flex min-w-0 flex-1 flex-col gap-1.5">
                <div className="flex flex-wrap items-center gap-2">
                  <span className="text-sm font-medium text-foreground">
                    {item.phrase}
                  </span>
                  <ChannelTag channel={item.channel} />
                  <span className="text-xs text-muted-foreground">
                    {item.groupName}
                  </span>
                  {item.sourceMissing && (
                    <span className="text-xs text-status-warn">
                      来源会话已删除
                    </span>
                  )}
                  {!item.conversationId && (
                    <span className="text-xs text-muted-foreground">
                      未关联会话
                    </span>
                  )}
                </div>
                <p className="text-sm leading-relaxed text-foreground/90">
                  {item.meaning}
                </p>
                {item.origin && (
                  <p className="text-xs text-muted-foreground">
                    出处：{item.origin}
                  </p>
                )}
              </div>

              <div className="flex shrink-0 items-center gap-1 self-end sm:self-start">
                <span className="mr-2 font-mono text-[11px] tabular-nums text-muted-foreground">
                  {item.updatedAt}
                </span>
                <Button
                  variant="ghost"
                  size="icon-sm"
                  onClick={() => onEdit(item)}
                  aria-label={`编辑 ${item.phrase}`}
                >
                  <Pencil />
                </Button>
                <Button
                  variant="ghost"
                  size="icon-sm"
                  onClick={() => onDelete(item)}
                  aria-label={`删除 ${item.phrase}`}
                  className="text-muted-foreground hover:text-destructive"
                >
                  <Trash />
                </Button>
              </div>
            </div>
          ))}
        </div>
      )}
    </div>
  )
}
