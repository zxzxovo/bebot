"use client"
import type * as React from "react"
import { cn } from "cn"
import { Dialog as P } from "radix-ui"
import { X } from "@/components/icons"
import { Button } from "@/components/ui/button"

export const Dialog = (props: React.ComponentProps<typeof P.Root>) => <P.Root data-slot="dialog" {...props} />

export const DialogContent = ({ className, children, showCloseButton = true, ...props }: React.ComponentProps<typeof P.Content> & { showCloseButton?: boolean }) => (
  <P.Portal data-slot="dialog-portal">
    <P.Overlay data-slot="dialog-overlay" className="fixed inset-0 isolate z-50 bg-black/10 duration-100 supports-backdrop-filter:backdrop-blur-xs data-open:animate-in data-open:fade-in-0 data-closed:animate-out data-closed:fade-out-0" />
    <P.Content
      data-slot="dialog-content"
      className={cn("fixed top-1/2 left-1/2 z-50 grid w-full max-w-[calc(100%-2rem)] -translate-x-1/2 -translate-y-1/2 gap-4 rounded-xl bg-popover p-4 text-sm text-popover-foreground ring-1 ring-foreground/10 duration-100 outline-none sm:max-w-sm data-open:animate-in data-open:fade-in-0 data-open:zoom-in-95 data-closed:animate-out data-closed:fade-out-0 data-closed:zoom-out-95", className)}
      {...props}
    >
      {children}
      {showCloseButton && (
        <P.Close data-slot="dialog-close" asChild>
          <Button variant="ghost" className="absolute top-2 right-2" size="icon-sm">
            <X /><span className="sr-only">Close</span>
          </Button>
        </P.Close>
      )}
    </P.Content>
  </P.Portal>
)

export const DialogHeader = ({ className, ...props }: React.ComponentProps<"div">) => (
  <div data-slot="dialog-header" className={cn("flex flex-col gap-2", className)} {...props} />
)

export const DialogFooter = ({ className, showCloseButton = false, children, ...props }: React.ComponentProps<"div"> & { showCloseButton?: boolean }) => (
  <div data-slot="dialog-footer" className={cn("-mx-4 -mb-4 flex flex-col-reverse gap-2 rounded-b-xl border-t bg-muted/50 p-4 sm:flex-row sm:justify-end", className)} {...props}>
    {children}
    {showCloseButton && <P.Close asChild><Button variant="outline">Close</Button></P.Close>}
  </div>
)

export const DialogTitle = ({ className, ...props }: React.ComponentProps<typeof P.Title>) => (
  <P.Title data-slot="dialog-title" className={cn("font-heading text-base leading-none font-medium", className)} {...props} />
)

export const DialogDescription = ({ className, ...props }: React.ComponentProps<typeof P.Description>) => (
  <P.Description data-slot="dialog-description" className={cn("text-sm text-muted-foreground *:[a]:underline *:[a]:underline-offset-3 *:[a]:hover:text-foreground", className)} {...props} />
)
