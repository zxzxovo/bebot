import { describe, expect, test } from 'bun:test'
import { ApiError } from './api'
import {
  MEMORY_RESOURCES,
  SECTION_RESOURCES,
  SOUL_RESOURCES,
  WORKSPACE_RESOURCES,
  createWorkspaceLoader,
  failureNotice,
  workspaceReaders,
  type ResourceKey,
  type ResourcePatch,
  type ResourceValues,
  type WorkspaceApi,
  type WorkspaceLoader,
} from './workspaceLoad'
import type { ProviderDto, ToolSettingDto } from '@/types/domain'

/** Response body every fake endpoint returns, so applied values are recognisable. */
const VALUES: ResourceValues = {
  providers: [],
  modelRoles: [],
  channels: [],
  conversations: [],
  people: [],
  lore: [],
  episodes: [],
  soul: {
    botName: 'BeBot',
    persona: '',
    speakingStyle: '',
    boundaries: '',
    quietHoursStart: null,
    quietHoursEnd: null,
    updatedAt: '',
  },
  chatPolicyOverview: {
    accessMode: 'auto',
    manualListMode: 'whitelist',
    whitelist: [],
    blacklist: [],
    policies: [],
  },
  memoryDigestConfig: {
    messageTriggerEnabled: false,
    messageTriggerCount: 0,
    contextEnabled: false,
    contextLimitMode: 'count',
    contextMessageCount: 0,
    contextTokenLimit: 0,
    timerTriggerEnabled: false,
    timerIntervalValue: 0,
    timerIntervalUnit: 'hours',
    timerDailyTime: '',
    timerDedupHours: 0,
    extractPeople: false,
    extractLore: false,
    extractEpisodes: false,
    maxMessagesPerDigest: 0,
  },
  tools: [],
  routines: [],
  systemStatus: {
    version: '0.1.0',
    uptimeLabel: '0s',
    startedAt: '',
    dbSizeLabel: '0 B',
    mediaCount: 0,
    conversationsCount: 0,
    messagesCount: 0,
    peopleCount: 0,
    loreCount: 0,
    episodesCount: 0,
    routinesCount: 0,
    channels: [],
    recentLogs: [],
  },
}

interface FakeEndpoints {
  api: WorkspaceApi
  /** One entry per request, in the order the console made them. */
  calls: ResourceKey[]
  /** Makes that endpoint reject from the next call on. */
  fail: (key: ResourceKey, error: unknown) => void
  clearFailure: (key: ResourceKey) => void
  /** Returns `value` for the next call of that endpoint instead of the default body. */
  queue: <K extends ResourceKey>(key: K, value: ResourceValues[K]) => void
  /** Holds the response of the next call of that endpoint until the returned callback runs. */
  deferNext: (key: ResourceKey) => () => void
}

function createFakeApi(): FakeEndpoints {
  const calls: ResourceKey[] = []
  const failures = new Map<ResourceKey, unknown>()
  const queued = new Map<ResourceKey, unknown[]>()
  const gates = new Map<ResourceKey, Promise<void>>()

  const endpoint = async <K extends ResourceKey>(
    key: K
  ): Promise<ResourceValues[K]> => {
    calls.push(key)
    // The outcome is decided when the request is made, so a test can release the
    // gate after the server would already have answered.
    const failure = failures.get(key)
    const value = (queued.get(key)?.shift() ?? VALUES[key]) as ResourceValues[K]
    const gate = gates.get(key)
    if (gate) {
      gates.delete(key)
      await gate
    }
    if (failure) throw failure
    return value
  }

  return {
    api: {
      listProviders: () => endpoint('providers'),
      listModelRoles: () => endpoint('modelRoles'),
      listChannels: () => endpoint('channels'),
      listConversations: () => endpoint('conversations'),
      listPeople: () => endpoint('people'),
      listLore: () => endpoint('lore'),
      listEpisodes: () => endpoint('episodes'),
      getSoul: () => endpoint('soul'),
      getChatPolicyOverview: () => endpoint('chatPolicyOverview'),
      getMemoryDigestConfig: () => endpoint('memoryDigestConfig'),
      listTools: () => endpoint('tools'),
      listRoutines: () => endpoint('routines'),
      getSystemStatus: () => endpoint('systemStatus'),
    },
    calls,
    fail: (key, error) => {
      failures.set(key, error)
    },
    clearFailure: (key) => {
      failures.delete(key)
    },
    queue: (key, value) => {
      queued.set(key, [...(queued.get(key) ?? []), value])
    },
    deferNext: (key) => {
      let release: () => void = () => {}
      gates.set(
        key,
        new Promise<void>((resolve) => {
          release = resolve
        })
      )
      return release
    },
  }
}

interface Harness {
  loader: WorkspaceLoader
  applied: ResourcePatch[]
  failures: string[]
  /** Moves the loader's clock forward. */
  advance: (ms: number) => void
}

