import type { ChatMessageDto, MessageQuoteDto } from '@/types/domain'

/** Single-line preview matching the server-side quote snippet stored with replies. */
export function messageSnippet(
  msg: Pick<ChatMessageDto, 'content' | 'attachments'>
): string {
  const collapsed = msg.content.replace(/\s+/g, ' ').trim()
  if (!collapsed) return msg.attachments?.length ? '[图片]' : ''
  return collapsed.length > 60 ? `${collapsed.slice(0, 60)}…` : collapsed
}

export function quoteFromMessage(msg: ChatMessageDto): MessageQuoteDto {
  return {
    messageId: msg.id,
    senderName: msg.senderName,
    snippet: messageSnippet(msg),
  }
}
