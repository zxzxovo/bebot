import { afterEach, expect, test } from 'bun:test'
import { api, ApiError } from './api'

const originalFetch = globalThis.fetch

afterEach(() => {
  globalThis.fetch = originalFetch
})

function respondWith(response: Response) {
  globalThis.fetch = (() => Promise.resolve(response)) as typeof fetch
}

test('REST errors retain the HTTP status and backend message', async () => {
  respondWith(Response.json({ error: '请先登录' }, { status: 401 }))

  const result = api.listProviders()
  await expect(result).rejects.toBeInstanceOf(ApiError)
  await expect(result).rejects.toMatchObject({ status: 401, message: '请先登录' })
})

test('REST errors fall back to the status when the body is not JSON', async () => {
  respondWith(new Response('Bad Gateway', { status: 502 }))

  await expect(api.listProviders()).rejects.toMatchObject({
    status: 502,
    message: '请求失败 (502)',
  })
})

test('REST success responses still reject malformed JSON', async () => {
  respondWith(Response.json([]))
  expect(await api.listProviders()).toEqual([])

  respondWith(new Response('[', { headers: { 'Content-Type': 'application/json' } }))
  await expect(api.listProviders()).rejects.toBeInstanceOf(SyntaxError)
})
