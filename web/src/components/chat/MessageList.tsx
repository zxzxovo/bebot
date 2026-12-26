import { memo, type MouseEvent as ReactMouseEvent, type RefObject } from 'react'
import {
  Check,
  LoaderCircle,
  OctagonX,
  Sparkles,
  X,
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
  LiveReplyPhase,
  StreamToolEvent,
} from '@/types/domain'
import type { LiveReplyState } from '@/controllers/types'

export interface MessageListProps {
  conversation: Pick<ConversationDto, 'channel' | 'isGroup'>
  messages: ChatMessageDto[]
  streamingText: string | null
  activeTools: StreamToolEvent[]
  isStreaming: boolean
  liveReply?: LiveReplyState | null
  onDismissLiveReply?: () => void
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
  channel: ConversationDto['channel']
  isGroup: boolean
  message: ChatMessageDto
  botName: string
  onContextMenu: MessageListProps['onContextMenu']
  onOpenMemoryTab?: MessageListProps['onOpenMemoryTab']
}

const MessageRow = memo(function MessageRow({
  channel,
  isGroup,
  message,
  botName,
  onContextMenu,
  onOpenMemoryTab,
}: MessageRowProps) {
  const isAssistant = message.senderRole === 'assistant'
  const isPlatformChat = channel !== 'web'
  // Web chat: user on right, BeBot on left.
  // Platform chat (Telegram / QQ): BeBot is "us" on right, external peers on left.
  const isRightSide = isPlatformChat ? isAssistant : !isAssistant
  const canMentionAvatar = !!(isGroup && !isAssistant)
  // Only platform conversations track delivery; a `sent` reply shows nothing.
  const deliveryBadge = isAssistant
    ? deliveryBadgeFor(message.deliveryStatus, channel)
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
})

interface StreamingMessageProps {
  botName: string
  side: 'left' | 'right'
  phase: LiveReplyPhase
  activeTools: StreamToolEvent[]
  streamingText: string
  error?: string
  onDismiss?: () => void
}

function StreamingMessage({
  botName,
  side,
  phase,
  activeTools,
  streamingText,
  error,
  onDismiss,
}: StreamingMessageProps) {
  const isRightSide = side === 'right'
  const isError = phase === 'error'
  const hasRunningTool = activeTools.some((tool) => tool.status === 'running')
  const statusLabel = isError
    ? '回复失败'
    : hasRunningTool
      ? '调用工具中…'
      : streamingText
        ? '回复中…'
        : '思考中…'

  return (
    <article
      data-live-reply={phase}
      data-live-side={side}
      className={cn(
        'flex items-start gap-3',
        isRightSide && 'flex-row-reverse'
      )}
    >
      <Avatar className="mt-0.5 size-7 shrink-0 border border-border">
        <AvatarFallback
          className={cn(
            'text-[11px] font-medium',
            isRightSide
              ? 'bg-secondary text-secondary-foreground'
              : 'bg-card text-foreground'
          )}
        >
          {botName.slice(0, 2)}
        </AvatarFallback>
      </Avatar>
      <div
        className={cn(
          'flex min-w-0 max-w-[78%] flex-col gap-2',
          isRightSide ? 'items-end' : 'items-start'
        )}
      >
        <div
          className={cn(
            'flex items-center gap-2 px-0.5',
            isRightSide && 'flex-row-reverse'
          )}
        >
          <span className="text-xs font-medium text-foreground">
            {botName}
          </span>
          <span
            className={cn(
              'text-[11px]',
              isError ? 'text-destructive' : 'text-muted-foreground'
            )}
          >
            {statusLabel}
          </span>
        </div>

        {activeTools.length > 0 && (
          <div
            className={cn(
              'flex flex-wrap gap-1.5',
              isRightSide && 'justify-end'
            )}
          >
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

        <div
          className={cn(
            'max-w-full rounded-xl px-4 py-2.5 text-sm leading-relaxed whitespace-pre-wrap',
            isError
              ? 'border border-destructive/30 bg-destructive/5 text-foreground'
              : isRightSide
                ? 'bg-primary text-primary-foreground'
                : 'border border-border-subtle bg-card text-foreground'
          )}
        >
          {streamingText ? (
            <div className="min-w-0">
              <MessageBody content={streamingText} />
              {!isError && (
                <span
                  aria-hidden="true"
                  className={cn(
                    'streaming-caret ml-0.5 inline-block h-[1em] w-[2px] align-[-0.12em] rounded-full',
                    isRightSide ? 'bg-primary-foreground/80' : 'bg-foreground/70'
                  )}
                />
              )}
            </div>
          ) : !isError ? (
            <div
              role="status"
              aria-label={hasRunningTool ? '正在调用工具' : '正在思考'}
              className="flex items-center gap-2 py-0.5 text-xs"
            >
              <span className="thinking-dots inline-flex items-center gap-1">
                <span className="size-1.5 rounded-full bg-current" />
                <span className="size-1.5 rounded-full bg-current" />
                <span className="size-1.5 rounded-full bg-current" />
              </span>
              <span
                className={cn(
                  isRightSide
                    ? 'text-primary-foreground/80'
                    : 'text-muted-foreground'
                )}
              >
                {hasRunningTool ? '正在调用工具…' : '正在思考…'}
              </span>
            </div>
          ) : null}

          {isError && (
            <div
              role="alert"
              className={cn(
                'flex items-start justify-between gap-2.5 text-xs text-destructive',
                streamingText && 'mt-2 border-t border-destructive/20 pt-2'
              )}
            >
              <div className="flex min-w-0 items-start gap-1.5">
                <OctagonX className="mt-0.5 size-3.5 shrink-0" />
                <span className="min-w-0 break-words">
                  {error ? `回复生成失败：${error}` : '回复生成失败，请稍后重试'}
                </span>
              </div>
              {onDismiss && (
                <button
                  type="button"
                  aria-label="关闭失败提示"
                  onClick={onDismiss}
                  className="shrink-0 rounded p-0.5 text-destructive/70 transition-colors hover:bg-destructive/10 hover:text-destructive"
                >
                  <X className="size-3" />
                </button>
              )}
            </div>
          )}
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
  liveReply = null,
  onDismissLiveReply,
  botName,
  endRef,
  contentRef,
  onContextMenu,
  onOpenMemoryTab,
}: MessageListProps) {
  const isPlatformChat = conversation.channel !== 'web'
  const showWebStream = !isPlatformChat && isStreaming
  const showPlatformLive = isPlatformChat && !!liveReply
  const hasActiveAssistantBubble = showWebStream || showPlatformLive

  return (
    <div ref={contentRef} className="mx-auto flex max-w-3xl flex-col gap-6 px-6 py-7">
      {messages.length === 0 && !hasActiveAssistantBubble ? (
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
            channel={conversation.channel}
            isGroup={conversation.isGroup}
            message={message}
            botName={botName}
            onContextMenu={onContextMenu}
            onOpenMemoryTab={onOpenMemoryTab}
          />
        ))
      )}

      {showWebStream && (
        <StreamingMessage
          botName={botName}
          side="left"
          phase={streamingText ? 'streaming' : 'thinking'}
          activeTools={activeTools}
          streamingText={streamingText ?? ''}
        />
      )}

      {showPlatformLive && liveReply && (
        <StreamingMessage
          botName={botName}
          side="right"
          phase={liveReply.phase}
          activeTools={liveReply.tools}
          streamingText={liveReply.text}
          error={liveReply.error}
          onDismiss={onDismissLiveReply}
        />
      )}

      <div ref={endRef} />
    </div>
  )
}
