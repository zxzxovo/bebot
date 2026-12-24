import { AppShell } from '@/components/layout/AppShell'
import {
  SECTION_RESOURCES,
} from '@/lib/workspaceLoad'
import { ChatPage } from '@/pages/ChatPage'
import { ConnectionsPage } from '@/pages/ConnectionsPage'
import { LoginPage } from '@/pages/LoginPage'
import { MemoryPage } from '@/pages/MemoryPage'
import { SoulPage } from '@/pages/SoulPage'
import { SystemPage } from '@/pages/SystemPage'
import { useAppController } from '@/controllers/appController'
import { createPageProps } from '@/controllers/pageProps'
import type { AppNavigation } from '@/controllers/types'
import type { NavSection } from '@/types/domain'

export function App() {
  const controller = useAppController()
  const { state, workspace, auth, chat, actions } = controller

  const handleSelectSection = (section: NavSection) => {
    state.setActiveSection(section)
    if (SECTION_RESOURCES[section].length === 0) return
    void workspace.workspace.enterSection(section)
  }

  const handleOpenMemoryFromChat = (
    kind: 'person' | 'lore' | 'episode'
  ) => {
    const map: Record<typeof kind, 'people' | 'lore' | 'episodes'> = {
      person: 'people',
      lore: 'lore',
      episode: 'episodes',
    }
    state.setMemoryTab(map[kind])
    handleSelectSection('memory')
  }

  const handleOpenPersonProfile = (personId: string) => {
    state.setPersonFocus((prev) => ({
      id: personId,
      seq: (prev?.seq ?? 0) + 1,
    }))
    state.setMemoryTab('people')
    handleSelectSection('memory')
  }

  const navigation: AppNavigation = {
    onSelectSection: handleSelectSection,
    onOpenMemoryTab: handleOpenMemoryFromChat,
    onOpenPersonProfile: handleOpenPersonProfile,
    onGoConnections: () => handleSelectSection('connections'),
    onOpenConversation: (conversationId) => {
      state.setSelectedConversationId(conversationId)
      handleSelectSection('chat')
    },
  }

  if (!state.authStatus) {
    return (
      <div className="flex h-dvh items-center justify-center bg-background text-xs text-muted-foreground">
        正在连接 BeBot…
      </div>
    )
  }

  if (!state.authStatus.authenticated) {
    return (
      <LoginPage
        needsSetup={state.authStatus.needsSetup}
        onAuthenticated={() =>
          state.setAuthStatus({ authenticated: true, needsSetup: false })
        }
      />
    )
  }

  const pageProps = createPageProps({
    state,
    workspace,
    chat,
    actions,
    navigation,
  })

  return (
    <AppShell
      activeSection={state.activeSection}
      onSelectSection={navigation.onSelectSection}
      onLogout={() => void auth.logout()}
    >
      {state.activeSection === 'chat' && <ChatPage {...pageProps.chat} />}
      {state.activeSection === 'memory' && (
        <MemoryPage {...pageProps.memory} />
      )}
      {state.activeSection === 'soul' && <SoulPage {...pageProps.soul} />}
      {state.activeSection === 'connections' && (
        <ConnectionsPage {...pageProps.connections} />
      )}
      {state.activeSection === 'system' && (
        <SystemPage {...pageProps.system} />
      )}
    </AppShell>
  )
}

export default App
