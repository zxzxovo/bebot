import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, test } from 'bun:test'
import { expect as bExp, type Browser, type Page } from 'playwright/test'
import type { ViteDevServer } from 'vite'
import { createConservativeGpt56SolDefaults } from './modelPresets'
import { createGate, respondJson, startViteBrowser, type RouteHandler } from './playwrightHarness'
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
let handlers: Map<string, RouteHandler[]>
let errors: string[]

const hold = (path: string) => createGate(handlers, path)
const btn = (name: string | RegExp, root: Page | ReturnType<Page['getByRole']> = page) => root.getByRole('button', { name, exact: typeof name === 'string' })
const sw = (name: string, root: Page | ReturnType<Page['getByRole']> = page) => root.getByRole('switch', { name, exact: true })
const lbl = (name: string, root: Page | ReturnType<Page['getByRole']> = page) => root.getByLabel(name, { exact: true })
const fetchButton = () => btn('一键抓取 /models')
const dialog = () => page.getByRole('dialog').filter({ has: page.getByRole('heading', { name: '编辑模型提供商', exact: true }) })
const fetchBody = (ids: string[], note = 'fixture models fetched') => ({ matchedCount: 0, fallbackCount: 0, models: ids.map(model), note })

async function open(providers = [provider()]) {
  await page.goto(`${origin}/connections-test.html`)
  await page.waitForFunction(() => !!(window as any).setTestProviders, undefined, { timeout: 5000 }).catch(async () => {
    throw new Error(JSON.stringify({ errors, body: await page.locator('body').innerText() }))
  })
  await page.evaluate((value) => (window as any).setTestProviders(value), providers)
  await btn(/模型.*2/).first().click({ timeout: 3000 }).catch(async () => {
    throw new Error(JSON.stringify({ errors, body: await page.locator('body').innerText() }))
  })
}
async function openChannels(channels: ChannelDto[]) {
  await page.goto(`${origin}/connections-test.html`)
  await page.waitForFunction(() => !!(window as any).setTestChannels, undefined, { timeout: 5000 })
  await page.evaluate((value) => (window as any).setTestChannels(value), channels)
}
async function releaseFetch(gate: ReturnType<typeof hold>, ids = ['a', 'b', 'remote']) {
  gate.release({ body: fetchBody(ids) })
  await bExp(page.getByText('抓取中…', { exact: true })).toHaveCount(0)
}

beforeAll(async () => {
  ;({ server, browser, origin } = await startViteBrowser({
    name: 'connections-regression-entry',
    htmlPath: '/connections-test.html',
    virtualId: '/__connections-test.jsx',
    entryCode: `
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
          onUpdateProvider: async (id, req) => { const u = await api.updateProvider(id, req); setProviders(p => p.map(x => x.id === id ? u : x)); return {refresh: {refreshed: false, error: 'fixture role refresh failed'}} },
          onDeleteProvider: async id => { await api.deleteProvider(id); setProviders(p => p.filter(x => x.id !== id)); return {refresh: {refreshed: true, roles: null}} },
          onCreateProvider: async req => { const value = await api.createProvider(req); setProviders(p => [...p, value]); return {value, refresh: {refreshed: true, roles: null}} },
          onTestProvider: async () => ({result: {ok: true, message: ''}, refresh: {refreshed: true, roles: null}}),
          onUpdateRole: async () => {}, onCreateChannel: async () => {throw Error('not used')},
          onUpdateChannel: async (id, req) => { const u = await api.updateChannel(id, req); setChannels(p => p.map(x => x.id === id ? u : x)); return {refresh: {refreshed: true}} },
          onDeleteChannel: async () => {throw Error('not used')},
        }), React.createElement(Toaster))
      }
      createRoot(document.getElementById('root')).render(React.createElement(React.StrictMode, null, React.createElement(ThemeProvider, null, React.createElement(Fixture))))
    `,
  }))
}, 30000)

