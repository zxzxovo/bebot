import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, test } from 'bun:test'
import { chromium, expect as browserExpect, type Browser, type Page, type Route } from 'playwright/test'
import { createServer, type ViteDevServer } from 'vite'
import { createConservativeGpt56SolDefaults } from './modelPresets'
import type { ChannelDto, ProviderDto } from '@/types/domain'

const model = (id: string) => createConservativeGpt56SolDefaults(id, 'manual')
const provider = (id = 'p'): ProviderDto => ({
  id, name: id, protocol: 'openai_completions', baseUrl: 'https://fixture.invalid/v1',
  apiKeyMasked: 'fixture', status: 'connected', models: ['a', 'b'], modelConfigs: [model('a'), model('b')],
})
const account = (kind: 'telegram' | 'qq', id: string, secondaryValue: string | null): ChannelDto => ({
  id, kind, name: id, status: 'connected', enabled: true, accountLabel: '未连接', summary: '',
  endpointOrTokenMasked: kind === 'qq' ? 'ws://127.0.0.1:3001' : '123456:AB••••',
  hasSecret: kind === 'telegram', secondaryLabel: kind === 'qq' ? 'Access Token' : null,
  secondaryValue, proxyUrl: null, lastError: null,
})
const legacyWhitelistLabel = '历史账号级群白名单（仅对当前账号生效）'
const clearWhitelistButton = '清空旧限制，交由全局名单控制'
let server: ViteDevServer
let browser: Browser
let page: Page
let origin: string
let requests: Array<{ path: string; body: any }>
let handlers: Map<string, Array<(route: Route) => Promise<void>>>
let errors: string[]
const respond = (route: Route, body: unknown, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) })
function hold(path: string) {
  let start!: () => void
  let release!: (reply: { body: unknown; status?: number }) => void
  const started = new Promise<void>((resolve) => { start = resolve })
  const response = new Promise<{ body: unknown; status?: number }>((resolve) => { release = resolve })
  handlers.set(path, [...(handlers.get(path) ?? []), async (route) => {
    start()
    const reply = await response
    await respond(route, reply.body, reply.status).catch(() => {})
  }])
  return { started, release }
}
async function open(providers = [provider()]) {
  await page.goto(`${origin}/connections-test.html`)
  await page.waitForFunction(() => !!(window as any).setTestProviders, undefined, { timeout: 5000 }).catch(async () => {
    throw new Error(JSON.stringify({ errors, body: await page.locator('body').innerText() }))
  })
  await page.evaluate((value) => (window as any).setTestProviders(value), providers)
  await page.getByRole('button', { name: /模型.*2/ }).first().click({ timeout: 3000 }).catch(async () => {
    throw new Error(JSON.stringify({ errors, body: await page.locator('body').innerText() }))
  })
}
async function openChannels(channels: ChannelDto[]) {
  await page.goto(`${origin}/connections-test.html`)
  await page.waitForFunction(() => !!(window as any).setTestChannels, undefined, { timeout: 5000 })
  await page.evaluate((value) => (window as any).setTestChannels(value), channels)
}
const fetchButton = () => page.getByRole('button', { name: '一键抓取 /models', exact: true })
const dialog = () => page.getByRole('dialog').filter({ has: page.getByRole('heading', { name: '编辑模型提供商', exact: true }) })
async function releaseFetch(gate: ReturnType<typeof hold>, ids = ['a', 'b', 'remote']) {
  gate.release({ body: { matchedCount: 0, fallbackCount: 0, models: ids.map(model), note: 'fixture models fetched' } })
  await browserExpect(page.getByText('抓取中…', { exact: true })).toHaveCount(0)
}

