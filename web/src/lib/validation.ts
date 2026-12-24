/** Error thrown when a payload does not match the generated DTO contract. */
export class ValidationError extends Error {
  path: string

  constructor(path: string, message: string) {
    super(`${path} ${message}`)
    this.name = 'ValidationError'
    this.path = path
  }
}

export type Validator<T> = (value: unknown, path: string) => T

export function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

export function expectRecord(
  value: unknown,
  path: string
): Record<string, unknown> {
  if (!isRecord(value)) throw new ValidationError(path, '应为对象')
  return value
}

export function expectString(value: unknown, path: string): string {
  if (typeof value !== 'string') throw new ValidationError(path, '应为字符串')
  return value
}

export function expectNullableString(
  value: unknown,
  path: string
): string | null {
  if (value === null) return null
  return expectString(value, path)
}

export function expectNumber(value: unknown, path: string): number {
  if (typeof value !== 'number' || !Number.isFinite(value)) {
    throw new ValidationError(path, '应为有限数字')
  }
  return value
}

function expectArray(value: unknown, path: string): unknown[] {
  if (!Array.isArray(value)) throw new ValidationError(path, '应为数组')
  return value
}

export function expectEnum<T extends string>(
  value: unknown,
  allowed: readonly T[],
  path: string
): T {
  for (const candidate of allowed) {
    if (value === candidate) return candidate
  }
  throw new ValidationError(path, `应为 ${allowed.join(' / ')} 之一`)
}

/** Parses an array whose items each follow `parseItem`. */
export function expectList<T>(
  value: unknown,
  path: string,
  parseItem: Validator<T>
): T[] {
  return expectArray(value, path).map((item, index) =>
    parseItem(item, `${path}[${index}]`)
  )
}

/** Parses an object-or-null field; a missing field is still a contract violation. */
export function expectNullable<T>(
  value: unknown,
  path: string,
  parse: Validator<T>
): T | null {
  if (value === null) return null
  return parse(value, path)
}
