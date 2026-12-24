import { Circle, CircleCheck, Clock, Pencil, Plus, Trash } from '@/components/icons'
import { ChannelTag } from '@/components/ChannelTag'
import { Button } from '@/components/ui/button'
import {
  Empty,
  EmptyContent,
  EmptyDescription,
  EmptyHeader,
  EmptyTitle,
} from '@/components/ui/empty'
import { cn } from '@/lib/utils'
import type { EpisodeDto } from '@/types/domain'

interface EpisodeSectionProps {
  query: string
  episodes: EpisodeDto[]
  onCreate: () => void
  onEdit: (item: EpisodeDto) => void
  onDelete: (item: EpisodeDto) => void
  onToggleStatus: (item: EpisodeDto) => void | Promise<void>
}

const statusMeta = {
  open: {
    label: '进行中',
    nextLabel: '标记为沉寂待确认',
    className: 'text-foreground',
  },
  stale: {
    label: '沉寂待确认',
    nextLabel: '标记为已完结',
    className: 'text-status-warn',
  },
  resolved: {
    label: '已完结',
    nextLabel: '重新打开话题',
    className: 'text-muted-foreground line-through',
  },
} as const

export function EpisodeSection({
  query,
  episodes,
  onCreate,
  onEdit,
  onDelete,
  onToggleStatus,
}: EpisodeSectionProps) {
  return (
    <div className="mx-auto max-w-5xl">
      {episodes.length === 0 ? (
        <Empty className="my-12">
          <EmptyHeader>
            <EmptyTitle>近期没有记录的话题</EmptyTitle>
            <EmptyDescription>
              进行中的话题会自动记录，长期没有进展的内容会标为沉寂待确认。
            </EmptyDescription>
          </EmptyHeader>
          {!query && (
            <EmptyContent>
              <Button size="sm" onClick={onCreate}>
                <Plus data-icon="inline-start" />
                新增话题
              </Button>
            </EmptyContent>
          )}
        </Empty>
      ) : (
        <div className="flex flex-col divide-y divide-border-subtle rounded-xl border border-border bg-card">
          {episodes.map((episode) => {
            const meta = statusMeta[episode.status]
            return (
              <div
                key={episode.id}
                className="flex flex-col gap-2 px-5 py-4 sm:flex-row sm:items-start sm:justify-between"
              >
                <div className="flex min-w-0 flex-1 items-start gap-3">
                  <button
                    type="button"
                    onClick={() => void onToggleStatus(episode)}
                    aria-label={`${meta.nextLabel}：${episode.title}`}
                    title={meta.nextLabel}
                    className={cn(
                      'mt-0.5 shrink-0 transition-colors hover:text-foreground',
                      meta.className
                    )}
                  >
                    {episode.status === 'resolved' ? (
                      <CircleCheck className="size-4 text-status-ok" />
                    ) : episode.status === 'stale' ? (
                      <Clock className="size-4 text-status-warn" />
                    ) : (
                      <Circle className="size-4" />
                    )}
                  </button>
                  <div className="flex min-w-0 flex-1 flex-col gap-1">
                    <div className="flex flex-wrap items-center gap-2">
                      <span
                        className={cn('text-sm font-medium', meta.className)}
                      >
                        {episode.title}
                      </span>
                      <span
                        className={cn(
                          'rounded-full border border-border-subtle px-2 py-0.5 text-[11px]',
                          episode.status === 'open'
                            ? 'text-status-ok'
                            : episode.status === 'stale'
                              ? 'text-status-warn'
                              : 'text-muted-foreground'
                        )}
                      >
                        {meta.label}
                      </span>
                      <ChannelTag channel={episode.channel} />
                      <span className="text-xs text-muted-foreground">
                        {episode.scopeLabel}
                      </span>
                      {episode.sourceMissing && (
                        <span className="text-xs text-status-warn">
                          来源会话已删除
                        </span>
                      )}
                      {!episode.conversationId && (
                        <span className="text-xs text-muted-foreground">
                          未关联会话
                        </span>
                      )}
                    </div>
                    <p className="text-sm leading-relaxed text-muted-foreground">
                      {episode.summary}
                    </p>
                  </div>
                </div>

                <div className="flex shrink-0 items-center gap-1 self-end sm:self-start">
                  <span className="mr-2 font-mono text-[11px] tabular-nums text-muted-foreground">
                    {episode.updatedAt}
                  </span>
                  <Button
                    variant="ghost"
                    size="icon-sm"
                    onClick={() => onEdit(episode)}
                    aria-label={`编辑 ${episode.title}`}
                  >
                    <Pencil />
                  </Button>
                  <Button
                    variant="ghost"
                    size="icon-sm"
                    onClick={() => onDelete(episode)}
                    aria-label={`删除 ${episode.title}`}
                    className="text-muted-foreground hover:text-destructive"
                  >
                    <Trash />
                  </Button>
                </div>
              </div>
            )
          })}
        </div>
      )}
    </div>
  )
}
