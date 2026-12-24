import { Globe, MessageCircle, Send } from '@/components/icons'
import { Badge } from '@/components/ui/badge'
import { cn } from '@/lib/utils'
import type { ChannelKind } from '@/types/domain'

const CHANNEL_META: Record<
  ChannelKind,
  { label: string; icon: typeof Globe }
> = {
  web: { label: 'Web', icon: Globe },
  telegram: { label: 'Telegram', icon: Send },
  qq: { label: 'QQ', icon: MessageCircle },
}

export function ChannelTag({
  channel,
  className,
}: {
  channel: ChannelKind
  className?: string
}) {
  const { label, icon: Icon } = CHANNEL_META[channel]
  return (
    <Badge
      variant="outline"
      className={cn(
        'gap-1 rounded-md border-border-subtle bg-background/60 px-1.5 py-0 text-[11px] font-normal text-muted-foreground',
        className
      )}
    >
      <Icon className="size-3 shrink-0" />
      {label}
    </Badge>
  )
}
