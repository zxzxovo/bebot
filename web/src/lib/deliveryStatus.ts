import type { ChannelKind, DeliveryStatus } from '@/types/domain'

export interface DeliveryBadge {
  label: string
  hint: string
  tone: 'muted' | 'warning' | 'destructive'
}

/**
 * Badge for an assistant message that was addressed to an external platform.
 * `sent` and a missing status are normal, so they show nothing; web conversations
 * never track delivery.
 */
export function deliveryBadgeFor(
  status: DeliveryStatus | null | undefined,
  channel: ChannelKind | null | undefined
): DeliveryBadge | null {
  if (!status || !channel || channel === 'web') return null
  switch (status) {
    case 'sent':
      return null
    case 'pending':
      return {
        label: '发送中…',
        hint: '回复已生成，正在发往外部平台。',
        tone: 'muted',
      }
    case 'partial':
      return {
        label: '部分送达',
        hint: '只有部分内容送达平台（例如文字已发出、图片失败）。',
        tone: 'warning',
      }
    case 'failed':
      return {
        label: '发送失败',
        hint: '外部平台拒绝了这条消息，内容没有送达。',
        tone: 'destructive',
      }
    case 'unknown':
      return {
        label: '可能未送达',
        hint: '发送结果未知（超时或进程中断），系统不会自动重发。',
        tone: 'warning',
      }
  }
}
