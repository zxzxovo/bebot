import type { AddChatAccessEntryRequest } from '@/types/generated/AddChatAccessEntryRequest'
import type { AttachmentDto } from '@/types/generated/AttachmentDto'
import type { AuthStatusDto } from '@/types/generated/AuthStatusDto'
import type { BackfillMemoryDigestRequest } from '@/types/generated/BackfillMemoryDigestRequest'
import type { BackfillMemoryDigestResponse } from '@/types/generated/BackfillMemoryDigestResponse'
import type { ChangePasswordRequest } from '@/types/generated/ChangePasswordRequest'
import type { ChannelDto } from '@/types/generated/ChannelDto'
import type { ChatMessageDto } from '@/types/generated/ChatMessageDto'
import type { ChatPolicyDto } from '@/types/generated/ChatPolicyDto'
import type { ChatPolicyOverviewDto } from '@/types/generated/ChatPolicyOverviewDto'
import type { ConversationDetailDto } from '@/types/generated/ConversationDetailDto'
import type { ConversationDto } from '@/types/generated/ConversationDto'
import type { CreateChannelRequest } from '@/types/generated/CreateChannelRequest'
import type { CreateConversationRequest } from '@/types/generated/CreateConversationRequest'
import type { DeleteConversationsRequest } from '@/types/generated/DeleteConversationsRequest'
import type { DeleteConversationsResponse } from '@/types/generated/DeleteConversationsResponse'
import type { EpisodeDto } from '@/types/generated/EpisodeDto'
import type { FetchProviderModelsRequest } from '@/types/generated/FetchProviderModelsRequest'
import type { FetchProviderModelsResponse } from '@/types/generated/FetchProviderModelsResponse'
import type { GroupLoreDto } from '@/types/generated/GroupLoreDto'
import type { LinkIdentityRequest } from '@/types/generated/LinkIdentityRequest'
import type { LiveReplySnapshotDto } from '@/types/generated/LiveReplySnapshotDto'
import type { MergePeopleRequest } from '@/types/generated/MergePeopleRequest'
import type { LoginRequest } from '@/types/generated/LoginRequest'
import type { MatchModelRequest } from '@/types/generated/MatchModelRequest'
import type { MemoryDigestConfigDto } from '@/types/generated/MemoryDigestConfigDto'
import type { CreatePersonMemoryRequest } from '@/types/generated/CreatePersonMemoryRequest'
import type { ModelConfigDto } from '@/types/generated/ModelConfigDto'
import type { ModelRoleDto } from '@/types/generated/ModelRoleDto'
import type { PersonMemoryDto } from '@/types/generated/PersonMemoryDto'
import type { PersonDto } from '@/types/generated/PersonDto'
import type { ProviderDto } from '@/types/generated/ProviderDto'
import type { ProviderTestResponse } from '@/types/generated/ProviderTestResponse'
import type { RestoreCancelRequest } from '@/types/generated/RestoreCancelRequest'
import type { RestoreConfirmRequest } from '@/types/generated/RestoreConfirmRequest'
import type { RestorePreviewDto } from '@/types/generated/RestorePreviewDto'
import type { RestoreStatusDto } from '@/types/generated/RestoreStatusDto'
import type { RoutineDto } from '@/types/generated/RoutineDto'
import type { SendMessageRequest } from '@/types/generated/SendMessageRequest'
import type { SoulConfigDto } from '@/types/generated/SoulConfigDto'
import type { StreamToolEvent } from '@/types/generated/StreamToolEvent'
import type { SystemStatusDto } from '@/types/generated/SystemStatusDto'
import type { ToolSettingDto } from '@/types/generated/ToolSettingDto'
import type { TriggerMemoryDigestResponse } from '@/types/generated/TriggerMemoryDigestResponse'
import type { UpdateApplyResponse } from '@/types/generated/UpdateApplyResponse'
import type { UpdateCheckDto } from '@/types/generated/UpdateCheckDto'
import type { UpdateChannelRequest } from '@/types/generated/UpdateChannelRequest'
import type { UpdateChatAccessConfigRequest } from '@/types/generated/UpdateChatAccessConfigRequest'
import type { UpdateChatPolicyRequest } from '@/types/generated/UpdateChatPolicyRequest'
import type { UpdateModelRoleRequest } from '@/types/generated/UpdateModelRoleRequest'
import type { UpdatePersonMemoryRequest } from '@/types/generated/UpdatePersonMemoryRequest'
import type { UpdateSoulConfigRequest } from '@/types/generated/UpdateSoulConfigRequest'
import type { UpdateToolSettingRequest } from '@/types/generated/UpdateToolSettingRequest'
import type { UploadImageRequest } from '@/types/generated/UploadImageRequest'
import type { UpsertEpisodeRequest } from '@/types/generated/UpsertEpisodeRequest'
import type { UpsertGroupLoreRequest } from '@/types/generated/UpsertGroupLoreRequest'
import type { UpsertPersonRequest } from '@/types/generated/UpsertPersonRequest'
import type { UpsertProviderRequest } from '@/types/generated/UpsertProviderRequest'
import type { UpsertRoutineRequest } from '@/types/generated/UpsertRoutineRequest'
import { classifyStreamEvent, createSseParser, type SseFrame } from '@/lib/sse'
import {
  networkFailureOutcome,
  readFailureOutcome,
  type SendOutcome,
} from '@/lib/sendOutcome'
import { isRecord } from '@/lib/validation'

