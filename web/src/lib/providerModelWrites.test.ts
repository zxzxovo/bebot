import { describe, expect, test } from 'bun:test'
import { createProviderModelWrites } from './providerModelWrites'
import { createConservativeGpt56SolDefaults } from './modelPresets'
import { refreshFailed, refreshSucceeded } from './refreshOutcome'
import type { ProviderDto } from '@/types/domain'
import type { UpsertProviderRequest } from '@/types/generated/UpsertProviderRequest'

function deferred<T>() {
  let resolve!: (value: T) => void
  let reject!: (error: unknown) => void
  const promise = new Promise<T>((res, rej) => { resolve = res; reject = rej })
  return { promise, resolve, reject }
}
const model = (id: string) => createConservativeGpt56SolDefaults(id, 'manual')
const provider = (id = 'p'): ProviderDto => ({
  id, name: 'fixture', protocol: 'openai_completions', baseUrl: 'https://fixture.invalid',
  apiKeyMasked: 'fixture', status: 'connected', models: ['a', 'b'], modelConfigs: [model('a'), model('b')],
})
const request = (p: ProviderDto): UpsertProviderRequest => ({
  name: p.name, protocol: p.protocol, baseUrl: p.baseUrl, apiKey: null, modelConfigs: p.modelConfigs,
})
const ok = { refresh: refreshSucceeded() }
const flush = async () => { await Promise.resolve(); await Promise.resolve() }

