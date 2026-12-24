/**
 * Whole-number text input parsing shared by the settings forms.
 *
 * Form drafts keep the raw string so a field can be cleared while editing, and
 * a legal `0` is never mistaken for "missing" (the old
 * `Number.parseInt(raw, 10) || fallback` pattern did exactly that).
 */

export interface IntFieldBounds {
  min: number
  max: number
  /** Human readable field name used in the error message. */
  label: string
  /**
   * A range inside `min..=max` the field still rejects, with its own message. The
   * per-conversation history limit uses it: `0` means "follow the global setting"
   * and `4..=80` is an override, so `1..=3` has no meaning.
   */
  reject?: { from: number; to: number; message: string }
}

export type IntFieldError = 'empty' | 'not-integer' | 'out-of-range'

export type IntFieldResult =
  | { ok: true; value: number }
  | { ok: false; reason: IntFieldError; message: string }

const WHOLE_NUMBER = /^[+-]?\d+$/

export function rangeMessage(bounds: IntFieldBounds): string {
  return `${bounds.label}需要在 ${bounds.min}–${bounds.max} 之间`
}

export function parseIntField(
  raw: string,
  bounds: IntFieldBounds
): IntFieldResult {
  const text = raw.trim()
  if (text === '') {
    return { ok: false, reason: 'empty', message: `请填写${bounds.label}` }
  }
  if (!WHOLE_NUMBER.test(text)) {
    return {
      ok: false,
      reason: 'not-integer',
      message: `${bounds.label}需要填写整数（不支持小数或其他字符）`,
    }
  }
  const value = Number(text)
  if (!Number.isSafeInteger(value)) {
    return { ok: false, reason: 'out-of-range', message: rangeMessage(bounds) }
  }
  if (value < bounds.min || value > bounds.max) {
    return { ok: false, reason: 'out-of-range', message: rangeMessage(bounds) }
  }
  if (bounds.reject && value >= bounds.reject.from && value <= bounds.reject.to) {
    return { ok: false, reason: 'out-of-range', message: bounds.reject.message }
  }
  return { ok: true, value }
}

export interface IntFieldSpec extends IntFieldBounds {
  raw: string
}

export type IntFieldsResult<Key extends string> =
  | { ok: true; values: Record<Key, number> }
  | { ok: false; field: Key; reason: IntFieldError; message: string }

/** Parses every field and reports the first invalid one so one toast can explain it. */
export function parseAllIntFields<Key extends string>(
  specs: Record<Key, IntFieldSpec>
): IntFieldsResult<Key> {
  const values = {} as Record<Key, number>
  for (const key of Object.keys(specs) as Key[]) {
    const spec = specs[key]
    if (!spec) continue
    const parsed = parseIntField(spec.raw, spec)
    if (!parsed.ok) {
      return {
        ok: false,
        field: key,
        reason: parsed.reason,
        message: parsed.message,
      }
    }
    values[key] = parsed.value
  }
  return { ok: true, values }
}
