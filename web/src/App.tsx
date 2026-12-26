import { Suspense, lazy, useCallback } from 'react'
import { AppShell } from '@/components/layout/AppShell'
import { SECTION_RESOURCES } from '@/lib/workspaceLoad'
import { useAppController } from '@/controllers/appController'
import { createPageProps } from '@/controllers/pageProps'
import type { AppNavigation } from '@/controllers/types'
import type { NavSection } from '@/types/domain'

const ChatPage = lazy(() => import('@/pages/ChatPage').then((m) => ({ default: m.ChatPage })))
const ConnectionsPage = lazy(() =>
  import('@/pages/ConnectionsPage').then((m) => ({ default: m.ConnectionsPage }))
)
const LoginPage = lazy(() => import('@/pages/LoginPage').then((m) => ({ default: m.LoginPage })))
const MemoryPage = lazy(() =>
  import('@/pages/MemoryPage').then((m) => ({ default: m.MemoryPage }))
)
const SoulPage = lazy(() => import('@/pages/SoulPage').then((m) => ({ default: m.SoulPage })))
const SystemPage = lazy(() =>
  import('@/pages/SystemPage').then((m) => ({ default: m.SystemPage }))
)

const PageFallback = (
  <div className="flex h-full min-h-[200px] items-center justify-center text-xs text-muted-foreground">
    加载中…
  </div>
)

export function App() {
  const controller = useAppController()
  const { state, workspace, auth, chat, actions } = controller
  const { setActiveSection, setMemoryTab, setPersonFocus, setSelectedConversationId } = state
  const enterSection = workspace.workspace.enterSection

  const handleSelectSection = useCallback(
    (section: NavSection) => {
      setActiveSection(section)
      if (SECTION_RESOURCES[section].length === 0) return
      void enterSection(section)
    },
    [setActiveSection, enterSection]
  )

  const handleOpenMemoryFromChat = useCallback(
    (kind: 'person' | 'lore' | 'episode') => {
      const map: Record<typeof kind, 'people' | 'lore' | 'episodes'> = {
        person: 'people',
        lore: 'lore',
        episode: 'episodes',
      }
      setMemoryTab(map[kind])
      handleSelectSection('memory')
    },
    [setMemoryTab, handleSelectSection]
  )

  const handleOpenPersonProfile = useCallback(
    (personId: string) => {
      setPersonFocus((prev) => ({
        id: personId,
        seq: (prev?.seq ?? 0) + 1,
      }))
      setMemoryTab('people')
      handleSelectSection('memory')
    },
    [setPersonFocus, setMemoryTab, handleSelectSection]
  )

  const handleGoConnections = useCallback(
    () => handleSelectSection('connections'),
    [handleSelectSection]
  )

  const handleOpenConversation = useCallback(
    (conversationId: string) => {
      setSelectedConversationId(conversationId)
      handleSelectSection('chat')
    },
    [setSelectedConversationId, handleSelectSection]
  )

  const navigation: AppNavigation = {
    onSelectSection: handleSelectSection,
    onOpenMemoryTab: handleOpenMemoryFromChat,
    onOpenPersonProfile: handleOpenPersonProfile,
    onGoConnections: handleGoConnections,
    onOpenConversation: handleOpenConversation,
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
      <Suspense key="login" fallback={PageFallback}>
        <LoginPage
          needsSetup={state.authStatus.needsSetup}
          onAuthenticated={() =>
            state.setAuthStatus({ authenticated: true, needsSetup: false })
          }
        />
      </Suspense>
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
      <Suspense key={state.activeSection} fallback={PageFallback}>
        {state.activeSection === 'chat' && <ChatPage {...pageProps.chat} />}
        {state.activeSection === 'memory' && <MemoryPage {...pageProps.memory} />}
        {state.activeSection === 'soul' && <SoulPage {...pageProps.soul} />}
        {state.activeSection === 'connections' && (
          <ConnectionsPage {...pageProps.connections} />
        )}
        {state.activeSection === 'system' && <SystemPage {...pageProps.system} />}
      </Suspense>
    </AppShell>
  )
}

export default App
