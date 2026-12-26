import { describe, expect, test } from 'bun:test'
import { createConservativeGpt56SolDefaults, formatReasoningEfforts, formatTokenCount, getProtocolMeta, PROTOCOL_OPTIONS } from './modelPresets'

describe('createConservativeGpt56SolDefaults', () => {
  test('fills the conservative chat defaults', () => {
    expect(createConservativeGpt56SolDefaults('gpt-5.6-sol')).toMatchObject({
      id: 'gpt-5.6-sol', displayName: 'GPT-5.6 Sol', category: 'chat',
      inputModalities: ['text', 'image', 'pdf'], outputModalities: ['text'],
      toolCall: true, structuredOutput: true, reasoning: true,
      reasoningEfforts: ['low', 'medium', 'high'], defaultReasoningEffort: 'medium',
      contextWindow: 1050000, maxOutputTokens: 128000, source: 'gpt-5.6-sol',
    })
  })
  test('detects image models by the same keywords the backend uses', () => {
    for (const id of ['gpt-image-2', 'dall-e-3', 'flux-pro', 'gemini-imagen-4']) {
      expect(createConservativeGpt56SolDefaults(id)).toMatchObject({
        category: 'image', outputModalities: ['image'], toolCall: false, structuredOutput: false,
        reasoning: false, defaultReasoningEffort: 'none', contextWindow: 32768, maxOutputTokens: 4096,
      })
    }
  })
  test('keeps a display name for an unmatched id and the caller source', () => {
    expect(createConservativeGpt56SolDefaults('deepseek-chat', 'manual')).toMatchObject({
      id: 'deepseek-chat', displayName: 'DEEPSEEK Chat', source: 'manual',
    })
  })
  test('leaves the unconsumed reasoning format at auto', () => {
    expect(createConservativeGpt56SolDefaults('gpt-5.6-sol').reasoningRequestFormat).toBe('auto')
    expect(createConservativeGpt56SolDefaults('gpt-image-2').reasoningRequestFormat).toBe('auto')
    expect(createConservativeGpt56SolDefaults('gpt-5.6-sol').reasoningBudgetTokens).toBeNull()
  })
})

describe('getProtocolMeta', () => {
  test('returns the matching protocol entry', () => {
    expect(getProtocolMeta('anthropic').defaultBaseUrl).toBe('https://api.anthropic.com')
    expect(getProtocolMeta('gemini').defaultBaseUrl).toBe('https://generativelanguage.googleapis.com/v1beta')
  })
  test('falls back to the first option for an unknown protocol', () => {
    expect(getProtocolMeta('nope' as never)).toEqual(PROTOCOL_OPTIONS[0])
  })
})

describe('formatTokenCount', () => {
  test('shows a placeholder for missing values', () => {
    expect(formatTokenCount(null)).toBe('默认')
    expect(formatTokenCount(0)).toBe('默认')
  })
  test('formats thousands and millions', () => {
    expect([formatTokenCount(999), formatTokenCount(128000), formatTokenCount(1000000), formatTokenCount(1050000)])
      .toEqual(['999', '128K', '1M', '1.1M'])
  })
})

describe('formatReasoningEfforts', () => {
  test('joins the labels and marks an empty list', () => {
    expect(formatReasoningEfforts([])).toBe('未设置')
    expect(formatReasoningEfforts(['low', 'medium', 'high'])).toBe('低、中、高')
  })
})
