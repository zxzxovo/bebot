import type { ChatMessageDto, StreamToolEvent } from '@/types/domain'
import { parseChatMessageDto, parseStreamDeltaEvent, parseStreamErrorEvent, parseStreamToolEvent } from './apiParsers'
import { errorMessage } from './errors'
import { ValidationError, type Validator } from './validation'

export interface SseFrame { event: string; data: string }
export interface SseParser { push(chunk: string): SseFrame[]; flush(): SseFrame[] }

export type StreamEvent =
  | { kind: 'user_message'; message: ChatMessageDto }
  | { kind: 'delta'; text: string }
  | { kind: 'tool_call'; tool: StreamToolEvent }
  | { kind: 'done'; message: ChatMessageDto }
  | { kind: 'error'; message: string }
  | { kind: 'unknown'; event: string }
  | { kind: 'invalid'; event: string; reason: string }

export function createSseParser(): SseParser {
  let buffer = ''
  let eventName = ''
  let dataLines: string[] = []

  const processLine = (line: string, frames: SseFrame[]) => {
    if (line === '') {
      if (dataLines.length) frames.push({ event: eventName || 'message', data: dataLines.join('\n') })
      eventName = ''; dataLines = []
      return
    }
    if (line.startsWith(':')) return
    const colon = line.indexOf(':')
    const field = colon === -1 ? line : line.slice(0, colon)
    let value = colon === -1 ? '' : line.slice(colon + 1)
    if (value.startsWith(' ')) value = value.slice(1)
    if (field === 'event') eventName = value
    else if (field === 'data') dataLines.push(value)
  }

  return {
    push(chunk: string) {
      const frames: SseFrame[] = []
      buffer += chunk
      const trailingCr = buffer.endsWith('\r')
      const lines = (trailingCr ? buffer.slice(0, -1) : buffer).split(/\r\n|\r|\n/)
      const incomplete = lines.pop() ?? ''
      for (const line of lines) processLine(line, frames)
      buffer = incomplete + (trailingCr ? '\r' : '')
      return frames
    },
    flush() {
      const frames: SseFrame[] = []
      if (buffer.endsWith('\r')) processLine(buffer.slice(0, -1), frames)
      buffer = ''; eventName = ''; dataLines = []
      return frames
    },
  }
}

function parseFrame<T>(frame: SseFrame, parse: Validator<T>, map: (v: T) => StreamEvent): StreamEvent {
  let json: unknown
  try { json = JSON.parse(frame.data) }
  catch (err) { return { kind: 'invalid', event: frame.event, reason: `JSON 无效（${errorMessage(err, '解析失败')}）` } }
  try { return map(parse(json, `${frame.event}.data`)) }
  catch (err) {
    if (err instanceof ValidationError) return { kind: 'invalid', event: frame.event, reason: err.message }
    throw err
  }
}

export function classifyStreamEvent(frame: SseFrame): StreamEvent {
  switch (frame.event) {
    case 'user_message': return parseFrame(frame, parseChatMessageDto, (message) => ({ kind: 'user_message', message }))
    case 'delta': return parseFrame(frame, parseStreamDeltaEvent, ({ text }) => ({ kind: 'delta', text }))
    case 'tool_call': return parseFrame(frame, parseStreamToolEvent, (tool) => ({ kind: 'tool_call', tool }))
    case 'done': return parseFrame(frame, parseChatMessageDto, (message) => ({ kind: 'done', message }))
    case 'error': return parseFrame(frame, parseStreamErrorEvent, ({ error }) => ({ kind: 'error', message: error }))
    default: return { kind: 'unknown', event: frame.event }
  }
}
