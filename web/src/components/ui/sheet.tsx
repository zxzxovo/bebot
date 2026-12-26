"use client"
import type * as React from "react"
import { cn } from "cn"
import { Dialog as P } from "radix-ui"
import { X } from "@/components/icons"
import { Button } from "@/components/ui/button"

export const Sheet = (props: React.ComponentProps<typeof P.Root>) => <P.Root data-slot="sheet" {...props} />
export const SheetTrigger = (props: React.ComponentProps<typeof P.Trigger>) => <P.Trigger data-slot="sheet-trigger" {...props} />

export const SheetContent = ({ className, children, side = "right", showCloseButton = true, ...props }: React.ComponentProps<typeof P.Content> & { side?: "top" | "right" | "bottom" | "left"; showCloseButton?: boolean }) => (
  <P.Portal data-slot="sheet-portal">
    <P.Overlay data-slot="sheet-overlay" className="fixed inset-0 z-50 bg-black/10 duration-100 supports-backdrop-filter:backdrop-blur-xs data-open:animate-in data-open:fade-in-0 data-closed:animate-out data-closed:fade-out-0" />
    <P.Content
      data-slot="sheet-content"
      data-side={side}
      className={cn("fixed z-50 flex flex-col gap-4 bg-popover bg-clip-padding text-sm text-popover-foreground shadow-lg transition duration-200 ease-in-out data-[side=bottom]:inset-x-0 data-[side=bottom]:bottom-0 data-[side=bottom]:h-auto data-[side=bottom]:border-t data-[side=left]:inset-y-0 data-[side=left]:left-0 data-[side=left]:h-full data-[side=left]:w-3/4 data-[side=left]:border-r data-[side=right]:inset-y-0 data-[side=right]:right-0 data-[side=right]:h-full data-[side=right]:w-3/4 data-[side=right]:border-l data-[side=top]:inset-x-0 data-[side=top]:top-0 data-[side=top]:h-auto data-[side=top]:border-b data-[side=left]:sm:max-w-sm data-[side=right]:sm:max-w-sm data-open:animate-in data-open:fade-in-0 data-[side=bottom]:data-open:slide-in-from-bottom-10 data-[side=left]:data-open:slide-in-from-left-10 data-[side=right]:data-open:slide-in-from-right-10 data-[side=top]:data-open:slide-in-from-top-10 data-closed:animate-out data-closed:fade-out-0 data-[side=bottom]:data-closed:slide-out-to-bottom-10 data-[side=left]:data-closed:slide-out-to-left-10 data-[side=right]:data-closed:slide-out-to-right-10 data-[side=top]:data-closed:slide-out-to-top-10", className)}
      {...props}
    >
      {children}
      {showCloseButton && (
        <P.Close data-slot="sheet-close" asChild>
          <Button variant="ghost" className="absolute top-3 right-3" size="icon-sm">
            <X /><span className="sr-only">Close</span>
          </Button>
        </P.Close>
      )}
    </P.Content>
  </P.Portal>
)

export const SheetHeader = ({ className, ...props }: React.ComponentProps<"div">) => (
  <div data-slot="sheet-header" className={cn("flex flex-col gap-0.5 p-4", className)} {...props} />
)

export const SheetTitle = ({ className, ...props }: React.ComponentProps<typeof P.Title>) => (
  <P.Title data-slot="sheet-title" className={cn("font-heading text-base font-medium text-foreground", className)} {...props} />
)
