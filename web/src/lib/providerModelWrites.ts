import type { ModelConfigDto, ProviderDto, UpsertProviderRequest } from '@/types/domain'
import type { WriteOutcome } from './refreshOutcome'

export class ProviderModelConflictError extends Error {}

interface ProviderState {
  received: ProviderDto; saved: ProviderDto; draft: ModelConfigDto[] | null
  failed: boolean; revision: number; listRevision: number; removed: Map<string, number>
  pending: number; configuring: boolean; deleting: boolean; tail: Promise<unknown>
}
export interface ProviderModelSnapshot {
  readonly providerId: string; readonly revision: number; readonly listRevision: number; readonly owner: object
}

const sameModels = (a: ModelConfigDto[], b: ModelConfigDto[]) => JSON.stringify(a) === JSON.stringify(b)
const credsChanged = (a: ProviderDto, b: ProviderDto) =>
  a.name !== b.name || a.protocol !== b.protocol || a.baseUrl !== b.baseUrl || a.apiKeyMasked !== b.apiKeyMasked

export function createProviderModelWrites(options: {
  write: (id: string, request: UpsertProviderRequest) => Promise<WriteOutcome>
  changed: () => void
}) {
  const states = new Map<string, ProviderState>()
  const models = (s: ProviderState) => s.draft ?? s.saved.modelConfigs
  const requireState = (id: string) => {
    const s = states.get(id)
    if (!s || s.deleting) throw new Error('提供商已不存在或正在移除，请刷新后重试')
    return s
  }
  const applyModels = (s: ProviderState, next: ModelConfigDto[]) => {
    if (!sameModels(models(s), next)) {
      s.listRevision += 1
      const ids = new Set(next.map((m) => m.id))
      for (const m of models(s)) if (!ids.has(m.id)) s.removed.set(m.id, s.listRevision)
    }
    s.draft = next
  }
  const enqueue = <T>(s: ProviderState, task: () => Promise<T>): Promise<T> => {
    s.pending += 1
    const result = s.tail.then(task)
    s.tail = result.catch(() => {})
    return result.finally(() => { s.pending -= 1; options.changed() })
  }
  const capture = (id: string): ProviderModelSnapshot => {
    const s = requireState(id)
    return { providerId: id, revision: s.revision, listRevision: s.listRevision, owner: s }
  }
  const isCurrent = (snap: ProviderModelSnapshot) => {
    const s = states.get(snap.providerId)
    return !!s && s === snap.owner && !s.deleting && s.revision === snap.revision
  }
  const updateModels = (id: string, next: ModelConfigDto[]) => {
    const s = requireState(id)
    if (s.configuring) throw new Error('提供商配置正在保存，请稍后重试')
    applyModels(s, next); s.failed = false
    const version = s.listRevision
    options.changed()
    return enqueue(s, async () => {
      try {
        const p = s.saved
        const outcome = await options.write(id, { name: p.name, protocol: p.protocol, baseUrl: p.baseUrl, apiKey: null, modelConfigs: next })
        s.saved = { ...s.saved, modelConfigs: next, models: next.map((m) => m.id) }
        if (s.listRevision === version) s.failed = false
        return outcome
      } catch (err) {
        if (s.listRevision === version) s.failed = true
        throw err
      }
    })
  }

  return {
    configure(next: typeof options) { options = next },
    sync(providers: ProviderDto[]) {
      const ids = new Set(providers.map((p) => p.id))
      for (const [id, s] of states) if (!ids.has(id)) { s.deleting = true; states.delete(id) }
      for (const p of providers) {
        const s = states.get(p.id)
        if (!s) {
          states.set(p.id, { received: p, saved: p, draft: null, failed: false, revision: 0, listRevision: 0, removed: new Map(), pending: 0, configuring: false, deleting: false, tail: Promise.resolve() })
        } else if (s.received !== p) {
          if (credsChanged(s.received, p)) s.revision += 1
          if (s.pending === 0 && !s.failed) { applyModels(s, p.modelConfigs); s.draft = null }
          s.received = p; s.saved = p
        }
      }
      options.changed()
    },
    provider: (id: string) => { const s = states.get(id); return s && !s.deleting ? { ...s.saved, modelConfigs: models(s) } : undefined },
    capture, isCurrent, updateModels,
    mergeFetched(snap: ProviderModelSnapshot, fetched: ModelConfigDto[]) {
      if (!isCurrent(snap)) return null
      const s = requireState(snap.providerId)
      if (s.configuring) return null
      const merged = new Map(models(s).map((m) => [m.id, m]))
      for (const m of fetched) if (!merged.has(m.id) && (s.removed.get(m.id) ?? -1) <= snap.listRevision) merged.set(m.id, m)
      return updateModels(snap.providerId, Array.from(merged.values()))
    },
    async save(snap: ProviderModelSnapshot, request: UpsertProviderRequest) {
      const s = requireState(snap.providerId)
      if (!isCurrent(snap) || s.listRevision !== snap.listRevision) throw new ProviderModelConflictError('提供商或模型列表已修改，草稿已保留，请重新打开配置后核对再保存')
      if (s.configuring) throw new Error('提供商配置正在保存，请稍后重试')
      s.configuring = true; s.revision += 1; options.changed()
      try {
        return await enqueue(s, async () => {
          const outcome = await options.write(snap.providerId, request)
          applyModels(s, request.modelConfigs)
          s.saved = { ...s.saved, name: request.name, protocol: request.protocol, baseUrl: request.baseUrl, modelConfigs: request.modelConfigs, models: request.modelConfigs.map((m) => m.id) }
          s.failed = false
          return outcome
        })
      } finally { s.configuring = false; options.changed() }
    },
    async remove(id: string, remove: () => Promise<WriteOutcome>) {
      const s = requireState(id)
      if (s.configuring) throw new Error('提供商配置正在保存，请稍后重试')
      s.deleting = true; s.revision += 1; options.changed()
      try { return await enqueue(s, remove) }
      catch (err) { s.deleting = false; options.changed(); throw err }
    },
  }
}
