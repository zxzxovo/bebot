import { memo, useState } from 'react'
import {
  BookOpen,
  ChevronDown,
  ChevronRight,
  Wrench,
} from '@/components/icons'
import { Badge } from '@/components/ui/badge'
import {
  Collapsible,
  CollapsibleContent,
  CollapsibleTrigger,
} from '@/components/ui/collapsible'
import { Separator } from '@/components/ui/separator'
import type { MemoryRefDto, ToolCallDto } from '@/types/domain'
import { cn } from '@/lib/utils'

export interface MessageContextDisclosureProps {
  memoryRefs?: MemoryRefDto[]
  toolCalls?: ToolCallDto[]
  align?: 'left' | 'right'
  onOpenMemoryTab?: (kind: 'person' | 'lore' | 'episode') => void
}

const MEMORY_KIND_LABEL: Record<string, string> = {
  person: '人物档案',
  person_event: '人物事件',
  lore: '群梗库',
  episode: '近期话题',
}

export const MessageContextDisclosure = memo(function MessageContextDisclosure({
  memoryRefs = [],
  toolCalls = [],
  align = 'left',
  onOpenMemoryTab,
}: MessageContextDisclosureProps) {
  const [open, setOpen] = useState(false)
  const memCount = memoryRefs.length
  const toolCount = toolCalls.length

  if (memCount === 0 && toolCount === 0) return null

  const summaryParts: string[] = []
  if (memCount > 0) summaryParts.push(`引用 ${memCount} 条记忆`)
  if (toolCount > 0) summaryParts.push(`调用 ${toolCount} 个工具`)

  return (
    <Collapsible
      open={open}
      onOpenChange={setOpen}
      className={cn(
        'mt-2 flex flex-col',
        align === 'right' ? 'items-end' : 'items-start'
      )}
    >
      <CollapsibleTrigger asChild>
        <button
          type="button"
          className="inline-flex items-center gap-1.5 rounded-md px-2 py-1 text-xs text-muted-foreground transition-colors hover:bg-muted hover:text-foreground"
        >
          {open ? (
            <ChevronDown className="size-3.5" />
          ) : (
            <ChevronRight className="size-3.5" />
          )}
          <span>{summaryParts.join(' · ')}</span>
        </button>
      </CollapsibleTrigger>

      <CollapsibleContent className="mt-2 w-full text-left">
        <div className="flex flex-col gap-3 rounded-lg border border-border-subtle bg-card px-3.5 py-3 text-xs">
          {memCount > 0 && (
            <div className="flex flex-col gap-2">
              <div className="flex items-center gap-1.5 font-medium text-muted-foreground">
                <BookOpen className="size-3.5" />
                <span>本次引用的记忆</span>
              </div>
              <div className="flex flex-col gap-1.5">
                {memoryRefs.map((ref) => (
                  <div
                    key={ref.id}
                    className="flex items-start justify-between gap-3 rounded-md border border-border-subtle bg-background/70 px-2.5 py-2"
                  >
                    <div className="flex min-w-0 flex-col gap-0.5">
                      <div className="flex items-center gap-1.5">
                        <Badge
                          variant="secondary"
                          className="h-4 rounded px-1.5 text-[10px] font-normal"
                        >
                          {MEMORY_KIND_LABEL[ref.kind] ?? '记忆'}
                        </Badge>
                        <span className="truncate font-medium text-foreground">
                          {ref.title}
                        </span>
                      </div>
                      <p className="leading-relaxed text-muted-foreground">
                        {ref.snippet}
                      </p>
                    </div>
                    {onOpenMemoryTab &&
                      (ref.kind === 'person' ||
                        ref.kind === 'person_event' ||
                        ref.kind === 'lore' ||
                        ref.kind === 'episode') && (
                        <button
                          type="button"
                          onClick={() =>
                            onOpenMemoryTab(
                              ref.kind === 'person_event'
                                ? 'person'
                                : (ref.kind as 'person' | 'lore' | 'episode')
                            )
                          }
                          className="shrink-0 text-[11px] text-status-info hover:underline"
                        >
                          查看
                        </button>
                      )}
                  </div>
                ))}
              </div>
            </div>
          )}

          {memCount > 0 && toolCount > 0 && (
            <Separator className="bg-border-subtle" />
          )}

          {toolCount > 0 && (
            <div className="flex flex-col gap-2">
              <div className="flex items-center gap-1.5 font-medium text-muted-foreground">
                <Wrench className="size-3.5" />
                <span>工具调用</span>
              </div>
              <div className="flex flex-col gap-1.5">
                {toolCalls.map((call) => (
                  <div
                    key={call.id}
                    className="flex flex-col gap-1 rounded-md border border-border-subtle bg-background/70 px-2.5 py-2"
                  >
                    <div className="flex items-center justify-between gap-2">
                      <div className="flex items-center gap-2">
                        <span className="font-mono text-[11px] font-medium text-foreground">
                          {call.toolName}
                        </span>
                        <span className="text-muted-foreground">
                          {call.summary}
                        </span>
                      </div>
                      <span className="shrink-0 font-mono text-[11px] tabular-nums text-muted-foreground">
                        {call.durationLabel}
                      </span>
                    </div>
                    <p className="leading-relaxed text-muted-foreground">
                      {call.resultSnippet}
                    </p>
                  </div>
                ))}
              </div>
            </div>
          )}
        </div>
      </CollapsibleContent>
    </Collapsible>
  )
})
