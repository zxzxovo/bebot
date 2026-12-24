import { useState, type ReactNode } from 'react'
import {
  Brain,
  LogOut,
  Menu,
  MessageSquare,
  Moon,
  Plug,
  Sliders,
  Sparkles,
  Sun,
} from '@/components/icons'
import { Button } from '@/components/ui/button'
import { Separator } from '@/components/ui/separator'
import {
  Sheet,
  SheetContent,
  SheetHeader,
  SheetTitle,
  SheetTrigger,
} from '@/components/ui/sheet'
import { useTheme } from '@/lib/themeContext'
import { cn } from '@/lib/utils'
import type { NavSection } from '@/types/domain'

interface NavItem {
  id: NavSection
  label: string
  icon: typeof MessageSquare
}

const NAV_ITEMS: NavItem[] = [
  { id: 'chat', label: '对话', icon: MessageSquare },
  { id: 'memory', label: '记忆与人', icon: Brain },
  { id: 'soul', label: '灵魂与能力', icon: Sparkles },
  { id: 'connections', label: '连接', icon: Plug },
  { id: 'system', label: '系统', icon: Sliders },
]

interface AppShellProps {
  activeSection: NavSection
  onSelectSection: (section: NavSection) => void
  onLogout: () => void
  children: ReactNode
}

function SidebarContent({
  activeSection,
  onSelectSection,
  onLogout,
  onNavigate,
}: Omit<AppShellProps, 'children'> & { onNavigate?: () => void }) {
  const { resolvedTheme, toggleTheme } = useTheme()

  return (
    <div className="flex h-full flex-col bg-sidebar text-sidebar-foreground">
      {/* Brand header */}
      <div className="flex h-14 items-center justify-between px-4">
        <div className="flex items-center gap-2.5">
          <div className="flex size-7 items-center justify-center rounded-md border border-sidebar-border bg-card text-xs font-semibold tracking-tight text-foreground">
            Be
          </div>
          <div className="flex flex-col">
            <span className="text-sm font-medium leading-none tracking-tight text-foreground">
              BeBot
            </span>
            <span className="mt-1 flex items-center gap-1.5 text-[11px] leading-none text-muted-foreground">
              <span className="size-1.5 rounded-full bg-status-ok" />
              运行中
            </span>
          </div>
        </div>
      </div>

      <Separator className="bg-sidebar-border" />

      {/* Fixed 5 top-level navigation items */}
      <nav aria-label="主导航" className="flex flex-1 flex-col gap-0.5 p-2.5">
        {NAV_ITEMS.map((item) => {
          const Icon = item.icon
          const active = activeSection === item.id
          return (
            <button
              key={item.id}
              type="button"
              onClick={() => {
                onSelectSection(item.id)
                onNavigate?.()
              }}
              aria-current={active ? 'page' : undefined}
              className={cn(
                'flex h-9 w-full items-center gap-2.5 rounded-md px-2.5 text-[13px] transition-colors',
                active
                  ? 'bg-sidebar-accent font-medium text-sidebar-accent-foreground'
                  : 'text-muted-foreground hover:bg-sidebar-accent/60 hover:text-sidebar-foreground'
              )}
            >
              <Icon className="size-4 shrink-0" strokeWidth={1.75} />
              <span className="truncate">{item.label}</span>
            </button>
          )
        })}
      </nav>

      {/* Quiet bottom controls */}
      <div className="flex flex-col gap-1 border-t border-sidebar-border p-2.5">
        <button
          type="button"
          onClick={toggleTheme}
          className="flex h-8 w-full items-center justify-between rounded-md px-2.5 text-xs text-muted-foreground transition-colors hover:bg-sidebar-accent/60 hover:text-sidebar-foreground"
        >
          <span className="flex items-center gap-2">
            {resolvedTheme === 'dark' ? (
              <Sun className="size-3.5" />
            ) : (
              <Moon className="size-3.5" />
            )}
            {resolvedTheme === 'dark' ? '切换浅色' : '切换深色'}
          </span>
          <span className="font-mono text-[10px] uppercase text-muted-foreground/70">
            {resolvedTheme}
          </span>
        </button>

        <button
          type="button"
          onClick={onLogout}
          className="flex h-8 w-full items-center gap-2 rounded-md px-2.5 text-xs text-muted-foreground transition-colors hover:bg-sidebar-accent/60 hover:text-sidebar-foreground"
        >
          <LogOut className="size-3.5" />
          退出登录
        </button>
      </div>
    </div>
  )
}

export function AppShell({
  activeSection,
  onSelectSection,
  onLogout,
  children,
}: AppShellProps) {
  const [mobileOpen, setMobileOpen] = useState(false)
  const currentItem = NAV_ITEMS.find((i) => i.id === activeSection)

  return (
    <div className="flex h-dvh w-full overflow-hidden bg-background text-foreground">
      {/* Desktop sidebar */}
      <aside className="hidden w-[216px] shrink-0 border-r border-sidebar-border md:block">
        <SidebarContent
          activeSection={activeSection}
          onSelectSection={onSelectSection}
          onLogout={onLogout}
        />
      </aside>

      {/* Main viewport */}
      <div className="flex min-w-0 flex-1 flex-col overflow-hidden">
        {/* Mobile top bar */}
        <header className="flex h-12 shrink-0 items-center gap-2 border-b border-border bg-sidebar px-3 md:hidden">
          <Sheet open={mobileOpen} onOpenChange={setMobileOpen}>
            <SheetTrigger asChild>
              <Button variant="ghost" size="icon-sm" aria-label="打开导航">
                <Menu />
              </Button>
            </SheetTrigger>
            <SheetContent side="left" className="w-[240px] p-0">
              <SheetHeader className="sr-only">
                <SheetTitle>导航菜单</SheetTitle>
              </SheetHeader>
              <SidebarContent
                activeSection={activeSection}
                onSelectSection={onSelectSection}
                onLogout={onLogout}
                onNavigate={() => setMobileOpen(false)}
              />
            </SheetContent>
          </Sheet>
          <span className="text-sm font-medium text-foreground">
            {currentItem?.label ?? 'BeBot'}
          </span>
        </header>

        <main className="min-h-0 flex-1 overflow-hidden">{children}</main>
      </div>
    </div>
  )
}
