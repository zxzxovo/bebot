import type { ReactNode } from 'react'
import { InfoTip } from '@/components/InfoTip'
import { cn } from '@/lib/utils'

interface PageHeaderProps {
  title: string
  tip?: ReactNode
  actions?: ReactNode
  className?: string
}

export function PageHeader({
  title,
  tip,
  actions,
  className,
}: PageHeaderProps) {
  return (
    <header
      className={cn(
        'shrink-0 border-b border-border bg-background px-6 md:px-8',
        className
      )}
    >
      <div className="mx-auto flex h-14 max-w-5xl items-center justify-between gap-4">
        <div className="flex min-w-0 items-center gap-1.5">
          <h1 className="truncate text-base font-medium tracking-tight text-foreground">
            {title}
          </h1>
          {tip && <InfoTip content={tip} label={`${title}说明`} />}
        </div>
        {actions && (
          <div className="flex shrink-0 items-center gap-2">{actions}</div>
        )}
      </div>
    </header>
  )
}

interface PageSubBarProps {
  children: ReactNode
  className?: string
}

export function PageSubBar({ children, className }: PageSubBarProps) {
  return (
    <div
      className={cn(
        'shrink-0 border-b border-border-subtle bg-background px-6 py-2.5 md:px-8',
        className
      )}
    >
      <div className="mx-auto flex max-w-5xl flex-wrap items-center justify-between gap-3">
        {children}
      </div>
    </div>
  )
}

interface PageShellProps {
  title: string
  tip?: ReactNode
  actions?: ReactNode
  children: ReactNode
  bodyClassName?: string
}

export function PageShell({
  title,
  tip,
  actions,
  children,
  bodyClassName,
}: PageShellProps) {
  return (
    <div className="flex h-full flex-col overflow-hidden bg-background">
      <PageHeader title={title} tip={tip} actions={actions} />
      <div className="min-h-0 flex-1 overflow-y-auto px-6 py-6 md:px-8">
        <div
          className={cn(
            'mx-auto flex max-w-5xl flex-col gap-6 pb-4',
            bodyClassName
          )}
        >
          {children}
        </div>
      </div>
    </div>
  )
}
