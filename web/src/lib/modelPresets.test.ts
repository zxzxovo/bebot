import { describe, expect, test } from 'bun:test'
import {
  createConservativeGpt56SolDefaults,
  formatReasoningEfforts,
  formatTokenCount,
  getProtocolMeta,
  PROTOCOL_OPTIONS,
} from './modelPresets'

describe('createConservativeGpt56SolDefaults', () => {
  // Mirrors `ModelConfigDto::conservative_gpt56_sol` in src/types.rs. If one side changes
  // the capability defaults, the other has to follow.
  test('fills the conservative chat defaults', () => {
    const cfg = createConservativeGpt56SolDefaults('gpt-5.6-sol')
    expect(cfg.id).toBe('gpt-5.6-sol')
    expect(cfg.displayName).toBe('GPT-5.6 Sol')
    expect(cfg.category).toBe('chat')
    expect(cfg.inputModalities).toEqual(['text', 'image', 'pdf'])
    expect(cfg.outputModalities).toEqual(['text'])
    expect(cfg.toolCall).toBe(true)
    expect(cfg.structuredOutput).toBe(true)
    expect(cfg.reasoning).toBe(true)
    expect(cfg.reasoningEfforts).toEqual(['low', 'medium', 'high'])
    expect(cfg.defaultReasoningEffort).toBe('medium')
    expect(cfg.contextWindow).toBe(1050000)
    expect(cfg.maxOutputTokens).toBe(128000)
    expect(cfg.source).toBe('gpt-5.6-sol')
  })

  test('detects image models by the same keywords the backend uses', () => {
    for (const id of ['gpt-image-2', 'dall-e-3', 'flux-pro', 'gemini-imagen-4']) {
      const cfg = createConservativeGpt56SolDefaults(id)
      expect(cfg.category).toBe('image')
      expect(cfg.outputModalities).toEqual(['image'])
      expect(cfg.toolCall).toBe(false)
      expect(cfg.structuredOutput).toBe(false)
      expect(cfg.reasoning).toBe(false)
      expect(cfg.defaultReasoningEffort).toBe('none')
      expect(cfg.contextWindow).toBe(32768)
      expect(cfg.maxOutputTokens).toBe(4096)
    }
  })

  test('keeps a display name for an unmatched id and the caller source', () => {
    const cfg = createConservativeGpt56SolDefaults('deepseek-chat', 'manual')
    // Vendor tokens are upper-cased here; the backend `format_model_display_name` would
    // render the same id as "Deepseek Chat". Cosmetic only, no capability is affected.
    expect(cfg.displayName).toBe('DEEPSEEK Chat')
    expect(cfg.source).toBe('manual')
    expect(cfg.id).toBe('deepseek-chat')
  })

  test('leaves the unconsumed reasoning format at auto', () => {
    // No adapter reads `reasoningRequestFormat`, and the modal no longer offers a choice.
    expect(createConservativeGpt56SolDefaults('gpt-5.6-sol').reasoningRequestFormat).toBe('auto')
    expect(createConservativeGpt56SolDefaults('gpt-image-2').reasoningRequestFormat).toBe('auto')
    expect(createConservativeGpt56SolDefaults('gpt-5.6-sol').reasoningBudgetTokens).toBeNull()
  })
})

describe('getProtocolMeta', () => {
  test('returns the matching protocol entry', () => {
    expect(getProtocolMeta('anthropic').defaultBaseUrl).toBe('https://api.anthropic.com')
    expect(getProtocolMeta('gemini').defaultBaseUrl).toBe(
      'https://generativelanguage.googleapis.com/v1beta'
    )
  })

  test('falls back to the first option for an unknown protocol', () => {
    const fallback = getProtocolMeta('nope' as never)
    expect(fallback).toEqual(PROTOCOL_OPTIONS[0])
  })
})

describe('formatTokenCount', () => {
  test('shows a placeholder for missing values', () => {
    expect(formatTokenCount(null)).toBe('默认')
    expect(formatTokenCount(0)).toBe('默认')
  })

  test('formats thousands and millions', () => {
    expect(formatTokenCount(999)).toBe('999')
    expect(formatTokenCount(128000)).toBe('128K')
    expect(formatTokenCount(1000000)).toBe('1M')
    expect(formatTokenCount(1050000)).toBe('1.1M')
  })
})

describe('formatReasoningEfforts', () => {
  test('joins the labels and marks an empty list', () => {
    expect(formatReasoningEfforts([])).toBe('未设置')
    expect(formatReasoningEfforts(['low', 'medium', 'high'])).toBe('低、中、高')
  })
})