function mount(
  fake: FakeEndpoints,
  options?: { maxAgeMs?: number }
): Harness {
  const applied: ResourcePatch[] = []
  const failures: string[] = []
  let clock = 0
  const loader = createWorkspaceLoader({
    reads: workspaceReaders(fake.api),
    apply: (patch) => applied.push(patch),
    onFailure: (failure) => failures.push(failure.key),
    now: () => clock,
    maxAgeMs: options?.maxAgeMs,
  })
  return { loader, applied, failures, advance: (ms) => (clock += ms) }
}

function appliedKeys(applied: readonly ResourcePatch[]): ResourceKey[] {
  return applied.map((patch) => patch.key)
}

function lastApplied<K extends ResourceKey>(
  applied: readonly ResourcePatch[],
  key: K
): ResourceValues[K] | undefined {
  for (const patch of [...applied].reverse()) {
    if (patch.key === key) return patch.value
  }
  return undefined
}

const tool = (name: string): ToolSettingDto => ({
  name,
  label: name,
  description: '',
  enabled: true,
  available: true,
  hint: null,
  config: [],
})

const provider = (id: string): ProviderDto => ({
  id,
  name: id,
  protocol: 'openai_completions',
  baseUrl: '',
  apiKeyMasked: '',
  status: 'ok',
  models: [],
  modelConfigs: [],
})

describe('console request counts', () => {
  test('authenticated init reads every resource once', async () => {
    const fake = createFakeApi()
    const { loader } = mount(fake)
    const report = await loader.load(WORKSPACE_RESOURCES)
    expect(report.failures).toEqual([])
    expect(fake.calls.length).toBe(12)
  })

  test('entering pages right after init adds no request', async () => {
    const fake = createFakeApi()
    const { loader } = mount(fake)
    await loader.load(WORKSPACE_RESOURCES)
    for (const section of ['memory', 'soul', 'chat', 'connections'] as const) {
      await loader.enterSection(section)
    }
    expect(fake.calls.length).toBe(12)
    // System status is not part of init and is read the first time its page opens.
    await loader.enterSection('system')
    expect(fake.calls).toEqual([...fake.calls.slice(0, 12), 'systemStatus'])
    await loader.enterSection('system')
    expect(fake.calls.length).toBe(13)
  })

  test('a page opened after its data went stale refetches only that page', async () => {
    const fake = createFakeApi()
    const { loader, advance } = mount(fake)
    await loader.load(WORKSPACE_RESOURCES)
    advance(61_000)
    fake.calls.length = 0
    await loader.enterSection('memory')
    expect(fake.calls).toEqual([...MEMORY_RESOURCES])
    fake.calls.length = 0
    await loader.enterSection('soul')
    expect(fake.calls).toEqual([...SOUL_RESOURCES])
  })

  test('reply with tool calls refreshes memory once and routines not at all', async () => {
    const fake = createFakeApi()
    const { loader } = mount(fake)
    await loader.load(WORKSPACE_RESOURCES)

    // A finished reply: the conversation list, tool-written routines marked stale, and
    // one delayed memory read that also covers the digest the backend queued.
    fake.calls.length = 0
    await loader.load(['conversations'])
    loader.invalidate(['routines'])
    await loader.load(MEMORY_RESOURCES)
    expect(fake.calls).toEqual(['conversations', ...MEMORY_RESOURCES])
  })

  test('saves reuse the returned entity and read only the affected list', async () => {
    const fake = createFakeApi()
    const { loader } = mount(fake)
    await loader.load(WORKSPACE_RESOURCES)

    // Provider edit: bindings are reconciled server side, so only model roles are read.
    fake.calls.length = 0
    loader.invalidate(['providers'])
    await loader.load(['modelRoles'])
    expect(fake.calls).toEqual(['modelRoles'])

    // Channel create: the saved channel is applied, one delayed read settles its status.
    fake.calls.length = 0
    loader.invalidate(['channels'])
    await loader.load(['channels'])
    expect(fake.calls).toEqual(['channels'])

    // Deleting conversations cascades into routines and chat policies.
    fake.calls.length = 0
    await loader.load(['routines', 'chatPolicyOverview'])
    expect(fake.calls).toEqual(['routines', 'chatPolicyOverview'])
  })
})

