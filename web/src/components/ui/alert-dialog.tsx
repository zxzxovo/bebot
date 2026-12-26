import type * as React from "react"
import { cn } from "cn"
import { AlertDialog as P } from "radix-ui"
import { Button } from "@/components/ui/button"

export const AlertDialog = (props: React.ComponentProps<typeof P.Root>) => <P.Root data-slot="alert-dialog" {...props} />

export const AlertDialogContent = ({ className, size = "default", ...props }: React.ComponentProps<typeof P.Content> & { size?: "default" | "sm" }) => (
  <P.Portal data-slot="alert-dialog-portal">
    <P.Overlay data-slot="alert-dialog-overlay" className="fixed inset-0 z-50 bg-black/10 duration-100 supports-backdrop-filter:backdrop-blur-xs data-open:animate-in data-open:fade-in-0 data-closed:animate-out data-closed:fade-out-0" />
    <P.Content
      data-slot="alert-dialog-content"
      data-size={size}
      className={cn(
        "group/alert-dialog-content fixed top-1/2 left-1/2 z-50 grid w-full -translate-x-1/2 -translate-y-1/2 gap-4 rounded-xl bg-popover p-4 text-popover-foreground ring-1 ring-foreground/10 duration-100 outline-none data-[size=default]:max-w-xs data-[size=sm]:max-w-xs data-[size=default]:sm:max-w-sm data-open:animate-in data-open:fade-in-0 data-open:zoom-in-95 data-closed:animate-out data-closed:fade-out-0 data-closed:zoom-out-95",
        className
      )}
      {...props}
    />
  </P.Portal>
)

export const AlertDialogHeader = ({ className, ...props }: React.ComponentProps<"div">) => (
  <div data-slot="alert-dialog-header" className={cn("grid grid-rows-[auto_1fr] place-items-center gap-1.5 text-center has-data-[slot=alert-dialog-media]:grid-rows-[auto_auto_1fr] has-data-[slot=alert-dialog-media]:gap-x-4 sm:group-data-[size=default]/alert-dialog-content:place-items-start sm:group-data-[size=default]/alert-dialog-content:text-left sm:group-data-[size=default]/alert-dialog-content:has-data-[slot=alert-dialog-media]:grid-rows-[auto_1fr]", className)} {...props} />
)

export const AlertDialogFooter = ({ className, ...props }: React.ComponentProps<"div">) => (
  <div data-slot="alert-dialog-footer" className={cn("-mx-4 -mb-4 flex flex-col-reverse gap-2 rounded-b-xl border-t bg-muted/50 p-4 group-data-[size=sm]/alert-dialog-content:grid group-data-[size=sm]/alert-dialog-content:grid-cols-2 sm:flex-row sm:justify-end", className)} {...props} />
)

export const AlertDialogTitle = ({ className, ...props }: React.ComponentProps<typeof P.Title>) => (
  <P.Title data-slot="alert-dialog-title" className={cn("font-heading text-base font-medium sm:group-data-[size=default]/alert-dialog-content:group-has-data-[slot=alert-dialog-media]/alert-dialog-content:col-start-2", className)} {...props} />
)

export const AlertDialogDescription = ({ className, ...props }: React.ComponentProps<typeof P.Description>) => (
  <P.Description data-slot="alert-dialog-description" className={cn("text-sm text-balance text-muted-foreground md:text-pretty *:[a]:underline *:[a]:underline-offset-3 *:[a]:hover:text-foreground", className)} {...props} />
)

type BtnPick = Pick<React.ComponentProps<typeof Button>, "variant" | "size">
export const AlertDialogAction = ({ className, variant = "default", size = "default", ...props }: React.ComponentProps<typeof P.Action> & BtnPick) => (
  <Button variant={variant} size={size} asChild><P.Action data-slot="alert-dialog-action" className={cn(className)} {...props} /></Button>
)

export const AlertDialogCancel = ({ className, variant = "outline", size = "default", ...props }: React.ComponentProps<typeof P.Cancel> & BtnPick) => (
  <Button variant={variant} size={size} asChild><P.Cancel data-slot="alert-dialog-cancel" className={cn(className)} {...props} /></Button>
)