describe('provider model write ownership', () => {
  test('delayed fetch preserves queued edits, rename/removal, category and capability arrays', async () => {
    const gates: ReturnType<typeof deferred<typeof ok>>[] = []
    const writes: UpsertProviderRequest[] = []
    const store = createProviderModelWrites({
      changed() {},
      write: async (_id, req) => { writes.push(req); const gate = deferred<typeof ok>(); gates.push(gate); return gate.promise },
    })
    store.sync([provider()])
    const remote = deferred<ReturnType<typeof model>[]>()
    const snapshot = store.capture('p')
    const fetched = remote.promise.then((models) => store.mergeFetched(snapshot, models))
    const edited = { ...model('a'), enabled: false, toolCall: false, inputModalities: ['text' as const], reasoningEfforts: ['high' as const] }
    const first = store.updateModels('p', [edited, model('b')])
    const second = store.updateModels('p', [edited, { ...model('renamed'), category: 'image', outputModalities: ['image'] }])
    remote.resolve([model('a'), model('b'), model('fresh')])
    await flush()
    expect(store.provider('p')?.modelConfigs).toEqual([edited, { ...model('renamed'), category: 'image', outputModalities: ['image'] }, model('fresh')])
    gates[0]!.resolve(ok)
    await first
    gates[1]!.resolve(ok)
    await second
    gates[2]!.resolve(ok)
    await fetched
    expect(writes.at(-1)?.modelConfigs).toEqual([edited, { ...model('renamed'), category: 'image', outputModalities: ['image'] }, model('fresh')])
  })

  test('successful writes stay authoritative until props catch up, and fetch uses current metadata', async () => {
    const writes: UpsertProviderRequest[] = []
    const p = provider()
    const store = createProviderModelWrites({ changed() {}, write: async (_id, req) => { writes.push(req); return ok } })
    store.sync([p])
    const snapshot = store.capture('p')
    await store.updateModels('p', [{ ...model('a'), enabled: false }])
    // React has not committed the new provider props yet.
    await store.mergeFetched(snapshot, [model('a'), model('b'), model('fresh')])
    expect(writes.at(-1)?.modelConfigs.map((m) => [m.id, m.enabled])).toEqual([['a', false], ['fresh', true]])
    const freshProvider = { ...p, name: 'new saved name', baseUrl: 'https://new.invalid' }
    store.sync([freshProvider])
    expect(store.mergeFetched(snapshot, [model('stale')])).toBeNull()
    await store.mergeFetched(store.capture('p'), [model('new')])
    expect(writes.at(-1)?.name).toBe('new saved name')
    expect(writes.at(-1)?.baseUrl).toBe('https://new.invalid')
  })

  test('full save waits for model saves and invalidates older fetches before they enqueue', async () => {
    const gate = deferred<typeof ok>()
    const writes: UpsertProviderRequest[] = []
    const store = createProviderModelWrites({ changed() {}, write: async (_id, req) => { writes.push(req); if (writes.length === 1) return gate.promise; return ok } })
    store.sync([provider()])
    const card = store.updateModels('p', [model('a')])
    const snapshot = store.capture('p')
    const save = store.save(snapshot, { ...request(provider()), name: 'new', apiKey: 'synthetic key', modelConfigs: [model('a')] })
    expect(store.mergeFetched(snapshot, [model('obsolete')])).toBeNull()
    await flush()
    expect(writes).toHaveLength(1)
    gate.resolve(ok)
    await Promise.all([card, save])
    expect(writes.map((req) => req.name)).toEqual(['fixture', 'new'])
    await store.updateModels('p', [model('latest')])
    expect(writes.at(-1)?.name).toBe('new')
    expect(writes.at(-1)?.apiKey).toBeNull()
  })

  test('an editor opened before a list change cannot overwrite it, and its draft remains caller-owned', async () => {
    const writes: UpsertProviderRequest[] = []
    const store = createProviderModelWrites({ changed() {}, write: async (_id, req) => { writes.push(req); return ok } })
    store.sync([provider()])
    const snapshot = store.capture('p')
    await store.updateModels('p', [model('a')])
    const draft = { ...request(provider()), name: 'unsaved draft' }
    await expect(store.save(snapshot, draft)).rejects.toThrow('草稿已保留')
    expect(writes).toHaveLength(1)
    expect(draft.name).toBe('unsaved draft')
    expect(store.provider('p')?.modelConfigs.map((m) => m.id)).toEqual(['a'])
  })

  test('failed model writes keep the latest draft across refresh and a later retry', async () => {
    let fail = true
    const writes: UpsertProviderRequest[] = []
    const store = createProviderModelWrites({ changed() {}, write: async (_id, req) => {
      writes.push(req)
      if (fail) throw new Error('fixture failure')
      return { refresh: refreshFailed(new Error('roles refresh failed')) }
    } })
    store.sync([provider()])
    const draft = [{ ...model('a'), enabled: false }]
    await expect(store.updateModels('p', draft)).rejects.toThrow('fixture failure')
    store.sync([{ ...provider(), status: 'disconnected' }])
    expect(store.provider('p')?.modelConfigs).toEqual(draft)
    fail = false
    const outcome = await store.mergeFetched(store.capture('p'), [model('fresh')])
    expect(outcome?.refresh.refreshed).toBe(false)
    expect(writes.at(-1)?.modelConfigs).toEqual([...draft, model('fresh')])
  })

  test('delete waits for pending writes and invalidates fetch even if delete fails', async () => {
    const gate = deferred<typeof ok>()
    const events: string[] = []
    const store = createProviderModelWrites({ changed() {}, write: async () => { events.push('write'); return gate.promise } })
    store.sync([provider()])
    const pending = store.updateModels('p', [model('a')])
    const snapshot = store.capture('p')
    const remove = store.remove('p', async () => { events.push('delete'); throw new Error('delete failed') })
    expect(store.mergeFetched(snapshot, [model('obsolete')])).toBeNull()
    await flush()
    expect(events).toEqual(['write'])
    gate.resolve(ok)
    await pending
    await expect(remove).rejects.toThrow('delete failed')
    expect(events).toEqual(['write', 'delete'])
    expect(store.isCurrent(snapshot)).toBe(false)
    expect(store.provider('p')?.modelConfigs.map((m) => m.id)).toEqual(['a'])
  })

  test('unrelated providers remain independent and recreated ids do not inherit old requests', async () => {
    const gate = deferred<typeof ok>()
    const store = createProviderModelWrites({ changed() {}, write: async (id) => id === 'p' ? gate.promise : ok })
    store.sync([provider(), provider('q')])
    const old = store.capture('p')
    const pending = store.updateModels('p', [model('a')])
    await store.updateModels('q', [model('independent')])
    expect(store.provider('q')?.modelConfigs.map((m) => m.id)).toEqual(['independent'])
    store.sync([provider('q')])
    store.sync([provider(), provider('q')])
    expect(store.mergeFetched(old, [model('obsolete')])).toBeNull()
    gate.resolve(ok)
    await pending
  })
})
