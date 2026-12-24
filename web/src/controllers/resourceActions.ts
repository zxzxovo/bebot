import { api } from '@/lib/api'
import type { RoleUpdate } from '@/lib/modelRolePolicy'
import { upsertMessage } from '@/lib/messageMerge'
import {
  refreshFailed,
  refreshSucceeded,
  type RefreshOutcome,
} from '@/lib/refreshOutcome'
import { MEMORY_RESOURCES } from '@/lib/workspaceLoad'
import type {
  AddChatAccessEntryRequest,
  BackfillMemoryDigestRequest,
  BackfillMemoryDigestResponse,
  ChangePasswordRequest,
  ChatMessageDto,
  CreateChannelRequest,
  EpisodeDto,
  LinkIdentityRequest,
  MemoryDigestConfigDto,
  TriggerMemoryDigestResponse,
  UpdateChatAccessConfigRequest,
  UpdateChatPolicyRequest,
  UpdateSoulConfigRequest,
  UpsertEpisodeRequest,
  UpsertGroupLoreRequest,
  UpsertPersonRequest,
  UpsertRoutineRequest,
  UpdateToolSettingRequest,
} from '@/types/domain'
import type { UpdateChannelRequest } from '@/types/generated/UpdateChannelRequest'
import type { UpsertProviderRequest } from '@/types/generated/UpsertProviderRequest'
import type {
  AppStateController,
  ResourceActions,
  WorkspaceController,
} from './types'

