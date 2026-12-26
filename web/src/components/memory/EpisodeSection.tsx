import { ChannelTag } from '@/components/ChannelTag'
import { Circle, CircleCheck, Clock, Pencil, Plus, Trash } from '@/components/icons'
import { Button } from '@/components/ui/button'
import { Empty, EmptyContent, EmptyDescription, EmptyHeader, EmptyTitle } from '@/components/ui/empty'
import { cn } from '@/lib/utils'
import type { EpisodeDto } from '@/types/domain'

interface EpisodeSectionProps {
  query: string; episodes: EpisodeDto[]; onCreate: () => void
  onEdit: (item: EpisodeDto) => void; onDelete: (item: EpisodeDto) => void
  onToggleStatus: (item: EpisodeDto) => void | Promise<void>
}

const STATUS_META = {
  open: { label: '进行中', nextLabel: '标记为沉寂待确认', cls: 'text-foreground', pill: 'text-status-ok', icon: <Circle className="size-4" /> },
  stale: { label: '沉寂待确认', nextLabel: '标记为已完结', cls: 'text-status-warn', pill: 'text-status-warn', icon: <Clock className="size-4 text-status-warn" /> },
  resolved: { label: '已完结', nextLabel: '重新打开话题', cls: 'text-muted-foreground line-through', pill: 'text-muted-foreground', icon: <CircleCheck className="size-4 text-status-ok" /> },
} as const

export function EpisodeSection({ query, episodes, onCreate, onEdit, onDelete, onToggleStatus }: EpisodeSectionProps) {
  return (
    <div className="mx-auto max-w-5xl">
      {episodes.length === 0 ? (
        <Empty className="my-12">
          <EmptyHeader><EmptyTitle>近期没有记录的话题</EmptyTitle><EmptyDescription>进行中的话题会自动记录，长期没有进展的内容会标为沉寂待确认。</EmptyDescription></EmptyHeader>
          {!query && <EmptyContent><Button size="sm" onClick={onCreate}><Plus data-icon="inline-start" />新增话题</Button></EmptyContent>}
        </Empty>
      ) : (
        <div className="flex flex-col divide-y divide-border-subtle rounded-xl border border-border bg-card">
          {episodes.map((ep) => {
            const meta = STATUS_META[ep.status]
            return (
              <div key={ep.id} className="flex flex-col gap-2 px-5 py-4 sm:flex-row sm:items-start sm:justify-between">
                <div className="flex min-w-0 flex-1 items-start gap-3">
                  <button type="button" onClick={() => void onToggleStatus(ep)} aria-label={`${meta.nextLabel}：${ep.title}`} title={meta.nextLabel} className={cn('mt-0.5 shrink-0 transition-colors hover:text-foreground', meta.cls)}>
                    {meta.icon}
                  </button>
                  <div className="flex min-w-0 flex-1 flex-col gap-1">
                    <div className="flex flex-wrap items-center gap-2">
                      <span className={cn('text-sm font-medium', meta.cls)}>{ep.title}</span>
                      <span className={cn('rounded-full border border-border-subtle px-2 py-0.5 text-[11px]', meta.pill)}>{meta.label}</span>
                      <ChannelTag channel={ep.channel} />
                      <span className="text-xs text-muted-foreground">{ep.scopeLabel}</span>
                      {ep.sourceMissing && <span className="text-xs text-status-warn">来源会话已删除</span>}
                      {!ep.conversationId && <span className="text-xs text-muted-foreground">未关联会话</span>}
                    </div>
                    <p className="text-sm leading-relaxed text-muted-foreground">{ep.summary}</p>
                  </div>
                </div>
                <div className="flex shrink-0 items-center gap-1 self-end sm:self-start">
                  <span className="mr-2 font-mono text-[11px] tabular-nums text-muted-foreground">{ep.updatedAt}</span>
                  <Button variant="ghost" size="icon-sm" onClick={() => onEdit(ep)} aria-label={`编辑 ${ep.title}`}><Pencil /></Button>
                  <Button variant="ghost" size="icon-sm" onClick={() => onDelete(ep)} aria-label={`删除 ${ep.title}`} className="text-muted-foreground hover:text-destructive"><Trash /></Button>
                </div>
              </div>
            )
          })}
        </div>
      )}
    </div>
  )
}
