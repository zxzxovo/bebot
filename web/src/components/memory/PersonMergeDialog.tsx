import { ChannelTag } from '@/components/ChannelTag'
import { Button } from '@/components/ui/button'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import type { PersonDto } from '@/types/domain'

interface PersonMergeDialogProps {
  open: boolean
  selectedPerson: PersonDto | null
  identityOwner: PersonDto | undefined
  saving: boolean
  onOpenChange: (open: boolean) => void
  onConfirm: () => void | Promise<void>
}

export function PersonMergeDialog({
  open,
  selectedPerson,
  identityOwner,
  saving,
  onOpenChange,
  onConfirm,
}: PersonMergeDialogProps) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-h-[85dvh] overflow-y-auto sm:max-w-2xl">
        <DialogHeader>
          <DialogTitle>人物合并预览</DialogTitle>
          <DialogDescription>
            保留当前档案「{selectedPerson?.name ?? ''}」，把「
            {identityOwner?.name ?? ''}」的身份和资料并入后删除来源档案。不同的称呼、关系和印象会按来源保留。
          </DialogDescription>
        </DialogHeader>
        {selectedPerson && identityOwner && (
          <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
            {[identityOwner, selectedPerson].map((person) => (
              <section
                key={person.id}
                className="flex min-w-0 flex-col gap-3 rounded-lg border border-border bg-card p-4"
              >
                <div>
                  <h3 className="text-sm font-medium text-foreground">
                    {person.name}
                  </h3>
                  <p className="text-xs text-muted-foreground">
                    {person.nickname || '无别名'} · {person.relationship}
                  </p>
                </div>
                <div className="flex flex-col gap-1">
                  <span className="text-xs font-medium text-muted-foreground">
                    人物印象
                  </span>
                  <p className="whitespace-pre-wrap break-words text-sm leading-relaxed">
                    {person.summary || '暂无资料'}
                  </p>
                </div>
                <div className="flex flex-col gap-1">
                  <span className="text-xs font-medium text-muted-foreground">
                    特点与偏好
                  </span>
                  <p className="break-words text-sm">
                    {person.traits.length
                      ? person.traits.join('、')
                      : '暂无资料'}
                  </p>
                </div>
                <div className="flex flex-col gap-1">
                  <span className="text-xs font-medium text-muted-foreground">
                    已关联身份
                  </span>
                  {person.identities.length ? (
                    person.identities.map((identity) => (
                      <div
                        key={identity.id}
                        className="flex min-w-0 flex-wrap items-center gap-1.5 text-xs"
                      >
                        <ChannelTag channel={identity.channel} />
                        <span className="break-all">
                          {identity.displayName} / {identity.handle}
                        </span>
                      </div>
                    ))
                  ) : (
                    <p className="text-sm">暂无身份</p>
                  )}
                </div>
              </section>
            ))}
          </div>
        )}
        <div className="rounded-lg border border-border-subtle bg-muted/30 p-3 text-sm leading-relaxed">
          <p className="font-medium">合并后</p>
          <p className="mt-1 text-muted-foreground">
            身份全部归到当前档案。印象、关系和外号如果不同，会注明来源，不会直接覆盖。此操作会删除来源档案，不能撤销。
          </p>
        </div>
        <DialogFooter>
          <Button variant="outline" onClick={() => onOpenChange(false)}>
            取消
          </Button>
          <Button
            disabled={saving || !identityOwner}
            onClick={() => void onConfirm()}
          >
            {saving ? '合并中…' : '确认合并'}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
