import type { MouseEvent as ReactMouseEvent, RefObject } from 'react'
import {
  Check,
  LoaderCircle,
  OctagonX,
  Sparkles,
} from '@/components/icons'
import { Avatar, AvatarFallback } from '@/components/ui/avatar'
import {
  Empty,
  EmptyDescription,
  EmptyHeader,
  EmptyMedia,
  EmptyTitle,
} from '@/components/ui/empty'
import { MessageAttachments } from '@/components/chat/MessageAttachments'
import { MessageBody } from '@/components/chat/MessageBody'
import { MessageContextDisclosure } from '@/components/chat/MessageContextDisclosure'
import { deliveryBadgeFor } from '@/lib/deliveryStatus'
import { cn } from '@/lib/utils'
import type {
  ChatMessageDto,
  ConversationDto,
  StreamToolEvent,
} from '@/types/domain'

export interface MessageListProps {
  conversation: Pick<ConversationDto, 'channel' | 'isGroup'>
  messages: ChatMessageDto[]
  streamingText: string | null
  activeTools: StreamToolEvent[]
  isStreaming: boolean
  botName: string
  endRef: RefObject<HTMLDivElement | null>
  contentRef: RefObject<HTMLDivElement | null>
  onContextMenu: (
    event: ReactMouseEvent,
    type: 'avatar' | 'message',
    message: ChatMessageDto
  ) => void
  onOpenMemoryTab?: (kind: 'person' | 'lore' | 'episode') => void
}

interface MessageRowProps {
  conversation: MessageListProps['conversation']
  message: ChatMessageDto
  botName: string
  onContextMenu: MessageListProps['onContextMenu']
  onOpenMemoryTab?: MessageListProps['onOpenMemoryTab']
}

function MessageRow({
  conversation,
  message,
  botName,
  onContextMenu,
  onOpenMemoryTab,
}: MessageRowProps) {
  const isAssistant = message.senderRole === 'assistant'
  const isPlatformChat = conversation.channel !== 'web'
  // Web chat: user on right, BeBot on left.
  // Platform chat (Telegram / QQ): BeBot is "us" on right, external peers on left.
  const isRightSide = isPlatformChat ? isAssistant : !isAssistant
  const canMentionAvatar = !!(conversation.isGroup && !isAssistant)
  // Only platform conversations track delivery; a `sent` reply shows nothing.
  const deliveryBadge = isAssistant
    ? deliveryBadgeFor(message.deliveryStatus, conversation.channel)
    : null

  return (
    <article
      data-message-row=""
      className={cn(
        'flex items-start gap-3',
        isRightSide && 'flex-row-reverse'
      )}
    >
      <Avatar
        className={cn(
          'mt-0.5 size-7 shrink-0 border border-border',
          canMentionAvatar && 'cursor-context-menu'
        )}
        title={
          canMentionAvatar ? '右键：at 该人或查看人物档案' : undefined
        }
        onContextMenu={
          canMentionAvatar
            ? (event) => onContextMenu(event, 'avatar', message)
            : undefined
        }
      >
        <AvatarFallback
          className={cn(
            'text-[11px] font-medium',
            isRightSide
              ? 'bg-secondary text-secondary-foreground'
              : 'bg-card text-foreground'
          )}
        >
          {isAssistant ? botName.slice(0, 2) : message.senderName.slice(0, 1)}
        </AvatarFallback>
      </Avatar>

      <div
        className={cn(
          'flex min-w-0 max-w-[78%] flex-col',
          isRightSide ? 'items-end' : 'items-start'
        )}
      >
        <div
          className={cn(
            'mb-1 flex items-center gap-2 px-0.5',
            isRightSide && 'flex-row-reverse'
          )}
        >
          <span className="text-xs font-medium text-foreground">
            {message.senderName}
          </span>
          <span className="font-mono text-[11px] tabular-nums text-muted-foreground">
            {message.sentAt}
          </span>
          {deliveryBadge && (
            <span
              title={deliveryBadge.hint}
              className={cn(
                'inline-flex items-center rounded px-1.5 py-0.5 text-[10px] leading-none whitespace-nowrap',
                deliveryBadge.tone === 'destructive' &&
                  'bg-destructive/10 text-destructive',
                deliveryBadge.tone === 'warning' &&
                  'bg-status-warn-surface text-status-warn',
                deliveryBadge.tone === 'muted' &&
                  'bg-muted text-muted-foreground'
              )}
            >
              {deliveryBadge.label}
            </span>
          )}
        </div>

        <div
          className={cn(
            'max-w-full rounded-xl px-4 py-2.5 text-sm leading-relaxed whitespace-pre-wrap',
            message.attachments?.length || message.replyTo
              ? 'flex flex-col gap-2'
              : '',
            isRightSide
              ? 'bg-primary text-primary-foreground'
              : 'border border-border-subtle bg-card text-foreground'
          )}
          onContextMenu={(event) => onContextMenu(event, 'message', message)}
        >
          {message.replyTo && (
            <div
              className={cn(
                'flex flex-col gap-0.5 rounded-md border-l-2 px-2.5 py-1.5 text-xs leading-snug whitespace-normal',
                isRightSide
                  ? 'border-primary-foreground/40 bg-primary-foreground/10 text-primary-foreground/85'
                  : 'border-border bg-muted/60 text-muted-foreground'
              )}
            >
              <span className="font-medium">
                {message.replyTo.senderName}
              </span>
              <span className="line-clamp-2 break-all">
                {message.replyTo.snippet}
              </span>
            </div>
          )}
          <MessageAttachments attachments={message.attachments} />
          {message.content && <MessageBody content={message.content} attachments={message.attachments} />}
        </div>

        {isAssistant && (
          <MessageContextDisclosure
            memoryRefs={message.memoryRefs}
            toolCalls={message.toolCalls}
            align={isRightSide ? 'right' : 'left'}
            onOpenMemoryTab={onOpenMemoryTab}
          />
        )}
      </div>
    </article>
  )
}