beforeEach(async () => {
  requests = []; handlers = new Map(); errors = []
  page = await browser.newPage()
  page.on('pageerror', (e) => errors.push(e.message))
  await page.route('**/api/**', async (route) => {
    const path = new URL(route.request().url()).pathname
    const body = route.request().postDataJSON()
    requests.push({ path, body })
    const handler = handlers.get(path)?.shift()
    if (handler) return handler(route)
    if (route.request().method() === 'PUT') return respondJson(route, { body: { ...provider(path.split('/').at(-1)), ...body, models: body.modelConfigs.map((m: { id: string }) => m.id) } })
    if (route.request().method() === 'DELETE') return respondJson(route, { body: {} })
    return respondJson(route, { status: 500, body: { error: `Unexpected fixture request ${path}` } })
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
    await sw('启用模型 a').click()
    await save.started
    await btn('移除模型 b').click()
    fetch.release({ body: fetchBody(['a', 'b', 'remote']) })
    await page.waitForTimeout(100)
    save.release({ body: { ...provider(), modelConfigs: [{ ...model('a'), enabled: false }, model('b')] } })
    await bExp(sw('启用模型 remote')).toBeVisible()
    await bExp(sw('启用模型 a')).not.toBeChecked()
    await bExp(sw('启用模型 b')).toHaveCount(0)
    await bExp(fetchButton()).toBeEnabled()
    const writes = requests.filter((r) => r.path === '/api/providers/p')
    expect(writes.at(-1)?.body.modelConfigs.map((m: { id: string; enabled: boolean }) => [m.id, m.enabled])).toEqual([['a', false], ['remote', true]])
  })

  for (const field of ['protocol', 'baseUrl', 'apiKey'] as const) {
    test(`dialog ${field} change invalidates the same-session fetch and allows a new fetch`, async () => {
      await open()
      await btn('编辑 p').click()
      const old = hold('/api/providers/fetch-models')
      await btn('一键抓取 /models', dialog()).click()
      await old.started
      if (field === 'protocol') {
        await dialog().getByRole('combobox').click()
        await page.getByRole('option', { name: 'Google Gemini', exact: false }).click()
      } else {
        await lbl(field === 'baseUrl' ? 'Base URL' : 'API Key', dialog()).fill(field === 'baseUrl' ? 'https://new-fixture.invalid' : 'new-fixture-key')
      }
      const next = hold('/api/providers/fetch-models')
      await btn('一键抓取 /models', dialog()).click({ timeout: 1500 })
      await next.started
      old.release({ body: fetchBody(['obsolete'], 'obsolete success') })
      await page.waitForTimeout(100)
      await bExp(btn('抓取中…', dialog())).toBeDisabled()
      await releaseFetch(next, ['fresh'])
      await bExp(sw('启用模型 obsolete', dialog())).toHaveCount(0)
      await bExp(sw('启用模型 fresh', dialog())).toBeVisible()
      await bExp(page.getByText('obsolete success', { exact: true })).toHaveCount(0)
    })
  }

  test('a card fetch does not write after provider deletion', async () => {
    await open()
    const fetch = hold('/api/providers/fetch-models')
    await fetchButton().click()
    await fetch.started
    await btn('删除 p').click()
    await btn('确认移除', page.getByRole('alertdialog')).click()
    await bExp(btn('编辑 p')).toHaveCount(0)
    await releaseFetch(fetch)
    expect(requests.filter((r) => r.path === '/api/providers/p' && r.body)).toEqual([])
  })

  test('provider save waits for queued card save and an older fetch cannot restore the old configuration', async () => {
    await open()
    const fetch = hold('/api/providers/fetch-models')
    await fetchButton().click()
    await fetch.started
    const cardSave = hold('/api/providers/p')
    await sw('启用模型 a').click()
    await cardSave.started
    await btn('编辑 p').click()
    await lbl('显示名称', dialog()).fill('changed provider')
    await lbl('API Key', dialog()).fill('synthetic-new-key')
    const fullSave = hold('/api/providers/p')
    await btn('保存提供商', dialog()).click()
    await bExp(lbl('API Key', dialog())).toBeDisabled()
    fetch.release({ body: fetchBody(['obsolete'], 'obsolete success') })
    cardSave.release({ body: { ...provider(), modelConfigs: [{ ...model('a'), enabled: false }, model('b')] } })
    await fullSave.started
    const writes = requests.filter((r) => r.path === '/api/providers/p')
    expect(writes).toHaveLength(2)
    expect(writes[1]?.body.name).toBe('changed provider')
    expect(writes[1]?.body.apiKey).toBe('synthetic-new-key')
    expect(writes[1]?.body.modelConfigs[0].enabled).toBe(false)
    fullSave.release({ status: 500, body: { error: 'provider save failed' } })
    await bExp(page.getByText('provider save failed', { exact: true })).toBeVisible()
    await bExp(lbl('API Key', dialog())).toHaveValue('synthetic-new-key')
    await bExp(lbl('显示名称', dialog())).toHaveValue('changed provider')
    await bExp(page.getByText('obsolete success', { exact: true })).toHaveCount(0)
    await btn('保存提供商', dialog()).click()
    await bExp(dialog()).toHaveCount(0)
    await bExp(btn('编辑 changed provider')).toBeVisible()
    expect(requests.filter((r) => r.path === '/api/providers/p')).toHaveLength(3)
  })

  test('obsolete dialog failures cannot clear a new request or display an error', async () => {
    await open()
    await btn('编辑 p').click()
    const old = hold('/api/providers/fetch-models')
    await btn('一键抓取 /models', dialog()).click()
    await old.started
    await lbl('API Key', dialog()).fill('new-fixture-key')
    const next = hold('/api/providers/fetch-models')
    await btn('一键抓取 /models', dialog()).click()
    await next.started
    old.release({ status: 500, body: { error: 'obsolete credential failure' } })
    await page.waitForTimeout(100)
    await bExp(btn('抓取中…', dialog())).toBeDisabled()
    await bExp(page.getByText('obsolete credential failure', { exact: true })).toHaveCount(0)
    await releaseFetch(next, ['fresh'])
    await bExp(sw('启用模型 fresh', dialog())).toBeVisible()
  })

  test('two card requests keep independent loading state and merge into their own providers', async () => {
    await open([provider('p'), provider('q')])
    await btn(/模型.*2/).last().click()
    const first = hold('/api/providers/fetch-models')
    const second = hold('/api/providers/fetch-models')
    await fetchButton().first().click()
    await first.started
    await bExp(fetchButton()).toHaveCount(1)
    await fetchButton().click()
    await second.started
    await bExp(btn('抓取中…')).toHaveCount(2)
    first.release({ body: fetchBody(['p-only'], 'p done') })
    await bExp(sw('启用模型 p-only')).toBeVisible()
    const busy = btn('抓取中…')
    await bExp(busy).toHaveCount(1)
    await bExp(fetchButton()).toBeEnabled()
    await bExp(busy).toBeDisabled()
    await releaseFetch(second, ['q-only'])
    await bExp(sw('启用模型 q-only')).toBeVisible()
    const writes = requests.filter((r) => r.path === '/api/providers/p' || r.path === '/api/providers/q')
    expect(writes.find((r) => r.path.endsWith('/p'))?.body.modelConfigs.map((m: { id: string }) => m.id)).toEqual(['a', 'b', 'p-only'])
    expect(writes.find((r) => r.path.endsWith('/q'))?.body.modelConfigs.map((m: { id: string }) => m.id)).toEqual(['a', 'b', 'q-only'])
  })

  test('model save invalidates metadata match and retains the draft on failure', async () => {
    await open()
    await btn('配置模型 a').click()
    const match = hold('/api/providers/match-model')
    await btn('匹配 models.dev').click()
    await match.started
    const save = hold('/api/providers/p')
    await btn('确认').click()
    await save.started
    match.release({ body: { ...model('a'), displayName: 'obsolete matched name' } })
    await page.waitForTimeout(100)
    save.release({ status: 500, body: { error: 'fixture save failed' } })
    await bExp(page.getByText('fixture save failed', { exact: true })).toBeVisible()
    await bExp(page.getByLabel('显示名称', { exact: false })).not.toHaveValue('obsolete matched name')
    await bExp(page.getByRole('dialog')).toBeVisible()
    await btn('确认').click()
    await bExp(page.getByRole('dialog')).toHaveCount(0)
  })

  test('a failed model rename keeps its draft and retries without duplicating or restoring the original id', async () => {
    await open()
    await btn('配置模型 a').click()
    await lbl('模型 ID').fill('renamed')
    const save = hold('/api/providers/p')
    await btn('确认').click()
    await save.started
    save.release({ status: 500, body: { error: 'rename failed' } })
    await bExp(page.getByText('rename failed', { exact: true })).toBeVisible()
    await bExp(lbl('模型 ID')).toHaveValue('renamed')
    await btn('确认').click()
    await bExp(page.getByRole('dialog')).toHaveCount(0)
    await bExp(sw('启用模型 renamed')).toBeVisible()
    expect(requests.filter((r) => r.path === '/api/providers/p').at(-1)?.body.modelConfigs.map((m: { id: string }) => m.id)).toEqual(['renamed', 'b'])
  })
})