export function useResourceActions(
  state: AppStateController,
  workspaceController: WorkspaceController
): ResourceActions {
  const {
    setProviders,
    setModelRoles,
    setChannels,
    setPeople,
    setLore,
    setEpisodes,
    setSoul,
    setChatPolicyOverview,
    setMemoryDigestConfig,
    setTools,
    setRoutines,
    setMessagesByConv,
  } = state
  const { workspace, scheduleAfter } = workspaceController

  const handleChangePassword = async (req: ChangePasswordRequest) => {
    await api.changePassword(req)
  }

  const refreshModelRoles = async (): Promise<RefreshOutcome> => {
    const report = await workspace.load(['modelRoles'], { silent: true })
    const failure = report.failures[0]
    if (failure) return refreshFailed(new Error(failure.message))
    return refreshSucceeded(report.applied.modelRoles ?? null)
  }

  const refreshChannels = async (): Promise<RefreshOutcome> => {
    const report = await workspace.load(['channels'], { silent: true })
    const failure = report.failures[0]
    if (failure) return refreshFailed(new Error(failure.message))
    return refreshSucceeded()
  }

  const handleCreateProvider = async (req: UpsertProviderRequest) => {
    const created = await api.createProvider(req)
    workspace.invalidate(['providers'])
    setProviders((prev) =>
      prev.some((p) => p.id === created.id)
        ? prev.map((p) => (p.id === created.id ? created : p))
        : [...prev, created]
    )
    return { value: created, refresh: await refreshModelRoles() }
  }

  const handleUpdateProvider = async (
    id: string,
    req: UpsertProviderRequest
  ) => {
    const updated = await api.updateProvider(id, req)
    workspace.invalidate(['providers'])
    setProviders((prev) => prev.map((p) => (p.id === id ? updated : p)))
    return { refresh: await refreshModelRoles() }
  }

  const handleDeleteProvider = async (id: string) => {
    await api.deleteProvider(id)
    workspace.invalidate(['providers'])
    setProviders((prev) => prev.filter((p) => p.id !== id))
    setModelRoles((prev) =>
      prev.map((role) =>
        role.providerId === id
          ? { ...role, providerId: null, model: null }
          : role
      )
    )
    return { refresh: await refreshModelRoles() }
  }

  const handleTestProvider = async (id: string) => {
    const result = await api.testProvider(id)
    const report = await workspace.load(['providers'], { silent: true })
    const failure = report.failures[0]
    if (failure) {
      return { result, refresh: refreshFailed(new Error(failure.message)) }
    }
    return { result, refresh: refreshSucceeded() }
  }

  const handleUpdateRole = async (request: RoleUpdate) => {
    const roles = await api.updateModelRole(request)
    workspace.invalidate(['modelRoles', 'tools'])
    setModelRoles(roles)
    void workspace.load(['tools'], { silent: true })
  }

  const handleCreateChannel = async (req: CreateChannelRequest) => {
    const created = await api.createChannel(req)
    workspace.invalidate(['channels'])
    setChannels((prev) =>
      prev.some((c) => c.id === created.id)
        ? prev.map((c) => (c.id === created.id ? created : c))
        : [...prev, created]
    )
    scheduleAfter(1500, () => {
      void workspace.load(['channels'], { silent: true })
    })
    return { value: created, refresh: refreshSucceeded() }
  }

  const handleUpdateChannel = async (
    id: string,
    req: UpdateChannelRequest
  ) => {
    const updated = await api.updateChannel(id, req)
    workspace.invalidate(['channels'])
    setChannels((prev) => prev.map((c) => (c.id === id ? updated : c)))
    scheduleAfter(1500, () => {
      void workspace.load(['channels'], { silent: true })
    })
    return { refresh: refreshSucceeded() }
  }

  const handleDeleteChannel = async (id: string) => {
    await api.deleteChannel(id)
    workspace.invalidate(['channels'])
    setChannels((prev) => prev.filter((c) => c.id !== id))
    return { refresh: await refreshChannels() }
  }

  const handleCreatePerson = async (req: UpsertPersonRequest) => {
    const created = await api.createPerson(req)
    workspace.invalidate(['people'])
    setPeople((prev) => [created, ...prev])
    return created
  }

  const handleUpdatePerson = async (id: string, req: UpsertPersonRequest) => {
    const updated = await api.updatePerson(id, req)
    workspace.invalidate(['people'])
    setPeople((prev) => prev.map((p) => (p.id === id ? updated : p)))
    return updated
  }

  const handleDeletePerson = async (id: string) => {
    await api.deletePerson(id)
    workspace.invalidate(['people'])
    setPeople((prev) => prev.filter((p) => p.id !== id))
  }

  const handleMergePeople = async (targetId: string, sourceId: string) => {
    const merged = await api.mergePeople(targetId, { sourcePersonId: sourceId })
    workspace.invalidate(['people'])
    setPeople((prev) =>
      prev
        .filter((person) => person.id !== sourceId)
        .map((person) => (person.id === targetId ? merged : person))
    )
    return merged
  }

  const handleLinkIdentity = async (
    personId: string,
    req: LinkIdentityRequest
  ) => {
    const updated = await api.linkIdentity(personId, req)
    workspace.invalidate(['people'])
    setPeople((prev) => prev.map((p) => (p.id === personId ? updated : p)))
    return updated
  }

  const handleUnlinkIdentity = async (personId: string, identityId: string) => {
    const updated = await api.unlinkIdentity(personId, identityId)
    workspace.invalidate(['people'])
    setPeople((prev) => prev.map((p) => (p.id === personId ? updated : p)))
    return updated
  }

  const handleCreateLore = async (req: UpsertGroupLoreRequest) => {
    const created = await api.createLore(req)
    workspace.invalidate(['lore'])
    setLore((prev) => [created, ...prev])
  }

  const handleUpdateLore = async (id: string, req: UpsertGroupLoreRequest) => {
    const updated = await api.updateLore(id, req)
    workspace.invalidate(['lore'])
    setLore((prev) => prev.map((l) => (l.id === id ? updated : l)))
  }

  const handleDeleteLore = async (id: string) => {
    await api.deleteLore(id)
    workspace.invalidate(['lore'])
    setLore((prev) => prev.filter((l) => l.id !== id))
  }

  const handleCreateEpisode = async (req: UpsertEpisodeRequest) => {
    const created = await api.createEpisode(req)
    workspace.invalidate(['episodes'])
    setEpisodes((prev) => [created, ...prev])
  }

  const handleUpdateEpisode = async (id: string, req: UpsertEpisodeRequest) => {
    const updated = await api.updateEpisode(id, req)
    workspace.invalidate(['episodes'])
    setEpisodes((prev) => prev.map((e) => (e.id === id ? updated : e)))
  }

  const handleDeleteEpisode = async (id: string) => {
    await api.deleteEpisode(id)
    workspace.invalidate(['episodes'])
    setEpisodes((prev) => prev.filter((e) => e.id !== id))
  }

  const handleToggleEpisodeStatus = async (item: EpisodeDto) => {
    const nextStatus =
      item.status === 'open'
        ? 'stale'
        : item.status === 'stale'
          ? 'resolved'
          : 'open'
    const updated = await api.updateEpisode(item.id, {
      title: item.title,
      scopeLabel: item.scopeLabel,
      channel: item.channel,
      conversationId: item.conversationId,
      status: nextStatus,
      summary: item.summary,
    })
    workspace.invalidate(['episodes'])
    setEpisodes((prev) => prev.map((e) => (e.id === item.id ? updated : e)))
  }

  const handleSaveSoul = async (req: UpdateSoulConfigRequest) => {
    const updated = await api.updateSoul(req)
    workspace.invalidate(['soul'])
    setSoul(updated)
    return updated
  }

  const handleUpdateChatAccessConfig = async (
    req: UpdateChatAccessConfigRequest
  ) => {
    const updated = await api.updateChatAccessConfig(req)
    workspace.invalidate(['chatPolicyOverview'])
    setChatPolicyOverview(updated)
    return updated
  }

  const handleAddChatAccessEntry = async (req: AddChatAccessEntryRequest) => {
    const updated = await api.addChatAccessEntry(req)
    workspace.invalidate(['chatPolicyOverview'])
    setChatPolicyOverview(updated)
    return updated
  }

  const handleRemoveChatAccessEntry = async (id: string) => {
    const updated = await api.removeChatAccessEntry(id)
    workspace.invalidate(['chatPolicyOverview'])
    setChatPolicyOverview(updated)
    return updated
  }

  const handleUpdateChatPolicy = async (req: UpdateChatPolicyRequest) => {
    const updated = await api.updateChatPolicy(req)
    workspace.invalidate(['chatPolicyOverview'])
    setChatPolicyOverview((prev) => {
      if (!prev) return prev
      return {
        ...prev,
        policies: prev.policies.map((p) =>
          p.channel === updated.channel &&
          p.externalId.toLowerCase() === updated.externalId.toLowerCase()
            ? { ...p, ...updated }
            : p
        ),
      }
    })
    return updated
  }

  const handleSaveMemoryDigestConfig = async (req: MemoryDigestConfigDto) => {
    const updated = await api.updateMemoryDigestConfig(req)
    workspace.invalidate(['memoryDigestConfig'])
    setMemoryDigestConfig(updated)
    return updated
  }

  const handleTriggerMemoryDigestNow =
    async (): Promise<TriggerMemoryDigestResponse> => {
      const res = await api.triggerMemoryDigestNow()
      if (res.queued > 0) {
        scheduleAfter(3500, () => {
          void workspace.load(MEMORY_RESOURCES, { silent: true })
        })
      }
      return res
    }

  const handleBackfillMemoryDigest = async (
    req: BackfillMemoryDigestRequest
  ): Promise<BackfillMemoryDigestResponse> => {
    const res = await api.backfillMemoryDigest(req)
    if (res.peopleUpdated + res.loreUpdated + res.episodesUpdated > 0) {
      void workspace.load(MEMORY_RESOURCES, { silent: true })
    }
    return res
  }

  const handleToggleTool = async (name: string, enabled: boolean) => {
    const next = await api.updateTool(name, { enabled })
    workspace.invalidate(['tools'])
    setTools(next)
  }

  const handleUpdateToolConfig = async (
    name: string,
    config: NonNullable<UpdateToolSettingRequest['config']>
  ) => {
    const next = await api.updateTool(name, { config })
    workspace.invalidate(['tools'])
    setTools(next)
  }

  const handleCreateRoutine = async (req: UpsertRoutineRequest) => {
    const created = await api.createRoutine(req)
    workspace.invalidate(['routines'])
    setRoutines((prev) => [created, ...prev])
    return created
  }

  const handleUpdateRoutine = async (id: string, req: UpsertRoutineRequest) => {
    const updated = await api.updateRoutine(id, req)
    workspace.invalidate(['routines'])
    setRoutines((prev) => prev.map((r) => (r.id === id ? updated : r)))
    return updated
  }

  const handleToggleRoutine = async (id: string, enabled: boolean) => {
    const updated = await api.toggleRoutine(id, enabled)
    workspace.invalidate(['routines'])
    setRoutines((prev) => prev.map((r) => (r.id === id ? updated : r)))
  }

  const handleDeleteRoutine = async (id: string) => {
    await api.deleteRoutine(id)
    workspace.invalidate(['routines'])
    setRoutines((prev) => prev.filter((r) => r.id !== id))
  }

  const handleRunRoutineNow = async (id: string): Promise<ChatMessageDto> => {
    const msg = await api.runRoutineNow(id)
    setMessagesByConv((prev) => ({
      ...prev,
      [msg.conversationId]: upsertMessage(prev[msg.conversationId] ?? [], msg),
    }))
    await workspace.load(['routines', 'conversations'])
    return msg
  }

  return {
    handleChangePassword,
    handleCreateProvider,
    handleUpdateProvider,
    handleDeleteProvider,
    handleTestProvider,
    handleUpdateRole,
    handleCreateChannel,
    handleUpdateChannel,
    handleDeleteChannel,
    handleCreatePerson,
    handleUpdatePerson,
    handleDeletePerson,
    handleMergePeople,
    handleLinkIdentity,
    handleUnlinkIdentity,
    handleCreateLore,
    handleUpdateLore,
    handleDeleteLore,
    handleCreateEpisode,
    handleUpdateEpisode,
    handleDeleteEpisode,
    handleToggleEpisodeStatus,
    handleSaveSoul,
    handleUpdateChatAccessConfig,
    handleAddChatAccessEntry,
    handleRemoveChatAccessEntry,
    handleUpdateChatPolicy,
    handleSaveMemoryDigestConfig,
    handleTriggerMemoryDigestNow,
    handleBackfillMemoryDigest,
    handleToggleTool,
    handleUpdateToolConfig,
    handleCreateRoutine,
    handleUpdateRoutine,
    handleToggleRoutine,
    handleDeleteRoutine,
    handleRunRoutineNow,
  }
}