export const CHAT_PAGE_SIZE = 100

const RESTORE_WRITE_HEADERS = { 'X-BeBot-Restore': '1' }

export class ApiError extends Error {
  status: number

  constructor(status: number, message: string) {
    super(message)
    this.status = status
  }
}

/** Reads the `{ error }` body the backend sends for failed requests. */
async function readErrorMessage(
  resp: Response,
  prefix = '请求失败'
): Promise<string> {
  const fallback = `${prefix} (${resp.status})`
  try {
    const data: unknown = await resp.json()
    if (isRecord(data) && typeof data.error === 'string') {
      const text = data.error.trim()
      if (text) return text
    }
  } catch {
    // non-json error body
  }
  return fallback
}

async function requestJson<T>(path: string, init?: RequestInit): Promise<T> {
  const resp = await fetch(path, {
    ...init,
    credentials: 'same-origin',
    headers: {
      'Content-Type': 'application/json',
      ...(init?.headers ?? {}),
    },
  })

  if (!resp.ok) {
    throw new ApiError(resp.status, await readErrorMessage(resp))
  }

  return (await resp.json()) as T
}

export const api = {
  // Auth
  getAuthStatus: () => requestJson<AuthStatusDto>('/api/auth/me'),
  setupAdmin: (req: LoginRequest) =>
    requestJson<AuthStatusDto>('/api/auth/setup', {
      method: 'POST',
      body: JSON.stringify(req),
    }),
  login: (req: LoginRequest) =>
    requestJson<AuthStatusDto>('/api/auth/login', {
      method: 'POST',
      body: JSON.stringify(req),
    }),
  logout: () =>
    requestJson<AuthStatusDto>('/api/auth/logout', {
      method: 'POST',
    }),

  // Providers & Model Roles
  listProviders: () => requestJson<ProviderDto[]>('/api/providers'),
  createProvider: (req: UpsertProviderRequest) =>
    requestJson<ProviderDto>('/api/providers', {
      method: 'POST',
      body: JSON.stringify(req),
    }),
  updateProvider: (id: string, req: UpsertProviderRequest) =>
    requestJson<ProviderDto>(`/api/providers/${encodeURIComponent(id)}`, {
      method: 'PUT',
      body: JSON.stringify(req),
    }),
  deleteProvider: (id: string) =>
    requestJson<{ ok: boolean }>(`/api/providers/${encodeURIComponent(id)}`, {
      method: 'DELETE',
    }),
  testProvider: (id: string) =>
    requestJson<ProviderTestResponse>(
      `/api/providers/${encodeURIComponent(id)}/test`,
      { method: 'POST' }
    ),
  fetchProviderModels: (req: FetchProviderModelsRequest) =>
    requestJson<FetchProviderModelsResponse>('/api/providers/fetch-models', {
      method: 'POST',
      body: JSON.stringify(req),
    }),
  matchModelMetadata: (req: MatchModelRequest) =>
    requestJson<ModelConfigDto>('/api/providers/match-model', {
      method: 'POST',
      body: JSON.stringify(req),
    }),
  refreshModelsDevPreset: () =>
    requestJson<{ ok: boolean; count: number; message: string }>(
      '/api/providers/refresh-models-dev',
      { method: 'POST' }
    ),
  listModelRoles: () => requestJson<ModelRoleDto[]>('/api/model-roles'),
  updateModelRole: (req: UpdateModelRoleRequest) =>
    requestJson<ModelRoleDto[]>('/api/model-roles', {
      method: 'PUT',
      body: JSON.stringify(req),
    }),

  // Channels (multi-account)
  listChannels: () => requestJson<ChannelDto[]>('/api/channels'),
  createChannel: (req: CreateChannelRequest) =>
    requestJson<ChannelDto>('/api/channels', {
      method: 'POST',
      body: JSON.stringify(req),
    }),
  updateChannel: (id: string, req: UpdateChannelRequest) =>
    requestJson<ChannelDto>(`/api/channels/${encodeURIComponent(id)}`, {
      method: 'PUT',
      body: JSON.stringify(req),
    }),
  deleteChannel: (id: string) =>
    requestJson<{ ok: boolean }>(`/api/channels/${encodeURIComponent(id)}`, {
      method: 'DELETE',
    }),

  // Conversations & Messages
  listConversations: () => requestJson<ConversationDto[]>('/api/conversations'),
  createConversation: (req: CreateConversationRequest = { title: null }) =>
    requestJson<ConversationDto>('/api/conversations', {
      method: 'POST',
      body: JSON.stringify(req),
    }),
  getConversationDetail: (conversationId: string) =>
    requestJson<ConversationDetailDto>(
      `/api/conversations/${encodeURIComponent(conversationId)}/detail`
    ),
  deleteConversations: (req: DeleteConversationsRequest) =>
    requestJson<DeleteConversationsResponse>('/api/conversations/delete', {
      method: 'POST',
      body: JSON.stringify(req),
    }),
  listMessages: (conversationId: string, beforeId?: string, signal?: AbortSignal) => {
    const path = `/api/conversations/${encodeURIComponent(conversationId)}/messages`
    const query = beforeId
      ? new URLSearchParams({ before_id: beforeId, limit: String(CHAT_PAGE_SIZE) })
      : null
    return requestJson<ChatMessageDto[]>(query ? `${path}?${query}` : path, { signal })
  },
  uploadImage: (req: UploadImageRequest) =>
    requestJson<AttachmentDto>('/api/media/upload', {
      method: 'POST',
      body: JSON.stringify(req),
    }),

  // Memory: People
  listPeople: () => requestJson<PersonDto[]>('/api/memory/people'),
  createPerson: (req: UpsertPersonRequest) =>
    requestJson<PersonDto>('/api/memory/people', {
      method: 'POST',
      body: JSON.stringify(req),
    }),
  updatePerson: (id: string, req: UpsertPersonRequest) =>
    requestJson<PersonDto>(`/api/memory/people/${encodeURIComponent(id)}`, {
      method: 'PUT',
      body: JSON.stringify(req),
    }),
  deletePerson: (id: string) =>
    requestJson<{ ok: boolean }>(
      `/api/memory/people/${encodeURIComponent(id)}`,
      { method: 'DELETE' }
    ),
  linkIdentity: (personId: string, req: LinkIdentityRequest) =>
    requestJson<PersonDto>(
      `/api/memory/people/${encodeURIComponent(personId)}/identities`,
      {
        method: 'POST',
        body: JSON.stringify(req),
      }
    ),
  listPersonMemories: (personId: string) =>
    requestJson<PersonMemoryDto[]>(
      `/api/memory/people/${encodeURIComponent(personId)}/memories`
    ),
  createPersonMemory: (personId: string, req: CreatePersonMemoryRequest) =>
    requestJson<PersonMemoryDto>(
      `/api/memory/people/${encodeURIComponent(personId)}/memories`,
      {
        method: 'POST',
        body: JSON.stringify(req),
      }
    ),
  updatePersonMemory: (
    personId: string,
    memoryId: string,
    req: UpdatePersonMemoryRequest
  ) =>
    requestJson<PersonMemoryDto>(
      `/api/memory/people/${encodeURIComponent(personId)}/memories/${encodeURIComponent(memoryId)}`,
      {
        method: 'PUT',
        body: JSON.stringify(req),
      }
    ),
  deletePersonMemory: (personId: string, memoryId: string) =>
    requestJson<{ ok: boolean }>(
      `/api/memory/people/${encodeURIComponent(personId)}/memories/${encodeURIComponent(memoryId)}`,
      { method: 'DELETE' }
    ),
  mergePeople: (targetId: string, req: MergePeopleRequest) =>
    requestJson<PersonDto>(
      `/api/memory/people/${encodeURIComponent(targetId)}/merge`,
      {
        method: 'POST',
        body: JSON.stringify(req),
      }
    ),
  unlinkIdentity: (personId: string, identityId: string) =>
    requestJson<PersonDto>(
      `/api/memory/people/${encodeURIComponent(personId)}/identities/${encodeURIComponent(identityId)}`,
      { method: 'DELETE' }
    ),

  // Memory: Group Lore
  listLore: () => requestJson<GroupLoreDto[]>('/api/memory/lore'),
  createLore: (req: UpsertGroupLoreRequest) =>
    requestJson<GroupLoreDto>('/api/memory/lore', {
      method: 'POST',
      body: JSON.stringify(req),
    }),
  updateLore: (id: string, req: UpsertGroupLoreRequest) =>
    requestJson<GroupLoreDto>(`/api/memory/lore/${encodeURIComponent(id)}`, {
      method: 'PUT',
      body: JSON.stringify(req),
    }),
  deleteLore: (id: string) =>
    requestJson<{ ok: boolean }>(`/api/memory/lore/${encodeURIComponent(id)}`, {
      method: 'DELETE',
    }),

  // Memory: Episodes
  listEpisodes: () => requestJson<EpisodeDto[]>('/api/memory/episodes'),
  createEpisode: (req: UpsertEpisodeRequest) =>
    requestJson<EpisodeDto>('/api/memory/episodes', {
      method: 'POST',
      body: JSON.stringify(req),
    }),
  updateEpisode: (id: string, req: UpsertEpisodeRequest) =>
    requestJson<EpisodeDto>(`/api/memory/episodes/${encodeURIComponent(id)}`, {
      method: 'PUT',
      body: JSON.stringify(req),
    }),
  deleteEpisode: (id: string) =>
    requestJson<{ ok: boolean }>(
      `/api/memory/episodes/${encodeURIComponent(id)}`,
      { method: 'DELETE' }
    ),

  // Soul, Chat Policies, Tools & Routines
  getSoul: () => requestJson<SoulConfigDto>('/api/soul'),
  updateSoul: (req: UpdateSoulConfigRequest) =>
    requestJson<SoulConfigDto>('/api/soul', {
      method: 'PUT',
      body: JSON.stringify(req),
    }),

  getChatPolicyOverview: () =>
    requestJson<ChatPolicyOverviewDto>('/api/chat-policies'),
  updateChatAccessConfig: (req: UpdateChatAccessConfigRequest) =>
    requestJson<ChatPolicyOverviewDto>('/api/chat-policies/access', {
      method: 'PUT',
      body: JSON.stringify(req),
    }),
  addChatAccessEntry: (req: AddChatAccessEntryRequest) =>
    requestJson<ChatPolicyOverviewDto>('/api/chat-policies/access/entries', {
      method: 'POST',
      body: JSON.stringify(req),
    }),
  removeChatAccessEntry: (id: string) =>
    requestJson<ChatPolicyOverviewDto>(
      `/api/chat-policies/access/entries/${encodeURIComponent(id)}`,
      { method: 'DELETE' }
    ),
  updateChatPolicy: (req: UpdateChatPolicyRequest) =>
    requestJson<ChatPolicyDto>('/api/chat-policies/item', {
      method: 'PUT',
      body: JSON.stringify(req),
    }),

  getMemoryDigestConfig: () =>
    requestJson<MemoryDigestConfigDto>('/api/memory-digest'),
  updateMemoryDigestConfig: (req: MemoryDigestConfigDto) =>
    requestJson<MemoryDigestConfigDto>('/api/memory-digest', {
      method: 'PUT',
      body: JSON.stringify(req),
    }),
  triggerMemoryDigestNow: () =>
    requestJson<TriggerMemoryDigestResponse>('/api/memory-digest/run', {
      method: 'POST',
    }),
  backfillMemoryDigest: (req: BackfillMemoryDigestRequest) =>
    requestJson<BackfillMemoryDigestResponse>('/api/memory-digest/backfill', {
      method: 'POST',
      body: JSON.stringify(req),
    }),

  listTools: () => requestJson<ToolSettingDto[]>('/api/tools'),
  updateTool: (name: string, req: UpdateToolSettingRequest) =>
    requestJson<ToolSettingDto[]>(`/api/tools/${encodeURIComponent(name)}`, {
      method: 'PUT',
      body: JSON.stringify(req),
    }),

  listRoutines: () => requestJson<RoutineDto[]>('/api/routines'),
  createRoutine: (req: UpsertRoutineRequest) =>
    requestJson<RoutineDto>('/api/routines', {
      method: 'POST',
      body: JSON.stringify(req),
    }),
  updateRoutine: (id: string, req: UpsertRoutineRequest) =>
    requestJson<RoutineDto>(`/api/routines/${encodeURIComponent(id)}`, {
      method: 'PUT',
      body: JSON.stringify(req),
    }),
  toggleRoutine: (id: string, enabled: boolean) =>
    requestJson<RoutineDto>(`/api/routines/${encodeURIComponent(id)}/toggle`, {
      method: 'POST',
      body: JSON.stringify({ enabled }),
    }),
  deleteRoutine: (id: string) =>
    requestJson<{ ok: boolean }>(`/api/routines/${encodeURIComponent(id)}`, {
      method: 'DELETE',
    }),
  runRoutineNow: (id: string) =>
    requestJson<ChatMessageDto>(`/api/routines/${encodeURIComponent(id)}/run`, {
      method: 'POST',
    }),

  // System
  getSystemStatus: () => requestJson<SystemStatusDto>('/api/system/status'),
  checkSystemUpdate: () =>
    requestJson<UpdateCheckDto>('/api/system/update/check', { cache: 'no-store' }),
  applySystemUpdate: () =>
    requestJson<UpdateApplyResponse>('/api/system/update/apply', {
      method: 'POST',
    }),
  getRestoreStatus: (signal?: AbortSignal) =>
    requestJson<RestoreStatusDto>('/api/system/restore/status', { signal, cache: 'no-store' }),
  previewRestore: (file: File) =>
    requestJson<RestorePreviewDto>('/api/system/restore/preview', {
      method: 'POST',
      headers: { ...RESTORE_WRITE_HEADERS, 'Content-Type': 'application/octet-stream' },
      body: file,
    }),
  confirmRestore: (req: RestoreConfirmRequest) =>
    requestJson<RestoreStatusDto>('/api/system/restore/confirm', {
      method: 'POST',
      headers: RESTORE_WRITE_HEADERS,
      body: JSON.stringify(req),
    }),
  cancelRestore: (req: RestoreCancelRequest) =>
    requestJson<RestoreStatusDto>('/api/system/restore/cancel', {
      method: 'POST',
      headers: RESTORE_WRITE_HEADERS,
      body: JSON.stringify(req),
    }),
  changePassword: (req: ChangePasswordRequest) =>
    requestJson<{ ok: boolean }>('/api/system/password', {
      method: 'POST',
      body: JSON.stringify(req),
    }),
}

