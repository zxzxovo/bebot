import type { ComponentProps } from 'react'
import type { ChatPage } from '@/pages/ChatPage'
import type { ConnectionsPage } from '@/pages/ConnectionsPage'
import type { MemoryPage } from '@/pages/MemoryPage'
import type { SoulPage } from '@/pages/SoulPage'
import type { SystemPage } from '@/pages/SystemPage'
import type {
  AppNavigation,
  AppStateController,
  ChatController,
  ResourceActions,
} from './types'
import type { WorkspaceController } from './types'

const NO_TOOLS: NonNullable<ComponentProps<typeof ChatPage>['activeTools']> = []
const NO_MESSAGES: NonNullable<ComponentProps<typeof ChatPage>['messages']> = []

export interface AppPageProps {
  chat: ComponentProps<typeof ChatPage>
  memory: ComponentProps<typeof MemoryPage>
  soul: ComponentProps<typeof SoulPage>
  connections: ComponentProps<typeof ConnectionsPage>
  system: ComponentProps<typeof SystemPage>
}

interface PagePropsInput {
  state: AppStateController
  workspace: WorkspaceController
  chat: ChatController
  actions: ResourceActions
  navigation: AppNavigation
}

export function createPageProps({
  state,
  workspace,
  chat,
  actions,
  navigation,
}: PagePropsInput): AppPageProps {
  const chatRole = state.modelRoles.find((role) => role.role === 'chat')
  const hasChatModel = !!(chatRole?.providerId && chatRole?.model)
  const selectedStream = state.streamsByConv[state.selectedConversationId]

  return {
    chat: {
      conversations: state.conversations,
      selectedConversationId: state.selectedConversationId,
      onSelectConversation: state.setSelectedConversationId,
      messages: state.messagesByConv[state.selectedConversationId] ?? NO_MESSAGES,
      hasOlderMessages: chat.hasOlderMessages,
      onLoadOlderMessages: chat.handleLoadOlderMessages,
      streamingText: selectedStream ? selectedStream.text : null,
      activeTools: selectedStream ? selectedStream.tools : NO_TOOLS,
      isStreaming: !!selectedStream,
      liveReply: chat.liveReply,
      onDismissLiveReply: () =>
        chat.handleDismissLiveReply(state.selectedConversationId),
      onCancelStream: () =>
        chat.handleCancelStream(state.selectedConversationId),
      hasChatModel,
      botName: state.soul?.botName || 'BeBot',
      people: state.people,
      onOpenPersonProfile: navigation.onOpenPersonProfile,
      onSendMessage: chat.handleSendMessage,
      onCreateWebConversation: chat.handleCreateWebConversation,
      onDeleteConversations: chat.handleDeleteConversations,
      onOpenMemoryTab: navigation.onOpenMemoryTab,
      onGoConnections: navigation.onGoConnections,
    },
    memory: {
      activeTab: state.memoryTab,
      onTabChange: state.setMemoryTab,
      focusPerson: state.personFocus,
      people: state.people,
      lore: state.lore,
      episodes: state.episodes,
      conversations: state.conversations,
      onCreatePerson: actions.handleCreatePerson,
      onUpdatePerson: actions.handleUpdatePerson,
      onDeletePerson: actions.handleDeletePerson,
      onLinkIdentity: actions.handleLinkIdentity,
      onMergePeople: actions.handleMergePeople,
      onUnlinkIdentity: actions.handleUnlinkIdentity,
      onCreateLore: actions.handleCreateLore,
      onUpdateLore: actions.handleUpdateLore,
      onDeleteLore: actions.handleDeleteLore,
      onCreateEpisode: actions.handleCreateEpisode,
      onUpdateEpisode: actions.handleUpdateEpisode,
      onDeleteEpisode: actions.handleDeleteEpisode,
      onToggleEpisodeStatus: actions.handleToggleEpisodeStatus,
    },
    soul: {
      soul: state.soul,
      chatPolicyOverview: state.chatPolicyOverview,
      memoryDigestConfig: state.memoryDigestConfig,
      tools: state.tools,
      routines: state.routines,
      conversations: state.conversations,
      onSaveSoul: actions.handleSaveSoul,
      onUpdateChatAccessConfig: actions.handleUpdateChatAccessConfig,
      onAddChatAccessEntry: actions.handleAddChatAccessEntry,
      onRemoveChatAccessEntry: actions.handleRemoveChatAccessEntry,
      onUpdateChatPolicy: actions.handleUpdateChatPolicy,
      onSaveMemoryDigestConfig: actions.handleSaveMemoryDigestConfig,
      onTriggerMemoryDigestNow: actions.handleTriggerMemoryDigestNow,
      onBackfillMemoryDigest: actions.handleBackfillMemoryDigest,
      onToggleTool: actions.handleToggleTool,
      onUpdateToolConfig: actions.handleUpdateToolConfig,
      onCreateRoutine: actions.handleCreateRoutine,
      onUpdateRoutine: actions.handleUpdateRoutine,
      onToggleRoutine: actions.handleToggleRoutine,
      onDeleteRoutine: actions.handleDeleteRoutine,
      onRunRoutineNow: actions.handleRunRoutineNow,
      onGoConnections: navigation.onGoConnections,
      onOpenConversation: navigation.onOpenConversation,
    },
    connections: {
      providers: state.providers,
      modelRoles: state.modelRoles,
      channels: state.channels,
      onCreateProvider: actions.handleCreateProvider,
      onUpdateProvider: actions.handleUpdateProvider,
      onDeleteProvider: actions.handleDeleteProvider,
      onTestProvider: actions.handleTestProvider,
      onUpdateRole: actions.handleUpdateRole,
      onCreateChannel: actions.handleCreateChannel,
      onUpdateChannel: actions.handleUpdateChannel,
      onDeleteChannel: actions.handleDeleteChannel,
    },
    system: {
      status: state.systemStatus,
      onRefresh: workspace.refreshSystemStatus,
      onChangePassword: actions.handleChangePassword,
    },
  }
}
