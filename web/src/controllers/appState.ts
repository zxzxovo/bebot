import { useCallback, useRef, useState } from 'react'
import type { ResourcePatch } from '@/lib/workspaceLoad'
import type {
  AppStateController,
  ActiveRequest,
  ConvStream,
} from './types'
import type { MemoryFocusRequest } from '@/lib/memoryFocus'
import type {
  AuthStatusDto,
  ChannelDto,
  ChatMessageDto,
  ChatPolicyOverviewDto,
  ConversationDto,
  EpisodeDto,
  GroupLoreDto,
  MemoryDigestConfigDto,
  ModelRoleDto,
  PersonDto,
  ProviderDto,
  RoutineDto,
  SoulConfigDto,
  SystemStatusDto,
  ToolSettingDto,
} from '@/types/domain'

export function useAppState(): AppStateController {
  const [authStatus, setAuthStatus] = useState<AuthStatusDto | null>(null)
  const [activeSection, setActiveSection] = useState<
    'chat' | 'memory' | 'soul' | 'connections' | 'system'
  >('chat')
  const [memoryTab, setMemoryTab] = useState<'people' | 'lore' | 'episodes'>(
    'people'
  )
  const [personFocus, setPersonFocus] = useState<MemoryFocusRequest | null>(
    null
  )

  const [conversations, setConversations] = useState<ConversationDto[]>([])
  const [selectedConversationId, setSelectedConversationId] = useState('')
  const [messagesByConv, setMessagesByConv] = useState<
    Record<string, ChatMessageDto[]>
  >({})
  const [streamsByConv, setStreamsByConv] = useState<
    Record<string, ConvStream>
  >({})

  const activeRequestsRef = useRef(new Map<string, ActiveRequest>())
  const latestRequestIdsRef = useRef(new Map<string, string>())
  const requestSeqRef = useRef(0)
  const pollSeqRef = useRef(0)
  const deletedConvIdsRef = useRef(new Set<string>())
  const conversationsRef = useRef<ConversationDto[]>([])
  const timersRef = useRef(new Set<number>())
  const mountedRef = useRef(true)

  const [providers, setProviders] = useState<ProviderDto[]>([])
  const [modelRoles, setModelRoles] = useState<ModelRoleDto[]>([])
  const [channels, setChannels] = useState<ChannelDto[]>([])
  const [people, setPeople] = useState<PersonDto[]>([])
  const [lore, setLore] = useState<GroupLoreDto[]>([])
  const [episodes, setEpisodes] = useState<EpisodeDto[]>([])
  const [soul, setSoul] = useState<SoulConfigDto | null>(null)
  const [chatPolicyOverview, setChatPolicyOverview] =
    useState<ChatPolicyOverviewDto | null>(null)
  const [memoryDigestConfig, setMemoryDigestConfig] =
    useState<MemoryDigestConfigDto | null>(null)
  const [tools, setTools] = useState<ToolSettingDto[]>([])
  const [routines, setRoutines] = useState<RoutineDto[]>([])
  const [systemStatus, setSystemStatus] = useState<SystemStatusDto | null>(null)

  const applyConversationList = useCallback((items: ConversationDto[]) => {
    const visible = items.filter((item) => !deletedConvIdsRef.current.has(item.id))
    conversationsRef.current = visible
    setConversations(visible)
    setSelectedConversationId((current) =>
      visible.some((item) => item.id === current) ? current : (visible[0]?.id ?? '')
    )
  }, [])

  const applyResource = useCallback(
    (patch: ResourcePatch) => {
      switch (patch.key) {
        case 'providers':
          setProviders(patch.value)
          break
        case 'modelRoles':
          setModelRoles(patch.value)
          break
        case 'channels':
          setChannels(patch.value)
          break
        case 'conversations':
          applyConversationList(patch.value)
          break
        case 'people':
          setPeople(patch.value)
          break
        case 'lore':
          setLore(patch.value)
          break
        case 'episodes':
          setEpisodes(patch.value)
          break
        case 'soul':
          setSoul(patch.value)
          break
        case 'chatPolicyOverview':
          setChatPolicyOverview(patch.value)
          break
        case 'memoryDigestConfig':
          setMemoryDigestConfig(patch.value)
          break
        case 'tools':
          setTools(patch.value)
          break
        case 'routines':
          setRoutines(patch.value)
          break
        case 'systemStatus':
          setSystemStatus(patch.value)
          break
      }
    },
    [applyConversationList]
  )

  return {
    authStatus,
    setAuthStatus,
    activeSection,
    setActiveSection,
    memoryTab,
    setMemoryTab,
    personFocus,
    setPersonFocus,
    conversations,
    setConversations,
    selectedConversationId,
    setSelectedConversationId,
    messagesByConv,
    setMessagesByConv,
    streamsByConv,
    setStreamsByConv,
    providers,
    setProviders,
    modelRoles,
    setModelRoles,
    channels,
    setChannels,
    people,
    setPeople,
    lore,
    setLore,
    episodes,
    setEpisodes,
    soul,
    setSoul,
    chatPolicyOverview,
    setChatPolicyOverview,
    memoryDigestConfig,
    setMemoryDigestConfig,
    tools,
    setTools,
    routines,
    setRoutines,
    systemStatus,
    setSystemStatus,
    refs: {
      activeRequestsRef,
      latestRequestIdsRef,
      requestSeqRef,
      pollSeqRef,
      deletedConvIdsRef,
      conversationsRef,
      timersRef,
      mountedRef,
    },
    applyConversationList,
    applyResource,
  }
}
