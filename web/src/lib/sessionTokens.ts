/**
 * Request ownership tokens.
 *
 * Every async read or write takes a token for its key; the token goes stale as
 * soon as a newer request starts for the same key or the owner (a dialog, a
 * selected person) closes. A stale response can then be dropped instead of
 * overwriting newer state or newer input.
 */
export class SessionTokens {
  private readonly latest = new Map<string, number>()

  /** Starts a new request for `key`; earlier tokens for the same key go stale. */
  begin(key: string): number {
    const next = (this.latest.get(key) ?? 0) + 1
    this.latest.set(key, next)
    return next
  }

  /** Marks in-flight requests for `key` stale without starting a new one. */
  invalidate(key: string): void {
    this.latest.set(key, (this.latest.get(key) ?? 0) + 1)
  }

  current(key: string): number {
    return this.latest.get(key) ?? 0
  }

  isCurrent(key: string, token: number): boolean {
    return this.current(key) === token
  }
}
