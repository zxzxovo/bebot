import { memo, useState } from 'react'
import { BookOpen, ChevronDown, ChevronRight, Wrench } from '@/components/icons'
import { Badge } from '@/components/ui/badge'
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from '@/components/ui/collapsible'
import { Separator } from '@/components/ui/separator'
import { cn } from '@/lib/utils'
import type { MemoryRefDto, ToolCallDto } from '@/types/domain'

export interface MessageContextDisclosureProps {
  memoryRefs?: MemoryRefDto[]
  toolCalls?: ToolCallDto[]
  align?: 'left' | 'right'
  onOpenMemoryTab?: (kind: 'person' | 'lore' | 'episode') => void
}

const MEMORY_KIND_LABEL: Record<string, string> = { person: '人物档案', person_event: '人物事件', lore: '群梗库', episode: '近期话题' }

export const MessageContextDisclosure = memo(function MessageContextDisclosure({
  memoryRefs = [], toolCalls = [], align = 'left', onOpenMemoryTab,
}: MessageContextDisclosureProps) {
  const [open, setOpen] = useState(false)
  if (!memoryRefs.length && !toolCalls.length) return null

  const hasHistory = toolCalls.some((call) => call.toolName === 'summarize_chat_history')
  const summary = [
    memoryRefs.length && `引用 ${memoryRefs.length} 条记忆`,
    hasHistory && '聊天总结覆盖范围',
    toolCalls.length > (hasHistory ? 1 : 0) && `调用 ${toolCalls.length} 个工具`,
  ].filter(Boolean).join(' · ')

  return (
    <Collapsible open={open} onOpenChange={setOpen} className={cn('mt-2 flex max-w-full flex-col wrap-anywhere', align === 'right' ? 'items-end' : 'items-start')}>
      <CollapsibleTrigger asChild>
        <button type="button" className="inline-flex items-center gap-1.5 rounded-md px-2 py-1 text-xs text-muted-foreground transition-colors hover:bg-muted hover:text-foreground">
          {open ? <ChevronDown className="size-3.5" /> : <ChevronRight className="size-3.5" />}
          <span>{summary}</span>
        </button>
      </CollapsibleTrigger>
      <CollapsibleContent className="mt-2 w-full text-left">
        <div className="flex flex-col gap-3 rounded-lg border border-border-subtle bg-card px-3.5 py-3 text-xs">
          {memoryRefs.length > 0 && (
            <div className="flex flex-col gap-2">
              <div className="flex items-center gap-1.5 font-medium text-muted-foreground"><BookOpen className="size-3.5" /><span>本次引用的记忆</span></div>
              <div className="flex flex-col gap-1.5">
                {memoryRefs.map((ref) => (
                  <div key={ref.id} className="flex items-start justify-between gap-3 rounded-md border border-border-subtle bg-background/70 px-2.5 py-2">
                    <div className="flex min-w-0 flex-col gap-0.5">
                      <div className="flex items-center gap-1.5">
                        <Badge variant="secondary" className="h-4 rounded px-1.5 text-[10px] font-normal">{MEMORY_KIND_LABEL[ref.kind] ?? '记忆'}</Badge>
                        <span className="truncate font-medium text-foreground">{ref.title}</span>
                      </div>
                      <p className="leading-relaxed text-muted-foreground">{ref.snippet}</p>
                    </div>
                    {onOpenMemoryTab && ref.kind in MEMORY_KIND_LABEL && (
                      <button type="button" onClick={() => onOpenMemoryTab(ref.kind === 'person_event' ? 'person' : (ref.kind as 'person' | 'lore' | 'episode'))} className="shrink-0 text-[11px] text-status-info hover:underline">查看</button>
                    )}
                  </div>
                ))}
              </div>
            </div>
          )}
          {memoryRefs.length > 0 && toolCalls.length > 0 && <Separator className="bg-border-subtle" />}
          {toolCalls.length > 0 && (
            <div className="flex flex-col gap-2">
              <div className="flex items-center gap-1.5 font-medium text-muted-foreground"><Wrench className="size-3.5" /><span>工具调用</span></div>
              <div className="flex flex-col gap-1.5">
                {toolCalls.map((call) => (
                  <div key={call.id} className="flex flex-col gap-1 rounded-md border border-border-subtle bg-background/70 px-2.5 py-2">
                    <div className="flex flex-wrap items-center justify-between gap-x-2 gap-y-1">
                      <div className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1">
                        <span className="font-mono text-[11px] font-medium text-foreground">{call.toolName}</span>
                        <span className="whitespace-pre-wrap text-muted-foreground">{call.summary}</span>
                      </div>
                      <span className="shrink-0 font-mono text-[11px] tabular-nums text-muted-foreground">{call.durationLabel}</span>
                    </div>
                    <p className="leading-relaxed whitespace-pre-wrap text-muted-foreground">{call.resultSnippet}</p>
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