describe('per-resource failure isolation', () => {
  test('a failing endpoint leaves the other resources loaded and usable', async () => {
    const fake = createFakeApi()
    fake.fail('channels', new ApiError(500, '渠道读取失败'))
    const { loader, applied, failures } = mount(fake)

    const report = await loader.load(WORKSPACE_RESOURCES)

    expect(report.failures.map((failure) => failure.key)).toEqual(['channels'])
    expect(failures).toEqual(['channels'])
    expect(appliedKeys(applied).sort()).toEqual(
      WORKSPACE_RESOURCES.filter((key) => key !== 'channels').sort()
    )
    expect(appliedKeys(applied)).not.toContain('channels')
    expect(failureNotice(report.failures)).toBe(
      '加载渠道账号失败：渠道读取失败'
    )
    // The rest of the console still works: chat, memory and soul got their data.
    expect(lastApplied(applied, 'conversations')).toEqual([])
    expect(lastApplied(applied, 'people')).toEqual([])
    expect(lastApplied(applied, 'soul')?.botName).toBe('BeBot')
  })

  test('a failed resource is read again when its page is opened', async () => {
    const fake = createFakeApi()
    fake.fail('people', new ApiError(500, '人物读取失败'))
    const { loader } = mount(fake)
    await loader.load(WORKSPACE_RESOURCES)
    fake.calls.length = 0
    await loader.enterSection('memory')
    expect(fake.calls).toEqual(['people'])
  })

  test('one toast covers several failures', () => {
    expect(
      failureNotice([
        { key: 'people', message: '人物读取失败', unauthorized: false },
        { key: 'soul', message: '人物读取失败', unauthorized: false },
      ])
    ).toBe('2 项数据加载失败（人物档案、人设配置）：人物读取失败')
  })

  test('401 is reported as unauthorized and applies nothing for that resource', async () => {
    const fake = createFakeApi()
    fake.fail('soul', new ApiError(401, '未登录'))
    const { loader, applied } = mount(fake)
    const report = await loader.load(WORKSPACE_RESOURCES)
    expect(report.failures).toHaveLength(1)
    expect(report.failures[0]?.unauthorized).toBe(true)
    expect(appliedKeys(applied)).not.toContain('soul')
    expect(appliedKeys(applied)).toContain('providers')
  })
})

describe('a late response never overwrites newer state', () => {
  test('the read that started last owns the resource', async () => {
    const fake = createFakeApi()
    fake.queue('tools', [tool('old')])
    fake.queue('tools', [tool('new')])
    const release = fake.deferNext('tools')
    const { loader, applied } = mount(fake)

    const slow = loader.load(['tools'])
    const fast = loader.load(['tools'])
    await fast
    release()
    await slow

    expect(appliedKeys(applied)).toEqual(['tools'])
    expect(lastApplied(applied, 'tools')?.map((item) => item.name)).toEqual([
      'new',
    ])
  })

  test('a list read in flight does not undo a save, and is re-read once', async () => {
    const fake = createFakeApi()
    fake.queue('providers', [provider('from-list')])
    fake.queue('providers', [provider('from-list'), provider('saved')])
    const release = fake.deferNext('providers')
    const { loader, applied } = mount(fake)

    const stale = loader.load(['providers'])
    // The save answered while the list read was still open: the answer wins and the
    // list read is dropped, then read again so the list carries every provider.
    loader.invalidate(['providers'])
    release()
    await stale
    await Bun.sleep(0)

    // The list without the saved provider never reached state.
    expect(appliedKeys(applied)).toEqual(['providers'])
    expect(lastApplied(applied, 'providers')?.map((item) => item.id)).toEqual([
      'from-list',
      'saved',
    ])
    expect(fake.calls).toEqual(['providers', 'providers'])
  })

  test('a page entry does not duplicate a read already in flight', async () => {
    const fake = createFakeApi()
    const release = fake.deferNext('people')
    const { loader } = mount(fake)

    const read = loader.load(['people'])
    const entered = loader.enterSection('memory')
    release()
    await read
    await entered

    expect(fake.calls.filter((key) => key === 'people')).toHaveLength(1)
  })

  test('a superseded read reports no failure', async () => {
    const fake = createFakeApi()
    fake.fail('tools', new ApiError(500, '工具读取失败'))
    const release = fake.deferNext('tools')
    const { loader, failures, applied } = mount(fake)

    const slow = loader.load(['tools'])
    fake.clearFailure('tools')
    fake.queue('tools', [tool('fresh')])
    const fresh = loader.load(['tools'])
    release()
    await fresh
    const report = await slow

    expect(report.failures).toEqual([])
    expect(failures).toEqual([])
    expect(lastApplied(applied, 'tools')?.map((item) => item.name)).toEqual([
      'fresh',
    ])
  })
})

describe('section table', () => {
  test('init covers every page resource except the on-demand system status', () => {
    expect([...WORKSPACE_RESOURCES]).toEqual([
      'providers',
      'modelRoles',
      'channels',
      'conversations',
      ...MEMORY_RESOURCES,
      ...SOUL_RESOURCES,
    ])
    expect(SECTION_RESOURCES.system).toEqual(['systemStatus'])
    expect(SECTION_RESOURCES.chat).toEqual([])
    expect(SECTION_RESOURCES.connections).toEqual([])
  })
})
