import type { AttachmentDto } from '@/types/generated/AttachmentDto'
import type { ChatMessageDto } from '@/types/generated/ChatMessageDto'
import type { DeliveryStatus } from '@/types/generated/DeliveryStatus'
import type { MemoryRefDto } from '@/types/generated/MemoryRefDto'
import type { MessageQuoteDto } from '@/types/generated/MessageQuoteDto'
import type { StreamDeltaEvent } from '@/types/generated/StreamDeltaEvent'
import type { StreamErrorEvent } from '@/types/generated/StreamErrorEvent'
import type { StreamToolEvent } from '@/types/generated/StreamToolEvent'
import type { ToolCallDto } from '@/types/generated/ToolCallDto'
import {
  expectEnum,
  expectList,
  expectNullable,
  expectNullableString,
  expectNumber,
  expectRecord,
  expectString,
} from './validation'

function parseAttachmentDto(value: unknown, path: string): AttachmentDto {
  const record = expectRecord(value, path)
  return {
    url: expectString(record.url, `${path}.url`),
    mimeType: expectString(record.mimeType, `${path}.mimeType`),
    filename: expectString(record.filename, `${path}.filename`),
    sizeBytes: expectNumber(record.sizeBytes, `${path}.sizeBytes`),
  }
}

function parseMemoryRefDto(value: unknown, path: string): MemoryRefDto {
  const record = expectRecord(value, path)
  return {
    id: expectString(record.id, `${path}.id`),
    kind: expectString(record.kind, `${path}.kind`),
    title: expectString(record.title, `${path}.title`),
    snippet: expectString(record.snippet, `${path}.snippet`),
  }
}

function parseToolCallDto(value: unknown, path: string): ToolCallDto {
  const record = expectRecord(value, path)
  return {
    id: expectString(record.id, `${path}.id`),
    toolName: expectString(record.toolName, `${path}.toolName`),
    summary: expectString(record.summary, `${path}.summary`),
    resultSnippet: expectString(record.resultSnippet, `${path}.resultSnippet`),
    durationLabel: expectString(record.durationLabel, `${path}.durationLabel`),
  }
}

function parseMessageQuoteDto(value: unknown, path: string): MessageQuoteDto {
  const record = expectRecord(value, path)
  return {
    messageId: expectString(record.messageId, `${path}.messageId`),
    senderName: expectString(record.senderName, `${path}.senderName`),
    snippet: expectString(record.snippet, `${path}.snippet`),
  }
}

const DELIVERY_STATUSES: readonly DeliveryStatus[] = [
  'pending',
  'sent',
  'partial',
  'failed',
  'unknown',
]

export function parseChatMessageDto(
  value: unknown,
  path: string
): ChatMessageDto {
  const record = expectRecord(value, path)
  return {
    id: expectString(record.id, `${path}.id`),
    conversationId: expectString(
      record.conversationId,
      `${path}.conversationId`
    ),
    senderRole: expectString(record.senderRole, `${path}.senderRole`),
    senderName: expectString(record.senderName, `${path}.senderName`),
    content: expectString(record.content, `${path}.content`),
    sentAt: expectString(record.sentAt, `${path}.sentAt`),
    memoryRefs: expectList(
      record.memoryRefs,
      `${path}.memoryRefs`,
      parseMemoryRefDto
    ),
    toolCalls: expectList(
      record.toolCalls,
      `${path}.toolCalls`,
      parseToolCallDto
    ),
    attachments: expectList(
      record.attachments,
      `${path}.attachments`,
      parseAttachmentDto
    ),
    replyTo: expectNullable(
      record.replyTo,
      `${path}.replyTo`,
      parseMessageQuoteDto
    ),
    senderHandle: expectNullableString(
      record.senderHandle,
      `${path}.senderHandle`
    ),
    deliveryStatus: expectNullable(
      record.deliveryStatus,
      `${path}.deliveryStatus`,
      (item, itemPath) => expectEnum(item, DELIVERY_STATUSES, itemPath)
    ),
  }
}

export function parseStreamToolEvent(
  value: unknown,
  path: string
): StreamToolEvent {
  const record = expectRecord(value, path)
  return {
    toolName: expectString(record.toolName, `${path}.toolName`),
    label: expectString(record.label, `${path}.label`),
    summary: expectString(record.summary, `${path}.summary`),
    status: expectString(record.status, `${path}.status`),
  }
}

export function parseStreamDeltaEvent(
  value: unknown,
  path: string
): StreamDeltaEvent {
  const record = expectRecord(value, path)
  return { text: expectString(record.text, `${path}.text`) }
}

export function parseStreamErrorEvent(
  value: unknown,
  path: string
): StreamErrorEvent {
  const record = expectRecord(value, path)
  return { error: expectString(record.error, `${path}.error`) }
}
