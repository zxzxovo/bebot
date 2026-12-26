import type * as T from '@/types/domain'
import { ApiError, type api } from './api'
import { errorMessage } from './errors'
import { SessionTokens } from './sessionTokens'

export interface ResourceValues {
  providers: T.ProviderDto[]
  modelRoles: T.ModelRoleDto[]
  channels: T.ChannelDto[]
  conversations: T.ConversationDto[]
  people: T.PersonDto[]
  lore: T.GroupLoreDto[]
  episodes: T.EpisodeDto[]
  soul: T.SoulConfigDto
  chatPolicyOverview: T.ChatPolicyOverviewDto
  memoryDigestConfig: T.MemoryDigestConfigDto
  tools: T.ToolSettingDto[]
  routines: T.RoutineDto[]
  systemStatus: T.SystemStatusDto
}

export type ResourceKey = keyof ResourceValues
export type ResourcePatch = { [K in ResourceKey]: { key: K; value: ResourceValues[K] } }[ResourceKey]
export type ResourceReader = { [K in ResourceKey]: () => Promise<{ key: K; value: ResourceValues[K] }> }

export type WorkspaceApi = Pick<
  typeof api,
  | 'listProviders' | 'listModelRoles' | 'listChannels' | 'listConversations'
  | 'listPeople' | 'listLore' | 'listEpisodes' | 'getSoul'
  | 'getChatPolicyOverview' | 'getMemoryDigestConfig' | 'listTools' | 'listRoutines' | 'getSystemStatus'
>

const API_METHOD: Record<ResourceKey, keyof WorkspaceApi> = {
  providers: 'listProviders', modelRoles: 'listModelRoles', channels: 'listChannels',
  conversations: 'listConversations', people: 'listPeople', lore: 'listLore',
  episodes: 'listEpisodes', soul: 'getSoul', chatPolicyOverview: 'getChatPolicyOverview',
  memoryDigestConfig: 'getMemoryDigestConfig', tools: 'listTools', routines: 'listRoutines',
  systemStatus: 'getSystemStatus',
}

export function workspaceReaders(source: WorkspaceApi): ResourceReader {
  return Object.fromEntries(
    (Object.keys(API_METHOD) as ResourceKey[]).map((key) => [
      key,
      async () => ({ key, value: await source[API_METHOD[key]]() }),
    ])
  ) as ResourceReader
}

export const MEMORY_RESOURCES: readonly ResourceKey[] = ['people', 'lore', 'episodes']
export const SOUL_RESOURCES: readonly ResourceKey[] = ['soul', 'chatPolicyOverview', 'memoryDigestConfig', 'tools', 'routines']
export const SECTION_RESOURCES: Record<T.NavSection, readonly ResourceKey[]> = {
  chat: [], memory: MEMORY_RESOURCES, soul: SOUL_RESOURCES, connections: [], system: ['systemStatus'],
}
export const WORKSPACE_RESOURCES: readonly ResourceKey[] = [
  'providers', 'modelRoles', 'channels', 'conversations', ...MEMORY_RESOURCES, ...SOUL_RESOURCES,
]

export interface ResourceFailure { key: ResourceKey; message: string; unauthorized: boolean }
export interface LoadReport { applied: Partial<ResourceValues>; failures: ResourceFailure[] }
export interface LoadOptions { silent?: boolean }
export interface WorkspaceLoader {
  load(keys: readonly ResourceKey[], options?: LoadOptions): Promise<LoadReport>
  enterSection(section: T.NavSection): Promise<LoadReport>
  invalidate(keys: readonly ResourceKey[]): void
}
export interface WorkspaceLoaderOptions {
  reads: ResourceReader
  apply: (patch: ResourcePatch) => void
  onFailure: (failure: ResourceFailure) => void
  now?: () => number
  maxAgeMs?: number
}

const RESOURCE_LABELS: Record<ResourceKey, string> = {
  providers: '模型提供商', modelRoles: '模型绑定', channels: '渠道账号', conversations: '会话列表',
  people: '人物档案', lore: '群梗', episodes: '话题线索', soul: '人设配置',
  chatPolicyOverview: '聊天策略', memoryDigestConfig: '记忆整理配置',
  tools: '工具开关', routines: '定时任务', systemStatus: '系统状态',
}

export function failureNotice(failures: readonly ResourceFailure[]): string | null {
  const first = failures[0]
  if (!first) return null
  if (failures.length === 1) return `加载${RESOURCE_LABELS[first.key]}失败：${first.message}`
  return `${failures.length} 项数据加载失败（${failures.map((f) => RESOURCE_LABELS[f.key]).join('、')}）：${first.message}`
}

export const SECTION_REFRESH_AGE_MS = 60_000

export function createWorkspaceLoader({ reads, apply, onFailure, now = Date.now, maxAgeMs = SECTION_REFRESH_AGE_MS }: WorkspaceLoaderOptions): WorkspaceLoader {
  const tokens = new SessionTokens()
  const lastLoadedAt = new Map<ResourceKey, number>()
  const pending = new Map<ResourceKey, number>()

  const read = async (key: ResourceKey): Promise<{ kind: 'ok'; patch: ResourcePatch } | { kind: 'failed'; failure: ResourceFailure } | { kind: 'stale' }> => {
    const token = tokens.begin(key)
    pending.set(key, token)
    try {
      const patch = await reads[key]()
      if (!tokens.isCurrent(key, token)) return { kind: 'stale' }
      apply(patch)
      lastLoadedAt.set(key, now())
      return { kind: 'ok', patch }
    } catch (error) {
      if (!tokens.isCurrent(key, token)) return { kind: 'stale' }
      return { kind: 'failed', failure: { key, message: errorMessage(error, '加载失败'), unauthorized: error instanceof ApiError && error.status === 401 } }
    } finally {
      if (pending.get(key) === token) pending.delete(key)
    }
  }

  const load = async (keys: readonly ResourceKey[], options?: LoadOptions): Promise<LoadReport> => {
    const applied: Partial<ResourceValues> = {}
    const failures: ResourceFailure[] = []
    for (const outcome of await Promise.all(keys.map(read))) {
      if (outcome.kind === 'ok') Object.assign(applied, { [outcome.patch.key]: outcome.patch.value })
      else if (outcome.kind === 'failed') { failures.push(outcome.failure); if (!options?.silent) onFailure(outcome.failure) }
    }
    return { applied, failures }
  }

  const enterSection = async (section: T.NavSection): Promise<LoadReport> => {
    const at = now()
    const due = SECTION_RESOURCES[section].filter((key) => {
      const loaded = lastLoadedAt.get(key)
      return (loaded === undefined || at - loaded >= maxAgeMs) && !pending.has(key)
    })
    return due.length ? load(due) : { applied: {}, failures: [] }
  }

  const invalidate = (keys: readonly ResourceKey[]): void => {
    const dropped: ResourceKey[] = []
    for (const key of keys) {
      lastLoadedAt.delete(key)
      tokens.invalidate(key)
      if (pending.has(key)) dropped.push(key)
    }
    if (dropped.length) void load(dropped)
  }

  return { load, enterSection, invalidate }
}