function StreamingMessage({
  botName,
  activeTools,
  streamingText,
}: Pick<MessageListProps, 'botName' | 'activeTools' | 'streamingText'>) {
  return (
    <article className="flex items-start gap-3">
      <Avatar className="mt-0.5 size-7 shrink-0 border border-border">
        <AvatarFallback className="bg-card text-[11px] font-medium text-foreground">
          {botName.slice(0, 2)}
        </AvatarFallback>
      </Avatar>
      <div className="flex min-w-0 max-w-[78%] flex-col items-start gap-2">
        <div className="flex items-center gap-2 px-0.5">
          <span className="text-xs font-medium text-foreground">
            {botName}
          </span>
          <span className="text-[11px] text-muted-foreground">
            {activeTools.some((tool) => tool.status === 'running')
              ? '调用工具中…'
              : '回复中…'}
          </span>
        </div>

        {activeTools.length > 0 && (
          <div className="flex flex-wrap gap-1.5">
            {activeTools.map((tool, index) => {
              const isFailed = tool.status === 'error'
              return (
                <div
                  key={`${tool.toolName}-${index}`}
                  className={cn(
                    'inline-flex items-center gap-1.5 rounded-md border px-2.5 py-1 text-xs',
                    isFailed
                      ? 'border-destructive/30 bg-destructive/5 text-destructive'
                      : 'border-border-subtle bg-card text-muted-foreground'
                  )}
                >
                  {isFailed ? (
                    <OctagonX className="size-3 shrink-0 text-destructive" />
                  ) : tool.status === 'running' ? (
                    <LoaderCircle className="size-3 shrink-0 animate-spin text-foreground" />
                  ) : (
                    <Check className="size-3 shrink-0 text-status-ok" />
                  )}
                  <span
                    className={cn(
                      'font-medium',
                      isFailed ? 'text-destructive' : 'text-foreground'
                    )}
                  >
                    {tool.label}
                  </span>
                  <span className="max-w-52 truncate">{tool.summary}</span>
                </div>
              )
            })}
          </div>
        )}

        <div className="max-w-full rounded-xl border border-border-subtle bg-card px-4 py-2.5 text-sm leading-relaxed whitespace-pre-wrap text-foreground">
          {streamingText ? <MessageBody content={streamingText} /> : '…'}
        </div>
      </div>
    </article>
  )
}

export function MessageList({
  conversation,
  messages,
  streamingText,
  activeTools,
  isStreaming,
  botName,
  endRef,
  contentRef,
  onContextMenu,
  onOpenMemoryTab,
}: MessageListProps) {
  const isPlatformChat = conversation.channel !== 'web'

  return (
    <div ref={contentRef} className="mx-auto flex max-w-3xl flex-col gap-6 px-6 py-7">
      {messages.length === 0 && (!isStreaming || isPlatformChat) ? (
        <Empty className="my-16 border-none">
          <EmptyHeader>
            <EmptyMedia variant="icon">
              <Sparkles />
            </EmptyMedia>
            <EmptyTitle>
              {isPlatformChat ? '暂无历史消息' : '开始一段新对话'}
            </EmptyTitle>
            <EmptyDescription>
              {isPlatformChat
                ? `你可以在此直接以 ${botName} 的身份向 ${conversation.channel === 'qq' ? 'QQ' : 'Telegram'} 发送消息。`
                : '网页对话与 Telegram、QQ 共用同一大脑与模型网关。'}
            </EmptyDescription>
          </EmptyHeader>
        </Empty>
      ) : (
        messages.map((message) => (
          <MessageRow
            key={message.id}
            conversation={conversation}
            message={message}
            botName={botName}
            onContextMenu={onContextMenu}
            onOpenMemoryTab={onOpenMemoryTab}
          />
        ))
      )}

      {isStreaming && !isPlatformChat && (
        <StreamingMessage
          botName={botName}
          activeTools={activeTools}
          streamingText={streamingText}
        />
      )}

      <div ref={endRef} />
    </div>
  )
}
