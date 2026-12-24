import { toast } from 'sonner'
import { ChannelTag } from '@/components/ChannelTag'
import { InfoTip } from '@/components/InfoTip'
import { Button } from '@/components/ui/button'
import type { PersonDto } from '@/types/domain'
import { Link2, Unlink } from '@/components/icons'

interface PersonIdentitySectionProps {
  person: PersonDto
  onLink: () => void
  onUnlink: (personId: string, identityId: string) => Promise<PersonDto>
}

export function PersonIdentitySection({
  person,
  onLink,
  onUnlink,
}: PersonIdentitySectionProps) {
  return (
    <div className="flex flex-col gap-3">
      <div className="flex items-center justify-between gap-2">
        <div className="flex items-center gap-1.5">
          <h3 className="text-xs font-medium text-muted-foreground">
            跨平台身份关联
          </h3>
          <InfoTip content="关联后，BeBot 在不同渠道见到这些账号时会识别为同一个人。给主人关联 Web 账号 admin 可在网页与其他平台间共享记忆。" />
        </div>
        <Button variant="outline" size="sm" onClick={onLink}>
          <Link2 data-icon="inline-start" />
          关联账号
        </Button>
      </div>

      {person.identities.length === 0 ? (
        <div className="rounded-lg border border-dashed border-border px-4 py-3.5 text-xs text-muted-foreground">
          尚未关联平台账号
        </div>
      ) : (
        <div className="flex flex-col divide-y divide-border-subtle rounded-lg border border-border-subtle bg-background/60">
          {person.identities.map((identity) => (
            <div
              key={identity.id}
              className="flex items-center justify-between gap-3 px-3.5 py-2.5"
            >
              <div className="flex min-w-0 items-center gap-2.5">
                <ChannelTag channel={identity.channel} />
                <span className="truncate text-sm text-foreground">
                  {identity.displayName}
                </span>
                <span className="truncate font-mono text-xs text-muted-foreground">
                  {identity.handle}
                </span>
              </div>
              <Button
                variant="ghost"
                size="sm"
                onClick={async () => {
                  try {
                    await onUnlink(person.id, identity.id)
                    toast.success('已解除该平台账号关联')
                  } catch (err) {
                    toast.error(
                      err instanceof Error ? err.message : '解绑失败'
                    )
                  }
                }}
                className="h-7 px-2 text-xs text-muted-foreground hover:text-destructive"
              >
                <Unlink data-icon="inline-start" />
                解绑
              </Button>
            </div>
          ))}
        </div>
      )}
    </div>
  )
}
