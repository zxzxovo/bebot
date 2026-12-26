export class ValidationError extends Error {
  path: string
  constructor(path: string, message: string) {
    super(`${path} ${message}`)
    this.name = 'ValidationError'
    this.path = path
  }
}

export type Validator<T> = (value: unknown, path: string) => T
export const isRecord = (v: unknown): v is Record<string, unknown> => typeof v === 'object' && v !== null && !Array.isArray(v)
export const expectRecord = (v: unknown, path: string) => { if (!isRecord(v)) throw new ValidationError(path, '应为对象'); return v }
export const expectString = (v: unknown, path: string) => { if (typeof v !== 'string') throw new ValidationError(path, '应为字符串'); return v }
export const expectNullableString = (v: unknown, path: string) => (v === null ? null : expectString(v, path))
export const expectNumber = (v: unknown, path: string) => { if (typeof v !== 'number' || !Number.isFinite(v)) throw new ValidationError(path, '应为有限数字'); return v }
export const expectEnum = <T extends string>(v: unknown, allowed: readonly T[], path: string): T => {
  for (const c of allowed) if (v === c) return c
  throw new ValidationError(path, `应为 ${allowed.join(' / ')} 之一`)
}
export const expectList = <T>(v: unknown, path: string, parseItem: Validator<T>): T[] => {
  if (!Array.isArray(v)) throw new ValidationError(path, '应为数组')
  return v.map((item, i) => parseItem(item, `${path}[${i}]`))
}
export const expectNullable = <T>(v: unknown, path: string, parse: Validator<T>): T | null => (v === null ? null : parse(v, path))
