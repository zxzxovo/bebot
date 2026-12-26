import { classifyStreamEvent, createSseParser, type SseFrame } from '@/lib/sse'
import { networkFailureOutcome, readFailureOutcome, type SendOutcome } from '@/lib/sendOutcome'
import { isRecord } from '@/lib/validation'
import type * as T from '@/types/domain'

export const CHAT_PAGE_SIZE = 100
const RESTORE_HEADERS = { 'X-BeBot-Restore': '1' }
const enc = encodeURIComponent

export class ApiError extends Error {
  status: number
  constructor(status: number, message: string) {
    super(message)
    this.status = status
  }
}

async function readErrorMessage(resp: Response, prefix = '请求失败'): Promise<string> {
  try {
    const data: unknown = await resp.json()
    if (isRecord(data) && typeof data.error === 'string' && data.error.trim()) return data.error.trim()
  } catch { /* non-json error body */ }
  return `${prefix} (${resp.status})`
}

async function req<R>(path: string, init?: RequestInit): Promise<R> {
  const resp = await fetch(path, {
    ...init,
    credentials: 'same-origin',
    headers: { 'Content-Type': 'application/json', ...(init?.headers ?? {}) },
  })
  if (!resp.ok) throw new ApiError(resp.status, await readErrorMessage(resp))
  return (await resp.json()) as R
}

const post = <R>(path: string, body?: unknown, headers?: HeadersInit) =>
  req<R>(path, { method: 'POST', headers, ...(body !== undefined ? { body: JSON.stringify(body) } : {}) })
const put = <R>(path: string, body: unknown) =>
  req<R>(path, { method: 'PUT', body: JSON.stringify(body) })
const del = <R = { ok: boolean }>(path: string) => req<R>(path, { method: 'DELETE' })

