import { describe, expect, test } from 'bun:test'
import {
  parseAllIntFields,
  parseIntField,
  type IntFieldBounds,
} from './intInput'

const cooldown: IntFieldBounds = { min: 0, max: 86400, label: '主动冷却（秒）' }
const dailyLimit: IntFieldBounds = { min: 0, max: 500, label: '每日主动上限' }
const historyLimit: IntFieldBounds = {
  min: 0,
  max: 80,
  label: '上下文条数',
  reject: {
    from: 1,
    to: 3,
    message: '上下文条数填 0 表示沿用全局，或填 4–80 之间的整数',
  },
}

describe('parseIntField', () => {
  test('a legal zero survives instead of falling back to the default', () => {
    expect(parseIntField('0', cooldown)).toEqual({ ok: true, value: 0 })
    expect(parseIntField('00', cooldown)).toEqual({ ok: true, value: 0 })
    expect(parseIntField('0', dailyLimit)).toEqual({ ok: true, value: 0 })
  })

  test('empty input is reported as empty, not as zero', () => {
    const empty = parseIntField('', cooldown)
    expect(empty).toMatchObject({ ok: false, reason: 'empty' })
    expect(parseIntField('   ', cooldown)).toMatchObject({
      ok: false,
      reason: 'empty',
    })
  })

  test('non numeric and decimal input are rejected as not-integer', () => {
    for (const raw of ['abc', '1.5', '1.0', '1e3', '12abc', '--1', '７']) {
      expect(parseIntField(raw, cooldown)).toMatchObject({
        ok: false,
        reason: 'not-integer',
      })
    }
  })

  test('surrounding whitespace is accepted', () => {
    expect(parseIntField(' 12 ', cooldown)).toEqual({ ok: true, value: 12 })
    expect(parseIntField(' 0 ', cooldown)).toEqual({ ok: true, value: 0 })
  })

  test('out of range values are rejected with the range in the message', () => {
    expect(parseIntField('-1', cooldown)).toMatchObject({
      ok: false,
      reason: 'out-of-range',
    })
    expect(parseIntField('86401', cooldown)).toMatchObject({
      ok: false,
      reason: 'out-of-range',
    })
    expect(parseIntField('501', dailyLimit)).toMatchObject({
      ok: false,
      reason: 'out-of-range',
    })
    expect(parseIntField('999999', cooldown)).toMatchObject({
      ok: false,
      reason: 'out-of-range',
    })
    const message = parseIntField('3', historyLimit)
    expect(message.ok).toBe(false)
    if (!message.ok) expect(message.message).toContain('4–80')
  })

  test('bounds are inclusive', () => {
    expect(parseIntField('4', historyLimit)).toEqual({ ok: true, value: 4 })
    expect(parseIntField('80', historyLimit)).toEqual({ ok: true, value: 80 })
    expect(parseIntField('86400', cooldown)).toEqual({ ok: true, value: 86400 })
  })

  test('0 stays legal where it means "follow the global setting"', () => {
    expect(parseIntField('0', historyLimit)).toEqual({ ok: true, value: 0 })
    for (const raw of ['1', '2', '3']) {
      const rejected = parseIntField(raw, historyLimit)
      expect(rejected).toMatchObject({ ok: false, reason: 'out-of-range' })
      if (!rejected.ok) expect(rejected.message).toContain('沿用全局')
    }
    expect(parseIntField('81', historyLimit)).toMatchObject({ ok: false })
  })
})

describe('parseAllIntFields', () => {
  test('returns every parsed value including zeros', () => {
    expect(
      parseAllIntFields({
        cooldownSeconds: { ...cooldown, raw: '0' },
        dailyProactiveLimit: { ...dailyLimit, raw: '0' },
      })
    ).toEqual({
      ok: true,
      values: { cooldownSeconds: 0, dailyProactiveLimit: 0 },
    })
  })

  test('reports the offending field', () => {
    const result = parseAllIntFields({
      cooldownSeconds: { ...cooldown, raw: '120' },
      dailyProactiveLimit: { ...dailyLimit, raw: '' },
    })
    expect(result).toMatchObject({
      ok: false,
      field: 'dailyProactiveLimit',
      reason: 'empty',
    })
  })
})
