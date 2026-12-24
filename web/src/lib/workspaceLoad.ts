import type {
  ChannelDto,
  ChatPolicyOverviewDto,
  ConversationDto,
  EpisodeDto,
  GroupLoreDto,
  MemoryDigestConfigDto,
  ModelRoleDto,
  NavSection,
  PersonDto,
  ProviderDto,
  RoutineDto,
  SoulConfigDto,
  SystemStatusDto,
  ToolSettingDto,
} from '@/types/domain'
import type { api } from './api'
import { ApiError } from './api'
import { errorMessage } from './errors'
import { SessionTokens } from './sessionTokens'

/**
 * The console's shared read model.
 *
 * Every resource is read on its own: one failing endpoint keeps only its own state
 * empty and never discards the resources that came back. Page entry refetches only
 * what is stale, and the read that started last owns the resource, so a slow earlier
 * answer cannot overwrite a newer one or a value a save just returned.
 */

/** Every read the console keeps in shared state, keyed by the resource it fills. */
export interface ResourceValues {
  providers: ProviderDto[]
  modelRoles: ModelRoleDto[]
  channels: ChannelDto[]
  conversations: ConversationDto[]
  people: PersonDto[]
  lore: GroupLoreDto[]
  episodes: EpisodeDto[]
  soul: SoulConfigDto
  chatPolicyOverview: ChatPolicyOverviewDto
  memoryDigestConfig: MemoryDigestConfigDto
  tools: ToolSettingDto[]
  routines: RoutineDto[]
  systemStatus: SystemStatusDto
}

export type ResourceKey = keyof ResourceValues

/** A resource that came back, ready to be written into that resource's state. */
export type ResourcePatch = {
  [K in ResourceKey]: { key: K; value: ResourceValues[K] }
}[ResourceKey]

export type ResourceReader = {
  [K in ResourceKey]: () => Promise<{ key: K; value: ResourceValues[K] }>
}

export type WorkspaceApi = Pick<
  typeof api,
  | 'listProviders'
  | 'listModelRoles'
  | 'listChannels'
  | 'listConversations'
  | 'listPeople'
  | 'listLore'
  | 'listEpisodes'
  | 'getSoul'
  | 'getChatPolicyOverview'
  | 'getMemoryDigestConfig'
  | 'listTools'
  | 'listRoutines'
  | 'getSystemStatus'
>

/** One console endpoint per resource; each reader also tags its own key. */
export function workspaceReaders(source: WorkspaceApi): ResourceReader {
  return {
    providers: async () => ({
      key: 'providers',
      value: await source.listProviders(),
    }),
    modelRoles: async () => ({
      key: 'modelRoles',
      value: await source.listModelRoles(),
    }),
    channels: async () => ({
      key: 'channels',
      value: await source.listChannels(),
    }),
    conversations: async () => ({
      key: 'conversations',
      value: await source.listConversations(),
    }),
    people: async () => ({ key: 'people', value: await source.listPeople() }),
    lore: async () => ({ key: 'lore', value: await source.listLore() }),
    episodes: async () => ({
      key: 'episodes',
      value: await source.listEpisodes(),
    }),
    soul: async () => ({ key: 'soul', value: await source.getSoul() }),
    chatPolicyOverview: async () => ({
      key: 'chatPolicyOverview',
      value: await source.getChatPolicyOverview(),
    }),
    memoryDigestConfig: async () => ({
      key: 'memoryDigestConfig',
      value: await source.getMemoryDigestConfig(),
    }),
    tools: async () => ({ key: 'tools', value: await source.listTools() }),
    routines: async () => ({
      key: 'routines',
      value: await source.listRoutines(),
    }),
    systemStatus: async () => ({
      key: 'systemStatus',
      value: await source.getSystemStatus(),
    }),
  }
}

/** Data a resource refreshes on entering its page. */
export const MEMORY_RESOURCES: readonly ResourceKey[] = [
  'people',
  'lore',
  'episodes',
]
export const SOUL_RESOURCES: readonly ResourceKey[] = [
  'soul',
  'chatPolicyOverview',
  'memoryDigestConfig',
  'tools',
  'routines',
]

export const SECTION_RESOURCES: Record<NavSection, readonly ResourceKey[]> = {
  chat: [],
  memory: MEMORY_RESOURCES,
  soul: SOUL_RESOURCES,
  connections: [],
  system: ['systemStatus'],
}

/** What the first load after login fills. */
export const WORKSPACE_RESOURCES: readonly ResourceKey[] = [
  'providers',
  'modelRoles',
  'channels',
  'conversations',
  ...MEMORY_RESOURCES,
  ...SOUL_RESOURCES,
]

export interface ResourceFailure {
  key: ResourceKey
  message: string
  /** The session is gone: the caller shows the login screen instead of an error. */
  unauthorized: boolean
}

export interface LoadReport {
  /** Resources this call landed, by key. */
  applied: Partial<ResourceValues>
  failures: ResourceFailure[]
}