export interface StreamHandlers {
  onUserMessage?: (msg: ChatMessageDto) => void
  onToolCall?: (ev: StreamToolEvent) => void
  onDelta?: (text: string) => void
  onDone?: (msg: ChatMessageDto) => void
  onError?: (message: string) => void
}

/**
 * Sends one message and streams the reply, returning what actually happened.
 *
 * Never throws: a network rejection, a broken read, an SSE `error` event, an event
 * stream that ends without a valid `done`, and a user abort each become their own
 * outcome, so no caller can mistake an interrupted stream for a finished reply.
 */
export async function sendMessageStream(
  conversationId: string,
  req: SendMessageRequest,
  handlers: StreamHandlers,
  signal?: AbortSignal
): Promise<SendOutcome> {
  let resp: Response
  try {
    resp = await fetch(
      `/api/conversations/${encodeURIComponent(conversationId)}/messages`,
      {
        method: 'POST',
        credentials: 'same-origin',
        headers: {
          'Content-Type': 'application/json',
          Accept: 'text/event-stream',
        },
        body: JSON.stringify(req),
        signal,
      }
    )
  } catch (error) {
    return networkFailureOutcome(error, signal)
  }

  if (!resp.ok) {
    return { kind: 'rejected', message: await readErrorMessage(resp, '发送失败') }
  }

  const reader = resp.body?.getReader()
  if (!reader) {
    return { kind: 'error', message: '浏览器不支持流式响应读取' }
  }

  const decoder = new TextDecoder('utf-8', { fatal: true })
  const parser = createSseParser()
  let outcome: SendOutcome | null = null

  const fail = (message: string) => {
    outcome = { kind: 'error', message }
    handlers.onError?.(message)
  }

  const dispatch = (frames: SseFrame[]) => {
    for (const frame of frames) {
      if (outcome) break
      const event = classifyStreamEvent(frame)
      if (
        (event.kind === 'user_message' || event.kind === 'done') &&
        event.message.conversationId !== conversationId
      ) {
        fail('收到不属于当前会话的流式消息')
        break
      }
      switch (event.kind) {
        case 'user_message':
          handlers.onUserMessage?.(event.message)
          break
        case 'tool_call':
          handlers.onToolCall?.(event.tool)
          break
        case 'delta':
          handlers.onDelta?.(event.text)
          break
        case 'done':
          outcome = { kind: 'done', message: event.message }
          handlers.onDone?.(event.message)
          break
        case 'error':
          fail(event.message)
          break
        case 'unknown':
          break
        case 'invalid':
          fail(`收到无法解析的流式事件（${event.event}）：${event.reason}`)
          break
      }
    }
  }

  try {
    while (!outcome) {
      const { done, value } = await reader.read()
      if (signal?.aborted) return { kind: 'aborted' }
      if (done) {
        dispatch(parser.push(decoder.decode()))
        dispatch(parser.flush())
        break
      }
      dispatch(parser.push(decoder.decode(value, { stream: true })))
    }
  } catch (error) {
    return outcome ?? readFailureOutcome(error, signal)
  } finally {
    // Cancellation is best effort and cannot change a terminal outcome.
    try {
      void reader.cancel().catch(() => {})
    } catch {
      // The reader may already have been released by the transport.
    }
  }

  return outcome ?? (signal?.aborted ? { kind: 'aborted' } : { kind: 'incomplete' })
}