beforeAll(async () => {
  server = await createServer({
    configFile: new URL('../../vite.config.ts', import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, '$1'),
    server: { host: '127.0.0.1', port: 0 },
    plugins: [{
      name: 'connections-regression-entry',
      resolveId(id) { if (id === '/__connections-test.jsx') return '\0connections-test.jsx' },
      load(id) {
        if (id !== '\0connections-test.jsx') return
        return `
          import React, { useState } from 'react'
          import { createRoot } from 'react-dom/client'
          import { ConnectionsPage } from '/src/pages/ConnectionsPage.tsx'
          import { TooltipProvider } from '/src/components/ui/tooltip.tsx'
          import { Toaster } from '/src/components/ui/sonner.tsx'
          import { api } from '/src/lib/api.ts'
          import { ThemeProvider } from '/src/lib/theme.tsx'
          import '/src/index.css'
          function Fixture() {
            const [providers, setProviders] = useState([])
            const [channels, setChannels] = useState([])
            window.setTestProviders = setProviders
            window.setTestChannels = setChannels
            return React.createElement(TooltipProvider, null, React.createElement(ConnectionsPage, {providers, modelRoles: [], channels,
              onUpdateProvider: async (id, req) => {
                const updated = await api.updateProvider(id, req)
                setProviders(prev => prev.map(p => p.id === id ? updated : p))
                return {refresh: {refreshed: false, error: 'fixture role refresh failed'}}
              },
              onDeleteProvider: async id => { await api.deleteProvider(id); setProviders(prev => prev.filter(p => p.id !== id)); return {refresh: {refreshed: true, roles: null}} },
              onCreateProvider: async req => { const value = await api.createProvider(req); setProviders(prev => [...prev, value]); return {value, refresh: {refreshed: true, roles: null}} },
              onTestProvider: async () => ({result: {ok: true, message: ''}, refresh: {refreshed: true, roles: null}}),
              onUpdateRole: async () => {}, onCreateChannel: async () => {throw Error('not used')},
              onUpdateChannel: async (id, req) => {
                const updated = await api.updateChannel(id, req)
                setChannels(prev => prev.map(c => c.id === id ? updated : c))
                return {refresh: {refreshed: true}}
              }, onDeleteChannel: async () => {throw Error('not used')},
            }), React.createElement(Toaster))
          }
          createRoot(document.getElementById('root')).render(React.createElement(React.StrictMode, null, React.createElement(ThemeProvider, null, React.createElement(Fixture))))
        `
      },
      configureServer(vite) {
        vite.middlewares.use('/connections-test.html', async (_req, res) => {
          res.setHeader('Content-Type', 'text/html')
          res.end(await vite.transformIndexHtml('/connections-test.html', '<!doctype html><html><body><div id="root"></div><script type="module" src="/__connections-test.jsx"></script></body></html>'))
        })
      },
    }],
  })
  await server.listen()
  origin = server.resolvedUrls!.local[0]!.replace(/\/$/, '')
  browser = await chromium.launch({ channel: process.env.PLAYWRIGHT_CHANNEL ?? 'msedge', headless: true })
}, 30000)
beforeEach(async () => {
  requests = []
  handlers = new Map()
  errors = []
  page = await browser.newPage()
  page.on('pageerror', (error) => errors.push(error.message))
  await page.route('**/api/**', async (route) => {
    const path = new URL(route.request().url()).pathname
    const body = route.request().postDataJSON()
    requests.push({ path, body })
    const handler = handlers.get(path)?.shift()
    if (handler) return handler(route)
    if (route.request().method() === 'PUT') return respond(route, { ...provider(path.split('/').at(-1)), ...body, models: body.modelConfigs.map((m: { id: string }) => m.id) })
    if (route.request().method() === 'DELETE') return respond(route, {})
    return respond(route, { error: `Unexpected fixture request ${path}` }, 500)
  })
})
afterEach(async () => { await page?.close(); expect(errors).toEqual([]) })
afterAll(async () => { await browser?.close(); await server?.close() })

