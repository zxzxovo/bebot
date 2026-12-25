import type { Dispatch, SetStateAction } from 'react'
import type { ComposerMention } from '@/components/RichComposer'
import type {
  AddChatAccessEntryRequest,
  AttachmentDto,
  AuthStatusDto,
  BackfillMemoryDigestRequest,
  BackfillMemoryDigestResponse,
  ChangePasswordRequest,
  ChannelDto,
  ChatMessageDto,
  ChatPolicyDto,
  ChatPolicyOverviewDto,
  ConversationDto,
  CreateChannelRequest,
  DeleteConversationsResponse,
  EpisodeDto,
  GroupLoreDto,
  LinkIdentityRequest,
  LiveReplyPhase,
  MemoryDigestConfigDto,
  ModelRoleDto,
  NavSection,
  PersonDto,
  ProviderDto,
  RoutineDto,
  SoulConfigDto,
  StreamToolEvent,
  SystemStatusDto,
  ToolSettingDto,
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
import type { RoleUpdate } from '@/lib/modelRolePolicy'
import type { MemoryFocusRequest } from '@/lib/memoryFocus'
import type { ProviderTestResponse } from '@/types/generated/ProviderTestResponse'
import type { UpdateChannelRequest } from '@/types/generated/UpdateChannelRequest'
import type { UpsertProviderRequest } from '@/types/generated/UpsertProviderRequest'
import type {
  CreateOutcome,
  RefreshOutcome,
  WriteOutcome,
} from '@/lib/refreshOutcome'
import type { SendResult } from '@/lib/sendOutcome'
import type {
  ResourcePatch,
  WorkspaceLoader,
} from '@/lib/workspaceLoad'

export interface ConvStream {
  requestId: string
  text: string
  tools: StreamToolEvent[]
}

export interface LiveReplyState {
  runId: string
  phase: LiveReplyPhase
  text: string
  tools: StreamToolEvent[]
  error?: string
}

export interface ActiveRequest {
  requestId: string
  controller: AbortController
}

interface MutableRef<T> {
  current: T
}

export interface AppStateRefs {
  activeRequestsRef: MutableRef<Map<string, ActiveRequest>>
  latestRequestIdsRef: MutableRef<Map<string, string>>
  requestSeqRef: MutableRef<number>
  pollSeqRef: MutableRef<number>
  deletedConvIdsRef: MutableRef<Set<string>>
  conversationsRef: MutableRef<ConversationDto[]>
  timersRef: MutableRef<Set<number>>
  mountedRef: MutableRef<boolean>
}

export interface AppStateController {
  authStatus: AuthStatusDto | null
  setAuthStatus: Dispatch<SetStateAction<AuthStatusDto | null>>
  activeSection: NavSection
  setActiveSection: Dispatch<SetStateAction<NavSection>>
  memoryTab: 'people' | 'lore' | 'episodes'
  setMemoryTab: Dispatch<SetStateAction<'people' | 'lore' | 'episodes'>>
  personFocus: MemoryFocusRequest | null
  setPersonFocus: Dispatch<SetStateAction<MemoryFocusRequest | null>>
  conversations: ConversationDto[]
  setConversations: Dispatch<SetStateAction<ConversationDto[]>>
  selectedConversationId: string
  setSelectedConversationId: Dispatch<SetStateAction<string>>
  messagesByConv: Record<string, ChatMessageDto[]>
  setMessagesByConv: Dispatch<
    SetStateAction<Record<string, ChatMessageDto[]>>
  >
  streamsByConv: Record<string, ConvStream>
  setStreamsByConv: Dispatch<SetStateAction<Record<string, ConvStream>>>
  providers: ProviderDto[]
  setProviders: Dispatch<SetStateAction<ProviderDto[]>>
  modelRoles: ModelRoleDto[]
  setModelRoles: Dispatch<SetStateAction<ModelRoleDto[]>>
  channels: ChannelDto[]
  setChannels: Dispatch<SetStateAction<ChannelDto[]>>
  people: PersonDto[]
  setPeople: Dispatch<SetStateAction<PersonDto[]>>
  lore: GroupLoreDto[]
  setLore: Dispatch<SetStateAction<GroupLoreDto[]>>
  episodes: EpisodeDto[]
  setEpisodes: Dispatch<SetStateAction<EpisodeDto[]>>
  soul: SoulConfigDto | null
  setSoul: Dispatch<SetStateAction<SoulConfigDto | null>>
  chatPolicyOverview: ChatPolicyOverviewDto | null
  setChatPolicyOverview: Dispatch<
    SetStateAction<ChatPolicyOverviewDto | null>
  >
  memoryDigestConfig: MemoryDigestConfigDto | null
  setMemoryDigestConfig: Dispatch<
    SetStateAction<MemoryDigestConfigDto | null>
  >
  tools: ToolSettingDto[]
  setTools: Dispatch<SetStateAction<ToolSettingDto[]>>
  routines: RoutineDto[]
  setRoutines: Dispatch<SetStateAction<RoutineDto[]>>
  systemStatus: SystemStatusDto | null
  setSystemStatus: Dispatch<SetStateAction<SystemStatusDto | null>>
  refs: AppStateRefs
  applyConversationList: (items: ConversationDto[]) => void
  applyResource: (patch: ResourcePatch) => void
}

export interface WorkspaceController {
  workspace: WorkspaceLoader
  scheduleAfter: (ms: number, task: () => void) => void
  refreshSystemStatus: () => Promise<void>
}

export interface AuthController {
  logout: () => Promise<void>
}

export interface ChatController {
  hasOlderMessages: boolean
  liveReply: LiveReplyState | null
  handleDismissLiveReply: (conversationId: string) => void
  handleLoadOlderMessages: (
    conversationId: string,
    beforeId: string,
    signal: AbortSignal,
    onPrepend: () => void
  ) => Promise<void>
  handleCreateWebConversation: () => Promise<void>
  handleDeleteConversations: (
    ids: string[],
    deleteRelatedMemory: boolean
  ) => Promise<DeleteConversationsResponse>
  handleCancelStream: (conversationId: string) => void
  handleSendMessage: (
    conversationId: string,
    content: string,
    attachments?: AttachmentDto[],
    replyToMessageId?: string | null,
    mentions?: ComposerMention[]
  ) => Promise<SendResult>
}

export interface ResourceActions {
  handleChangePassword: (req: ChangePasswordRequest) => Promise<void>
  handleCreateProvider: (
    req: UpsertProviderRequest
  ) => Promise<CreateOutcome<ProviderDto>>
  handleUpdateProvider: (
    id: string,
    req: UpsertProviderRequest
  ) => Promise<WriteOutcome>
  handleDeleteProvider: (id: string) => Promise<WriteOutcome>
  handleTestProvider: (
    id: string
  ) => Promise<{ result: ProviderTestResponse; refresh: RefreshOutcome }>
  handleUpdateRole: (request: RoleUpdate) => Promise<void>
  handleCreateChannel: (
    req: CreateChannelRequest
  ) => Promise<CreateOutcome<ChannelDto>>
  handleUpdateChannel: (
    id: string,
    req: UpdateChannelRequest
  ) => Promise<WriteOutcome>
  handleDeleteChannel: (id: string) => Promise<WriteOutcome>
  handleCreatePerson: (req: UpsertPersonRequest) => Promise<PersonDto>
  handleUpdatePerson: (
    id: string,
    req: UpsertPersonRequest
  ) => Promise<PersonDto>
  handleDeletePerson: (id: string) => Promise<void>
  handleMergePeople: (targetId: string, sourceId: string) => Promise<PersonDto>
  handleLinkIdentity: (
    personId: string,
    req: LinkIdentityRequest
  ) => Promise<PersonDto>
  handleUnlinkIdentity: (
    personId: string,
    identityId: string
  ) => Promise<PersonDto>
  handleCreateLore: (req: UpsertGroupLoreRequest) => Promise<void>
  handleUpdateLore: (
    id: string,
    req: UpsertGroupLoreRequest
  ) => Promise<void>
  handleDeleteLore: (id: string) => Promise<void>
  handleCreateEpisode: (req: UpsertEpisodeRequest) => Promise<void>
  handleUpdateEpisode: (
    id: string,
    req: UpsertEpisodeRequest
  ) => Promise<void>
  handleDeleteEpisode: (id: string) => Promise<void>
  handleToggleEpisodeStatus: (item: EpisodeDto) => Promise<void>
  handleSaveSoul: (req: UpdateSoulConfigRequest) => Promise<SoulConfigDto>
  handleUpdateChatAccessConfig: (
    req: UpdateChatAccessConfigRequest
  ) => Promise<ChatPolicyOverviewDto>
  handleAddChatAccessEntry: (
    req: AddChatAccessEntryRequest
  ) => Promise<ChatPolicyOverviewDto>
  handleRemoveChatAccessEntry: (id: string) => Promise<ChatPolicyOverviewDto>
  handleUpdateChatPolicy: (
    req: UpdateChatPolicyRequest
  ) => Promise<ChatPolicyDto>
  handleSaveMemoryDigestConfig: (
    req: MemoryDigestConfigDto
  ) => Promise<MemoryDigestConfigDto>
  handleTriggerMemoryDigestNow: () => Promise<TriggerMemoryDigestResponse>
  handleBackfillMemoryDigest: (
    req: BackfillMemoryDigestRequest
  ) => Promise<BackfillMemoryDigestResponse>
  handleToggleTool: (name: string, enabled: boolean) => Promise<void>
  handleUpdateToolConfig: (
    name: string,
    config: NonNullable<UpdateToolSettingRequest['config']>
  ) => Promise<void>
  handleCreateRoutine: (req: UpsertRoutineRequest) => Promise<RoutineDto>
  handleUpdateRoutine: (
    id: string,
    req: UpsertRoutineRequest
  ) => Promise<RoutineDto>
  handleToggleRoutine: (id: string, enabled: boolean) => Promise<void>
  handleDeleteRoutine: (id: string) => Promise<void>
  handleRunRoutineNow: (id: string) => Promise<ChatMessageDto>
}

export interface AppController {
  state: AppStateController
  workspace: WorkspaceController
  auth: AuthController
  chat: ChatController
  actions: ResourceActions
}

export interface AppNavigation {
  onSelectSection: (section: NavSection) => void
  onOpenMemoryTab: (kind: 'person' | 'lore' | 'episode') => void
  onOpenPersonProfile: (personId: string) => void
  onGoConnections: () => void
  onOpenConversation: (conversationId: string) => void
}