export interface ConversationLiveHandlers {
  onSnapshot?: (snapshot: LiveReplySnapshotDto) => void
  onDelta?: (runId: string, delta: string) => void
  onTool?: (runId: string, tool: StreamToolEvent) => void
  onMessage?: (message: ChatMessageDto) => void
  onDone?: (runId: string, message: ChatMessageDto) => void
  onError?: (runId: string, error: string) => void
  onCleared?: (runId: string) => void
}

/**
 * Subscribe to real-time inbound messages and live bot thinking/streaming replies
 * for an external platform conversation via `GET /api/conversations/{id}/live`.
 */
export async function subscribeConversationLive(
  conversationId: string,
  handlers: ConversationLiveHandlers,
  signal?: AbortSignal
): Promise<'closed' | 'aborted' | 'unavailable'> {
  let resp: Response
  try {
    resp = await fetch(
      `/api/conversations/${encodeURIComponent(conversationId)}/live`,
      {
        method: 'GET',
        credentials: 'same-origin',
        headers: { Accept: 'text/event-stream' },
        cache: 'no-store',
        signal,
      }
    )
  } catch {
    return signal?.aborted ? 'aborted' : 'unavailable'
  }

  if (signal?.aborted) return 'aborted'
  if (!resp.ok || !resp.body) return 'unavailable'

  const reader = resp.body.getReader()
  const decoder = new TextDecoder('utf-8')
  const parser = createSseParser()

  const dispatch = (frames: SseFrame[]) => {
    for (const frame of frames) {
      let payload: unknown
      try {
        payload = JSON.parse(frame.data)
      } catch {
        continue
      }
      if (!payload || typeof payload !== 'object') continue
      const obj = payload as Record<string, unknown>
      switch (frame.event) {
        case 'snapshot': {
          const snap = payload as LiveReplySnapshotDto
          if (snap.conversationId === conversationId && typeof snap.runId === 'string') {
            handlers.onSnapshot?.(snap)
          }
          break
        }
        case 'delta': {
          if (typeof obj.runId === 'string' && typeof obj.delta === 'string') {
            handlers.onDelta?.(obj.runId, obj.delta)
          }
          break
        }
        case 'tool': {
          if (typeof obj.runId === 'string' && obj.tool && typeof obj.tool === 'object') {
            handlers.onTool?.(obj.runId, obj.tool as StreamToolEvent)
          }
          break
        }
        case 'message': {
          const msg = payload as ChatMessageDto
          if (msg.conversationId === conversationId && typeof msg.id === 'string') {
            handlers.onMessage?.(msg)
          }
          break
        }
        case 'done': {
          const msg = obj.message as ChatMessageDto | undefined
          if (
            typeof obj.runId === 'string' &&
            msg &&
            msg.conversationId === conversationId &&
            typeof msg.id === 'string'
          ) {
            handlers.onDone?.(obj.runId, msg)
          }
          break
        }
        case 'error': {
          if (typeof obj.runId === 'string' && typeof obj.error === 'string') {
            handlers.onError?.(obj.runId, obj.error)
          }
          break
        }
        case 'cleared': {
          if (typeof obj.runId === 'string') {
            handlers.onCleared?.(obj.runId)
          }
          break
        }
      }
    }
  }

  try {
    for (;;) {
      const { done, value } = await reader.read()
      if (signal?.aborted) return 'aborted'
      if (done) {
        dispatch(parser.push(decoder.decode()))
        dispatch(parser.flush())
        return 'closed'
      }
      dispatch(parser.push(decoder.decode(value, { stream: true })))
    }
  } catch {
    return signal?.aborted ? 'aborted' : 'closed'
  } finally {
    try {
      void reader.cancel().catch(() => {})
    } catch {
      // Ignore cleanup errors.
    }
  }
}