export interface LoadOptions {
  /** The caller reports the failure itself, so no toast is raised here. */
  silent?: boolean
}

export interface WorkspaceLoader {
  /** Reads the given resources now. Never throws: failures come back in the report. */
  load(
    keys: readonly ResourceKey[],
    options?: LoadOptions
  ): Promise<LoadReport>
  /** Page entry: reads the resources of that page that are not fresh, unless read in flight. */
  enterSection(section: NavSection): Promise<LoadReport>
  /** A local write changed these resources: drop in-flight reads and forget freshness. */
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
  providers: '模型提供商',
  modelRoles: '模型绑定',
  channels: '渠道账号',
  conversations: '会话列表',
  people: '人物档案',
  lore: '群梗',
  episodes: '话题线索',
  soul: '人设配置',
  chatPolicyOverview: '聊天策略',
  memoryDigestConfig: '记忆整理配置',
  tools: '工具开关',
  routines: '定时任务',
  systemStatus: '系统状态',
}

/** One toast for however many resources failed. */
export function failureNotice(
  failures: readonly ResourceFailure[]
): string | null {
  const first = failures[0]
  if (!first) return null
  if (failures.length === 1) {
    return `加载${RESOURCE_LABELS[first.key]}失败：${first.message}`
  }
  const labels = failures
    .map((failure) => RESOURCE_LABELS[failure.key])
    .join('、')
  return `${failures.length} 项数据加载失败（${labels}）：${first.message}`
}

function toFailure(key: ResourceKey, error: unknown): ResourceFailure {
  return {
    key,
    message: errorMessage(error, '加载失败'),
    unauthorized: error instanceof ApiError && error.status === 401,
  }
}

type ReadOutcome =
  | { kind: 'ok'; patch: ResourcePatch }
  | { kind: 'failed'; failure: ResourceFailure }
  /** A newer read or a local write owns this resource now. */
  | { kind: 'stale' }

/** A page shows fresh enough data until this much time passed since its last read. */
export const SECTION_REFRESH_AGE_MS = 60_000

export function createWorkspaceLoader(
  options: WorkspaceLoaderOptions
): WorkspaceLoader {
  const {
    reads,
    apply,
    onFailure,
    now = Date.now,
    maxAgeMs = SECTION_REFRESH_AGE_MS,
  } = options
  // One token per resource: the request that started last owns the value.
  const tokens = new SessionTokens()
  const lastLoadedAt = new Map<ResourceKey, number>()
  const pending = new Map<ResourceKey, number>()

  const read = async (key: ResourceKey): Promise<ReadOutcome> => {
    const token = tokens.begin(key)
    pending.set(key, token)
    try {
      const patch = await reads[key]()
      if (!tokens.isCurrent(key, token)) return { kind: 'stale' }
      apply(patch)
      lastLoadedAt.set(key, now())
      return { kind: 'ok', patch }
    } catch (error) {
      // A superseded failure is not worth reporting: a newer request is in charge.
      if (!tokens.isCurrent(key, token)) return { kind: 'stale' }
      return { kind: 'failed', failure: toFailure(key, error) }
    } finally {
      if (pending.get(key) === token) pending.delete(key)
    }
  }

  const load = async (
    keys: readonly ResourceKey[],
    loadOptions?: LoadOptions
  ): Promise<LoadReport> => {
    const outcomes = await Promise.all(keys.map((key) => read(key)))
    const applied: Partial<ResourceValues> = {}
    const failures: ResourceFailure[] = []
    for (const outcome of outcomes) {
      if (outcome.kind === 'ok') {
        Object.assign(applied, {
          [outcome.patch.key]: outcome.patch.value,
        })
      } else if (outcome.kind === 'failed') {
        failures.push(outcome.failure)
        if (!loadOptions?.silent) onFailure(outcome.failure)
      }
    }
    return { applied, failures }
  }

  const isFresh = (key: ResourceKey, at: number): boolean => {
    const loadedAt = lastLoadedAt.get(key)
    return loadedAt !== undefined && at - loadedAt < maxAgeMs
  }

  /**
   * Page entry reads a resource only when it is missing, stale, or was not read at
   * all; a read already in flight owns the value and is left to finish.
   */
  const enterSection = async (section: NavSection): Promise<LoadReport> => {
    const at = now()
    const due = SECTION_RESOURCES[section].filter(
      (key) => !isFresh(key, at) && !pending.has(key)
    )
    if (due.length === 0) return { applied: {}, failures: [] }
    return load(due)
  }

  /**
   * A local write landed: the server answer it returned is authoritative until the
   * next read, so any read that started before it is dropped. A dropped read would
   * leave its list incomplete, so that resource is read again right away.
   */
  const invalidate = (keys: readonly ResourceKey[]): void => {
    const dropped: ResourceKey[] = []
    for (const key of keys) {
      lastLoadedAt.delete(key)
      tokens.invalidate(key)
      if (pending.has(key)) dropped.push(key)
    }
    if (dropped.length > 0) void load(dropped)
  }

  return { load, enterSection, invalidate }
}
