import type { ModelConfigDto, ProviderDto } from '@/types/domain'
import type { UpsertProviderRequest } from '@/types/generated/UpsertProviderRequest'
import type { WriteOutcome } from './refreshOutcome'

export class ProviderModelConflictError extends Error {}

interface ProviderState {
  received: ProviderDto
  saved: ProviderDto
  draft: ModelConfigDto[] | null
  failed: boolean
  revision: number
  listRevision: number
  removed: Map<string, number>
  pending: number
  configuring: boolean
  deleting: boolean
  tail: Promise<unknown>
}

export interface ProviderModelSnapshot {
  readonly providerId: string
  readonly revision: number
  readonly listRevision: number
  readonly owner: object
}

const sameModels = (a: ModelConfigDto[], b: ModelConfigDto[]) =>
  JSON.stringify(a) === JSON.stringify(b)

const credentialsChanged = (a: ProviderDto, b: ProviderDto) =>
  a.name !== b.name || a.protocol !== b.protocol || a.baseUrl !== b.baseUrl || a.apiKeyMasked !== b.apiKeyMasked

/** Owns the latest model intent and serializes every write to a provider. */
export function createProviderModelWrites(options: {
  write: (id: string, request: UpsertProviderRequest) => Promise<WriteOutcome>
  changed: () => void
}) {
  const changed = () => options.changed()
  const write = (id: string, request: UpsertProviderRequest) => options.write(id, request)
  const states = new Map<string, ProviderState>()
  const models = (state: ProviderState) => state.draft ?? state.saved.modelConfigs
  const requireState = (id: string) => {
    const state = states.get(id)
    if (!state || state.deleting) throw new Error('提供商已不存在或正在移除，请刷新后重试')
    return state
  }
  const applyModels = (state: ProviderState, next: ModelConfigDto[]) => {
    if (!sameModels(models(state), next)) {
      state.listRevision += 1
      const ids = new Set(next.map((model) => model.id))
      for (const model of models(state)) {
        if (!ids.has(model.id)) state.removed.set(model.id, state.listRevision)
      }
    }
    state.draft = next
  }
  const enqueue = <T>(state: ProviderState, task: () => Promise<T>): Promise<T> => {
    state.pending += 1
    const result = state.tail.then(task)
    state.tail = result.catch(() => {})
    return result.finally(() => {
      state.pending -= 1
      changed()
    })
  }
  const capture = (id: string): ProviderModelSnapshot => {
    const state = requireState(id)
    return { providerId: id, revision: state.revision, listRevision: state.listRevision, owner: state }
  }
  const isCurrent = (snapshot: ProviderModelSnapshot) => {
    const state = states.get(snapshot.providerId)
    return !!state && state === snapshot.owner && !state.deleting && state.revision === snapshot.revision
  }
  const updateModels = (id: string, next: ModelConfigDto[]) => {
    const state = requireState(id)
    if (state.configuring) throw new Error('提供商配置正在保存，请稍后重试')
    applyModels(state, next)
    state.failed = false
    const version = state.listRevision
    changed()
    return enqueue(state, async () => {
      try {
        // Metadata comes from the latest saved provider, never a fetch/editor snapshot.
        const provider = state.saved
        const outcome = await write(id, {
          name: provider.name,
          protocol: provider.protocol,
          baseUrl: provider.baseUrl,
          apiKey: null,
          modelConfigs: next,
        })
        state.saved = { ...state.saved, modelConfigs: next, models: next.map((model) => model.id) }
        if (state.listRevision === version) state.failed = false
        return outcome
      } catch (error) {
        if (state.listRevision === version) state.failed = true
        throw error
      }
    })
  }

  return {
    configure(next: typeof options) {
      options = next
    },
    sync(providers: ProviderDto[]) {
      const ids = new Set(providers.map((provider) => provider.id))
      for (const [id, state] of states) {
        if (!ids.has(id)) {
          state.deleting = true
          states.delete(id)
        }
      }
      for (const provider of providers) {
        const state = states.get(provider.id)
        if (!state) {
          states.set(provider.id, {
            received: provider, saved: provider, draft: null, failed: false,
            revision: 0, listRevision: 0, removed: new Map(), pending: 0,
            configuring: false, deleting: false, tail: Promise.resolve(),
          })
        } else if (state.received !== provider) {
          if (credentialsChanged(state.received, provider)) state.revision += 1
          if (state.pending === 0 && !state.failed) {
            applyModels(state, provider.modelConfigs)
            state.draft = null
          }
          state.received = provider
          state.saved = provider
        }
      }
      changed()
    },
    provider(id: string): ProviderDto | undefined {
      const state = states.get(id)
      return state && !state.deleting ? { ...state.saved, modelConfigs: models(state) } : undefined
    },
    capture,
    isCurrent,
    updateModels,
    mergeFetched(snapshot: ProviderModelSnapshot, fetched: ModelConfigDto[]) {
      if (!isCurrent(snapshot)) return null
      const state = requireState(snapshot.providerId)
      if (state.configuring) return null
      const merged = new Map(models(state).map((model) => [model.id, model]))
      for (const model of fetched) {
        if (!merged.has(model.id) && (state.removed.get(model.id) ?? -1) <= snapshot.listRevision) {
          merged.set(model.id, model)
        }
      }
      return updateModels(snapshot.providerId, Array.from(merged.values()))
    },
    async save(snapshot: ProviderModelSnapshot, request: UpsertProviderRequest) {
      const state = requireState(snapshot.providerId)
      if (!isCurrent(snapshot) || state.listRevision !== snapshot.listRevision) {
        throw new ProviderModelConflictError('提供商或模型列表已修改，草稿已保留，请重新打开配置后核对再保存')
      }
      if (state.configuring) throw new Error('提供商配置正在保存，请稍后重试')
      state.configuring = true
      state.revision += 1
      changed()
      try {
        return await enqueue(state, async () => {
          const outcome = await write(snapshot.providerId, request)
          applyModels(state, request.modelConfigs)
          state.saved = {
            ...state.saved, name: request.name, protocol: request.protocol,
            baseUrl: request.baseUrl, modelConfigs: request.modelConfigs,
            models: request.modelConfigs.map((model) => model.id),
          }
          state.failed = false
          return outcome
        })
      } finally {
        state.configuring = false
        changed()
      }
    },
    async remove(id: string, remove: () => Promise<WriteOutcome>) {
      const state = requireState(id)
      if (state.configuring) throw new Error('提供商配置正在保存，请稍后重试')
      state.deleting = true
      state.revision += 1
      changed()
      try {
        return await enqueue(state, remove)
      } catch (error) {
        state.deleting = false
        changed()
        throw error
      }
    },
  }
}
