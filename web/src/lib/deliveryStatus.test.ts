import { describe, expect, test } from 'bun:test'
import { deliveryBadgeFor } from './deliveryStatus'

describe('deliveryBadgeFor', () => {
  test('failed is destructive and explains the platform rejection', () => {
    const badge = deliveryBadgeFor('failed', 'qq')
    expect(badge?.label).toBe('发送失败')
    expect(badge?.tone).toBe('destructive')
    expect(badge?.hint).toContain('平台拒绝')
  })

  test('unknown says the message may not have arrived', () => {
    const badge = deliveryBadgeFor('unknown', 'telegram')
    expect(badge?.label).toBe('可能未送达')
    expect(badge?.hint).toContain('不会自动重发')
  })

  test('partial is a warning about partial content', () => {
    const badge = deliveryBadgeFor('partial', 'telegram')
    expect(badge?.label).toBe('部分送达')
    expect(badge?.tone).toBe('warning')
  })

  test('pending is subtle because it is normal right after the reply is created', () => {
    const badge = deliveryBadgeFor('pending', 'qq')
    expect(badge?.label).toBe('发送中…')
    expect(badge?.tone).toBe('muted')
  })

  test('sent and missing statuses show no badge', () => {
    expect(deliveryBadgeFor('sent', 'qq')).toBeNull()
    expect(deliveryBadgeFor(null, 'qq')).toBeNull()
    expect(deliveryBadgeFor(undefined, 'telegram')).toBeNull()
  })

  test('web conversations never track delivery', () => {
    expect(deliveryBadgeFor('failed', 'web')).toBeNull()
    expect(deliveryBadgeFor('pending', null)).toBeNull()
  })
})