export const api = {
  // Auth
  getAuthStatus: () => req<T.AuthStatusDto>('/api/auth/me'),
  setupAdmin: (body: T.LoginRequest) => post<T.AuthStatusDto>('/api/auth/setup', body),
  login: (body: T.LoginRequest) => post<T.AuthStatusDto>('/api/auth/login', body),
  logout: () => post<T.AuthStatusDto>('/api/auth/logout'),

  // Providers & Model Roles
  listProviders: () => req<T.ProviderDto[]>('/api/providers'),
  createProvider: (body: T.UpsertProviderRequest) => post<T.ProviderDto>('/api/providers', body),
  updateProvider: (id: string, body: T.UpsertProviderRequest) => put<T.ProviderDto>(`/api/providers/${enc(id)}`, body),
  deleteProvider: (id: string) => del(`/api/providers/${enc(id)}`),
  testProvider: (id: string) => post<T.ProviderTestResponse>(`/api/providers/${enc(id)}/test`),
  fetchProviderModels: (body: T.FetchProviderModelsRequest) => post<T.FetchProviderModelsResponse>('/api/providers/fetch-models', body),
  matchModelMetadata: (body: T.MatchModelRequest) => post<T.ModelConfigDto>('/api/providers/match-model', body),
  refreshModelsDevPreset: () => post<{ ok: boolean; count: number; message: string }>('/api/providers/refresh-models-dev'),
  listModelRoles: () => req<T.ModelRoleDto[]>('/api/model-roles'),
  updateModelRole: (body: T.UpdateModelRoleRequest) => put<T.ModelRoleDto[]>('/api/model-roles', body),

  // Channels
  listChannels: () => req<T.ChannelDto[]>('/api/channels'),
  createChannel: (body: T.CreateChannelRequest) => post<T.ChannelDto>('/api/channels', body),
  updateChannel: (id: string, body: T.UpdateChannelRequest) => put<T.ChannelDto>(`/api/channels/${enc(id)}`, body),
  deleteChannel: (id: string) => del(`/api/channels/${enc(id)}`),

  // Conversations & Messages
  listConversations: () => req<T.ConversationDto[]>('/api/conversations'),
  createConversation: (body: T.CreateConversationRequest = { title: null }) => post<T.ConversationDto>('/api/conversations', body),
  getConversationDetail: (id: string) => req<T.ConversationDetailDto>(`/api/conversations/${enc(id)}/detail`),
  deleteConversations: (body: T.DeleteConversationsRequest) => post<T.DeleteConversationsResponse>('/api/conversations/delete', body),
  listMessages: (id: string, beforeId?: string, signal?: AbortSignal) => {
    const path = `/api/conversations/${enc(id)}/messages`
    const query = beforeId ? `?${new URLSearchParams({ before_id: beforeId, limit: String(CHAT_PAGE_SIZE) })}` : ''
    return req<T.ChatMessageDto[]>(`${path}${query}`, { signal })
  },
  uploadImage: (body: T.UploadImageRequest) => post<T.AttachmentDto>('/api/media/upload', body),

  // Memory: People, Lore, Episodes
  listPeople: () => req<T.PersonDto[]>('/api/memory/people'),
  createPerson: (body: T.UpsertPersonRequest) => post<T.PersonDto>('/api/memory/people', body),
  updatePerson: (id: string, body: T.UpsertPersonRequest) => put<T.PersonDto>(`/api/memory/people/${enc(id)}`, body),
  deletePerson: (id: string) => del(`/api/memory/people/${enc(id)}`),
  linkIdentity: (personId: string, body: T.LinkIdentityRequest) => post<T.PersonDto>(`/api/memory/people/${enc(personId)}/identities`, body),
  unlinkIdentity: (personId: string, identityId: string) => del<T.PersonDto>(`/api/memory/people/${enc(personId)}/identities/${enc(identityId)}`),
  mergePeople: (targetId: string, body: T.MergePeopleRequest) => post<T.PersonDto>(`/api/memory/people/${enc(targetId)}/merge`, body),
  listPersonMemories: (personId: string) => req<T.PersonMemoryDto[]>(`/api/memory/people/${enc(personId)}/memories`),
  createPersonMemory: (personId: string, body: T.CreatePersonMemoryRequest) => post<T.PersonMemoryDto>(`/api/memory/people/${enc(personId)}/memories`, body),
  updatePersonMemory: (personId: string, memoryId: string, body: T.UpdatePersonMemoryRequest) =>
    put<T.PersonMemoryDto>(`/api/memory/people/${enc(personId)}/memories/${enc(memoryId)}`, body),
  deletePersonMemory: (personId: string, memoryId: string) => del(`/api/memory/people/${enc(personId)}/memories/${enc(memoryId)}`),

  listLore: () => req<T.GroupLoreDto[]>('/api/memory/lore'),
  createLore: (body: T.UpsertGroupLoreRequest) => post<T.GroupLoreDto>('/api/memory/lore', body),
  updateLore: (id: string, body: T.UpsertGroupLoreRequest) => put<T.GroupLoreDto>(`/api/memory/lore/${enc(id)}`, body),
  deleteLore: (id: string) => del(`/api/memory/lore/${enc(id)}`),

  listEpisodes: () => req<T.EpisodeDto[]>('/api/memory/episodes'),
  createEpisode: (body: T.UpsertEpisodeRequest) => post<T.EpisodeDto>('/api/memory/episodes', body),
  updateEpisode: (id: string, body: T.UpsertEpisodeRequest) => put<T.EpisodeDto>(`/api/memory/episodes/${enc(id)}`, body),
  deleteEpisode: (id: string) => del(`/api/memory/episodes/${enc(id)}`),

  // Soul, Chat Policies, Digest, Tools & Routines
  getSoul: () => req<T.SoulConfigDto>('/api/soul'),
  updateSoul: (body: T.UpdateSoulConfigRequest) => put<T.SoulConfigDto>('/api/soul', body),
  getChatPolicyOverview: () => req<T.ChatPolicyOverviewDto>('/api/chat-policies'),
  updateChatAccessConfig: (body: T.UpdateChatAccessConfigRequest) => put<T.ChatPolicyOverviewDto>('/api/chat-policies/access', body),
  addChatAccessEntry: (body: T.AddChatAccessEntryRequest) => post<T.ChatPolicyOverviewDto>('/api/chat-policies/access/entries', body),
  removeChatAccessEntry: (id: string) => del<T.ChatPolicyOverviewDto>(`/api/chat-policies/access/entries/${enc(id)}`),
  updateChatPolicy: (body: T.UpdateChatPolicyRequest) => put<T.ChatPolicyDto>('/api/chat-policies/item', body),
  getMemoryDigestConfig: () => req<T.MemoryDigestConfigDto>('/api/memory-digest'),
  updateMemoryDigestConfig: (body: T.MemoryDigestConfigDto) => put<T.MemoryDigestConfigDto>('/api/memory-digest', body),
  triggerMemoryDigestNow: () => post<T.TriggerMemoryDigestResponse>('/api/memory-digest/run'),
  backfillMemoryDigest: (body: T.BackfillMemoryDigestRequest) => post<T.BackfillMemoryDigestResponse>('/api/memory-digest/backfill', body),
  listTools: () => req<T.ToolSettingDto[]>('/api/tools'),
  updateTool: (name: string, body: T.UpdateToolSettingRequest) => put<T.ToolSettingDto[]>(`/api/tools/${enc(name)}`, body),
  listRoutines: () => req<T.RoutineDto[]>('/api/routines'),
  createRoutine: (body: T.UpsertRoutineRequest) => post<T.RoutineDto>('/api/routines', body),
  updateRoutine: (id: string, body: T.UpsertRoutineRequest) => put<T.RoutineDto>(`/api/routines/${enc(id)}`, body),
  toggleRoutine: (id: string, enabled: boolean) => post<T.RoutineDto>(`/api/routines/${enc(id)}/toggle`, { enabled }),
  deleteRoutine: (id: string) => del(`/api/routines/${enc(id)}`),
  runRoutineNow: (id: string) => post<T.ChatMessageDto>(`/api/routines/${enc(id)}/run`),

  // System
  getSystemStatus: () => req<T.SystemStatusDto>('/api/system/status'),
  checkSystemUpdate: () => req<T.UpdateCheckDto>('/api/system/update/check', { cache: 'no-store' }),
  applySystemUpdate: () => post<T.UpdateApplyResponse>('/api/system/update/apply'),
  getRestoreStatus: (signal?: AbortSignal) => req<T.RestoreStatusDto>('/api/system/restore/status', { signal, cache: 'no-store' }),
  previewRestore: (file: File) =>
    req<T.RestorePreviewDto>('/api/system/restore/preview', {
      method: 'POST',
      headers: { ...RESTORE_HEADERS, 'Content-Type': 'application/octet-stream' },
      body: file,
    }),
  confirmRestore: (body: T.RestoreConfirmRequest) => post<T.RestoreStatusDto>('/api/system/restore/confirm', body, RESTORE_HEADERS),
  cancelRestore: (body: T.RestoreCancelRequest) => post<T.RestoreStatusDto>('/api/system/restore/cancel', body, RESTORE_HEADERS),
  changePassword: (body: T.ChangePasswordRequest) => post<{ ok: boolean }>('/api/system/password', body),
}