describe('ConnectionsPage account dialog legacy whitelist', () => {
  const channelWrites = (id: string) => requests.filter((r) => r.path === `/api/channels/${id}`)
  const replyCh = (id: string, body: ChannelDto) => handlers.set(`/api/channels/${id}`, [async (r) => respondJson(r, { body })])

  test('saving other Telegram fields keeps the legacy account whitelist', async () => {
    const telegram = account('telegram', 'tg-legacy', '-1001,-1002')
    await openChannels([telegram])
    await btn('配置').click()
    await bExp(lbl(legacyWhitelistLabel)).toHaveValue('-1001,-1002')
    replyCh('tg-legacy', telegram)
    await lbl('账号备注名称').fill('Telegram 改名')
    await btn('保存账号').click()
    await bExp(page.getByRole('dialog')).toHaveCount(0)
    const writes = channelWrites('tg-legacy')
    expect(writes).toHaveLength(1)
    expect(writes[0]?.body.name).toBe('Telegram 改名')
    expect(writes[0]?.body.secondaryValue).toBeNull()
  })

  test('clearing the legacy whitelist submits an empty string and hides it afterwards', async () => {
    const telegram = account('telegram', 'tg-legacy', '-1001')
    await openChannels([telegram])
    await btn('配置').click()
    await btn(clearWhitelistButton).click()
    replyCh('tg-legacy', { ...telegram, secondaryValue: null })
    await btn('保存账号').click()
    await bExp(page.getByRole('dialog')).toHaveCount(0)
    expect(channelWrites('tg-legacy')[0]?.body.secondaryValue).toBe('')
    await btn('配置').click()
    await bExp(lbl(legacyWhitelistLabel)).toHaveCount(0)
  })

  test('a QQ access token is never echoed through the Telegram whitelist field', async () => {
    await openChannels([account('qq', 'qq-main', 'qq-access-token-secret')])
    await btn('配置').click()
    await bExp(lbl(legacyWhitelistLabel)).toHaveCount(0)
    expect(await page.evaluate(() => Array.from(document.querySelectorAll('input')).filter((i) => i.value === 'qq-access-token-secret').map((i) => i.type))).toEqual(['password'])
  })

  test('clearing a Telegram proxy URL submits an empty string instead of null and saves a replacement', async () => {
    const telegram = { ...account('telegram', 'tg-proxy', null), proxyUrl: 'http://127.0.0.1:7897' }
    await openChannels([telegram])
    await btn('配置').click()
    await bExp(lbl('代理地址（可选）')).toHaveValue('http://127.0.0.1:7897')
    await lbl('代理地址（可选）').fill('')
    replyCh('tg-proxy', { ...telegram, proxyUrl: null })
    await btn('保存账号').click()
    await bExp(page.getByRole('dialog')).toHaveCount(0)
    expect(channelWrites('tg-proxy')[0]?.body.proxyUrl).toBe('')
    await btn('配置').click()
    await bExp(lbl('代理地址（可选）')).toHaveValue('')
    await lbl('代理地址（可选）').fill('socks5://127.0.0.1:1080')
    replyCh('tg-proxy', { ...telegram, proxyUrl: 'socks5://127.0.0.1:1080' })
    await btn('保存账号').click()
    await bExp(page.getByRole('dialog')).toHaveCount(0)
    expect(channelWrites('tg-proxy')[1]?.body.proxyUrl).toBe('socks5://127.0.0.1:1080')
  })
})
