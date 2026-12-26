import type { Dispatch, SetStateAction } from 'react'
import { api } from '@/lib/api'
import { upsertMessage } from '@/lib/messageMerge'
import type { RoleUpdate } from '@/lib/modelRolePolicy'
import { refreshFailed, refreshSucceeded, type RefreshOutcome } from '@/lib/refreshOutcome'
import { MEMORY_RESOURCES, type ResourceKey } from '@/lib/workspaceLoad'
import type * as T from '@/types/domain'
import type { AppStateController, WorkspaceController } from './types'

const upsertById = <Item extends { id: string }>(prev: Item[], item: Item) =>
  prev.some((x) => x.id === item.id) ? prev.map((x) => (x.id === item.id ? item : x)) : [...prev, item]
const replaceById = <Item extends { id: string }>(prev: Item[], item: Item) =>
  prev.map((x) => (x.id === item.id ? item : x))
const removeById = <Item extends { id: string }>(prev: Item[], id: string) =>
  prev.filter((x) => x.id !== id)

export function useResourceActions(state: AppStateController, workspaceController: WorkspaceController) {
  const { workspace, scheduleAfter } = workspaceController

  const silentRefresh = async <K extends ResourceKey>(key: K): Promise<RefreshOutcome> => {
    const report = await workspace.load([key], { silent: true })
    if (report.failures[0]) return refreshFailed(new Error(report.failures[0].message))
    return key === 'modelRoles' ? refreshSucceeded(report.applied.modelRoles ?? null) : refreshSucceeded()
  }

  const setAfter = <R>(key: ResourceKey, setter: (value: R) => void, call: Promise<R>) =>
    call.then((next) => { workspace.invalidate([key]); setter(next); return next })

  const listCrud = <Item extends { id: string }, Req>(
    key: ResourceKey,
    setter: Dispatch<SetStateAction<Item[]>>,
    fns: { create: (r: Req) => Promise<Item>; update: (id: string, r: Req) => Promise<Item>; del: (id: string) => Promise<unknown> }
  ) => ({
    create: async (r: Req) => { const item = await fns.create(r); workspace.invalidate([key]); setter((p) => [item, ...p]); return item },
    update: async (id: string, r: Req) => { const item = await fns.update(id, r); workspace.invalidate([key]); setter((p) => replaceById(p, item)); return item },
    del: async (id: string) => { await fns.del(id); workspace.invalidate([key]); setter((p) => removeById(p, id)) },
  })

  const people = listCrud('people', state.setPeople, { create: api.createPerson, update: api.updatePerson, del: api.deletePerson })
  const lore = listCrud('lore', state.setLore, { create: api.createLore, update: api.updateLore, del: api.deleteLore })
  const episodes = listCrud('episodes', state.setEpisodes, { create: api.createEpisode, update: api.updateEpisode, del: api.deleteEpisode })
  const routines = listCrud('routines', state.setRoutines, { create: api.createRoutine, update: api.updateRoutine, del: api.deleteRoutine })

  const replacePerson = async (call: Promise<T.PersonDto>) => {
    const updated = await call
    workspace.invalidate(['people'])
    state.setPeople((p) => replaceById(p, updated))
    return updated
  }

  return {
    handleChangePassword: async (req: T.ChangePasswordRequest) => { await api.changePassword(req) },

    handleCreateProvider: async (req: T.UpsertProviderRequest) => {
      const created = await api.createProvider(req)
      workspace.invalidate(['providers'])
      state.setProviders((p) => upsertById(p, created))
      return { value: created, refresh: await silentRefresh('modelRoles') }
    },
    handleUpdateProvider: async (id: string, req: T.UpsertProviderRequest) => {
      const updated = await api.updateProvider(id, req)
      workspace.invalidate(['providers'])
      state.setProviders((p) => replaceById(p, updated))
      return { refresh: await silentRefresh('modelRoles') }
    },
    handleDeleteProvider: async (id: string) => {
      await api.deleteProvider(id)
      workspace.invalidate(['providers'])
      state.setProviders((p) => removeById(p, id))
      state.setModelRoles((p) => p.map((r) => (r.providerId === id ? { ...r, providerId: null, model: null } : r)))
      return { refresh: await silentRefresh('modelRoles') }
    },
    handleTestProvider: async (id: string) => ({
      result: await api.testProvider(id),
      refresh: await silentRefresh('providers'),
    }),
    handleUpdateRole: async (request: RoleUpdate) => {
      const roles = await api.updateModelRole(request)
      workspace.invalidate(['modelRoles', 'tools'])
      state.setModelRoles(roles)
      void workspace.load(['tools'], { silent: true })
    },

    handleCreateChannel: async (req: T.CreateChannelRequest) => {
      const created = await api.createChannel(req)
      workspace.invalidate(['channels'])
      state.setChannels((p) => upsertById(p, created))
      scheduleAfter(1500, () => void workspace.load(['channels'], { silent: true }))
      return { value: created, refresh: refreshSucceeded() }
    },
    handleUpdateChannel: async (id: string, req: T.UpdateChannelRequest) => {
      const updated = await api.updateChannel(id, req)
      workspace.invalidate(['channels'])
      state.setChannels((p) => replaceById(p, updated))
      scheduleAfter(1500, () => void workspace.load(['channels'], { silent: true }))
      return { refresh: refreshSucceeded() }
    },
    handleDeleteChannel: async (id: string) => {
      await api.deleteChannel(id)
      workspace.invalidate(['channels'])
      state.setChannels((p) => removeById(p, id))
      return { refresh: await silentRefresh('channels') }
    },

    handleCreatePerson: people.create,
    handleUpdatePerson: people.update,
    handleDeletePerson: people.del,
    handleMergePeople: async (targetId: string, sourceId: string) => {
      const merged = await api.mergePeople(targetId, { sourcePersonId: sourceId })
      workspace.invalidate(['people'])
      state.setPeople((p) => replaceById(removeById(p, sourceId), merged))
      return merged
    },
    handleLinkIdentity: (personId: string, req: T.LinkIdentityRequest) => replacePerson(api.linkIdentity(personId, req)),
    handleUnlinkIdentity: (personId: string, identityId: string) => replacePerson(api.unlinkIdentity(personId, identityId)),

    handleCreateLore: async (req: T.UpsertGroupLoreRequest) => { await lore.create(req) },
    handleUpdateLore: async (id: string, req: T.UpsertGroupLoreRequest) => { await lore.update(id, req) },
    handleDeleteLore: lore.del,

    handleCreateEpisode: async (req: T.UpsertEpisodeRequest) => { await episodes.create(req) },
    handleUpdateEpisode: async (id: string, req: T.UpsertEpisodeRequest) => { await episodes.update(id, req) },
    handleDeleteEpisode: episodes.del,
    handleToggleEpisodeStatus: async (item: T.EpisodeDto) => {
      const status = item.status === 'open' ? 'stale' : item.status === 'stale' ? 'resolved' : 'open'
      await episodes.update(item.id, {
        title: item.title, scopeLabel: item.scopeLabel, channel: item.channel,
        conversationId: item.conversationId, status, summary: item.summary,
      })
    },

    handleSaveSoul: (req: T.UpdateSoulConfigRequest) => setAfter('soul', state.setSoul, api.updateSoul(req)),
    handleUpdateChatAccessConfig: (req: T.UpdateChatAccessConfigRequest) => setAfter('chatPolicyOverview', state.setChatPolicyOverview, api.updateChatAccessConfig(req)),
    handleAddChatAccessEntry: (req: T.AddChatAccessEntryRequest) => setAfter('chatPolicyOverview', state.setChatPolicyOverview, api.addChatAccessEntry(req)),
    handleRemoveChatAccessEntry: (id: string) => setAfter('chatPolicyOverview', state.setChatPolicyOverview, api.removeChatAccessEntry(id)),
    handleUpdateChatPolicy: async (req: T.UpdateChatPolicyRequest) => {
      const updated = await api.updateChatPolicy(req)
      workspace.invalidate(['chatPolicyOverview'])
      state.setChatPolicyOverview((prev) => !prev ? prev : {
        ...prev,
        policies: prev.policies.map((p) =>
          p.channel === updated.channel && p.externalId.toLowerCase() === updated.externalId.toLowerCase()
            ? { ...p, ...updated } : p
        ),
      })
      return updated
    },
    handleSaveMemoryDigestConfig: (req: T.MemoryDigestConfigDto) => setAfter('memoryDigestConfig', state.setMemoryDigestConfig, api.updateMemoryDigestConfig(req)),
    handleTriggerMemoryDigestNow: async (): Promise<T.TriggerMemoryDigestResponse> => {
      const res = await api.triggerMemoryDigestNow()
      if (res.queued > 0) scheduleAfter(3500, () => void workspace.load(MEMORY_RESOURCES, { silent: true }))
      return res
    },
    handleBackfillMemoryDigest: async (req: T.BackfillMemoryDigestRequest): Promise<T.BackfillMemoryDigestResponse> => {
      const res = await api.backfillMemoryDigest(req)
      if (res.peopleUpdated + res.loreUpdated + res.episodesUpdated > 0) void workspace.load(MEMORY_RESOURCES, { silent: true })
      return res
    },
    handleToggleTool: async (name: string, enabled: boolean) => { await setAfter('tools', state.setTools, api.updateTool(name, { enabled })) },
    handleUpdateToolConfig: async (name: string, config: NonNullable<T.UpdateToolSettingRequest['config']>) => {
      await setAfter('tools', state.setTools, api.updateTool(name, { config }))
    },

    handleCreateRoutine: routines.create,
    handleUpdateRoutine: routines.update,
    handleDeleteRoutine: routines.del,
    handleToggleRoutine: async (id: string, enabled: boolean) => {
      const updated = await api.toggleRoutine(id, enabled)
      workspace.invalidate(['routines'])
      state.setRoutines((p) => replaceById(p, updated))
    },
    handleRunRoutineNow: async (id: string): Promise<T.ChatMessageDto> => {
      const msg = await api.runRoutineNow(id)
      state.setMessagesByConv((p) => ({ ...p, [msg.conversationId]: upsertMessage(p[msg.conversationId] ?? [], msg) }))
      await workspace.load(['routines', 'conversations'])
      return msg
    },
  }
}
