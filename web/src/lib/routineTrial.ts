import type { DeliveryStatus } from '@/types/domain'

/**
 * Trial ("立即试跑") wording for scheduled routines.
 *
 * A trial really sends to the target conversation: it neither consumes a
 * one-shot task nor moves `next_run_at`. The backend answers with the created
 * message, whose `deliveryStatus` says whether the send reached the platform,
 * so a trial result must be reported apart from a scheduled execution.
 */
export interface TrialMessage {
  content: string
  deliveryStatus: DeliveryStatus | null
}

export type TrialSeverity = 'success' | 'warning' | 'error'

export interface TrialToast {
  severity: TrialSeverity
  title: string
  description: string
}

/** Trial runs never touch the schedule; every trial toast says so. */
const SCHEDULE_NOTE = '试跑不消耗一次性任务，也不改变下次运行时间'

const PREVIEW_LIMIT = 48

/** One-line excerpt of the message a trial sent. */
export function trialPreview(content: string): string {
  const flat = content.replace(/\s+/g, ' ').trim()
  if (!flat) return '（空消息）'
  return flat.length <= PREVIEW_LIMIT ? flat : `${flat.slice(0, PREVIEW_LIMIT)}…`
}

/**
 * Reports one trial run. `message` is what the run returned; `null` means the
 * caller did not surface it, so delivery stays explicitly unconfirmed.
 */
export function describeTrialResult(
  conversationTitle: string,
  message: TrialMessage | null
): TrialToast {
  const target = `「${conversationTitle}」`
  if (!message) {
    return {
      severity: 'warning',
      title: `试跑已发出：发送到${target}，送达状态未确认`,
      description: SCHEDULE_NOTE,
    }
  }
  const content = `内容：${trialPreview(message.content)}`
  switch (message.deliveryStatus) {
    case 'sent':
      return {
        severity: 'success',
        title: `试跑完成：已发送到${target}`,
        description: `${content} · ${SCHEDULE_NOTE}`,
      }
    case 'failed':
      return {
        severity: 'error',
        title: `试跑已生成消息但发送失败：发送到${target}未送达`,
        description: `${content} · ${SCHEDULE_NOTE}`,
      }
    case 'partial':
      return {
        severity: 'error',
        title: `试跑已生成消息但发送失败：发送到${target}未全部送达`,
        description: `${content} · ${SCHEDULE_NOTE}`,
      }
    case 'unknown':
      return {
        severity: 'warning',
        title: `试跑已生成消息但送达结果未知：发送到${target}未确认`,
        description: `${content} · ${SCHEDULE_NOTE}`,
      }
    case 'pending':
      return {
        severity: 'warning',
        title: `试跑已生成消息，发送到${target}还未完成`,
        description: `${content} · ${SCHEDULE_NOTE}`,
      }
    default:
      // `null` delivery status: web conversation, where nothing is delivered out.
      return {
        severity: 'success',
        title: `试跑完成：已发送到${target}`,
        description: `${content} · ${SCHEDULE_NOTE}`,
      }
  }
}

/** The trial request itself failed; the formal schedule never moved. */
export function describeTrialFailure(err: unknown): TrialToast {
  const reason = err instanceof Error && err.message ? err.message : '未知错误'
  return {
    severity: 'error',
    title: `试跑失败：${reason}（正式计划未受影响）`,
    description: SCHEDULE_NOTE,
  }
}

/**
 * Narrows what the run request resolved with. A caller that only awaits the
 * run resolves nothing useful, so a payload without message content counts as
 * absent and the trial reports delivery as unconfirmed.
 */
export function trialMessageOf(value: unknown): TrialMessage | null {
  if (typeof value !== 'object' || value === null) return null
  const payload = value as { content?: unknown; deliveryStatus?: unknown }
  if (typeof payload.content !== 'string') return null
  return {
    content: payload.content,
    deliveryStatus: isDeliveryStatus(payload.deliveryStatus)
      ? payload.deliveryStatus
      : null,
  }
}

function isDeliveryStatus(value: unknown): value is DeliveryStatus {
  return (
    value === 'pending' ||
    value === 'sent' ||
    value === 'partial' ||
    value === 'failed' ||
    value === 'unknown'
  )
}
