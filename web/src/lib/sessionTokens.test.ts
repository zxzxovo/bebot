import { describe, expect, test } from 'bun:test'
import { SessionTokens } from './sessionTokens'

describe('SessionTokens', () => {
  test('a newer request for the same key makes the older token stale', () => {
    const tokens = new SessionTokens()
    const first = tokens.begin('memories:A')
    const second = tokens.begin('memories:A')

    expect(tokens.isCurrent('memories:A', first)).toBe(false)
    expect(tokens.isCurrent('memories:A', second)).toBe(true)
  })

  test('keys are independent', () => {
    const tokens = new SessionTokens()
    const a = tokens.begin('memories:A')
    tokens.begin('memories:B')

    expect(tokens.isCurrent('memories:A', a)).toBe(true)
  })

  test('invalidate drops the current token without issuing a new request', () => {
    const tokens = new SessionTokens()
    const token = tokens.begin('dialog:password')
    tokens.invalidate('dialog:password')

    expect(tokens.isCurrent('dialog:password', token)).toBe(false)
    // An unknown key starts at 0 and a fresh begin returns 1.
    expect(tokens.current('dialog:other')).toBe(0)
    expect(tokens.begin('dialog:other')).toBe(1)
  })
})
