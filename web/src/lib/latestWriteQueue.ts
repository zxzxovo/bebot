export interface LatestWriteQueueOptions<T> {
  /** Performs one write. Rejections settle the waiters of that payload. */
  write: (key: string, payload: T) => Promise<void>
  /** Called once the key has no in-flight or queued write left. */
  onSettled?: (key: string) => void
}

export interface LatestWriteQueue<T> {
  /**
   * Queues `payload` as the newest intent for `key`. At most one write runs per
   * key, and a payload queued while a write is in flight replaces any payload
   * still waiting, so the last intent always wins.
   */
  submit(key: string, payload: T): Promise<void>
  isBusy(key: string): boolean
}

interface Waiter {
  resolve: () => void
  reject: (error: unknown) => void
}

interface QueueEntry<T> {
  payload: T
  waiters: Waiter[]
}

/**
 * Serializes writes per key and coalesces queued payloads. Payloads must be
 * absolute states (a full model list, not a delta) so a replaced payload
 * implies the newer one.
 */
export function createLatestWriteQueue<T>(
  options: LatestWriteQueueOptions<T>
): LatestWriteQueue<T> {
  const pending = new Map<string, QueueEntry<T>>()
  const busy = new Set<string>()

  const drain = async (key: string) => {
    busy.add(key)
    try {
      for (;;) {
        const entry = pending.get(key)
        if (!entry) break
        pending.delete(key)
        try {
          await options.write(key, entry.payload)
          for (const waiter of entry.waiters) waiter.resolve()
        } catch (error) {
          for (const waiter of entry.waiters) waiter.reject(error)
        }
      }
    } finally {
      busy.delete(key)
      options.onSettled?.(key)
    }
  }

  return {
    submit(key, payload) {
      return new Promise<void>((resolve, reject) => {
        const existing = pending.get(key)
        if (existing) {
          existing.payload = payload
          existing.waiters.push({ resolve, reject })
        } else {
          pending.set(key, { payload, waiters: [{ resolve, reject }] })
        }
        if (!busy.has(key)) void drain(key)
      })
    },
    isBusy(key) {
      return busy.has(key) || pending.has(key)
    },
  }
}