describe('ConnectionsPage delayed requests', () => {
  test('card fetch merges into the newest queued list without restoring removed or edited models', async () => {
    await open()
    const fetch = hold('/api/providers/fetch-models')
    await fetchButton().click()
    await fetch.started
    const save = hold('/api/providers/p')
    await page.getByRole('switch', { name: '启用模型 a', exact: true }).click()
    await save.started
    await page.getByRole('button', { name: '移除模型 b', exact: true }).click()
    fetch.release({ body: { matchedCount: 0, fallbackCount: 0, models: [model('a'), model('b'), model('remote')], note: 'fixture models fetched' } })
    await page.waitForTimeout(100)
    save.release({ body: { ...provider(), modelConfigs: [{ ...model('a'), enabled: false }, model('b')] } })
    await browserExpect(page.getByRole('switch', { name: '启用模型 remote', exact: true })).toBeVisible()
    await browserExpect(page.getByRole('switch', { name: '启用模型 a', exact: true })).not.toBeChecked()
    await browserExpect(page.getByRole('switch', { name: '启用模型 b', exact: true })).toHaveCount(0)
    await browserExpect(fetchButton()).toBeEnabled()
    const writes = requests.filter((request) => request.path === '/api/providers/p')
    expect(writes.at(-1)?.body.modelConfigs.map((m: { id: string; enabled: boolean }) => [m.id, m.enabled])).toEqual([['a', false], ['remote', true]])
  })

  for (const field of ['protocol', 'baseUrl', 'apiKey'] as const) {
    test(`dialog ${field} change invalidates the same-session fetch and allows a new fetch`, async () => {
      await open()
      await page.getByRole('button', { name: '编辑 p', exact: true }).click()
      const old = hold('/api/providers/fetch-models')
      await dialog().getByRole('button', { name: '一键抓取 /models', exact: true }).click()
      await old.started
      if (field === 'protocol') {
        await dialog().getByRole('combobox').click()
        await page.getByRole('option', { name: 'Google Gemini', exact: false }).click()
      } else {
        await dialog().getByLabel(field === 'baseUrl' ? 'Base URL' : 'API Key', { exact: true }).fill(field === 'baseUrl' ? 'https://new-fixture.invalid' : 'new-fixture-key')
      }
      const next = hold('/api/providers/fetch-models')
      await dialog().getByRole('button', { name: '一键抓取 /models', exact: true }).click({ timeout: 1500 })
      await next.started
      old.release({ body: { matchedCount: 0, fallbackCount: 0, models: [model('obsolete')], note: 'obsolete success' } })
      await page.waitForTimeout(100)
      await browserExpect(dialog().getByRole('button', { name: '抓取中…', exact: true })).toBeDisabled()
      await releaseFetch(next, ['fresh'])
      await browserExpect(dialog().getByRole('switch', { name: '启用模型 obsolete', exact: true })).toHaveCount(0)
      await browserExpect(dialog().getByRole('switch', { name: '启用模型 fresh', exact: true })).toBeVisible()
      await browserExpect(page.getByText('obsolete success', { exact: true })).toHaveCount(0)
    })
  }

  test('a card fetch does not write after provider deletion', async () => {
    await open()
    const fetch = hold('/api/providers/fetch-models')
    await fetchButton().click()
    await fetch.started
    await page.getByRole('button', { name: '删除 p', exact: true }).click()
    await page.getByRole('alertdialog').getByRole('button', { name: '确认移除', exact: true }).click()
    await browserExpect(page.getByRole('button', { name: '编辑 p', exact: true })).toHaveCount(0)
    await releaseFetch(fetch)
    expect(requests.filter((request) => request.path === '/api/providers/p' && request.body)).toEqual([])
  })

  test('provider save waits for queued card save and an older fetch cannot restore the old configuration', async () => {
    await open()
    const fetch = hold('/api/providers/fetch-models')
    await fetchButton().click()
    await fetch.started
    const cardSave = hold('/api/providers/p')
    await page.getByRole('switch', { name: '启用模型 a', exact: true }).click()
    await cardSave.started
    await page.getByRole('button', { name: '编辑 p', exact: true }).click()
    await dialog().getByLabel('显示名称', { exact: true }).fill('changed provider')
    await dialog().getByLabel('API Key', { exact: true }).fill('synthetic-new-key')
    const fullSave = hold('/api/providers/p')
    await dialog().getByRole('button', { name: '保存提供商', exact: true }).click()
    await browserExpect(dialog().getByLabel('API Key', { exact: true })).toBeDisabled()
    fetch.release({ body: { matchedCount: 0, fallbackCount: 0, models: [model('obsolete')], note: 'obsolete success' } })
    cardSave.release({ body: { ...provider(), modelConfigs: [{ ...model('a'), enabled: false }, model('b')] } })
    await fullSave.started
    const writes = requests.filter((req) => req.path === '/api/providers/p')
    expect(writes).toHaveLength(2)
    expect(writes[1]?.body.name).toBe('changed provider')
    expect(writes[1]?.body.apiKey).toBe('synthetic-new-key')
    expect(writes[1]?.body.modelConfigs[0].enabled).toBe(false)
    fullSave.release({ status: 500, body: { error: 'provider save failed' } })
    await browserExpect(page.getByText('provider save failed', { exact: true })).toBeVisible()
    await browserExpect(dialog().getByLabel('API Key', { exact: true })).toHaveValue('synthetic-new-key')
    await browserExpect(dialog().getByLabel('显示名称', { exact: true })).toHaveValue('changed provider')
    await browserExpect(page.getByText('obsolete success', { exact: true })).toHaveCount(0)
    await dialog().getByRole('button', { name: '保存提供商', exact: true }).click()
    await browserExpect(dialog()).toHaveCount(0)
    await browserExpect(page.getByRole('button', { name: '编辑 changed provider', exact: true })).toBeVisible()
    expect(requests.filter((req) => req.path === '/api/providers/p')).toHaveLength(3)
  })

  test('obsolete dialog failures cannot clear a new request or display an error', async () => {
    await open()
    await page.getByRole('button', { name: '编辑 p', exact: true }).click()
    const old = hold('/api/providers/fetch-models')
    await dialog().getByRole('button', { name: '一键抓取 /models', exact: true }).click()
    await old.started
    await dialog().getByLabel('API Key', { exact: true }).fill('new-fixture-key')
    const next = hold('/api/providers/fetch-models')
    await dialog().getByRole('button', { name: '一键抓取 /models', exact: true }).click()
    await next.started
    old.release({ status: 500, body: { error: 'obsolete credential failure' } })
    await page.waitForTimeout(100)
    await browserExpect(dialog().getByRole('button', { name: '抓取中…', exact: true })).toBeDisabled()
    await browserExpect(page.getByText('obsolete credential failure', { exact: true })).toHaveCount(0)
    await releaseFetch(next, ['fresh'])
    await browserExpect(dialog().getByRole('switch', { name: '启用模型 fresh', exact: true })).toBeVisible()
  })

  test('two card requests keep independent loading state and merge into their own providers', async () => {
    await open([provider('p'), provider('q')])
    await page.getByRole('button', { name: /模型.*2/ }).last().click()
    const first = hold('/api/providers/fetch-models')
    const second = hold('/api/providers/fetch-models')
    await fetchButton().first().click()
    await first.started
    await browserExpect(fetchButton()).toHaveCount(1)
    await fetchButton().click()
    await second.started
    await browserExpect(page.getByRole('button', { name: '抓取中…', exact: true })).toHaveCount(2)
    first.release({ body: { matchedCount: 0, fallbackCount: 0, models: [model('p-only')], note: 'p done' } })
    await browserExpect(page.getByRole('switch', { name: '启用模型 p-only', exact: true })).toBeVisible()
    // The models are rendered before the first save finishes. Wait for its button to
    // be released before using a single-element assertion on the other pending request.
    const busy = page.getByRole('button', { name: '抓取中…', exact: true })
    await browserExpect(busy).toHaveCount(1)
    await browserExpect(fetchButton()).toBeEnabled()
    await browserExpect(busy).toBeDisabled()
    await releaseFetch(second, ['q-only'])
    await browserExpect(page.getByRole('switch', { name: '启用模型 q-only', exact: true })).toBeVisible()
    const writes = requests.filter((req) => req.path === '/api/providers/p' || req.path === '/api/providers/q')
    expect(writes.find((req) => req.path.endsWith('/p'))?.body.modelConfigs.map((m: { id: string }) => m.id)).toEqual(['a', 'b', 'p-only'])
    expect(writes.find((req) => req.path.endsWith('/q'))?.body.modelConfigs.map((m: { id: string }) => m.id)).toEqual(['a', 'b', 'q-only'])
  })

  test('model save invalidates metadata match and retains the draft on failure', async () => {
    await open()
    await page.getByRole('button', { name: '配置模型 a', exact: true }).click()
    const match = hold('/api/providers/match-model')
    await page.getByRole('button', { name: '匹配 models.dev', exact: true }).click()
    await match.started
    const save = hold('/api/providers/p')
    await page.getByRole('button', { name: '确认', exact: true }).click()
    await save.started
    match.release({ body: { ...model('a'), displayName: 'obsolete matched name' } })
    await page.waitForTimeout(100)
    save.release({ status: 500, body: { error: 'fixture save failed' } })
    await browserExpect(page.getByText('fixture save failed', { exact: true })).toBeVisible()
    await browserExpect(page.getByLabel('显示名称', { exact: false })).not.toHaveValue('obsolete matched name')
    await browserExpect(page.getByRole('dialog')).toBeVisible()
    await page.getByRole('button', { name: '确认', exact: true }).click()
    await browserExpect(page.getByRole('dialog')).toHaveCount(0)
  })

  test('a failed model rename keeps its draft and retries without duplicating or restoring the original id', async () => {
    await open()
    await page.getByRole('button', { name: '配置模型 a', exact: true }).click()
    await page.getByLabel('模型 ID', { exact: true }).fill('renamed')
    const save = hold('/api/providers/p')
    await page.getByRole('button', { name: '确认', exact: true }).click()
    await save.started
    save.release({ status: 500, body: { error: 'rename failed' } })
    await browserExpect(page.getByText('rename failed', { exact: true })).toBeVisible()
    await browserExpect(page.getByLabel('模型 ID', { exact: true })).toHaveValue('renamed')
    await page.getByRole('button', { name: '确认', exact: true }).click()
    await browserExpect(page.getByRole('dialog')).toHaveCount(0)
    await browserExpect(page.getByRole('switch', { name: '启用模型 renamed', exact: true })).toBeVisible()
    expect(requests.filter((req) => req.path === '/api/providers/p').at(-1)?.body.modelConfigs.map((m: { id: string }) => m.id)).toEqual(['renamed', 'b'])
  })
})

