import type { ChatMessageDto } from '@/types/generated/ChatMessageDto'
import { errorMessage } from './errors'

/**
 * Result of one send request. The union is the single source of truth for what the
 * user is told and whether their draft comes back.
 *
 * A stream that ends without a valid `done` event is never success: `incomplete`
 * covers a premature EOF, `rejected` an HTTP error, `error` a stream or network
 * failure, `aborted` the user cancelling.
 */
export type SendOutcome =
  | { kind: 'done'; message: ChatMessageDto }
  | { kind: 'rejected'; message: string }
  | { kind: 'error'; message: string }
  | { kind: 'incomplete' }
  | { kind: 'aborted' }

export const INCOMPLETE_NOTICE =
  '回复未完成：连接在收到完成信号前结束，内容可能不完整'

/**
 * What one send reports back to the composer. `userMessagePersisted` is true once the
 * server confirmed the user's own message, which is what tells the composer whether the
 * text already lives in the chat.
 */
export interface SendResult {
  outcome: SendOutcome
  userMessagePersisted: boolean
}

/** True when a thrown value means "the request was cancelled", not "the request failed". */
export function isAbortLike(error: unknown, signal?: AbortSignal): boolean {
  if (signal?.aborted) return true
  if (typeof error === 'object' && error !== null && 'name' in error) {
    return (error as { name?: unknown }).name === 'AbortError'
  }
  return false
}

/** Outcome for a request that never produced a response (offline, DNS, CORS, abort). */
export function networkFailureOutcome(
  error: unknown,
  signal?: AbortSignal
): SendOutcome {
  if (isAbortLike(error, signal)) return { kind: 'aborted' }
  return {
    kind: 'error',
    message: `无法连接服务器：${errorMessage(error, '网络异常，请检查网络后重试')}`,
  }
}

/** Outcome for a stream that broke while being read, after part of the reply arrived. */
export function readFailureOutcome(
  error: unknown,
  signal?: AbortSignal
): SendOutcome {
  if (isAbortLike(error, signal)) return { kind: 'aborted' }
  return {
    kind: 'error',
    message: `读取回复中断：${errorMessage(error, '连接已断开')}`,
  }
}

/** Toast text for a failed send; `null` means there is nothing to scold the user about. */
export function sendFailureNotice(outcome: SendOutcome): string | null {
  switch (outcome.kind) {
    case 'done':
      return null
    case 'aborted':
      return null
    case 'rejected':
    case 'error':
      return outcome.message
    case 'incomplete':
      return INCOMPLETE_NOTICE
  }
}

/**
 * Draft restore rule: text, attachments and the quote come back to the composer only
 * when the user message was never confirmed persisted. Once `user_message` arrived the
 * text is already in the chat, so restoring it would duplicate the user's input.
 * Restoring never triggers a resend, because the request may have reached the server.
 */
export function shouldRestoreDraft(
  outcome: SendOutcome,
  userMessagePersisted: boolean
): boolean {
  if (outcome.kind === 'done') return false
  return !userMessagePersisted
}
