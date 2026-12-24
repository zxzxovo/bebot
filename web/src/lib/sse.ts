import type { ChatMessageDto } from '@/types/generated/ChatMessageDto'
import type { StreamToolEvent } from '@/types/generated/StreamToolEvent'
import {
  parseChatMessageDto,
  parseStreamDeltaEvent,
  parseStreamErrorEvent,
  parseStreamToolEvent,
} from './apiParsers'
import { errorMessage } from './errors'
import type { Validator } from './validation'
import { ValidationError } from './validation'

/** One complete server-sent event: the event name and its joined data lines. */
export interface SseFrame {
  event: string
  data: string
}

export interface SseParser {
  /** Feed a decoded chunk; returns the frames this chunk completed. */
  push(chunk: string): SseFrame[]
  /** Ends input, dispatching only frames closed by a blank line. */
  flush(): SseFrame[]
}

/** Classification of a stream frame: valid events, unknown names and broken payloads stay distinct. */
export type StreamEvent =
  | { kind: 'user_message'; message: ChatMessageDto }
  | { kind: 'delta'; text: string }
  | { kind: 'tool_call'; tool: StreamToolEvent }
  | { kind: 'done'; message: ChatMessageDto }
  | { kind: 'error'; message: string }
  | { kind: 'unknown'; event: string }
  | { kind: 'invalid'; event: string; reason: string }

/**
 * Incremental SSE parser following the event-stream framing rules: `event:` and
 * `data:` fields, comment lines starting with `:`, CRLF/LF/CR line endings and
 * dispatch on a blank line. Unknown fields (`id`, `retry`, others) are ignored.
 */
export function createSseParser(): SseParser {
  let buffer = ''
  let eventName = ''
  let dataLines: string[] = []

  const processLine = (line: string, frames: SseFrame[]) => {
    if (line === '') {
      if (dataLines.length > 0) {
        frames.push({
          event: eventName === '' ? 'message' : eventName,
          data: dataLines.join('\n'),
        })
      }
      eventName = ''
      dataLines = []
      return
    }
    if (line.startsWith(':')) return
    const colon = line.indexOf(':')
    const field = colon === -1 ? line : line.slice(0, colon)
    let value = colon === -1 ? '' : line.slice(colon + 1)
    if (value.startsWith(' ')) value = value.slice(1)
    if (field === 'event') {
      eventName = value
    } else if (field === 'data') {
      dataLines.push(value)
    }
  }

  const push = (chunk: string): SseFrame[] => {
    const frames: SseFrame[] = []
    buffer += chunk
    // Keep a trailing CR in the buffer so a CRLF split across chunks still ends one line.
    let processable = buffer
    if (processable.endsWith('\r')) {
      processable = processable.slice(0, -1)
      buffer = '\r'
    } else {
      buffer = ''
    }
    const lines = processable.split(/\r\n|\r|\n/)
    const incomplete = lines.pop() ?? ''
    for (const line of lines) processLine(line, frames)
    buffer = incomplete + buffer
    return frames
  }

  const flush = (): SseFrame[] => {
    const frames: SseFrame[] = []
    // push keeps a final CR until it can distinguish CR from a split CRLF.
    if (buffer.endsWith('\r')) processLine(buffer.slice(0, -1), frames)
    buffer = ''
    eventName = ''
    dataLines = []
    return frames
  }

  return { push, flush }
}

function parsePayload<T>(
  frame: SseFrame,
  parse: Validator<T>
): { ok: true; value: T } | { ok: false; reason: string } {
  let json: unknown
  try {
    json = JSON.parse(frame.data)
  } catch (error) {
    return { ok: false, reason: `JSON 无效（${errorMessage(error, '解析失败')}）` }
  }
  try {
    return { ok: true, value: parse(json, `${frame.event}.data`) }
  } catch (error) {
    if (error instanceof ValidationError) {
      return { ok: false, reason: error.message }
    }
    throw error
  }
}

/** Maps one frame onto a typed stream event without throwing on bad payloads. */
export function classifyStreamEvent(frame: SseFrame): StreamEvent {
  switch (frame.event) {
    case 'user_message': {
      const parsed = parsePayload(frame, parseChatMessageDto)
      return parsed.ok
        ? { kind: 'user_message', message: parsed.value }
        : { kind: 'invalid', event: frame.event, reason: parsed.reason }
    }
    case 'delta': {
      const parsed = parsePayload(frame, parseStreamDeltaEvent)
      return parsed.ok
        ? { kind: 'delta', text: parsed.value.text }
        : { kind: 'invalid', event: frame.event, reason: parsed.reason }
    }
    case 'tool_call': {
      const parsed = parsePayload(frame, parseStreamToolEvent)
      return parsed.ok
        ? { kind: 'tool_call', tool: parsed.value }
        : { kind: 'invalid', event: frame.event, reason: parsed.reason }
    }
    case 'done': {
      const parsed = parsePayload(frame, parseChatMessageDto)
      return parsed.ok
        ? { kind: 'done', message: parsed.value }
        : { kind: 'invalid', event: frame.event, reason: parsed.reason }
    }
    case 'error': {
      const parsed = parsePayload(frame, parseStreamErrorEvent)
      return parsed.ok
        ? { kind: 'error', message: parsed.value.error }
        : { kind: 'invalid', event: frame.event, reason: parsed.reason }
    }
    default:
      return { kind: 'unknown', event: frame.event }
  }
}
