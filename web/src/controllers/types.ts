import type { useAppState } from './appState'
import type { useAuthController } from './authController'
import type { useChatController } from './chatController'
import type { useResourceActions } from './resourceActions'
import type { useWorkspaceController } from './workspaceController'
import type { LiveReplyPhase, NavSection, StreamToolEvent } from '@/types/domain'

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

export type AppStateController = ReturnType<typeof useAppState>
export type WorkspaceController = ReturnType<typeof useWorkspaceController>
export type AuthController = ReturnType<typeof useAuthController>
export type ChatController = ReturnType<typeof useChatController>
export type ResourceActions = ReturnType<typeof useResourceActions>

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