export interface StreamHandlers {
  onUserMessage?: (msg: T.ChatMessageDto) => void
  onToolCall?: (ev: T.StreamToolEvent) => void
  onDelta?: (text: string) => void
  onDone?: (msg: T.ChatMessageDto) => void
  onError?: (message: string) => void
}

async function pumpSse(
  body: ReadableStream<Uint8Array>,
  fatal: boolean,
  onFrames: (frames: SseFrame[]) => boolean,
  signal?: AbortSignal
): Promise<'aborted' | 'ended'> {
  const reader = body.getReader()
  const decoder = new TextDecoder('utf-8', { fatal })
  const parser = createSseParser()
  try {
    for (;;) {
      const { done, value } = await reader.read()
      if (signal?.aborted) return 'aborted'
      if (done) {
        onFrames(parser.push(decoder.decode()))
        onFrames(parser.flush())
        return 'ended'
      }
      if (onFrames(parser.push(decoder.decode(value, { stream: true })))) return 'ended'
    }
  } finally {
    try { void reader.cancel().catch(() => {}) } catch { /* already released */ }
  }
}

export async function sendMessageStream(
  conversationId: string,
  body: T.SendMessageRequest,
  handlers: StreamHandlers,
  signal?: AbortSignal
): Promise<SendOutcome> {
  let resp: Response
  try {
    resp = await fetch(`/api/conversations/${enc(conversationId)}/messages`, {
      method: 'POST',
      credentials: 'same-origin',
      headers: { 'Content-Type': 'application/json', Accept: 'text/event-stream' },
      body: JSON.stringify(body),
      signal,
    })
  } catch (error) {
    return networkFailureOutcome(error, signal)
  }
  if (!resp.ok) return { kind: 'rejected', message: await readErrorMessage(resp, '发送失败') }
  if (!resp.body) return { kind: 'error', message: '浏览器不支持流式响应读取' }

  let outcome: SendOutcome | null = null
  const fail = (message: string) => { outcome = { kind: 'error', message }; handlers.onError?.(message) }

  try {
    const status = await pumpSse(resp.body, true, (frames) => {
      for (const frame of frames) {
        if (outcome) return true
        const event = classifyStreamEvent(frame)
        if ((event.kind === 'user_message' || event.kind === 'done') && event.message.conversationId !== conversationId) {
          fail('收到不属于当前会话的流式消息')
          return true
        }
        if (event.kind === 'user_message') handlers.onUserMessage?.(event.message)
        else if (event.kind === 'tool_call') handlers.onToolCall?.(event.tool)
        else if (event.kind === 'delta') handlers.onDelta?.(event.text)
        else if (event.kind === 'done') { outcome = { kind: 'done', message: event.message }; handlers.onDone?.(event.message) }
        else if (event.kind === 'error') fail(event.message)
        else if (event.kind === 'invalid') fail(`收到无法解析的流式事件（${event.event}）：${event.reason}`)
      }
      return !!outcome
    }, signal)
    if (status === 'aborted') return { kind: 'aborted' }
  } catch (error) {
    return outcome ?? readFailureOutcome(error, signal)
  }
  return outcome ?? (signal?.aborted ? { kind: 'aborted' } : { kind: 'incomplete' })
}

