import type * as React from "react"
import { cn } from "cn"
import { Avatar as P } from "radix-ui"

export const Avatar = ({ className, size = "default", ...props }: React.ComponentProps<typeof P.Root> & { size?: "default" | "sm" | "lg" }) => (
  <P.Root data-slot="avatar" data-size={size} className={cn("group/avatar relative flex size-8 shrink-0 rounded-full select-none after:absolute after:inset-0 after:rounded-full after:border after:border-border after:mix-blend-darken data-[size=lg]:size-10 data-[size=sm]:size-6 dark:after:mix-blend-lighten", className)} {...props} />
)

export const AvatarFallback = ({ className, ...props }: React.ComponentProps<typeof P.Fallback>) => (
  <P.Fallback data-slot="avatar-fallback" className={cn("flex size-full items-center justify-center rounded-full bg-muted text-sm text-muted-foreground group-data-[size=sm]/avatar:text-xs", className)} {...props} />
)
