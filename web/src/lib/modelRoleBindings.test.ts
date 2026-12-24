import { describe, expect, test } from 'bun:test'
import type { ModelConfigDto } from '@/types/generated/ModelConfigDto'
import type { ModelRoleDto } from '@/types/generated/ModelRoleDto'
import type { ProviderDto } from '@/types/generated/ProviderDto'
import { attemptLimits, defaultRolePolicy, effectivePrimary, fallbackChain, roleTargets } from './modelRolePolicy'
import {
  findInvalidatedRoleBindings,
  pickDefaultRoleModel,
  roleEligibleModels,
} from './modelRoleBindings'

function model(id: string, enabled: boolean, category: 'chat' | 'image'): ModelConfigDto {
  return {
    id,
    displayName: id,
    description: '',
    category,
    enabled,
    inputModalities: ['text'],
    outputModalities: ['text'],
    toolCall: false,
    structuredOutput: false,
    reasoning: false,
    reasoningEfforts: [],
    defaultReasoningEffort: 'none',
    canToggleReasoning: false,
    reasoningRequestFormat: 'auto',
    reasoningBudgetTokens: null,
    contextWindow: null,
    maxOutputTokens: null,
    source: 'manual',
  }
}

function provider(modelConfigs: ModelConfigDto[]): ProviderDto {
  return {
    id: 'p1',
    name: 'OpenAI',
    protocol: 'openai_completions',
    baseUrl: 'https://api.openai.com/v1',
    apiKeyMasked: 'sk-***',
    status: 'connected',
    models: modelConfigs.map((m) => m.id),
    modelConfigs,
  }
}

function role(
  name: ModelRoleDto['role'],
  providerId: string | null,
  modelId: string | null
): ModelRoleDto {
  return {
    role: name,
    label: name,
    hint: '',
    providerId,
    model: modelId,
    policy: defaultRolePolicy(),
  }
}

describe('role policies', () => {
  const vision: ModelConfigDto = { ...model('vision', true, 'chat'), inputModalities: ['image'] }
  const p = provider([
    model('main', true, 'chat'), vision, { ...vision, id: 'disabled', enabled: false },
    { ...vision, id: 'draw', category: 'image', outputModalities: ['image'] },
  ])

  test('only enabled image readers with text output can transcribe', () => {
    expect([...roleTargets('vision', [p]).values()].map((item) => item.target.model)).toEqual(['vision'])
    expect([...roleTargets('image', [p]).values()].map((item) => item.target.model)).toEqual(['draw'])
  })

  test('unbound memory inherits only the chat primary and deduplicates by provider and model', () => {
    const chat = role('chat', 'p1', 'main')
    const memory = role('memory', null, null)
    const primary = effectivePrimary(memory, chat)
    expect(primary).toEqual({ providerId: 'p1', model: 'main' })
    expect(effectivePrimary(role('image', null, null), chat)).toBeNull()
    const other = { providerId: 'p2', model: 'main' }
    const targets = roleTargets('memory', [p, { ...p, id: 'p2' }])
    const chain = fallbackChain(targets, primary, [primary!, other, other, { providerId: 'p1', model: 'disabled' }])
    expect(chain.entries.map((entry) => entry.invalid)).toEqual([true, false, true, true])
    expect(chain.perRound).toBe(2)
    expect([...chain.remaining.values()].map((item) => item.target.model)).toEqual(['vision', 'vision'])
    expect(fallbackChain(targets, null, [other]).perRound).toBe(0)
  })

  test('zero retries keeps the first chain and only inter-round waits reduce the theoretical maximum', () => {
    const policy = defaultRolePolicy()
    expect(attemptLimits(3, policy)).toEqual({ attempts: 3, seconds: 120 })
    expect(attemptLimits(6, { ...policy, retryCount: 5, retryDelayMs: 0 })).toEqual({ attempts: 36, seconds: 120 })
    expect(attemptLimits(2, { ...policy, retryCount: 5, totalTimeoutSecs: 2 })).toEqual({ attempts: 4, seconds: 2 })
  })
})

describe('roleEligibleModels', () => {
  const p = provider([
    model('gpt-disabled', false, 'chat'),
    model('gpt-chat', true, 'chat'),
    model('image-enabled', true, 'image'),
    model('image-disabled', false, 'image'),
  ])

  test('only offers enabled models of the category the role can use', () => {
    expect(roleEligibleModels('chat', p).map((m) => m.id)).toEqual(['gpt-chat'])
    expect(roleEligibleModels('memory', p).map((m) => m.id)).toEqual([
      'gpt-chat',
    ])
    expect(roleEligibleModels('image', p).map((m) => m.id)).toEqual([
      'image-enabled',
    ])
  })

  test('capability mirrors the backend rule for text and image output models', () => {
    const imageOutputChat: ModelConfigDto = {
      ...model('chat-image-out', true, 'chat'),
      outputModalities: ['text', 'image'],
    }
    const nonTextChat: ModelConfigDto = {
      ...model('chat-no-text', true, 'chat'),
      outputModalities: ['image'],
    }
    const mixed = provider([
      imageOutputChat,
      nonTextChat,
      model('image-cat', true, 'image'),
    ])
    expect(roleEligibleModels('chat', mixed).map((m) => m.id)).toEqual([
      'chat-image-out',
    ])
    // Both image-output models satisfy the image role rule (category or output modality).
    expect(roleEligibleModels('image', mixed).map((m) => m.id)).toEqual([
      'chat-image-out',
      'chat-no-text',
      'image-cat',
    ])
  })

  test('a provider without eligible models yields none', () => {
    const empty = provider([model('gpt-disabled', false, 'chat')])
    expect(roleEligibleModels('chat', empty)).toEqual([])
    expect(roleEligibleModels('chat', null)).toEqual([])
  })

  test('pickDefaultRoleModel returns the first eligible model or null', () => {
    expect(pickDefaultRoleModel('image', p)).toBe('image-enabled')
    expect(pickDefaultRoleModel('chat', p)).toBe('gpt-chat')
    expect(
      pickDefaultRoleModel('image', provider([model('chat', true, 'chat')]))
    ).toBeNull()
  })
})

describe('findInvalidatedRoleBindings', () => {
  test('reports roles that were bound and came back unbound', () => {
    const before = [
      role('chat', 'p1', 'gpt-5.6-sol'),
      role('memory', 'p1', 'gpt-5.6-sol'),
      role('image', null, null),
    ]
    const after = [
      role('chat', null, null),
      role('memory', 'p1', 'gpt-5.6-sol'),
      role('image', null, null),
    ]
    expect(findInvalidatedRoleBindings(before, after)).toEqual([
      { role: 'chat', label: 'chat' },
    ])
  })

  test('ignores roles that were never bound', () => {
    const before = [role('chat', null, null)]
    const after = [role('chat', null, null)]
    expect(findInvalidatedRoleBindings(before, after)).toEqual([])
  })

  test('ignores a model that stayed bound but was rebound elsewhere', () => {
    const before = [role('chat', 'p1', 'a')]
    const after = [role('chat', 'p2', 'b')]
    expect(findInvalidatedRoleBindings(before, after)).toEqual([])
  })
})
