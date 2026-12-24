import { ChevronDown, ChevronUp, Trash } from '@/components/icons'
import { Button } from '@/components/ui/button'
import { Field, FieldDescription, FieldGroup, FieldLabel } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { Select, SelectContent, SelectGroup, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import {
  attemptLimits,
  defaultRolePolicy,
  MAX_FALLBACKS,
  POLICY_FIELDS,
  targetKey,
  validPolicyNumber,
  type fallbackChain,
  type roleTargets,
} from '@/lib/modelRolePolicy'
import type { ModelRole } from '@/types/domain'
import type { ModelRolePolicyDto } from '@/types/generated/ModelRolePolicyDto'

interface PolicyEditorProps {
  role: ModelRole
  policy: ModelRolePolicyDto
  chain: ReturnType<typeof fallbackChain>
  vision: ReturnType<typeof roleTargets>
  dirty: boolean
  disabled: boolean
  invalid: boolean
  onChange: (policy: ModelRolePolicyDto) => void
  onCancel: () => void
  onSave: () => Promise<void>
}

export function ModelRolePolicyEditor({
  role, policy, chain, vision, dirty, disabled, invalid, onChange, onCancel, onSave,
}: PolicyEditorProps) {
  const { fallbacks, visionModel } = policy
  const visionKey = visionModel ? targetKey(visionModel) : 'none'
  const full = fallbacks.length >= MAX_FALLBACKS
  const validNumbers = POLICY_FIELDS.every((field) => validPolicyNumber(policy[field.key], field))
  const limits = attemptLimits(chain.perRound, policy)

  const move = (index: number, direction: -1 | 1) => {
    const next = [...fallbacks]
    const [item] = next.splice(index, 1)
    if (!item) return
    next.splice(index + direction, 0, item)
    onChange({ ...policy, fallbacks: next })
  }

  return (
    <FieldGroup className="mt-3 gap-3 rounded-lg bg-muted/30 p-3">
      <Field className="gap-1.5">
        <FieldLabel htmlFor={`${role}-fallback`}>按序回退（{fallbacks.length}/{MAX_FALLBACKS}）</FieldLabel>
        {chain.entries.length > 0 && (
          <ol className="flex flex-col gap-1">
            {chain.entries.map((entry, index) => (
              <li key={`${entry.key}-${index}`} className="flex min-w-0 items-center gap-1 text-xs">
                <span className="w-4 text-muted-foreground tabular-nums">{index + 1}.</span>
                <span className="flex-1 truncate" title={entry.label}>{entry.label}</span>
                {entry.invalid && <span className="text-status-warn">失效或重复</span>}
                <Button size="icon-xs" variant="ghost" disabled={disabled || index === 0}
                  aria-label={`上移回退模型 ${index + 1}`} onClick={() => move(index, -1)}><ChevronUp /></Button>
                <Button size="icon-xs" variant="ghost" disabled={disabled || index === fallbacks.length - 1}
                  aria-label={`下移回退模型 ${index + 1}`} onClick={() => move(index, 1)}><ChevronDown /></Button>
                <Button size="icon-xs" variant="ghost" disabled={disabled} aria-label={`移除回退模型 ${index + 1}`}
                  onClick={() => onChange({ ...policy, fallbacks: fallbacks.filter((_, i) => i !== index) })}><Trash /></Button>
              </li>
            ))}
          </ol>
        )}
        <Select
          value=""
          disabled={disabled || full || !chain.remaining.size}
          onValueChange={(key) => {
            const option = chain.remaining.get(key)
            if (option && !full) onChange({ ...policy, fallbacks: [...fallbacks, option.target] })
          }}
        >
          <SelectTrigger id={`${role}-fallback`} aria-label="添加回退模型" className="w-full min-w-0">
            <SelectValue placeholder={full ? '已达回退上限' : chain.remaining.size ? '添加回退模型' : '没有其他可用模型'} />
          </SelectTrigger>
          <SelectContent><SelectGroup>
            {Array.from(chain.remaining, ([key, item]) => <SelectItem key={key} value={key}>{item.label}</SelectItem>)}
          </SelectGroup></SelectContent>
        </Select>
        <FieldDescription>
          主模型或回退模型失败一次，立即尝试下一个。整条链都失败后才等待并从主模型重试。额外重试为 0 时仍按序回退。
        </FieldDescription>
      </Field>

      <FieldGroup className="grid grid-cols-2 gap-3 md:grid-cols-4">
        {POLICY_FIELDS.map((field) => {
          const { key, label, min, max } = field
          const value = policy[key]
          const error = !validPolicyNumber(value, field)
          return (
            <Field key={key} className="gap-1" data-invalid={error}>
              <FieldLabel htmlFor={`${role}-${key}`}>{label}</FieldLabel>
              <Input id={`${role}-${key}`} type="number" min={min} max={max} step={1}
                disabled={disabled} aria-invalid={error} value={Number.isFinite(value) ? value : ''}
                onChange={(event) => onChange({ ...policy, [key]: event.currentTarget.valueAsNumber })} />
              {error && <span className="text-xs text-destructive">请输入 {min}–{max} 的整数</span>}
            </Field>
          )
        })}
      </FieldGroup>
      <div className="flex flex-col gap-1 text-xs leading-relaxed text-muted-foreground">
        {validNumbers && (
          <p aria-live="polite">
            <strong className="font-medium text-foreground">每轮 {chain.perRound} 次，最多尝试 {limits.attempts} 次</strong>
            {chain.perRound === 0 ? '（需要可用的主模型）' : `，单次最多 ${limits.seconds} 秒。`}
            总预算包含轮间等待，剩余时间不足时会缩短单次上限，耗尽即停止。
          </p>
        )}
        {role === 'image'
          ? <p className="text-status-warn">生图超时后原请求仍可能完成，回退或重试可能导致重复生成和重复计费。</p>
          : <p>流式响应一旦输出内容，就不再回退或重试。</p>}
      </div>

      {role !== 'image' && (
        <Field className="gap-1.5">
          <FieldLabel htmlFor={`${role}-vision`}>图片转述（可选）</FieldLabel>
          <Select value={visionKey} disabled={disabled} onValueChange={(key) => {
            onChange({ ...policy, visionModel: vision.get(key)?.target ?? null })
          }}>
            <SelectTrigger id={`${role}-vision`} className="w-full min-w-0"><SelectValue /></SelectTrigger>
            <SelectContent><SelectGroup>
              <SelectItem value="none">不启用转述</SelectItem>
              {visionModel && !vision.has(visionKey) && (
                <SelectItem value={visionKey} disabled>{visionModel.providerId} / {visionModel.model}（已失效）</SelectItem>
              )}
              {Array.from(vision, ([key, item]) => <SelectItem key={key} value={key}>{item.label}</SelectItem>)}
            </SelectGroup></SelectContent>
          </Select>
          <FieldDescription>
            转述可复用主模型或回退模型。优先原生识图，无法识图时仅发送图片给转述模型。未启用或转述失败时保留文字占位。
            {!vision.size && '请先启用支持图片输入和文本输出的模型。'}
          </FieldDescription>
        </Field>
      )}
      {invalid && <p className="text-xs text-status-warn">请更换失效的主模型，或移除失效、重复的配置后保存。</p>}
      <div className="flex flex-wrap items-center gap-2">
        <Button size="sm" variant="ghost" disabled={disabled} onClick={() => onChange(defaultRolePolicy())}>恢复默认策略</Button>
        <Button size="sm" variant="outline" className="ml-auto" disabled={disabled || !dirty} onClick={onCancel}>取消</Button>
        <Button size="sm" disabled={disabled || !dirty || invalid || !validNumbers} onClick={() => void onSave()}>保存配置</Button>
      </div>
    </FieldGroup>
  )
}
