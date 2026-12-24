import { Button } from '@/components/ui/button'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { Field, FieldGroup, FieldLabel } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import {
  Select,
  SelectContent,
  SelectGroup,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select'
import type { ChannelKind, PersonDto } from '@/types/domain'
import type { IdentityFormValues } from './types'

export interface IdentityCandidate {
  person: PersonDto
  identity: PersonDto['identities'][number]
}

interface IdentityBindingDialogProps {
  open: boolean
  selectedPersonName?: string
  identityForm: IdentityFormValues
  identityCandidate: string
  identityCandidates: IdentityCandidate[]
  identityOwner: PersonDto | undefined
  saving: boolean
  onOpenChange: (open: boolean) => void
  onChannelChange: (channel: ChannelKind) => void
  onCandidateChange: (value: string) => void
  onHandleChange: (value: string) => void
  onDisplayNameChange: (value: string) => void
  onMergePreview: () => void
  onSubmit: () => void | Promise<void>
}

export function IdentityBindingDialog({
  open,
  selectedPersonName,
  identityForm,
  identityCandidate,
  identityCandidates,
  identityOwner,
  saving,
  onOpenChange,
  onChannelChange,
  onCandidateChange,
  onHandleChange,
  onDisplayNameChange,
  onMergePreview,
  onSubmit,
}: IdentityBindingDialogProps) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-h-[85dvh] overflow-y-auto sm:max-w-lg">
        <DialogHeader>
          <DialogTitle>关联跨平台账号 · {selectedPersonName}</DialogTitle>
          <DialogDescription>
            选择其他人物已关联的身份，或手动输入尚未关联的账号。
          </DialogDescription>
        </DialogHeader>
        <FieldGroup className="gap-4 py-1">
          <Field>
            <FieldLabel>所属渠道</FieldLabel>
            <Select value={identityForm.channel} onValueChange={onChannelChange}>
              <SelectTrigger className="w-full">
                <SelectValue placeholder="选择平台" />
              </SelectTrigger>
              <SelectContent>
                <SelectGroup>
                  <SelectItem value="telegram">Telegram</SelectItem>
                  <SelectItem value="qq">QQ</SelectItem>
                  <SelectItem value="web">Web</SelectItem>
                </SelectGroup>
              </SelectContent>
            </Select>
          </Field>
          <Field>
            <FieldLabel>其他人物已有身份</FieldLabel>
            <Select value={identityCandidate} onValueChange={onCandidateChange}>
              <SelectTrigger className="w-full">
                <SelectValue placeholder="选择已有身份或手动填写" />
              </SelectTrigger>
              <SelectContent>
                <SelectGroup>
                  <SelectItem value="manual">手动填写</SelectItem>
                  {identityCandidates.map(({ person, identity }) => (
                    <SelectItem
                      key={`${person.id}:${identity.id}`}
                      value={`${person.id}:${identity.id}`}
                    >
                      {identity.channel.toUpperCase()} · {identity.displayName} /{' '}
                      {identity.handle} · 归属：{person.name}
                    </SelectItem>
                  ))}
                </SelectGroup>
              </SelectContent>
            </Select>
            <p className="text-xs leading-relaxed text-muted-foreground">
              候选按渠道筛选，包含平台、显示名、账号和当前归属人物。
              {identityCandidates.length === 0 &&
                ' 当前渠道没有其他人物的身份候选，可手动填写。'}
            </p>
          </Field>
          <Field>
            <FieldLabel htmlFor="ident-handle">平台账号 / ID</FieldLabel>
            <Input
              id="ident-handle"
              value={identityForm.handle}
              onChange={(event) => onHandleChange(event.target.value)}
              placeholder={
                identityForm.channel === 'web'
                  ? '网页管理员请填 admin'
                  : identityForm.channel === 'telegram'
                    ? '例如：@username 或数字 user_id'
                    : '例如：QQ 号'
              }
            />
          </Field>
          <Field>
            <FieldLabel htmlFor="ident-display">该平台昵称</FieldLabel>
            <Input
              id="ident-display"
              value={identityForm.displayName}
              onChange={(event) => onDisplayNameChange(event.target.value)}
              placeholder="留空则沿用人物称呼"
            />
          </Field>
          {identityOwner && (
            <div className="flex flex-col gap-2 rounded-lg border border-status-warn/40 bg-status-warn-surface p-3">
              <p className="text-sm font-medium text-foreground">
                此账号当前归属「{identityOwner.name}」
              </p>
              <p className="text-xs leading-relaxed text-muted-foreground">
                同一平台账号只能属于一个人。确认后会把「{identityOwner.name}」并入当前档案，并删除来源档案。
              </p>
              <Button
                type="button"
                variant="outline"
                size="sm"
                className="self-start"
                onClick={onMergePreview}
              >
                查看合并预览
              </Button>
            </div>
          )}
        </FieldGroup>
        <DialogFooter className="flex-col-reverse sm:flex-row">
          <Button variant="outline" onClick={() => onOpenChange(false)}>
            取消
          </Button>
          <Button
            disabled={saving || !!identityOwner}
            onClick={() => void onSubmit()}
          >
            {saving ? '关联中…' : identityOwner ? '请确认合并' : '确认关联'}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
