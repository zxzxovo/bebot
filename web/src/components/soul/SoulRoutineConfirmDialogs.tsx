import { AlertDialog, AlertDialogAction, AlertDialogCancel, AlertDialogContent, AlertDialogDescription, AlertDialogFooter, AlertDialogHeader, AlertDialogTitle } from '@/components/ui/alert-dialog'
import type { RoutineDto } from '@/types/domain'

interface SoulRoutineConfirmDialogsProps {
  trialTarget: RoutineDto | null
  deletingRoutine: RoutineDto | null
  onCancelTrial: () => void
  onConfirmTrial: () => void
  onCancelDelete: () => void
  onConfirmDelete: () => void
}

export function SoulRoutineConfirmDialogs({
  trialTarget,
  deletingRoutine,
  onCancelTrial,
  onConfirmTrial,
  onCancelDelete,
  onConfirmDelete,
}: SoulRoutineConfirmDialogsProps) {
  return (
    <>
      <AlertDialog open={!!trialTarget} onOpenChange={(open) => { if (!open) onCancelTrial() }}>
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>立即试跑「{trialTarget?.name}」？</AlertDialogTitle>
            <AlertDialogDescription>试跑会真实发送到「{trialTarget?.conversationTitle}」，不消耗一次性任务，也不改变下次运行时间。正式计划仍按原定时间执行。</AlertDialogDescription>
          </AlertDialogHeader>
          {trialTarget && <div className="line-clamp-3 rounded-md border border-border-subtle bg-muted/40 px-2.5 py-2 text-xs leading-relaxed text-muted-foreground">{trialTarget.prompt}</div>}
          <AlertDialogFooter>
            <AlertDialogCancel>取消</AlertDialogCancel>
            <AlertDialogAction onClick={onConfirmTrial}>试跑并发送</AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>

      <AlertDialog open={!!deletingRoutine} onOpenChange={(open) => { if (!open) onCancelDelete() }}>
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>删除定时任务？</AlertDialogTitle>
            <AlertDialogDescription>删除「{deletingRoutine?.name}」后将不再按计划触发，已有聊天记录不受影响。</AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel>取消</AlertDialogCancel>
            <AlertDialogAction onClick={onConfirmDelete}>确认删除</AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </>
  )
}
