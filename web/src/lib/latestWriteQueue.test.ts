import { describe, expect, test } from 'bun:test'
import { createLatestWriteQueue } from './latestWriteQueue'

function deferred() {
  let resolve: () => void = () => {}
  let reject: (error: unknown) => void = () => {}
  const promise = new Promise<void>((res, rej) => {
    resolve = res
    reject = rej
  })
  return { promise, resolve, reject }
}

describe('createLatestWriteQueue', () => {
  test('serializes writes per key and keeps only the latest queued payload', async () => {
    const gates: Array<ReturnType<typeof deferred>> = []
    const calls: string[] = []
    const settled: string[] = []
    const queue = createLatestWriteQueue<string>({
      write: async (_key, payload) => {
        calls.push(payload)
        const gate = deferred()
        gates.push(gate)
        await gate.promise
      },
      onSettled: (key) => settled.push(key),
    })

    const first = queue.submit('p1', 'toggle-x-off')
    const second = queue.submit('p1', 'toggle-x-on')
    const third = queue.submit('p1', 'toggle-y-off')

    // Only one write is in flight; the queued payloads collapsed to the newest one.
    expect(calls).toEqual(['toggle-x-off'])
    expect(queue.isBusy('p1')).toBe(true)

    gates[0]?.resolve()
    await first
    expect(calls).toEqual(['toggle-x-off', 'toggle-y-off'])

    gates[1]?.resolve()
    await Promise.all([second, third])
    expect(calls).toEqual(['toggle-x-off', 'toggle-y-off'])
    // The superseded payload never reached the backend, yet its caller settled.
    expect(settled).toEqual(['p1'])
    expect(queue.isBusy('p1')).toBe(false)
  })

  test('keeps different keys independent', async () => {
    const gates = new Map<string, ReturnType<typeof deferred>>()
    const calls: string[] = []
    const queue = createLatestWriteQueue<string>({
      write: async (key) => {
        calls.push(key)
        const gate = deferred()
        gates.set(key, gate)
        await gate.promise
      },
    })

    const a = queue.submit('a', 'a1')
    const b = queue.submit('b', 'b1')
    expect(calls).toEqual(['a', 'b'])

    gates.get('b')?.resolve()
    await b
    gates.get('a')?.resolve()
    await a
    expect(queue.isBusy('a')).toBe(false)
    expect(queue.isBusy('b')).toBe(false)
  })

  test('rejects waiters of a failed write and still runs a newer queued payload', async () => {
    const gates: Array<ReturnType<typeof deferred>> = []
    const calls: string[] = []
    const queue = createLatestWriteQueue<string>({
      write: async (_key, payload) => {
        calls.push(payload)
        const gate = deferred()
        gates.push(gate)
        await gate.promise
      },
    })

    const failing = queue.submit('p1', 'bad')
    const queued = queue.submit('p1', 'good')

    gates[0]?.reject(new Error('duplicate model id'))
    await expect(failing).rejects.toThrow('duplicate model id')

    expect(calls).toEqual(['bad', 'good'])
    gates[1]?.resolve()
    await queued
    expect(queue.isBusy('p1')).toBe(false)
  })

  test('waiters of a superseded payload settle with the write that replaced it', async () => {
    const gate = deferred()
    const calls: string[] = []
    const settledPayloads: string[] = []
    const queue = createLatestWriteQueue<string>({
      write: async (_key, payload) => {
        calls.push(payload)
        // The first write finishes immediately, the second one blocks on the gate.
        if (calls.length === 2) await gate.promise
      },
      onSettled: () => settledPayloads.push(calls.join(',')),
    })

    const first = queue.submit('p1', 'a')
    const second = queue.submit('p1', 'b')
    await first
    const third = queue.submit('p1', 'c')
    const fourth = queue.submit('p1', 'd')

    expect(calls).toEqual(['a', 'b'])
    gate.resolve()
    await Promise.all([second, third, fourth])
    expect(calls).toEqual(['a', 'b', 'd'])
    expect(settledPayloads).toEqual(['a,b,d'])
    expect(queue.isBusy('p1')).toBe(false)
  })

  test('a queued payload that fails rejects its own waiters only', async () => {
    const gate = deferred()
    const queue = createLatestWriteQueue<string>({
      write: async (_key, payload) => {
        if (payload === 'bad') throw new Error('server error')
        await gate.promise
      },
    })

    const failing = queue.submit('p1', 'bad')
    const queued = queue.submit('p1', 'good')
    await expect(failing).rejects.toThrow('server error')
    gate.resolve()
    await queued
    expect(queue.isBusy('p1')).toBe(false)
  })
})
