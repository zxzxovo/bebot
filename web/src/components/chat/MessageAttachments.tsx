import { memo } from 'react'
import { MessageImage } from '@/components/chat/MessageBody'
import type { AttachmentDto } from '@/types/domain'

interface MessageAttachmentsProps {
  attachments?: AttachmentDto[]
}

export const MessageAttachments = memo(function MessageAttachments({
  attachments,
}: MessageAttachmentsProps) {
  if (!attachments || attachments.length === 0) return null
  return (
    <div className="flex flex-wrap gap-2">
      {attachments.map((att) => (
        <MessageImage key={att.url} src={att.url} label={att.filename || '图片附件'} attachment />
      ))}
    </div>
  )
})
