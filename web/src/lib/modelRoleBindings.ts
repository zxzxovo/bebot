import type { ModelConfigDto } from '@/types/generated/ModelConfigDto'
import type { ModelRole } from '@/types/generated/ModelRole'
import type { ModelRoleDto } from '@/types/generated/ModelRoleDto'
import type { ProviderDto } from '@/types/generated/ProviderDto'

/**
 * Mirrors the backend capability rule in src/db/mod.rs `model_supports_role`:
 * chat/memory need a chat model that outputs text; image needs an image category
 * or a model that can output images.
 */
export function modelSupportsRole(
  role: ModelRole,
  model: ModelConfigDto
): boolean {
  if (role === 'image') {
    return model.category === 'image' || model.outputModalities.includes('image')
  }
  return model.category === 'chat' && model.outputModalities.includes('text')
}

/** Enabled models of a provider that can actually serve `role`. */
export function roleEligibleModels(
  role: ModelRole,
  provider: ProviderDto | null
): ModelConfigDto[] {
  if (!provider) return []
  return provider.modelConfigs.filter(
    (model) => model.enabled && modelSupportsRole(role, model)
  )
}

/** First eligible model for the role, or null when the provider has none. */
export function pickDefaultRoleModel(
  role: ModelRole,
  provider: ProviderDto | null
): string | null {
  const [first] = roleEligibleModels(role, provider)
  return first?.id ?? null
}

export interface InvalidatedBinding {
  role: ModelRole
  label: string
}

/**
 * Roles that were bound before a provider change and came back unbound, so the
 * user has to pick a model again instead of the UI implying the old binding still holds.
 */
export function findInvalidatedRoleBindings(
  previous: readonly ModelRoleDto[],
  next: readonly ModelRoleDto[]
): InvalidatedBinding[] {
  const nextByRole = new Map(next.map((item) => [item.role, item]))
  const invalidated: InvalidatedBinding[] = []
  for (const before of previous) {
    if (!before.providerId || !before.model) continue
    const after = nextByRole.get(before.role)
    if (!after) continue
    if (!after.providerId || !after.model) {
      invalidated.push({ role: before.role, label: after.label || before.label })
    }
  }
  return invalidated
}
