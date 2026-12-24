import { useAppState } from './appState'
import { useAuthController } from './authController'
import { useChatController } from './chatController'
import { useResourceActions } from './resourceActions'
import type { AppController } from './types'
import { useWorkspaceController } from './workspaceController'

export function useAppController(): AppController {
  const state = useAppState()
  const workspace = useWorkspaceController(state)
  const auth = useAuthController(state)
  const chat = useChatController(state, workspace)
  const actions = useResourceActions(state, workspace)

  return { state, workspace, auth, chat, actions }
}