export interface ConversationLiveHandlers {
  onSnapshot?: (snapshot: T.LiveReplySnapshotDto) => void
  onDelta?: (runId: string, delta: string) => void
  onTool?: (runId: string, tool: T.StreamToolEvent) => void
  onMessage?: (message: T.ChatMessageDto) => void
  onDone?: (runId: string, message: T.ChatMessageDto) => void
  onError?: (runId: string, error: string) => void
  onCleared?: (runId: string) => void
}

export async function subscribeConversationLive(
  conversationId: string,
  handlers: ConversationLiveHandlers,
  signal?: AbortSignal
): Promise<'closed' | 'aborted' | 'unavailable'> {
  let resp: Response
  try {
    resp = await fetch(`/api/conversations/${enc(conversationId)}/live`, {
      method: 'GET',
      credentials: 'same-origin',
      headers: { Accept: 'text/event-stream' },
      cache: 'no-store',
      signal,
    })
  } catch {
    return signal?.aborted ? 'aborted' : 'unavailable'
  }
  if (signal?.aborted) return 'aborted'
  if (!resp.ok || !resp.body) return 'unavailable'

  try {
    const status = await pumpSse(resp.body, false, (frames) => {
      for (const frame of frames) {
        let payload: unknown
        try { payload = JSON.parse(frame.data) } catch { continue }
        if (!isRecord(payload)) continue
        const runId = typeof payload.runId === 'string' ? payload.runId : null
        if (frame.event === 'snapshot' && runId && payload.conversationId === conversationId) {
          handlers.onSnapshot?.(payload as unknown as T.LiveReplySnapshotDto)
        } else if (frame.event === 'delta' && runId && typeof payload.delta === 'string') {
          handlers.onDelta?.(runId, payload.delta)
        } else if (frame.event === 'tool' && runId && isRecord(payload.tool)) {
          handlers.onTool?.(runId, payload.tool as unknown as T.StreamToolEvent)
        } else if (frame.event === 'message' && payload.conversationId === conversationId && typeof payload.id === 'string') {
          handlers.onMessage?.(payload as unknown as T.ChatMessageDto)
        } else if (frame.event === 'done' && runId && isRecord(payload.message) && payload.message.conversationId === conversationId && typeof payload.message.id === 'string') {
          handlers.onDone?.(runId, payload.message as unknown as T.ChatMessageDto)
        } else if (frame.event === 'error' && runId && typeof payload.error === 'string') {
          handlers.onError?.(runId, payload.error)
        } else if (frame.event === 'cleared' && runId) {
          handlers.onCleared?.(runId)
        }
      }
      return false
    }, signal)
    return status === 'aborted' ? 'aborted' : 'closed'
  } catch {
    return signal?.aborted ? 'aborted' : 'closed'
  }
}
