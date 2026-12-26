import type {
  AttachmentDto, ChatMessageDto, DeliveryStatus, MemoryRefDto,
  MessageQuoteDto, StreamToolEvent, ToolCallDto,
} from '@/types/domain'
import type { StreamDeltaEvent } from '@/types/generated/StreamDeltaEvent'
import type { StreamErrorEvent } from '@/types/generated/StreamErrorEvent'
import { expectEnum, expectList, expectNullable, expectNullableString, expectNumber, expectRecord, expectString } from './validation'

const DELIVERY_STATUSES: readonly DeliveryStatus[] = ['pending', 'sent', 'partial', 'failed', 'unknown']

const strFields = <K extends string>(value: unknown, path: string, keys: readonly K[]): Record<K, string> => {
  const rec = expectRecord(value, path)
  return Object.fromEntries(keys.map((k) => [k, expectString(rec[k], `${path}.${k}`)])) as Record<K, string>
}

const parseAttachmentDto = (value: unknown, path: string): AttachmentDto => {
  const r = expectRecord(value, path)
  return {
    url: expectString(r.url, `${path}.url`), mimeType: expectString(r.mimeType, `${path}.mimeType`),
    filename: expectString(r.filename, `${path}.filename`), sizeBytes: expectNumber(r.sizeBytes, `${path}.sizeBytes`),
  }
}
const parseMemoryRefDto = (v: unknown, p: string): MemoryRefDto => strFields(v, p, ['id', 'kind', 'title', 'snippet'])
const parseToolCallDto = (v: unknown, p: string): ToolCallDto => strFields(v, p, ['id', 'toolName', 'summary', 'resultSnippet', 'durationLabel'])
const parseMessageQuoteDto = (v: unknown, p: string): MessageQuoteDto => strFields(v, p, ['messageId', 'senderName', 'snippet'])

export function parseChatMessageDto(value: unknown, path: string): ChatMessageDto {
  const r = expectRecord(value, path)
  return {
    ...strFields(r, path, ['id', 'conversationId', 'senderRole', 'senderName', 'content', 'sentAt']),
    memoryRefs: expectList(r.memoryRefs, `${path}.memoryRefs`, parseMemoryRefDto),
    toolCalls: expectList(r.toolCalls, `${path}.toolCalls`, parseToolCallDto),
    attachments: expectList(r.attachments, `${path}.attachments`, parseAttachmentDto),
    replyTo: expectNullable(r.replyTo, `${path}.replyTo`, parseMessageQuoteDto),
    senderHandle: expectNullableString(r.senderHandle, `${path}.senderHandle`),
    deliveryStatus: expectNullable(r.deliveryStatus, `${path}.deliveryStatus`, (x, p) => expectEnum(x, DELIVERY_STATUSES, p)),
  }
}

export const parseStreamToolEvent = (v: unknown, p: string): StreamToolEvent => strFields(v, p, ['toolName', 'label', 'summary', 'status'])
export const parseStreamDeltaEvent = (v: unknown, p: string): StreamDeltaEvent => strFields(v, p, ['text'])
export const parseStreamErrorEvent = (v: unknown, p: string): StreamErrorEvent => strFields(v, p, ['error'])
