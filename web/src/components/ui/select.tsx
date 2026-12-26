"use client"
import type * as React from "react"
import { cn } from "cn"
import { Select as P } from "radix-ui"
import { Check, ChevronDown, ChevronUp } from "@/components/icons"

export const Select = (props: React.ComponentProps<typeof P.Root>) => <P.Root data-slot="select" {...props} />
export const SelectGroup = ({ className, ...props }: React.ComponentProps<typeof P.Group>) => (
  <P.Group data-slot="select-group" className={cn("scroll-my-1 p-1", className)} {...props} />
)
export const SelectValue = (props: React.ComponentProps<typeof P.Value>) => <P.Value data-slot="select-value" {...props} />

export const SelectTrigger = ({ className, size = "default", children, ...props }: React.ComponentProps<typeof P.Trigger> & { size?: "sm" | "default" }) => (
  <P.Trigger
    data-slot="select-trigger"
    data-size={size}
    className={cn("flex w-fit items-center justify-between gap-1.5 rounded-lg border border-input bg-transparent py-2 pr-2 pl-2.5 text-sm whitespace-nowrap transition-colors outline-none select-none focus-visible:border-ring focus-visible:ring-3 focus-visible:ring-ring/50 disabled:cursor-not-allowed disabled:opacity-50 aria-invalid:border-destructive aria-invalid:ring-3 aria-invalid:ring-destructive/20 data-placeholder:text-muted-foreground data-[size=default]:h-8 data-[size=sm]:h-7 data-[size=sm]:rounded-[min(var(--radius-md),10px)] *:data-[slot=select-value]:line-clamp-1 *:data-[slot=select-value]:flex *:data-[slot=select-value]:items-center *:data-[slot=select-value]:gap-1.5 dark:bg-input/30 dark:hover:bg-input/50 dark:aria-invalid:border-destructive/50 dark:aria-invalid:ring-destructive/40 [&_svg]:pointer-events-none [&_svg]:shrink-0 [&_svg:not([class*='size-'])]:size-4", className)}
    {...props}
  >
    {children}
    <P.Icon asChild><ChevronDown className="pointer-events-none size-4 text-muted-foreground" /></P.Icon>
  </P.Trigger>
)

const scrollBtnCls = "z-10 flex cursor-default items-center justify-center bg-popover py-1 [&_svg:not([class*='size-'])]:size-4"

export const SelectContent = ({ className, children, position = "item-aligned", align = "center", ...props }: React.ComponentProps<typeof P.Content>) => (
  <P.Portal>
    <P.Content
      data-slot="select-content"
      data-align-trigger={position === "item-aligned"}
      className={cn("relative z-50 max-h-(--radix-select-content-available-height) min-w-36 origin-(--radix-select-content-transform-origin) overflow-x-hidden overflow-y-auto rounded-lg bg-popover text-popover-foreground shadow-md ring-1 ring-foreground/10 duration-100 data-[align-trigger=true]:animate-none data-[side=bottom]:slide-in-from-top-2 data-[side=left]:slide-in-from-right-2 data-[side=right]:slide-in-from-left-2 data-[side=top]:slide-in-from-bottom-2 data-open:animate-in data-open:fade-in-0 data-open:zoom-in-95 data-closed:animate-out data-closed:fade-out-0 data-closed:zoom-out-95", position === "popper" && "data-[side=bottom]:translate-y-1 data-[side=left]:-translate-x-1 data-[side=right]:translate-x-1 data-[side=top]:-translate-y-1", className)}
      position={position}
      align={align}
      {...props}
    >
      <P.ScrollUpButton data-slot="select-scroll-up-button" className={scrollBtnCls}><ChevronUp /></P.ScrollUpButton>
      <P.Viewport data-position={position} className="data-[position=popper]:h-(--radix-select-trigger-height) data-[position=popper]:w-full data-[position=popper]:min-w-(--radix-select-trigger-width)">
        {children}
      </P.Viewport>
      <P.ScrollDownButton data-slot="select-scroll-down-button" className={scrollBtnCls}><ChevronDown /></P.ScrollDownButton>
    </P.Content>
  </P.Portal>
)

export const SelectItem = ({ className, children, ...props }: React.ComponentProps<typeof P.Item>) => (
  <P.Item
    data-slot="select-item"
    className={cn("relative flex w-full cursor-default items-center gap-1.5 rounded-md py-1 pr-8 pl-1.5 text-sm outline-hidden select-none focus:bg-accent focus:text-accent-foreground not-data-[variant=destructive]:focus:**:text-accent-foreground data-disabled:pointer-events-none data-disabled:opacity-50 [&_svg]:pointer-events-none [&_svg]:shrink-0 [&_svg:not([class*='size-'])]:size-4 *:[span]:last:flex *:[span]:last:items-center *:[span]:last:gap-2", className)}
    {...props}
  >
    <span className="pointer-events-none absolute right-2 flex size-4 items-center justify-center">
      <P.ItemIndicator><Check className="pointer-events-none" /></P.ItemIndicator>
    </span>
    <P.ItemText>{children}</P.ItemText>
  </P.Item>
)