describe('ConnectionsPage account dialog legacy whitelist', () => {
  const channelWrites = (id: string) => requests.filter((req) => req.path === `/api/channels/${id}`)

  test('saving other Telegram fields keeps the legacy account whitelist', async () => {
    const telegram = account('telegram', 'tg-legacy', '-1001,-1002')
    await openChannels([telegram])
    await page.getByRole('button', { name: '配置', exact: true }).click()
    await browserExpect(page.getByLabel(legacyWhitelistLabel, { exact: true })).toHaveValue('-1001,-1002')
    handlers.set('/api/channels/tg-legacy', [async (route) => respond(route, telegram)])
    await page.getByLabel('账号备注名称', { exact: true }).fill('Telegram 改名')
    await page.getByRole('button', { name: '保存账号', exact: true }).click()
    await browserExpect(page.getByRole('dialog')).toHaveCount(0)
    const writes = channelWrites('tg-legacy')
    expect(writes).toHaveLength(1)
    expect(writes[0]?.body.name).toBe('Telegram 改名')
    expect(writes[0]?.body.secondaryValue).toBeNull()
  })

  test('clearing the legacy whitelist submits an empty string and hides it afterwards', async () => {
    const telegram = account('telegram', 'tg-legacy', '-1001')
    await openChannels([telegram])
    await page.getByRole('button', { name: '配置', exact: true }).click()
    await page.getByRole('button', { name: clearWhitelistButton, exact: true }).click()
    handlers.set('/api/channels/tg-legacy', [async (route) => respond(route, { ...telegram, secondaryValue: null })])
    await page.getByRole('button', { name: '保存账号', exact: true }).click()
    await browserExpect(page.getByRole('dialog')).toHaveCount(0)
    expect(channelWrites('tg-legacy')[0]?.body.secondaryValue).toBe('')
    await page.getByRole('button', { name: '配置', exact: true }).click()
    await browserExpect(page.getByLabel(legacyWhitelistLabel, { exact: true })).toHaveCount(0)
  })

  test('a QQ access token is never echoed through the Telegram whitelist field', async () => {
    await openChannels([account('qq', 'qq-main', 'qq-access-token-secret')])
    await page.getByRole('button', { name: '配置', exact: true }).click()
    await browserExpect(page.getByLabel(legacyWhitelistLabel, { exact: true })).toHaveCount(0)
    const secretInputTypes = await page.evaluate(() =>
      Array.from(document.querySelectorAll('input'))
        .filter((input) => input.value === 'qq-access-token-secret')
        .map((input) => input.type)
    )
    expect(secretInputTypes).toEqual(['password'])
  })

  test('clearing a Telegram proxy URL submits an empty string instead of null and saves a replacement', async () => {
    const telegram = { ...account('telegram', 'tg-proxy', null), proxyUrl: 'http://127.0.0.1:7897' }
    await openChannels([telegram])
    await page.getByRole('button', { name: '配置', exact: true }).click()
    await browserExpect(page.getByLabel('代理地址（可选）', { exact: true })).toHaveValue('http://127.0.0.1:7897')
    await page.getByLabel('代理地址（可选）', { exact: true }).fill('')
    handlers.set('/api/channels/tg-proxy', [
      async (route) => respond(route, { ...telegram, proxyUrl: null }),
    ])
    await page.getByRole('button', { name: '保存账号', exact: true }).click()
    await browserExpect(page.getByRole('dialog')).toHaveCount(0)
    expect(channelWrites('tg-proxy')[0]?.body.proxyUrl).toBe('')

    await page.getByRole('button', { name: '配置', exact: true }).click()
    await browserExpect(page.getByLabel('代理地址（可选）', { exact: true })).toHaveValue('')
    await page.getByLabel('代理地址（可选）', { exact: true }).fill('socks5://127.0.0.1:1080')
    handlers.set('/api/channels/tg-proxy', [
      async (route) => respond(route, { ...telegram, proxyUrl: 'socks5://127.0.0.1:1080' }),
    ])
    await page.getByRole('button', { name: '保存账号', exact: true }).click()
    await browserExpect(page.getByRole('dialog')).toHaveCount(0)
    expect(channelWrites('tg-proxy')[1]?.body.proxyUrl).toBe('socks5://127.0.0.1:1080')
  })
})
