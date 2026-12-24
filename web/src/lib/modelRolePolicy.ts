import type { ModelRole, ModelRoleDto, ProviderDto } from '@/types/domain'
import type { ModelRolePolicyDto } from '@/types/generated/ModelRolePolicyDto'
import type { ModelTargetDto } from '@/types/generated/ModelTargetDto'
import type { UpdateModelRoleRequest } from '@/types/generated/UpdateModelRoleRequest'
import { modelSupportsRole } from './modelRoleBindings'

export type RoleUpdate = UpdateModelRoleRequest & { policy: ModelRolePolicyDto }

export const MAX_FALLBACKS = 5
export const POLICY_FIELDS = [
  { key: 'attemptTimeoutSecs', label: '单次上限（秒）', min: 1, max: 120 },
  { key: 'totalTimeoutSecs', label: '总预算（秒）', min: 1, max: 600 },
  { key: 'retryCount', label: '额外重试（轮）', min: 0, max: 5 },
  { key: 'retryDelayMs', label: '轮间等待（毫秒）', min: 0, max: 10000 },
] as const

export function defaultRolePolicy(): ModelRolePolicyDto {
  return {
    retryCount: 0, attemptTimeoutSecs: 120, totalTimeoutSecs: 120,
    retryDelayMs: 1000, fallbacks: [], visionModel: null,
  }
}

export function validPolicyNumber(value: number, { min, max }: typeof POLICY_FIELDS[number]) {
  return Number.isInteger(value) && value >= min && value <= max
}

export function targetKey(target: ModelTargetDto) {
  return JSON.stringify([target.providerId, target.model])
}

export function effectivePrimary(
  binding: Pick<ModelRoleDto, 'role' | 'model' | 'providerId'>,
  chat?: ModelRoleDto
): ModelTargetDto | null {
  const source = binding.role === 'memory' && !binding.model ? chat : binding
  return source?.providerId && source.model
    ? { providerId: source.providerId, model: source.model }
    : null
}

export function roleTargets(role: ModelRole | 'vision', providers: readonly ProviderDto[]) {
  const options = new Map<string, { target: ModelTargetDto; label: string }>()
  for (const provider of providers) {
    for (const config of provider.modelConfigs) {
      if (!config.enabled) continue
      const eligible = role === 'vision'
        ? config.inputModalities.includes('image') && config.outputModalities.includes('text')
        : modelSupportsRole(role, config)
      if (!eligible) continue
      const target = { providerId: provider.id, model: config.id }
      options.set(targetKey(target), { target, label: `${provider.name} / ${config.id}` })
    }
  }
  return options
}

export function fallbackChain(
  options: ReturnType<typeof roleTargets>,
  primary: ModelTargetDto | null,
  fallbacks: readonly ModelTargetDto[]
) {
  const remaining = new Map(options)
  const hasPrimary = primary !== null && remaining.delete(targetKey(primary))
  const entries = fallbacks.map((target) => {
    const key = targetKey(target)
    const option = remaining.get(key)
    remaining.delete(key)
    return { key, label: option?.label ?? `${target.providerId} / ${target.model}`, invalid: !option }
  })
  const perRound = hasPrimary ? 1 + entries.filter((item) => !item.invalid).length : 0
  return { entries, remaining, perRound }
}

export function attemptLimits(perRound: number, policy: ModelRolePolicyDto) {
  // Even instantaneous failures cannot start another round once waits exhaust the budget.
  const rounds = policy.retryDelayMs === 0 ? policy.retryCount + 1 : Math.min(
    policy.retryCount + 1, Math.ceil(policy.totalTimeoutSecs * 1000 / policy.retryDelayMs)
  )
  return {
    attempts: perRound * rounds,
    seconds: Math.min(policy.attemptTimeoutSecs, policy.totalTimeoutSecs),
  }
}
