import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, setDefaultTimeout, test } from 'bun:test'
import { chromium, expect as browserExpect, type Browser, type Page, type Route } from 'playwright/test'
import { createServer, type ViteDevServer } from 'vite'
import { defaultRolePolicy } from './modelRolePolicy'
import { createConservativeGpt56SolDefaults } from './modelPresets'
import type { ChannelDto, ChatMessageDto, ConversationDto, ModelRoleDto, ProviderDto, ToolConfigFieldDto, ToolSettingDto } from '@/types/domain'
import type { RestorePreviewDto } from '@/types/generated/RestorePreviewDto'
import type { RestoreStatusDto } from '@/types/generated/RestoreStatusDto'

setDefaultTimeout(15_000)

const conversation = (id: string): ConversationDto => ({
  id, title: `会话 ${id}`, channel: 'web', isGroup: false,
  participants: [], lastMessagePreview: '', updatedAt: '',
})
const message = (id: string, content: string, senderRole = 'assistant'): ChatMessageDto => ({
  id, content, senderRole, conversationId: 'a', senderName: senderRole === 'user' ? '你' : 'BeBot',
  sentAt: '', memoryRefs: [], toolCalls: [], attachments: [], replyTo: null,
  senderHandle: null, deliveryStatus: null,
})
const channel: ChannelDto = {
  id: 'test-channel', kind: 'telegram', name: '本地测试渠道', status: 'connected', enabled: true,
  accountLabel: '', summary: '', endpointOrTokenMasked: '', hasSecret: true,
  secondaryLabel: null, secondaryValue: null, proxyUrl: null, lastError: null,
}
const role: ModelRoleDto = { role: 'chat', label: '主聊天', hint: '', providerId: 'p', model: 'm', policy: defaultRolePolicy() }
const model = createConservativeGpt56SolDefaults('fixture-model', 'manual')
const provider: ProviderDto = {
  id: 'p', name: '本地测试提供商', protocol: 'openai_completions', baseUrl: 'https://fixture.invalid',
  apiKeyMasked: '', status: 'ok', models: [model.id], modelConfigs: [model],
}
const frame = (event: string, data: unknown) => `event: ${event}\ndata: ${JSON.stringify(data)}\n\n`

type Reply = { body: unknown; status?: number; contentType?: string }
type Handler = (route: Route) => Promise<void>

let server: ViteDevServer
let browser: Browser
let page: Page
let origin: string
let defaults: Record<string, unknown>
let calls: string[]
let writes: Array<{ key: string; raw: string }>
let queued: Map<string, Handler[]>
let pageErrors: string[]

function respond(route: Route, reply: Reply) {
  return route.fulfill({
    status: reply.status ?? 200,
    contentType: reply.contentType ?? 'application/json',
    body: reply.contentType ? String(reply.body) : JSON.stringify(reply.body),
  })
}
function enqueue(key: string, reply: Reply) {
  queued.set(key, [...(queued.get(key) ?? []), (route) => respond(route, reply)])
}
function hold(key: string) {
  let arrived!: () => void
  let release!: (reply: Reply) => void
  const started = new Promise<void>((resolve) => { arrived = resolve })
  const response = new Promise<Reply>((resolve) => { release = resolve })
  queued.set(key, [...(queued.get(key) ?? []), async (route) => {
    arrived()
    await respond(route, await response).catch(() => {})
  }])
  return { started, release }
}
async function openApp() {
  await page.goto(`${origin}/behavior.html`)
  await page.getByRole('textbox', { name: '消息输入框' }).waitFor({ timeout: 4000 }).catch(async () => {
    throw new Error(JSON.stringify({ body: await page.locator('body').innerText(), pageErrors, calls }))
  })
}
async function send(text: string) {
  await page.getByRole('textbox', { name: '消息输入框' }).fill(text)
  await page.getByRole('button', { name: '发送消息', exact: true }).click()
}
async function navigate(name: string) {
  await page.getByRole('navigation', { name: '主导航' }).getByRole('button', { name, exact: true }).click()
}
async function upload() {
  await page.locator('input[type=file]').setInputFiles({ name: 'test.png', mimeType: 'image/png', buffer: Buffer.from('fixture') })
}
async function deferImageReads() {
  await page.addInitScript(() => {
    const original = FileReader.prototype.readAsDataURL
    const reads: Array<() => Promise<void>> = []
    Object.assign(window, { finishImageReads: () => Promise.all(reads.splice(0).map((read) => read())) })
    FileReader.prototype.readAsDataURL = function (file) {
      reads.push(() => new Promise<void>((resolve) => {
        this.addEventListener('loadend', () => resolve(), { once: true })
        original.call(this, file)
      }))
    }
  })
}
async function finishImageReads() {
  await page.evaluate(() => (window as unknown as { finishImageReads(): Promise<void> }).finishImageReads())
}
async function finishResponse(path: string, release: () => void) {
  const response = page.waitForResponse((response) => new URL(response.url()).pathname === path)
  release()
  await (await response).finished()
  await page.evaluate(() => new Promise<void>((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve()))))
}
async function createProvider() {
  await navigate('连接')
  await page.getByRole('button', { name: '添加提供商', exact: true }).first().click()
  await page.getByLabel('显示名称', { exact: true }).fill(provider.name)
  await page.getByLabel('Base URL', { exact: true }).fill(provider.baseUrl)
  enqueue('POST /api/providers/fetch-models', {
    body: { models: [model], matchedCount: 0, fallbackCount: 1, note: '' },
  })
  await page.getByRole('button', { name: '一键抓取 /models', exact: true }).click()
  await browserExpect(page.getByRole('switch', { name: `启用模型 ${model.id}`, exact: true })).toBeVisible()
  defaults['GET /api/providers'] = [provider]
  enqueue('POST /api/providers', { body: provider })
  await page.getByRole('button', { name: '保存提供商', exact: true }).click()
  await browserExpect(page.getByRole('dialog')).toHaveCount(0)
}

beforeAll(async () => {
  server = await createServer({
    configFile: new URL('../../vite.config.ts', import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, '$1'),
    server: { host: '127.0.0.1', port: 4173 },
    plugins: [{
      name: 'local-behavior-entry',
      resolveId(id) { if (id === '/__frontend-test-entry.jsx') return '\0frontend-test-entry.jsx' },
      load(id) {
        if (id !== '\0frontend-test-entry.jsx') return
        return `
          import React from 'react'
          import { createRoot } from 'react-dom/client'
          import App from '/src/App.tsx'
          import { ThemeProvider } from '/src/lib/theme.tsx'
          import { TooltipProvider } from '/src/components/ui/tooltip.tsx'
          import { Toaster } from '/src/components/ui/sonner.tsx'
          import '/src/index.css'
          const root = createRoot(document.getElementById('root'))
          root.render(React.createElement(React.StrictMode, null,
            React.createElement(ThemeProvider, null, React.createElement(TooltipProvider, null,
              React.createElement(App), React.createElement(Toaster)))))
          window.unmountTestApp = () => root.unmount()
        `
      },
      configureServer(vite) {
        vite.middlewares.use('/api', (_req, res) => res.writeHead(503).end())
        vite.middlewares.use('/behavior.html', async (_req, res) => {
          res.setHeader('Content-Type', 'text/html')
          res.end(await vite.transformIndexHtml('/behavior.html', '<!doctype html><html><body><div id="root"></div><script type="module" src="/__frontend-test-entry.jsx"></script></body></html>'))
        })
      },
    }],
  })
  await server.listen()
  origin = server.resolvedUrls!.local[0]!.replace(/\/$/, '')
  browser = await chromium.launch({ channel: process.env.PLAYWRIGHT_CHANNEL ?? 'msedge', headless: true })
}, 30000)

beforeEach(async () => {
  calls = []
  writes = []
  queued = new Map()
  pageErrors = []
  defaults = {
    'GET /api/auth/me': { authenticated: true, needsSetup: false },
    'GET /api/providers': [], 'GET /api/model-roles': [role],
    'GET /api/channels': [channel], 'GET /api/conversations': [conversation('a'), conversation('b')],
    'GET /api/memory/people': [], 'GET /api/memory/lore': [], 'GET /api/memory/episodes': [],
    'GET /api/soul': { botName: 'BeBot' }, 'GET /api/chat-policies': {},
    'GET /api/memory-digest': {}, 'GET /api/tools': [], 'GET /api/routines': [],
    'GET /api/conversations/a/messages': [], 'GET /api/conversations/b/messages': [],
    'POST /api/conversations/delete': { deletedConversations: 1, deletedPeople: 0, deletedLore: 0, deletedEpisodes: 0 },
  }
  page = await browser.newPage()
  page.on('pageerror', (error) => pageErrors.push(error.message))
  await page.route('**/api/**', async (route) => {
    const url = new URL(route.request().url())
    const key = `${route.request().method()} ${url.pathname}`
    calls.push(key)
    if (key.startsWith('PUT ')) writes.push({ key, raw: route.request().postData() ?? '' })
    const handler = queued.get(key + url.search)?.shift() ?? queued.get(key)?.shift()
    if (handler) return handler(route)
    if (key in defaults) return respond(route, { body: defaults[key] })
    return respond(route, { status: 500, body: { error: `Unexpected local request ${key}` } })
  })
})
afterEach(async () => {
  await page?.close()
  expect(pageErrors).toEqual([])
})
afterAll(async () => {
  await browser?.close()
  await server?.close()
})

describe('backup and restore in SystemPage', () => {
  const statusKey = 'GET /api/system/restore/status'
  const previewKey = 'POST /api/system/restore/preview'
  const confirmKey = 'POST /api/system/restore/confirm'
  const cancelKey = 'POST /api/system/restore/cancel'
  const idle: RestoreStatusDto = { pendingId: null, lastBackup: null, restoreError: null }
  const pending: RestoreStatusDto = { ...idle, pendingId: 'fixture-preview' }
  const packagePreview: RestorePreviewDto = {
    id: 'fixture-preview', withMedia: true, conversationsCount: 3, messagesCount: 42,
    peopleCount: 5, loreCount: 4, episodesCount: 6, routinesCount: 2,
    mediaCount: 12, missingMediaCount: 7,
  }
  const backupBytes = 'SQLite fixture bytes'
  const restore = () => page.getByRole('region', { name: '从备份恢复' })
  const chooseFile = () => restore().getByLabel('选择备份文件')
  const uploadButton = () => restore().getByRole('button', { name: '上传并校验', exact: true })
  const password = () => restore().getByLabel('当前服务器的管理员密码')
  const confirmButton = () => restore().getByRole('button', { name: /^确认恢复|^提交中/ })
  const refreshButton = () => restore().getByRole('button', { name: '刷新恢复状态', exact: true })
  const cancelPending = () => restore().getByRole('button', { name: '取消等待重启的恢复' })

  async function openSystem() {
    defaults[statusKey] ??= idle
    defaults['GET /api/system/status'] = {
      version: 'fixture', uptimeLabel: '1s', dbSizeLabel: '1 KB', mediaCount: 0,
      conversationsCount: 0, messagesCount: 0, peopleCount: 0, loreCount: 0,
      episodesCount: 0, routinesCount: 0, channels: [], recentLogs: [],
    }
    await openApp()
    const mobileNav = page.getByRole('button', { name: '打开导航' })
    if (await mobileNav.isVisible()) await mobileNav.click()
    await navigate('系统')
  }

  async function choose(name: string) {
    await chooseFile().setInputFiles({ name, mimeType: 'application/octet-stream', buffer: Buffer.from(backupBytes) })
  }

  async function preview(name = 'fixture.bebot', body = packagePreview) {
    enqueue(previewKey, { body })
    await choose(name)
    await uploadButton().click()
    await browserExpect(restore().getByText(/校验通过/)).toBeVisible()
  }

  async function assertRestoreWrite(route: Route, contentType: string) {
    const headers = await route.request().allHeaders()
    expect(headers['x-bebot-restore']).toBe('1')
    expect(headers['content-type']).toBe(contentType)
    expect(headers.cookie).toContain('fixture_session=local-test')
  }

  test('downloads both formats with native navigation and server filenames', async () => {
    await openSystem()
    await page.context().addCookies([{ name: 'fixture_session', value: 'local-test', url: origin }])
    for (const [path, name, label] of [
      ['/api/system/backup', 'fixture-backup.db', '下载备份（.db）'],
      ['/api/system/backup/full', 'fixture-package.bebot', '下载迁移包（.bebot）'],
    ] as const) {
      const downloadEvent = page.waitForEvent('download')
      let requestCount = 0
      await page.context().route(`${origin}${path}`, async (route) => {
        requestCount += 1
        expect(route.request().method()).toBe('GET')
        expect(route.request().isNavigationRequest()).toBe(true)
        const headers = await route.request().allHeaders()
        expect(headers.cookie).toContain('fixture_session=local-test')
        expect(headers['x-bebot-restore']).toBeUndefined()
        await route.fulfill({
          body: backupBytes, contentType: 'application/octet-stream',
          headers: { 'content-disposition': `attachment; filename="${name}"` },
        })
      })
      await page.getByRole('link', { name: label }).click()
      const download = await downloadEvent
      expect(download.suggestedFilename()).toBe(name)
      expect(await Bun.file(await download.path()).text()).toBe(backupBytes)
      expect(requestCount).toBe(1)
    }
    await browserExpect(restore()).toBeVisible()
    await browserExpect(page.getByText(/凭据.*不要分享.*HTTPS/)).toBeVisible()
  })

  test('previews a package as a raw File, rejects a wrong password and never double-confirms on mobile', async () => {
    await page.setViewportSize({ width: 390, height: 844 })
    await page.context().addCookies([{ name: 'fixture_session', value: 'local-test', url: origin }])
    await page.addInitScript(() => {
      const fetchImpl = window.fetch
      window.fetch = (input, init) => {
        if (input === '/api/system/restore/preview' && !(init?.body instanceof File)) {
          throw new Error('Restore preview must pass the File directly')
        }
        return fetchImpl(input, init)
      }
    })
    await openSystem()
    queued.set(previewKey, [async (route) => {
      await assertRestoreWrite(route, 'application/octet-stream')
      expect(route.request().postDataBuffer()?.toString()).toBe(backupBytes)
      await respond(route, { body: packagePreview })
    }])
    await choose('fixture.bebot')
    await uploadButton().click()
    await browserExpect(restore().getByText(/含图片迁移包/)).toBeVisible()
    await browserExpect(restore().locator('dl > div')).toHaveText([
      '对话3', '消息42', '人物5', '群梗4', '话题6', '定时任务2', '可用图片12', '缺失图片7',
    ])
    await browserExpect(restore().getByText(/缺失的图片无法/)).toBeVisible()
    await browserExpect(restore().getByText(/不是合并.*密码会保留/)).toBeVisible()
    expect(await restore().evaluate((element) => element.scrollWidth)).toBe(await restore().evaluate((element) => element.clientWidth))
    expect((await confirmButton().boundingBox())?.height).toBeGreaterThanOrEqual(44)

    queued.set(confirmKey, [async (route) => {
      await assertRestoreWrite(route, 'application/json')
      expect(route.request().postDataJSON()).toEqual({ id: packagePreview.id, currentPassword: 'wrong-fixture' })
      await respond(route, { status: 400, body: { error: '当前密码不正确：不可显示的凭据字段' } })
    }])
    await password().fill('wrong-fixture')
    await password().press('Enter')
    await browserExpect(restore().getByRole('alert')).toHaveText('当前管理员密码不正确，请重新输入。')
    await browserExpect(password()).toHaveValue('')

    const confirm = hold(confirmKey)
    await password().fill('correct-fixture')
    const request = page.waitForRequest((req) => req.method() === 'POST' && req.url().endsWith('/restore/confirm'))
    // Two submit events in the same browser task, before React re-renders.
    await confirmButton().evaluate((button) => {
      const form = (button as HTMLButtonElement).form!
      const input = form.querySelector('input')!
      const value = input.value
      form.dispatchEvent(new SubmitEvent('submit', { bubbles: true, cancelable: true }))
      input.value = value
      form.dispatchEvent(new SubmitEvent('submit', { bubbles: true, cancelable: true }))
      input.value = ''
    })
    await confirm.started
    expect((await request).postDataJSON()).toEqual({ id: packagePreview.id, currentPassword: 'correct-fixture' })
    await browserExpect(confirmButton()).toBeDisabled()
    await browserExpect(password()).toHaveValue('')
    await browserExpect(refreshButton()).toBeDisabled()
    await browserExpect(restore().getByRole('button', { name: '丢弃预览' })).toBeDisabled()
    confirm.release({ body: pending })
    await browserExpect(restore().getByText(/恢复已安排，等待重启/)).toBeVisible()
    await browserExpect(restore().getByText(/原服务器.*重新登录.*本地旧实例已下线/)).toBeVisible()
    await browserExpect(confirmButton()).toHaveCount(0)
    expect(calls.filter((call) => call === confirmKey)).toHaveLength(2)

    defaults[statusKey] = { ...idle, lastBackup: 'bebot-before-restore.db' }
    await refreshButton().click()
    await browserExpect(restore().getByText(/最近一次导入成功.*同一目录/)).toBeVisible()
    await browserExpect(restore().getByText('bebot-before-restore.db', { exact: true })).toBeVisible()
    await browserExpect(cancelPending()).toHaveCount(0)
  })

  test('previews a legacy .db and discards it, then expires an unconfirmed preview', async () => {
    await page.clock.install()
    await page.context().addCookies([{ name: 'fixture_session', value: 'local-test', url: origin }])
    await openSystem()
    await preview('legacy.db', { ...packagePreview, withMedia: false, mediaCount: 0, missingMediaCount: 1 })
    await browserExpect(restore().getByText(/仅数据库备份/)).toBeVisible()
    await browserExpect(restore().getByText(/旧 .db 备份不包含图片/)).toBeVisible()
    await password().fill('not-submitted')
    queued.set(cancelKey, [async (route) => {
      await assertRestoreWrite(route, 'application/json')
      expect(route.request().postDataJSON()).toEqual({ id: packagePreview.id })
      await respond(route, { body: idle })
    }])
    await restore().getByRole('button', { name: '丢弃预览' }).click()
    await browserExpect(restore().getByText(/已丢弃预览/)).toBeVisible()
    await browserExpect(password()).toHaveCount(0)
    await preview()
    await page.clock.fastForward(15 * 60_000 + 1000)
    await browserExpect(restore().getByRole('alert')).toHaveText(/预览已过期/)
    await browserExpect(chooseFile()).toBeEnabled()
    expect(calls.filter((key) => key === confirmKey)).toHaveLength(0)
  })

  test('shows a failed startup, retries status after a cancel error and cancels the pending import', async () => {
    const failed = { ...pending, restoreError: '暂时无法替换数据库文件。' }
    defaults[statusKey] = failed
    await openSystem()
    await browserExpect(restore().getByRole('alert')).toHaveText(/应用恢复失败：暂时无法替换数据库文件。.*下次重启会重试/)
    await browserExpect(chooseFile()).toHaveCount(0)
    const cancel = hold(cancelKey)
    await cancelPending().click()
    await cancel.started
    await browserExpect(restore().getByRole('button', { name: '取消中…' })).toBeDisabled()
    cancel.release({ status: 500, body: { error: 'internal-fixture-details' } })
    await browserExpect(restore().getByText(/未收到取消结果/)).toBeVisible()
    await browserExpect(restore().getByText(/internal-fixture-details/)).toHaveCount(0)
    await cancelPending().click({ trial: true })
    const request = page.waitForRequest((req) => req.method() === 'POST' && req.url().endsWith('/restore/cancel'))
    enqueue(cancelKey, { body: idle })
    await cancelPending().click()
    expect((await request).postDataJSON()).toEqual({ id: pending.pendingId })
    await browserExpect(restore().getByText(/已取消等待重启的恢复/)).toBeVisible()
    await browserExpect(chooseFile()).toBeEnabled()
    await browserExpect(restore().getByRole('alert')).toHaveCount(0)
  })

  test('rejects invalid and oversized selections locally, and can retry after server validation fails', async () => {
    await page.addInitScript(() => {
      const size = Object.getOwnPropertyDescriptor(Blob.prototype, 'size')!.get!
      Object.defineProperty(File.prototype, 'size', {
        get(this: File) { return this.name === 'oversized.bebot' ? 1024 ** 3 + 1 : size.call(this) },
      })
    })
    await openSystem()
    await choose('not-a-backup.txt')
    await browserExpect(restore().getByRole('alert')).toHaveText('请选择非空的 .db 或 .bebot 备份。')
    await browserExpect(uploadButton()).toBeDisabled()
    await choose('oversized.bebot')
    await browserExpect(restore().getByRole('alert')).toHaveText('备份文件不能超过 1 GiB。')
    await browserExpect(uploadButton()).toBeDisabled()
    expect(calls.filter((call) => call === previewKey)).toHaveLength(0)

    enqueue(previewKey, { status: 422, body: { error: 'invalid-db-internal-details' } })
    await choose('fixture.db')
    await uploadButton().click()
    await browserExpect(restore().getByRole('alert')).toHaveText(/无法校验备份/)
    await browserExpect(uploadButton()).toBeEnabled()
    await browserExpect(restore().getByText(/invalid-db-internal-details/)).toHaveCount(0)
    await preview()
    await browserExpect(restore().getByRole('alert')).toHaveCount(0)
  })

  test('handles a proxy 413, server-side expiry and an unknown confirm result without blindly retrying', async () => {
    await openSystem()
    enqueue(previewKey, { status: 413, body: '<html>proxy-fixture-error</html>', contentType: 'text/html' })
    await choose('fixture.bebot')
    await uploadButton().click()
    await browserExpect(restore().getByRole('alert')).toHaveText(/413.*反向代理/)
    await browserExpect(uploadButton()).toBeEnabled()
    await browserExpect(restore().getByText(/proxy-fixture-error/)).toHaveCount(0)

    await preview()
    enqueue(confirmKey, { status: 404, body: { error: '预览不存在' } })
    await password().fill('expired-fixture')
    await confirmButton().click()
    await browserExpect(restore().getByRole('alert')).toHaveText(/预览已过期/)
    await browserExpect(chooseFile()).toBeEnabled()

    await preview()
    enqueue(confirmKey, { status: 502, body: { error: 'unknown-fixture-result' } })
    enqueue(statusKey, { status: 502, body: { error: 'unavailable-fixture-status' } })
    await password().fill('possibly-sent-fixture')
    await confirmButton().click()
    await browserExpect(restore().getByText(/恢复状态未知/)).toBeVisible()
    await browserExpect(restore().getByRole('alert')).toHaveText(/未收到确认结果/)
    await browserExpect(confirmButton()).toBeDisabled()
    await browserExpect(password()).toHaveValue('')
    defaults[statusKey] = pending
    await refreshButton().click()
    await browserExpect(cancelPending()).toBeEnabled()
    await browserExpect(confirmButton()).toHaveCount(0)
    expect(calls.filter((key) => key === confirmKey)).toHaveLength(2)
  })
})

describe('model role policies in ConnectionsPage', () => {
  const target = (model: string) => ({ providerId: 'p', model })
  const memory = { ...role, role: 'memory', label: '记忆总结', model: null, providerId: null }
  const image = { ...role, role: 'image', label: '生图', model: 'draw' }
  const save = () => page.getByRole('button', { name: '保存配置', exact: true })
  const advanced = (label: string) => page.getByRole('button', { name: `${label}高级配置` })
  async function setup() {
    const modelConfigs = [
      ...['m', 'b', 'c'].map((id) => ({ ...model, id, displayName: id, inputModalities: id === 'c' ? ['text'] : ['text', 'image'] })),
      { ...model, id: 'vision', inputModalities: ['image'] },
      { ...model, id: 'disabled', enabled: false },
      { ...model, id: 'draw', category: 'image', outputModalities: ['image'] },
    ]
    defaults['GET /api/providers'] = [{ ...provider, name: 'P', modelConfigs }]
    await openApp()
    await navigate('连接')
  }

  test('orders fallbacks, saves an independent memory policy and preserves a draft on safe errors', async () => {
    defaults['GET /api/model-roles'] = [role, memory, image]
    await setup()
    await advanced('记忆总结').click()
    const add = page.getByRole('combobox', { name: '添加回退模型' })
    await add.click()
    expect(await page.getByRole('option').allTextContents()).toEqual(['P / b', 'P / c', 'P / vision'])
    await page.getByRole('option', { name: 'P / b' }).click()
    await add.click()
    await browserExpect(page.getByRole('option', { name: 'P / b' })).toHaveCount(0)
    await page.getByRole('option', { name: 'P / c' }).click()
    await page.getByRole('button', { name: '上移回退模型 2' }).click()
    await page.getByLabel('图片转述（可选）').click()
    await browserExpect(page.getByRole('option')).toHaveText(['不启用转述', 'P / m', 'P / b', 'P / vision'])
    await page.getByRole('option', { name: 'P / b' }).click()
    await page.getByLabel('额外重试（轮）').fill('6')
    await browserExpect(save()).toBeDisabled()
    await page.getByLabel('额外重试（轮）').fill('1')
    await page.getByLabel('总预算（秒）').fill('10')
    await browserExpect(page.getByText(/最多尝试 6 次，单次最多 10 秒/)).toBeVisible()
    enqueue('PUT /api/model-roles', { status: 400, body: { error: 'credential-fixture-secret' } })
    await save().click()
    await browserExpect(page.getByText(/记忆总结」保存失败/)).toBeVisible()
    await browserExpect(page.getByText(/credential-fixture-secret/)).toHaveCount(0)
    const policy = { ...memory.policy, retryCount: 1, totalTimeoutSecs: 10, fallbacks: [target('c'), target('b')], visionModel: target('b') }
    enqueue('PUT /api/model-roles', { body: [role, { ...memory, policy }, image] })
    const request = page.waitForRequest((req) => req.method() === 'PUT')
    await save().click()
    expect((await request).postDataJSON()).toEqual({ role: 'memory', providerId: null, model: null, policy })
    await browserExpect(save()).toBeDisabled()
    await advanced('记忆总结').click()
    await advanced('生图').click()
    await browserExpect(page.getByText(/重复计费/)).toBeVisible()
    await browserExpect(page.getByLabel('图片转述（可选）')).toHaveCount(0)
  })

  test('removes stale entries and keeps the complete saved policy on a primary model change', async () => {
    const policy = { ...role.policy, retryCount: 2, retryDelayMs: 0, fallbacks: [target('b')], visionModel: target('m') }
    defaults['GET /api/model-roles'] = [{ ...role, policy: { ...policy, visionModel: target('gone'), fallbacks: [target('gone'), target('b')] } }]
    await setup()
    await advanced('主聊天').click()
    await page.getByRole('button', { name: '移除回退模型 1' }).click()
    await browserExpect(save()).toBeDisabled()
    await page.getByLabel('图片转述（可选）').click()
    await page.getByRole('option', { name: 'P / m' }).click()
    enqueue('PUT /api/model-roles', { body: [{ ...role, policy }] })
    const update = page.waitForRequest((req) => req.method() === 'PUT')
    await save().click()
    expect((await update).postDataJSON()).toEqual({ role: 'chat', providerId: 'p', model: 'm', policy })
    await browserExpect(page.getByText('已保存「主聊天」配置')).toBeVisible()
    await page.getByRole('combobox', { name: '主聊天主模型' }).click()
    enqueue('PUT /api/model-roles', { body: [{ ...role, policy, model: 'c' }] })
    const request = page.waitForRequest((req) => req.method() === 'PUT')
    await page.getByRole('option', { name: 'c', exact: true }).click()
    expect((await request).postDataJSON()).toEqual({ role: 'chat', providerId: 'p', model: 'c', policy })
  })
})

describe('real App and ChatPage with local HTTP fixtures', () => {
  test.each([true, false])('fills a non-overlapping window after switching (exhausted: %s)', async (exhausted) => {
    const latest = 'GET /api/conversations/a/messages'
    const all = Array.from({ length: 300 }, (_, index) => message(`gap-${index + 1}`, `Window row ${index + 1}`))
    defaults[latest] = all.slice(50, 150)
    defaults['GET /api/conversations/b/messages'] = [{ ...message('b-only', 'Other chat only'), conversationId: 'b' }]
    await openApp()
    const scroller = page.getByTestId('message-scroll')
    const load = page.getByRole('button', { name: '加载更早消息', exact: true })
    const select = (id: string) => page.getByRole('button').filter({ hasText: `会话 ${id}` }).first().click()
    if (exhausted) {
      enqueue(`${latest}?before_id=gap-51&limit=100`, { body: all.slice(0, 50) })
      await load.click()
      await browserExpect(scroller.locator('article')).toHaveCount(150)
      await browserExpect(load).toHaveCount(0)
    }
    await select('b')
    await browserExpect(scroller.getByText('Other chat only')).toHaveCount(1)
    defaults[latest] = all.slice(200)
    await select('a')
    await browserExpect(scroller.getByText('Window row 300', { exact: true })).toHaveCount(1)
    await browserExpect(scroller.getByText('Other chat only')).toHaveCount(0)
    await browserExpect(scroller.getByText('Window row 151', { exact: true })).toHaveCount(0)

    const gap = hold(`${latest}?before_id=gap-201&limit=100`)
    await load.click()
    await gap.started
    gap.release({ body: all.slice(100, 200) })
    if (!exhausted) {
      enqueue(`${latest}?before_id=gap-51&limit=100`, { body: all.slice(0, 50) })
      await load.click()
    }
    await browserExpect(scroller.locator('article')).toHaveCount(300)
    expect(await scroller.locator('article').evaluateAll((rows) => rows.map((row) => row.textContent?.match(/Window row \d+/)?.[0])))
      .toEqual(all.map((msg) => msg.content))
    await browserExpect(load).toHaveCount(0)
  })

  test('slow polling completes across ticks without displacing loaded history or blocking a foreground refresh', async () => {
    await page.clock.install()
    const latest = 'GET /api/conversations/a/messages'
    const all = Array.from({ length: 107 }, (_, index) => message(`slow-${index}`, `Slow row ${index}`))
    defaults[latest] = all.slice(2, 102)
    await openApp()
    const scroller = page.getByTestId('message-scroll')
    await browserExpect(scroller.getByText('Slow row 101', { exact: true })).toHaveCount(1)
    enqueue(`${latest}?before_id=slow-2&limit=100`, { body: all.slice(0, 2) })
    await page.getByRole('button', { name: '加载更早消息', exact: true }).click()
    const anchor = scroller.getByText('Slow row 2', { exact: true })
    await browserExpect(scroller.getByText('Slow row 0', { exact: true })).toHaveCount(1)
    const top = (await anchor.boundingBox())!.y

    const list = 'GET /api/conversations'
    const listCount = () => calls.filter((key) => key === list).length
    const initialLists = listCount()
    const slowList = hold(list)
    const slowMessages = hold(latest)
    await page.clock.runFor(5000)
    await slowList.started
    await page.clock.runFor(6000)
    expect(listCount()).toBe(initialLists + 1)
    slowList.release({ body: [{ ...conversation('a'), title: 'Slow list applied' }, conversation('b')] })
    await slowMessages.started
    await browserExpect(page.getByRole('heading', { name: 'Slow list applied', exact: true })).toBeVisible()
    await page.clock.runFor(5000)
    expect(listCount()).toBe(initialLists + 1)
    slowMessages.release({ body: all.slice(3, 103) })
    await browserExpect(scroller.getByText('Slow row 102', { exact: true })).toHaveCount(1)
    expect(Math.abs((await anchor.boundingBox())!.y - top)).toBeLessThanOrEqual(1)

    const stale = hold(latest)
    await page.clock.runFor(5000)
    await stale.started
    const failedSend = hold('POST /api/conversations/a/messages')
    await send('Foreground reconciliation')
    await failedSend.started
    await page.clock.runFor(5000)
    await browserExpect(scroller.getByText('Foreground reconciliation', { exact: true })).toHaveCount(1)
    defaults[latest] = all.slice(6)
    failedSend.release({ status: 500, body: { error: 'fixture send failure' } })
    await browserExpect(scroller.getByText('Slow row 106', { exact: true })).toHaveCount(1)
    await finishResponse('/api/conversations/a/messages', () => stale.release({
      body: [...all.slice(4, 103), message('stale', 'Stale poll row')],
    }))
    await browserExpect(scroller.getByText('Stale poll row', { exact: true })).toHaveCount(0)
    await browserExpect(scroller.getByText('Slow row 0', { exact: true })).toHaveCount(1)
    await browserExpect(scroller.getByText('Slow row 106', { exact: true })).toHaveCount(1)
  })

  test('returning to chat refreshes immediately and a poll cannot replace that read', async () => {
    await page.clock.install()
    const latest = 'GET /api/conversations/a/messages'
    const readCount = () => calls.filter((key) => key === latest).length
    defaults[latest] = [message('base', 'Cached before leaving')]
    await openApp()
    const scroller = page.getByTestId('message-scroll')
    await browserExpect(scroller.getByText('Cached before leaving')).toHaveCount(1)

    const stale = hold(latest)
    await page.clock.runFor(5000)
    await stale.started
    await navigate('连接')
    const refresh = hold(latest)
    await navigate('对话')
    await refresh.started
    const count = readCount()
    await page.clock.runFor(6000)
    expect(readCount()).toBe(count)
    await finishResponse('/api/conversations/a/messages', () => refresh.release({
      body: [...defaults[latest] as ChatMessageDto[], message('fresh', 'Refreshed on return')],
    }))
    await browserExpect(scroller.getByText('Refreshed on return')).toHaveCount(1)
    await finishResponse('/api/conversations/a/messages', () => stale.release({
      body: [message('base', 'Cached before leaving'), message('stale', 'Stale hidden poll')],
    }))
    await browserExpect(scroller.getByText('Stale hidden poll')).toHaveCount(0)
    await browserExpect(scroller.getByText('Refreshed on return')).toHaveCount(1)
  })

  test('loading older history preserves the anchor and new messages through real polling', async () => {
    const latest = 'GET /api/conversations/a/messages'
    const all = Array.from({ length: 103 }, (_, index) => message(`m${index}`, `历史消息 ${index}`))
    defaults['GET /api/conversations'] = [{ ...conversation('a'), channel: 'telegram' }, conversation('b')]
    defaults[latest] = all.slice(1, 101)
    const older = hold(`${latest}?before_id=m1&limit=100`)
    await openApp()
    const scroller = page.getByTestId('message-scroll')
    const existing = scroller.getByText('历史消息 1', { exact: true })
    const anchorTop = async () => (await existing.boundingBox())!.y
    await page.getByRole('button', { name: '加载更早消息', exact: true }).click()
    await older.started
    const anchor = await anchorTop()
    defaults[latest] = all.slice(2, 102)
    await browserExpect(scroller.getByText('历史消息 101', { exact: true })).toHaveCount(1, { timeout: 7000 })
    expect(Math.abs(await anchorTop() - anchor)).toBeLessThanOrEqual(1)
    older.release({ body: [{ ...all[0]!, deliveryStatus: 'failed' }] })
    await browserExpect(scroller.getByText('历史消息 0', { exact: true })).toHaveCount(1)
    expect(Math.abs(await anchorTop() - anchor)).toBeLessThanOrEqual(1)
    await browserExpect(scroller.locator('article').filter({ hasText: '历史消息 0' }).getByText('发送失败')).toBeVisible()
    await browserExpect(page.getByRole('button', { name: '加载更早消息', exact: true })).toHaveCount(0)

    defaults[latest] = all.slice(3)
    const pollsBefore = calls.filter((key) => key === latest).length
    await page.waitForTimeout(10_750)
    expect(calls.filter((key) => key === latest).length - pollsBefore).toBeGreaterThanOrEqual(2)
    await browserExpect(scroller.locator('article')).toHaveCount(103)
    await browserExpect(scroller.getByText('历史消息 0', { exact: true })).toHaveCount(1)
    await browserExpect(scroller.getByText('历史消息 102', { exact: true })).toHaveCount(1)
    expect(Math.abs(await anchorTop() - anchor)).toBeLessThanOrEqual(1)
  }, 30_000)

  test('platform live stream shows right-side thinking, progressive reveal, auto-scroll and failure dismissal', async () => {
    const initial = Array.from({ length: 24 }, (_, index) => ({
      ...message(`m${index}`, `旧消息 ${index}`),
      senderRole: 'user',
      senderName: '群友',
    }))
    defaults['GET /api/conversations'] = [{ ...conversation('a'), channel: 'qq', isGroup: true }, conversation('b')]
    defaults['GET /api/conversations/a/messages'] = initial

    const sse = (event: string, data: unknown) => `event: ${event}\ndata: ${JSON.stringify(data)}\n\n`
    const doneMessage = {
      ...message('bot-live-1', '流式回复完成'),
      senderRole: 'assistant',
      senderName: 'BeBot',
    }
    const liveKey = 'GET /api/conversations/a/live'
    queued.set(liveKey, [
      // First connection: thinking -> streaming -> error -> stays visible until dismissed
      async (route) => route.fulfill({
        status: 200,
        contentType: 'text/event-stream; charset=utf-8',
        body: [
          sse('snapshot', {
            conversationId: 'a',
            runId: 'run-1',
            phase: 'thinking',
            text: '',
            tools: [],
            error: null,
          }),
          sse('delta', { runId: 'run-1', delta: '流式回复' }),
          sse('delta', { runId: 'run-1', delta: '完成' }),
          sse('done', { runId: 'run-1', message: doneMessage }),
          sse('snapshot', {
            conversationId: 'a',
            runId: 'run-2',
            phase: 'thinking',
            text: '',
            tools: [],
            error: null,
          }),
          sse('delta', { runId: 'run-2', delta: '半截回复' }),
          sse('error', { runId: 'run-2', error: '模型网关超时' }),
        ].join(''),
      }),
    ])

    await openApp()
    const scroller = page.getByTestId('message-scroll')
    // Done message arrived via live SSE and auto-scrolled into view at the bottom.
    await browserExpect(scroller.getByText('流式回复完成', { exact: true })).toHaveCount(1)
    // Subsequent failure renders on the right side with partial text and alert, and can be dismissed.
    const liveBubble = scroller.locator('[data-live-side="right"][data-live-reply="error"]')
    await browserExpect(liveBubble).toBeVisible()
    await browserExpect(liveBubble.getByText('半截回复')).toBeVisible()
    await browserExpect(liveBubble.getByRole('alert')).toContainText('模型网关超时')
    const distanceFromBottom = await scroller.evaluate(
      (el) => el.scrollHeight - el.clientHeight - el.scrollTop
    )
    expect(distanceFromBottom).toBeLessThanOrEqual(4)
    await liveBubble.getByRole('button', { name: '关闭失败提示', exact: true }).click()
    await browserExpect(liveBubble).toHaveCount(0)
  })

  test('safe Markdown and the mobile sheet survive a late history response after switching', async () => {
    await page.setViewportSize({ width: 390, height: 844 })
    const latest = 'GET /api/conversations/a/messages'
    defaults[latest] = [
      ...Array.from({ length: 99 }, (_, index) => message(`m${index}`, `消息 ${index}`)),
      {
        ...message('md', [
          '**粗体** 与 `行内代码`', '', '- 列表项', '', '```js', 'const code = 1', '```', '',
          '[普通链接](https://fixture.invalid/page)',
          '[不安全链接](javascript:void(0))',
          '![本地图](/api/media/fixture.png)',
          '![外链图](https://fixture.invalid/remote.png)',
          '![协议相对图](//fixture.invalid/relative.png)', '',
          '<img src="https://fixture.invalid/raw.png" alt="原始 HTML">',
        ].join('\n')),
        attachments: [{
          url: 'https://fixture.invalid/attachment.png', filename: '远程附件', mimeType: 'image/png', sizeBytes: 100,
        }],
      },
    ]
    defaults['GET /api/conversations/b/messages'] = [{ ...message('b', '窄屏会话内容'), conversationId: 'b' }]
    const externalRequests: string[] = []
    await page.route('https://fixture.invalid/**', (route) => {
      externalRequests.push(route.request().url())
      return route.abort()
    })
    await page.route('**/api/media/fixture.png', (route) => route.fulfill({
      contentType: 'image/png',
      body: Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jqfsAAAAASUVORK5CYII=', 'base64'),
    }))
    const pending = hold(`${latest}?before_id=m0&limit=100`)
    await openApp()
    const scroller = page.getByTestId('message-scroll')
    await browserExpect(scroller.locator('strong')).toHaveText('粗体')
    await browserExpect(scroller.locator('p code')).toHaveText('行内代码')
    await browserExpect(scroller.locator('pre code')).toHaveText('const code = 1')
    await browserExpect(scroller.getByRole('listitem')).toHaveText('列表项')
    await browserExpect(scroller.getByRole('link', { name: '普通链接' })).toHaveAttribute('target', '_blank')
    await browserExpect(scroller.getByText('不安全链接', { exact: false })).toBeVisible()
    await browserExpect(scroller.getByRole('link', { name: '不安全链接' })).toHaveCount(0)
    await browserExpect(scroller.getByRole('link', { name: '远程附件（打开图片）' })).toHaveAttribute('href', 'https://fixture.invalid/attachment.png')
    await browserExpect(scroller.getByRole('link', { name: '外链图（打开图片）' })).toHaveAttribute('rel', 'noopener noreferrer')
    await browserExpect(scroller.getByRole('link', { name: '协议相对图（打开图片）' })).toHaveAttribute('href', '//fixture.invalid/relative.png')
    await browserExpect(scroller.locator('img')).toHaveCount(1)
    await browserExpect.poll(() => scroller.getByRole('img', { name: '本地图' }).evaluate((img: HTMLImageElement) => img.naturalWidth)).toBe(1)

    await page.getByRole('button', { name: '加载更早消息', exact: true }).click()
    await pending.started
    const drawer = page.getByRole('dialog', { name: '会话列表' })
    const openDrawer = () => page.getByRole('button', { name: '打开会话列表' }).click()
    await openDrawer()
    await browserExpect(drawer).toBeVisible()
    const cancellation = page.waitForEvent('requestfailed', {
      predicate: (request) => new URL(request.url()).searchParams.get('before_id') === 'm0',
    })
    await drawer.getByRole('button').filter({ hasText: '会话 b' }).click()
    await cancellation
    await browserExpect(drawer).toHaveCount(0)
    await browserExpect(scroller.getByText('窄屏会话内容')).toBeVisible()
    await openDrawer()
    await drawer.getByRole('button').filter({ hasText: '会话 a' }).click()
    pending.release({ body: [message('stale', '迟到历史不应出现')] })
    await browserExpect(drawer).toHaveCount(0)
    await browserExpect(page.getByRole('heading', { name: '会话 a' })).toBeVisible()
    await browserExpect(scroller.getByText('迟到历史不应出现')).toHaveCount(0)
    enqueue(`${latest}?before_id=m0&limit=100`, { body: [message('retried', '重试加载的历史')] })
    await page.getByRole('button', { name: '加载更早消息', exact: true }).click()
    await browserExpect(scroller.getByText('重试加载的历史')).toHaveCount(1)
    expect(externalRequests).toEqual([])
  })
  test('missing historical Markdown images and attachments show text without a broken link', async () => {
    const url = '/api/media/missing.png'
    const inline = '/api/media/missing-inline.png'
    defaults['GET /api/conversations/a/messages'] = [{
      ...message('restored', `历史消息 ![旧图片](${inline}) ![重复图片](${url})`),
      attachments: [{ url, filename: '旧附件', mimeType: 'image/png', sizeBytes: 68 }],
    }]
    for (const missing of [url, inline]) {
      await page.route(`**${missing}`, (route) => route.fulfill({ status: 404 }))
    }

    await openApp()
    const history = page.getByTestId('message-scroll')
    await browserExpect(history.getByText('历史消息', { exact: false }).first()).toBeVisible()
    await browserExpect(history.getByText('旧图片（图片不可用）', { exact: true })).toBeVisible()
    await browserExpect(history.getByText('旧附件（图片不可用）', { exact: true })).toBeVisible()
    await browserExpect(history.getByText('重复图片', { exact: false })).toHaveCount(0)
    for (const missing of [url, inline]) {
      await browserExpect(history.locator(`a[href="${missing}"], img[src="${missing}"]`)).toHaveCount(0)
    }
  })

  test('a switched conversation stays at its newest message after async content grows', async () => {
    const distanceFromBottom = () => page.getByTestId('message-scroll').evaluate((scroller) =>
      scroller.scrollHeight - scroller.clientHeight - scroller.scrollTop
    )
    await openApp()
    await page.route('**/api/media/delayed-image.png', async (route) => {
      await new Promise((resolve) => setTimeout(resolve, 100))
      await route.fulfill({
        contentType: 'image/svg+xml',
        body: '<svg xmlns="http://www.w3.org/2000/svg" width="160" height="600"></svg>',
      })
    })
    const pending = hold('GET /api/conversations/b/messages')
    await page.getByRole('button').filter({ hasText: '会话 b' }).first().click()
    await pending.started
    pending.release({
      body: Array.from({ length: 30 }, (_, index) => ({
        ...message(`b${index}`, `会话 b 消息 ${index}`),
        conversationId: 'b',
        ...(index === 29 ? {
          attachments: [{ url: '/api/media/delayed-image.png', filename: 'late.png', mimeType: 'image/svg+xml', sizeBytes: 100 }],
        } : {}),
      })),
    })
    await browserExpect(page.locator('article').filter({ hasText: '会话 b 消息 29' })).toBeVisible()
    await browserExpect.poll(distanceFromBottom).toBeLessThanOrEqual(1)
    await browserExpect.poll(async () => page.locator('img[alt="late.png"]').evaluate((image) => (image as HTMLImageElement).complete)).toBe(true)
    await browserExpect.poll(distanceFromBottom).toBeLessThanOrEqual(1)
    await page.getByTestId('message-scroll').evaluate((scroller) => {
      scroller.scrollTop = 0
      scroller.dispatchEvent(new Event('scroll'))
    })
    expect(await distanceFromBottom()).toBeGreaterThan(100)
    await page.evaluate(() => window.dispatchEvent(new Event('resize')))
    await page.waitForTimeout(100)
    expect(await distanceFromBottom()).toBeGreaterThan(100)
  })

  test('a failed send removes its bubble even when reconciliation fails', async () => {
    await openApp()
    enqueue('POST /api/conversations/a/messages', { status: 500, body: { error: 'synthetic failure' } })
    enqueue('GET /api/conversations/a/messages', { status: 500, body: { error: 'synthetic reload failure' } })
    await send('失败草稿')
    await browserExpect(page.getByRole('textbox', { name: '消息输入框' })).toHaveText('失败草稿')
    await browserExpect(page.locator('article')).toHaveCount(0)
  })

  test('an old reconciliation preserves the next request bubble with repeated text', async () => {
    await openApp()
    enqueue('POST /api/conversations/a/messages', { status: 500, body: { error: 'first failed' } })
    const oldReload = hold('GET /api/conversations/a/messages')
    await send('相同文字')
    await oldReload.started
    const nextSend = hold('POST /api/conversations/a/messages')
    await send('相同文字')
    await nextSend.started
    oldReload.release({ body: [] })
    await browserExpect(page.getByRole('textbox', { name: '消息输入框' })).toHaveAttribute('aria-disabled', 'true')
    await browserExpect(page.locator('article').filter({ hasText: '相同文字' })).toHaveCount(1)
    nextSend.release({ body: frame('done', message('next', '第二次完成')), contentType: 'text/event-stream' })
    await browserExpect(page.getByRole('textbox', { name: '消息输入框' })).toHaveAttribute('aria-disabled', 'false')
  })

  test('deletion survives a late polling list and leaves the remaining selection', async () => {
    await page.clock.install()
    await openApp()
    const oldList = hold('GET /api/conversations')
    await page.clock.runFor(5000)
    await oldList.started
    await page.getByRole('button', { name: '删除当前对话', exact: true }).click()
    await page.getByRole('dialog').getByRole('button', { name: '确认删除', exact: true }).click()
    await browserExpect(page.getByRole('heading', { name: '会话 b', exact: true })).toBeVisible()
    oldList.release({ body: [conversation('a'), conversation('b')] })
    await browserExpect(page.getByRole('button', { name: '删除「会话 a」', exact: true })).toHaveCount(0)
  })

  test('an expired draft refreshes its original photo; a failed refresh never sends or loses it', async () => {
    const before = new Date('2026-01-01T00:00:00Z')
    await page.clock.setFixedTime(before)
    await openApp()
    const key = 'POST /api/media/upload'
    const submit = 'POST /api/conversations/a/messages'
    const photo = { url: '/api/media/old.png', filename: 'test.png', mimeType: 'image/png', sizeBytes: 7 }
    enqueue(key, { body: photo })
    await upload()
    const button = page.getByRole('button', { name: '发送消息', exact: true })
    await browserExpect(button).toBeEnabled()
    await page.clock.setFixedTime(new Date(before.getTime() + 61 * 60_000))
    enqueue(key, { status: 503, body: { error: '照片暂时无法刷新' } })
    await send('一小时后的图片')
    await browserExpect(page.getByText('照片暂时无法刷新', { exact: false }).first()).toBeVisible()
    await browserExpect(page.getByRole('textbox', { name: '消息输入框' })).toHaveText('一小时后的图片')
    await browserExpect(page.getByRole('button', { name: '移除图片' })).toHaveCount(1)
    expect(calls.filter((call) => call === submit)).toHaveLength(0)
    const renewed = { ...photo, url: '/api/media/renewed.png' }
    enqueue(key, { body: renewed })
    enqueue(submit, { body: frame('done', message('ok', '图片已收到')), contentType: 'text/event-stream' })
    const uploadRequest = page.waitForRequest('**/api/media/upload')
    const messageRequest = page.waitForRequest('**/api/conversations/a/messages', { timeout: 4000 })
    await button.click()
    expect((await uploadRequest).postDataJSON().dataBase64).toBe(Buffer.from('fixture').toString('base64'))
    expect((await messageRequest).postDataJSON().attachments).toEqual([renewed])
    await browserExpect(page.getByText('图片已收到', { exact: true })).toBeVisible()
    expect(calls.filter((call) => call === submit)).toHaveLength(1)
    expect(calls.filter((call) => call === key)).toHaveLength(3)
  })

  test('removing an image before FileReader finishes prevents upload and late errors', async () => {
    await deferImageReads()
    await openApp()
    await upload()
    await page.getByRole('button', { name: '移除图片', exact: true }).click()
    await finishImageReads()
    expect(calls.filter((key) => key === 'POST /api/media/upload')).toEqual([])
    await browserExpect(page.getByText('Unexpected local request', { exact: false })).toHaveCount(0)
  })

  test('a removed upload rejection produces no stale error notification', async () => {
    await openApp()
    const pending = hold('POST /api/media/upload')
    await upload()
    await pending.started
    await page.getByRole('button', { name: '移除图片', exact: true }).click()
    await finishResponse('/api/media/upload', () => pending.release({ status: 500, body: { error: 'obsolete upload error' } }))
    expect(await page.getByText('obsolete upload error', { exact: true }).count()).toBe(0)
  })

  test('an old failed-send reconciliation cannot overwrite the next receipt', async () => {
    await openApp()
    enqueue('POST /api/conversations/a/messages', { status: 500, body: { error: 'first failed' } })
    const oldReload = hold('GET /api/conversations/a/messages')
    await send('第一次')
    await oldReload.started
    enqueue('POST /api/conversations/a/messages', {
      body: frame('done', message('reply', '最新回复')), contentType: 'text/event-stream',
    })
    await send('第二次')
    await browserExpect(page.locator('article').filter({ hasText: '最新回复' })).toHaveCount(1, { timeout: 3000 }).catch(async () => {
      throw new Error(JSON.stringify({ body: await page.locator('body').innerText(), calls, pageErrors }))
    })
    await finishResponse('/api/conversations/a/messages', () => oldReload.release({ body: [message('reply', '过期回复')] }))
    await browserExpect(page.locator('article').filter({ hasText: '最新回复' })).toHaveCount(1)
    await browserExpect(page.locator('article').filter({ hasText: '过期回复' })).toHaveCount(0)
  })

  test.each(['switch', 'unmount', 'delete'] as const)('%s discards a pending image read', async (action) => {
    await deferImageReads()
    await openApp()
    await upload()
    if (action === 'switch') {
      await page.getByRole('button').filter({ hasText: '会话 b' }).first().click()
    } else if (action === 'delete') {
      await page.getByRole('button', { name: '删除当前对话', exact: true }).click()
      await page.getByRole('dialog').getByRole('button', { name: '确认删除', exact: true }).click()
    } else {
      await navigate('连接')
    }
    await finishImageReads()
    expect(calls.filter((key) => key === 'POST /api/media/upload')).toEqual([])
    await navigate('对话')
    if (action !== 'delete') {
      await page.getByRole('button').filter({ hasText: '会话 a' }).first().click()
    }
    await browserExpect(page.getByRole('button', { name: '移除图片', exact: true })).toHaveCount(0)
  })

  test.each(['switch', 'unmount', 'remove'] as const)('%s discards an upload failure without a notification', async (action) => {
    await openApp()
    const pending = hold('POST /api/media/upload')
    await upload()
    await pending.started
    if (action === 'switch') {
      await page.getByRole('button').filter({ hasText: '会话 b' }).first().click()
    } else if (action === 'unmount') {
      await navigate('连接')
    } else {
      await page.getByRole('button', { name: '移除图片', exact: true }).click()
    }
    await finishResponse('/api/media/upload', () => pending.release({ status: 500, body: { error: 'obsolete upload failure' } }))
    expect(await page.getByText('obsolete upload failure', { exact: true }).count()).toBe(0)
  })

  test.each(['switch', 'unmount', 'remove'] as const)('%s discards a successful upload result', async (action) => {
    await openApp()
    const pending = hold('POST /api/media/upload')
    await upload()
    await pending.started
    if (action === 'switch') {
      await page.getByRole('button').filter({ hasText: '会话 b' }).first().click()
    } else if (action === 'unmount') {
      await navigate('连接')
    } else {
      await page.getByRole('button', { name: '移除图片', exact: true }).click()
    }
    const response = page.waitForResponse((response) => response.url().endsWith('/api/media/upload'))
    pending.release({ body: { url: '/api/media/fixture.png', filename: 'test.png', mimeType: 'image/png', sizeBytes: 7 } })
    await (await response).finished()
    await navigate('对话')
    await page.getByRole('button').filter({ hasText: '会话 a' }).first().click()
    await browserExpect(page.getByRole('button', { name: '移除图片', exact: true })).toHaveCount(0)
  })

  test('a current upload failure still notifies and releases its preview once', async () => {
    await page.addInitScript(() => {
      const revoke = URL.revokeObjectURL
      Object.assign(window, { revokedPreviews: [] as string[] })
      URL.revokeObjectURL = (url) => {
        (window as unknown as { revokedPreviews: string[] }).revokedPreviews.push(url)
        revoke.call(URL, url)
      }
    })
    await openApp()
    enqueue('POST /api/media/upload', { status: 500, body: { error: 'current upload failure' } })
    await upload()
    await browserExpect(page.getByText('current upload failure', { exact: true })).toBeVisible()
    await browserExpect(page.getByRole('button', { name: '移除图片', exact: true })).toHaveCount(0)
    await navigate('连接')
    expect(await page.evaluate(() => (window as unknown as { revokedPreviews: string[] }).revokedPreviews.length)).toBe(1)
  })

  test('unmount releases the polling interval and delayed memory refresh', async () => {
    await page.clock.install()
    await page.addInitScript(() => {
      const timeouts = new Set<number>()
      const intervals = new Set<number>()
      Object.assign(window, { appTimers: { timeouts, intervals } })
      const setTimeout = window.setTimeout.bind(window)
      const clearTimeout = window.clearTimeout.bind(window)
      const setInterval = window.setInterval.bind(window)
      const clearInterval = window.clearInterval.bind(window)
      window.setTimeout = (handler, delay, ...args) => {
        if (delay !== 2500 || typeof handler !== 'function') return setTimeout(handler, delay, ...args)
        const id = setTimeout(() => {
          timeouts.delete(id)
          handler(...args)
        }, delay)
        timeouts.add(id)
        return id
      }
      window.clearTimeout = (id) => {
        if (id !== undefined) timeouts.delete(id)
        clearTimeout(id)
      }
      window.setInterval = (handler, delay, ...args) => {
        const id = setInterval(handler, delay, ...args)
        if (delay === 5000) intervals.add(id)
        return id
      }
      window.clearInterval = (id) => {
        if (id !== undefined) intervals.delete(id)
        clearInterval(id)
      }
    })
    const timerCounts = () => page.evaluate(() => {
      const timers = (window as unknown as { appTimers: { timeouts: Set<number>; intervals: Set<number> } }).appTimers
      return [timers.timeouts.size, timers.intervals.size]
    })
    await openApp()
    enqueue('POST /api/conversations/a/messages', {
      body: frame('done', message('done', '已完成')), contentType: 'text/event-stream',
    })
    await send('定时刷新测试')
    await browserExpect(page.getByRole('textbox', { name: '消息输入框' })).toHaveAttribute('aria-disabled', 'false')
    expect(await timerCounts()).toEqual([1, 1])
    await page.evaluate(() => (window as unknown as { unmountTestApp(): void }).unmountTestApp())
    expect(await timerCounts()).toEqual([0, 0])
    const before = [...calls]
    await page.clock.runFor(10000)
    expect(calls).toEqual(before)
  })

  test.each([false, true])('provider create refreshes roles and preserves the saved provider on refresh failure %s', async (failRefresh) => {
    defaults['GET /api/model-roles'] = []
    const oldList = hold('GET /api/providers')
    await openApp()
    await oldList.started
    await browserExpect(page.getByText('尚未指派主聊天模型，配置后即可开始真实对话。')).toBeVisible()
    enqueue('GET /api/model-roles', failRefresh
      ? { status: 500, body: { error: 'role refresh failed' } }
      : { body: [{ ...role, model: model.id }] })
    await createProvider()
    oldList.release({ body: [] })
    await browserExpect(page.getByText(provider.name, { exact: true }).first()).toBeVisible()
    expect(calls.filter((key) => key === 'GET /api/model-roles')).toHaveLength(2)
    if (failRefresh) {
      await browserExpect(page.getByText(/role refresh failed/)).toBeVisible()
    }
    await navigate('对话')
    await browserExpect(page.getByText('尚未指派主聊天模型，配置后即可开始真实对话。')).toHaveCount(failRefresh ? 1 : 0)
  })

  test('deleting a conversation discards its late stream and does not block the remaining one', async () => {
    await openApp()
    const pending = hold('POST /api/conversations/a/messages')
    await send('删除中的请求')
    await pending.started
    await page.getByRole('button', { name: '删除当前对话', exact: true }).click()
    await page.getByRole('dialog').getByRole('button', { name: '确认删除', exact: true }).click()
    await browserExpect(page.getByRole('heading', { name: '会话 b', exact: true })).toBeVisible()
    pending.release({ body: frame('done', message('late', '已删除会话的迟到回复')), contentType: 'text/event-stream' })
    enqueue('POST /api/conversations/b/messages', {
      body: frame('done', { ...message('b-reply', '剩余会话可用'), conversationId: 'b' }), contentType: 'text/event-stream',
    })
    await send('新的请求')
    await browserExpect(page.locator('article').filter({ hasText: '剩余会话可用' })).toHaveCount(1)
    await browserExpect(page.getByRole('button', { name: '删除「会话 a」', exact: true })).toHaveCount(0)
    await browserExpect(page.locator('article').filter({ hasText: '已删除会话的迟到回复' })).toHaveCount(0)
  })

  test.each(['done', 'error'] as const)('the first %s is the only terminal event visible on the page', async (first) => {
    await openApp()
    const done = frame('done', message('terminal', '终态回复'))
    const error = frame('error', { error: '终态失败' })
    enqueue('POST /api/conversations/a/messages', {
      body: first === 'done' ? done + error + done : error + done, contentType: 'text/event-stream',
    })
    await send('终态测试')
    await browserExpect(page.getByRole('textbox', { name: '消息输入框' })).toHaveAttribute('aria-disabled', 'false')
    await browserExpect(page.locator('article').filter({ hasText: '终态回复' })).toHaveCount(first === 'done' ? 1 : 0)
    if (first === 'error') {
      await browserExpect(page.getByText('终态失败', { exact: true })).toBeVisible()
      await browserExpect(page.getByRole('textbox', { name: '消息输入框' })).toHaveText('终态测试')
    } else {
      await browserExpect(page.getByText('终态失败', { exact: true })).toHaveCount(0)
    }
  })

  test('a mounted app refreshes memory once after a completed reply', async () => {
    await page.clock.install()
    await openApp()
    enqueue('POST /api/conversations/a/messages', {
      body: frame('done', message('done', '已完成')), contentType: 'text/event-stream',
    })
    await send('正常定时刷新')
    await browserExpect(page.locator('article').filter({ hasText: '已完成' })).toHaveCount(1)
    const readsBefore = calls.filter((key) => key.startsWith('GET /api/memory/')).length
    await page.clock.runFor(2500)
    await browserExpect.poll(() => calls.filter((key) => key.startsWith('GET /api/memory/')).length).toBe(readsBefore + 3)
  })

  test('channel save invalidates the initial list before applying its response', async () => {
    const oldList = hold('GET /api/channels')
    await openApp()
    await oldList.started
    await navigate('连接')
    await page.getByRole('button', { name: '添加渠道账号', exact: true }).click()
    await page.getByLabel('账号备注名称', { exact: true }).fill('新建测试渠道')
    await page.getByLabel('Bot Token', { exact: true }).fill('synthetic-token')
    const created = { ...channel, id: 'created', name: '新建测试渠道' }
    defaults['GET /api/channels'] = [created]
    enqueue('POST /api/channels', { body: created })
    await page.getByRole('dialog').getByRole('button', { name: '保存账号', exact: true }).click()
    await browserExpect(page.getByRole('switch', { name: '开关 新建测试渠道' })).toBeVisible()
    oldList.release({ body: [] })
    await browserExpect(page.getByRole('switch', { name: '开关 新建测试渠道' })).toBeVisible()
  })
})

describe('web_search provider credentials in SoulPage', () => {
  // The two keys a wrong provider would leak are distinct strings, so any request
  // carrying the other provider's key fails the assertion on its own.
  const TAVILY_KEY = 'tvly-fixture-tavily-key'
  const BRAVE_KEY = 'brave-fixture-brave-key'
  // Labels mirror `WebSearchTool::config_fields` so the page is queried by what a user reads.
  const field = (
    key: string,
    label: string,
    kind: ToolConfigFieldDto['kind'],
    value: string,
    extra: Partial<ToolConfigFieldDto> = {}
  ): ToolConfigFieldDto => ({
    key, label, help: '', kind, value, defaultValue: value, isSet: false,
    options: [], min: null, max: null, unit: null, ...extra,
  })
  const tool = (provider: string, configured = true): ToolSettingDto => ({
    name: 'web_search', label: '联网搜索', description: '', enabled: true, available: configured,
    hint: configured ? null : `请先配置 ${provider === 'searxng' ? 'SearXNG 地址' : provider === 'brave' ? 'Brave API 密钥' : 'Tavily API 密钥'}`,
    config: [
      field('provider', '搜索源', 'select', provider, {
        options: [
          { value: 'free', label: '免费搜索（DuckDuckGo / Bing）' },
          { value: 'tavily', label: 'Tavily' },
          { value: 'brave', label: 'Brave' },
          { value: 'searxng', label: 'SearXNG' },
        ],
      }),
      field('tavily_api_key', 'Tavily API 密钥', 'secret', '', { isSet: provider !== 'tavily' || configured }),
      field('brave_api_key', 'Brave API 密钥', 'secret', '', { isSet: provider !== 'brave' || configured }),
      field('endpoint', 'SearXNG 地址', 'text', provider !== 'searxng' || configured ? 'https://searx.fixture.invalid' : ''),
      field('proxy_url', '搜索代理地址', 'secret', ''),
      field('default_max_results', '默认返回条数', 'number', '5'),
    ],
  })
  const searchWrites = () => writes.filter(({ key }) => key === 'PUT /api/tools/web_search')
  // Answer the save with the state it produced, so a refetch the save triggers agrees with it.
  const saveTool = (next: ToolSettingDto) => {
    defaults['GET /api/tools'] = [next]
    enqueue('PUT /api/tools/web_search', { body: [next] })
  }
  const fieldInput = (name: string) => page.getByLabel(name, { exact: true })
  const secretInput = (name: string) => page.locator(`input[type=password][id$="-${name}"]`)

  async function openSearchConfig(next = tool('tavily')) {
    defaults['GET /api/tools'] = [next]
    await openApp()
    await navigate('灵魂与能力')
    await page.getByRole('tab', { name: '工具与定时' }).click()
    await page.getByRole('button', { name: next.available ? '配置 联网搜索' : '补全搜索配置' }).click()
  }

  test('switching provider never sends the other provider credential', async () => {
    await openSearchConfig()
    // Tavily is selected, so only its own field exists; nothing else can be submitted.
    await browserExpect(fieldInput('Tavily API 密钥')).toBeVisible()
    await browserExpect(fieldInput('Brave API 密钥')).toHaveCount(0)
    await browserExpect(fieldInput('SearXNG 地址')).toHaveCount(0)

    saveTool(tool('tavily'))
    await fieldInput('Tavily API 密钥').fill(TAVILY_KEY)
    await page.getByRole('button', { name: '保存Tavily API 密钥' }).click()
    await browserExpect.poll(() => searchWrites().length).toBe(1)
    expect(JSON.parse(searchWrites()[0]!.raw)).toEqual({ config: { tavily_api_key: TAVILY_KEY } })
    await browserExpect(secretInput('tavily_api_key')).toHaveValue('')

    // A typed-but-unsaved Tavily key must not follow the switch to Brave.
    await fieldInput('Tavily API 密钥').fill('tvly-unsaved-draft')
    saveTool(tool('brave', false))
    await page.getByRole('combobox', { name: '联网搜索：搜索源' }).click()
    await page.getByRole('option', { name: 'Brave', exact: true }).click()
    await browserExpect.poll(() => searchWrites().length).toBe(2)
    expect(JSON.parse(searchWrites()[1]!.raw)).toEqual({ config: { provider: 'brave' } })
    expect(searchWrites()[1]!.raw).not.toContain(TAVILY_KEY)
    expect(searchWrites()[1]!.raw).not.toContain('tvly-unsaved-draft')

    // Brave now shows its own field, still empty: the saved Tavily key was not mixed in.
    await browserExpect(fieldInput('Brave API 密钥')).toBeVisible()
    await browserExpect(fieldInput('Tavily API 密钥')).toHaveCount(0)
    await browserExpect(secretInput('brave_api_key')).toHaveValue('')
    const missingBrave = page.getByText('暂不可用：请先配置 Brave API 密钥', { exact: true })
    await browserExpect(missingBrave).toBeVisible()
    await browserExpect(page.getByRole('button', { name: '去配置', exact: true })).toHaveCount(0)
    saveTool(tool('brave'))
    await fieldInput('Brave API 密钥').fill(BRAVE_KEY)
    await page.getByRole('button', { name: '保存Brave API 密钥' }).click()
    await browserExpect.poll(() => searchWrites().length).toBe(3)
    const braveWrite = searchWrites()[2]!.raw
    expect(JSON.parse(braveWrite)).toEqual({ config: { brave_api_key: BRAVE_KEY } })
    expect(braveWrite).not.toContain(TAVILY_KEY)
    await browserExpect(missingBrave).toHaveCount(0)
    await browserExpect(secretInput('brave_api_key')).toHaveValue('')

    // Switching back keeps the saved Tavily key masked and sends nothing.
    saveTool(tool('tavily'))
    await page.getByRole('combobox', { name: '联网搜索：搜索源' }).click()
    await page.getByRole('option', { name: 'Tavily', exact: true }).click()
    await browserExpect.poll(() => searchWrites().length).toBe(4)
    expect(JSON.parse(searchWrites()[3]!.raw)).toEqual({ config: { provider: 'tavily' } })
    await browserExpect(secretInput('tavily_api_key')).toHaveValue('')
    await browserExpect(secretInput('tavily_api_key')).toHaveAttribute('placeholder', '已设置，留空保留')
  })

  test('a blank secret keeps the saved value and an explicit clear sends null', async () => {
    await openSearchConfig()
    await browserExpect(secretInput('tavily_api_key')).toHaveAttribute('placeholder', '已设置，留空保留')

    // Leaving a set secret blank is not a change: no button, no request.
    await browserExpect(page.getByRole('button', { name: '保存Tavily API 密钥' })).toBeDisabled()
    await fieldInput('Tavily API 密钥').fill('   ')
    await browserExpect(page.getByRole('button', { name: '保存Tavily API 密钥' })).toBeDisabled()
    expect(searchWrites()).toEqual([])

    // Whitespace only is still blank, so it never overwrites the stored key.
    await fieldInput('Tavily API 密钥').press('Enter')
    expect(searchWrites()).toEqual([])

    // An unset secret has no clear button: nothing stored means nothing to clear.
    await browserExpect(page.getByRole('button', { name: '清除搜索代理地址' })).toHaveCount(0)

    // Explicit clear is the only way to drop it, and it sends JSON null, not "".
    saveTool(tool('tavily', false))
    await page.getByRole('button', { name: '清除Tavily API 密钥' }).click()
    await browserExpect.poll(() => searchWrites().length).toBe(1)
    const cleared = searchWrites()[0]!.raw
    expect(cleared).toContain('"tavily_api_key":null')
    expect(JSON.parse(cleared)).toEqual({ config: { tavily_api_key: null } })
    await browserExpect(secretInput('tavily_api_key')).toHaveAttribute('placeholder', '未设置')
    await browserExpect(page.getByRole('button', { name: '清除Tavily API 密钥' })).toHaveCount(0)
    const missingTavily = page.getByText('暂不可用：请先配置 Tavily API 密钥', { exact: true })
    await browserExpect(missingTavily).toBeVisible()
    await browserExpect(page.getByRole('switch', { name: '开关 联网搜索' })).toBeChecked()

    // A cleared secret accepts a new value again.
    saveTool(tool('tavily'))
    await fieldInput('Tavily API 密钥').fill(TAVILY_KEY)
    await page.getByRole('button', { name: '保存Tavily API 密钥' }).click()
    await browserExpect.poll(() => searchWrites().length).toBe(2)
    expect(JSON.parse(searchWrites()[1]!.raw)).toEqual({ config: { tavily_api_key: TAVILY_KEY } })
    await browserExpect(missingTavily).toHaveCount(0)
    await browserExpect(secretInput('tavily_api_key')).toHaveValue('')
  })

  test('a missing SearXNG address can be filled and failed saves keep the draft', async () => {
    await openSearchConfig(tool('searxng', false))
    const missingEndpoint = page.getByText('暂不可用：请先配置 SearXNG 地址', { exact: true })
    await browserExpect(missingEndpoint).toBeVisible()
    await browserExpect(fieldInput('SearXNG 地址')).toHaveValue('')
    await fieldInput('SearXNG 地址').fill('not-a-url')
    enqueue('PUT /api/tools/web_search', {
      status: 400, body: { error: `「SearXNG 地址」取值无效 key=${TAVILY_KEY}` },
    })
    await page.getByRole('button', { name: '保存SearXNG 地址' }).click()
    await browserExpect.poll(() => searchWrites().length).toBe(1)
    // The failure is reported without echoing the server body, and the typed draft survives.
    await browserExpect(page.getByText('保存搜索配置失败，请检查输入后重试')).toBeVisible()
    await browserExpect(page.getByText(TAVILY_KEY)).toHaveCount(0)
    await browserExpect(fieldInput('SearXNG 地址')).toHaveValue('not-a-url')
    await browserExpect(page.getByRole('button', { name: '保存SearXNG 地址' })).toBeEnabled()
    await browserExpect(missingEndpoint).toBeVisible()

    saveTool(tool('searxng'))
    await fieldInput('SearXNG 地址').fill('https://searx.fixture.invalid')
    await page.getByRole('button', { name: '保存SearXNG 地址' }).click()
    await browserExpect(missingEndpoint).toHaveCount(0)

    saveTool(tool('searxng', false))
    await fieldInput('SearXNG 地址').fill('')
    await page.getByRole('button', { name: '保存SearXNG 地址' }).click()
    await browserExpect(missingEndpoint).toBeVisible()
    expect(JSON.parse(searchWrites()[2]!.raw)).toEqual({ config: { endpoint: '' } })
  })
})

describe('person memory timeline edits and deletes in MemoryPage', () => {
  const personA = {
    id: 'p-a', name: '阿甲', nickname: null, relationship: '群友', summary: '', traits: [],
    identities: [], lastSeenAt: '2026-05-01',
  }
  const personB = { ...personA, id: 'p-b', name: '阿乙', lastSeenAt: '2026-05-02' }
  const memory = (id: string, personId: string, eventDate: string, eventText: string) => ({
    id, personId, eventDate, eventText, sourceLabel: null, conversationId: null,
    createdAt: `${eventDate}T09:00:00Z`,
  })
  const dates = () => page.locator('ol li time').allInnerTexts()
  const personButton = (name: string) =>
    page.getByRole('button').filter({ hasText: name }).first()

  async function openTimeline(fixtures: Record<string, ReturnType<typeof memory>[]>) {
    defaults['GET /api/memory/people'] = [personA, personB]
    defaults['GET /api/memory/people/p-a/memories'] = fixtures['p-a'] ?? []
    defaults['GET /api/memory/people/p-b/memories'] = fixtures['p-b'] ?? []
    await openApp()
    await navigate('记忆与人')
    await browserExpect(page.getByRole('heading', { name: '阿甲', exact: true })).toBeVisible()
  }

  test('editing an entry rewrites it and moves it to the corrected date', async () => {
    await openTimeline({
      'p-a': [
        memory('m1', 'p-a', '2026-03-01', '一起熬夜'),
        memory('m2', 'p-a', '2026-03-20', '换了键盘'),
      ],
    })
    expect(await dates()).toEqual(['2026-03-01', '2026-03-20'])

    await page.getByRole('button', { name: '编辑记忆 2026-03-20', exact: true }).click()
    const dialog = page.getByRole('dialog')
    await browserExpect(dialog.getByLabel('日期', { exact: true })).toHaveValue('2026-03-20')
    await dialog.getByLabel('日期', { exact: true }).fill('2026-02-01')
    await dialog.getByLabel('事件与记忆', { exact: true }).fill('换成静音键盘')
    enqueue('PUT /api/memory/people/p-a/memories/m2', {
      body: memory('m2', 'p-a', '2026-02-01', '换成静音键盘'),
    })
    const request = page.waitForRequest((req) => req.method() === 'PUT')
    await dialog.getByRole('button', { name: '保存', exact: true }).click()
    // The write is addressed by the person that owns the entry, not by whoever is on screen.
    expect(new URL((await request).url()).pathname).toBe('/api/memory/people/p-a/memories/m2')
    expect(writes[0]!.raw).toBe(JSON.stringify({ eventDate: '2026-02-01', eventText: '换成静音键盘' }))

    await browserExpect(dialog).toHaveCount(0)
    expect(await dates()).toEqual(['2026-02-01', '2026-03-01'])
    await browserExpect(page.getByText('换成静音键盘', { exact: true })).toBeVisible()
    await browserExpect(page.getByText('换了键盘', { exact: true })).toHaveCount(0)
  })

  test('deleting an entry removes it and says what the remaining snapshots keep', async () => {
    await openTimeline({
      'p-a': [
        memory('m1', 'p-a', '2026-03-01', '一起熬夜'),
        memory('m2', 'p-a', '2026-03-20', '换了键盘'),
      ],
    })
    await page.getByRole('button', { name: '删除记忆 2026-03-20', exact: true }).click()
    const confirm = page.getByRole('alertdialog')
    await browserExpect(confirm.getByText(/不再作为当前有效记忆参与检索/)).toBeVisible()
    await browserExpect(confirm.getByText(/历史消息里的记忆快照不会被改动/)).toBeVisible()
    enqueue('DELETE /api/memory/people/p-a/memories/m2', { body: { ok: true } })
    await confirm.getByRole('button', { name: '确认删除', exact: true }).click()

    await browserExpect(confirm).toHaveCount(0)
    expect(calls).toContain('DELETE /api/memory/people/p-a/memories/m2')
    expect(await dates()).toEqual(['2026-03-01'])
    await browserExpect(page.getByText('换了键盘', { exact: true })).toHaveCount(0)
    await browserExpect(page.getByText('一起熬夜', { exact: true })).toBeVisible()
  })

  test('failed edit and delete retain safe retries', async () => {
    await openTimeline({
      'p-a': [
        memory('m1', 'p-a', '2026-03-01', '一起熬夜'),
        memory('m2', 'p-a', '2026-03-20', '换了键盘'),
      ],
    })

    await page.getByRole('button', { name: '编辑记忆 2026-03-01', exact: true }).click()
    let dialog = page.getByRole('dialog')
    await dialog.getByLabel('事件与记忆', { exact: true }).fill('修改后内容')
    enqueue('PUT /api/memory/people/p-a/memories/m1', {
      status: 500, body: { error: '本地测试保存失败' },
    })
    await dialog.getByRole('button', { name: '保存', exact: true }).click()
    await browserExpect(page.getByText('本地测试保存失败')).toBeVisible()
    await browserExpect(dialog).toBeVisible()
    await browserExpect(dialog.getByLabel('事件与记忆', { exact: true })).toHaveValue('修改后内容')
    await browserExpect(dialog.getByRole('button', { name: '保存', exact: true })).toBeEnabled()

    enqueue('PUT /api/memory/people/p-a/memories/m1', {
      body: memory('m1', 'p-a', '2026-03-01', '修改后内容'),
    })
    await dialog.getByRole('button', { name: '保存', exact: true }).click()
    await browserExpect(page.locator('ol').getByText('修改后内容', { exact: true })).toBeVisible()

    await page.getByRole('button', { name: '删除记忆 2026-03-20', exact: true }).click()
    let confirm = page.getByRole('alertdialog')
    enqueue('DELETE /api/memory/people/p-a/memories/m2', {
      status: 500, body: { error: '本地测试删除失败' },
    })
    await confirm.getByRole('button', { name: '确认删除', exact: true }).click()
    await browserExpect(page.getByText('本地测试删除失败')).toBeVisible()
    await browserExpect(page.locator('ol').getByText('换了键盘', { exact: true })).toBeVisible()

    await page.getByRole('button', { name: '删除记忆 2026-03-20', exact: true }).click()
    confirm = page.getByRole('alertdialog')
    enqueue('DELETE /api/memory/people/p-a/memories/m2', { body: { ok: true } })
    await confirm.getByRole('button', { name: '确认删除', exact: true }).click()
    await browserExpect(page.locator('ol').getByText('换了键盘', { exact: true })).toHaveCount(0)
  })

  test('keeps a reopened edit dialog intact when the previous save completes late', async () => {
    await openTimeline({
      'p-a': [
        memory('m1', 'p-a', '2026-03-01', '一起熬夜'),
        memory('m2', 'p-a', '2026-03-20', '换了键盘'),
      ],
    })
    await page.getByRole('button', { name: '编辑记忆 2026-03-01', exact: true }).click()
    let dialog = page.getByRole('dialog')
    await dialog.getByLabel('事件与记忆', { exact: true }).fill('阿甲的新事件')
    const pending = hold('PUT /api/memory/people/p-a/memories/m1')
    await dialog.getByRole('button', { name: '保存', exact: true }).click()
    await pending.started

    await page.keyboard.press('Escape')
    await browserExpect(dialog).toHaveCount(0)
    await page.getByRole('button', { name: '编辑记忆 2026-03-20', exact: true }).click()
    dialog = page.getByRole('dialog')
    await browserExpect(dialog.getByLabel('事件与记忆', { exact: true })).toHaveValue('换了键盘')

    pending.release({ body: memory('m1', 'p-a', '2026-03-01', '阿甲的新事件') })
    await browserExpect(page.getByText('阿甲的新事件', { exact: true })).toBeVisible()
    await browserExpect(dialog).toBeVisible()
    await browserExpect(dialog.getByLabel('事件与记忆', { exact: true })).toHaveValue('换了键盘')
  })

  test('a late update cannot restore the same entry after confirmed deletion', async () => {
    await openTimeline({ 'p-a': [memory('m1', 'p-a', '2026-03-01', '旧内容')] })
    await page.getByRole('button', { name: '编辑记忆 2026-03-01', exact: true }).click()
    const dialog = page.getByRole('dialog')
    await dialog.getByLabel('事件与记忆', { exact: true }).fill('迟到的更新')
    const path = '/api/memory/people/p-a/memories/m1'
    const edit = hold(`PUT ${path}`)
    await dialog.getByRole('button', { name: '保存', exact: true }).click()
    await edit.started
    await page.keyboard.press('Escape')
    await page.getByRole('button', { name: '删除记忆 2026-03-01', exact: true }).click()
    enqueue(`DELETE ${path}`, { body: { ok: true } })
    await page.getByRole('alertdialog').getByRole('button', { name: '确认删除', exact: true }).click()
    await browserExpect(page.getByText('已删除这条人物记忆', { exact: true })).toBeVisible()
    await finishResponse(path, () => edit.release({ body: memory('m1', 'p-a', '2026-03-01', '迟到的更新') }))
    expect(await dates()).toEqual([])
    await browserExpect(page.locator('ol').getByText('迟到的更新', { exact: true })).toHaveCount(0)
  })

  test('keeps two distinct edit and delete results in either response order', async () => {
    await openTimeline({
      'p-a': [
        memory('m1', 'p-a', '2026-03-01', '事件一'),
        memory('m2', 'p-a', '2026-03-10', '事件二'),
        memory('m3', 'p-a', '2026-03-20', '事件三'),
        memory('m4', 'p-a', '2026-03-30', '事件四'),
      ],
    })

    // Delete returns first: the older edit must still patch its own entry.
    await page.getByRole('button', { name: '编辑记忆 2026-03-01', exact: true }).click()
    let dialog = page.getByRole('dialog')
    await dialog.getByLabel('事件与记忆', { exact: true }).fill('事件一已修正')
    const firstEdit = hold('PUT /api/memory/people/p-a/memories/m1')
    await dialog.getByRole('button', { name: '保存', exact: true }).click()
    await firstEdit.started
    await page.keyboard.press('Escape')

    await page.getByRole('button', { name: '删除记忆 2026-03-10', exact: true }).click()
    let confirm = page.getByRole('alertdialog')
    const firstDelete = hold('DELETE /api/memory/people/p-a/memories/m2')
    await confirm.getByRole('button', { name: '确认删除', exact: true }).click()
    await firstDelete.started
    firstDelete.release({ body: { ok: true } })
    await browserExpect(confirm).toHaveCount(0)
    firstEdit.release({ body: memory('m1', 'p-a', '2026-03-01', '事件一已修正') })
    await browserExpect(page.getByText('事件一已修正', { exact: true })).toBeVisible()
    await browserExpect(page.getByText('事件二', { exact: true })).toHaveCount(0)

    // Edit returns first: the later successful delete must not leave its row.
    await page.getByRole('button', { name: '编辑记忆 2026-03-20', exact: true }).click()
    dialog = page.getByRole('dialog')
    await dialog.getByLabel('事件与记忆', { exact: true }).fill('事件三已修正')
    const secondEdit = hold('PUT /api/memory/people/p-a/memories/m3')
    await dialog.getByRole('button', { name: '保存', exact: true }).click()
    await secondEdit.started
    await page.keyboard.press('Escape')

    await page.getByRole('button', { name: '删除记忆 2026-03-30', exact: true }).click()
    confirm = page.getByRole('alertdialog')
    const secondDelete = hold('DELETE /api/memory/people/p-a/memories/m4')
    await confirm.getByRole('button', { name: '确认删除', exact: true }).click()
    await secondDelete.started
    secondEdit.release({ body: memory('m3', 'p-a', '2026-03-20', '事件三已修正') })
    await browserExpect(page.getByText('事件三已修正', { exact: true })).toBeVisible()
    secondDelete.release({ body: { ok: true } })
    await browserExpect(confirm).toHaveCount(0)

    expect(await dates()).toEqual(['2026-03-01', '2026-03-20'])
    await browserExpect(page.getByText('事件一已修正', { exact: true })).toBeVisible()
    await browserExpect(page.getByText('事件三已修正', { exact: true })).toBeVisible()
    await browserExpect(page.getByText('事件四', { exact: true })).toHaveCount(0)
  })

  test('an in-flight stale timeline read cannot undo a successful edit', async () => {
    await openTimeline({
      'p-a': [memory('m1', 'p-a', '2026-03-01', '一起熬夜')],
      'p-b': [memory('n1', 'p-b', '2026-04-02', '阿乙的事件')],
    })
    await personButton('阿乙').click()
    await browserExpect(page.getByText('阿乙的事件', { exact: true })).toBeVisible()
    const staleRead = hold('GET /api/memory/people/p-a/memories')
    await personButton('阿甲').click()
    await staleRead.started

    await page.getByRole('button', { name: '编辑记忆 2026-03-01', exact: true }).click()
    const dialog = page.getByRole('dialog')
    await dialog.getByLabel('事件与记忆', { exact: true }).fill('读取期间保存的新内容')
    enqueue('PUT /api/memory/people/p-a/memories/m1', {
      body: memory('m1', 'p-a', '2026-03-01', '读取期间保存的新内容'),
    })
    await dialog.getByRole('button', { name: '保存', exact: true }).click()
    await browserExpect(page.locator('ol').getByText('读取期间保存的新内容', { exact: true })).toBeVisible()

    staleRead.release({ body: [memory('m1', 'p-a', '2026-03-01', '一起熬夜')] })
    await browserExpect(page.locator('ol').getByText('读取期间保存的新内容', { exact: true })).toBeVisible()
    await browserExpect(page.locator('ol').getByText('一起熬夜', { exact: true })).toHaveCount(0)
    expect(await dates()).toEqual(['2026-03-01'])
  })

  test('a late edit reply updates only its owning person after switching away and back', async () => {
    await openTimeline({
      'p-a': [memory('m1', 'p-a', '2026-03-01', '一起熬夜')],
      'p-b': [memory('n1', 'p-b', '2026-04-02', '阿乙的事件')],
    })
    await page.getByRole('button', { name: '编辑记忆 2026-03-01', exact: true }).click()
    const dialog = page.getByRole('dialog')
    await dialog.getByLabel('事件与记忆', { exact: true }).fill('阿甲的改动')
    const pending = hold('PUT /api/memory/people/p-a/memories/m1')
    await dialog.getByRole('button', { name: '保存', exact: true }).click()
    await pending.started

    // Dismissing the editor and switching people does not retarget the request.
    await page.keyboard.press('Escape')
    await browserExpect(dialog).toHaveCount(0)
    await personButton('阿乙').click()
    await browserExpect(page.getByText('阿乙的事件', { exact: true })).toBeVisible()
    expect(await dates()).toEqual(['2026-04-02'])

    // The late result updates 阿甲's cache, never the visible 阿乙 timeline.
    defaults['GET /api/memory/people/p-a/memories'] = [
      memory('m1', 'p-a', '2026-03-01', '阿甲的改动'),
    ]
    pending.release({ body: memory('m1', 'p-a', '2026-03-01', '阿甲的改动') })
    await browserExpect(page.getByText('阿甲的改动', { exact: true })).toHaveCount(0)
    await browserExpect(page.getByText('阿乙的事件', { exact: true })).toBeVisible()
    expect(await dates()).toEqual(['2026-04-02'])

    await personButton('阿甲').click()
    await browserExpect(page.locator('ol').getByText('阿甲的改动', { exact: true })).toBeVisible()
    await browserExpect(page.getByText('阿乙的事件', { exact: true })).toHaveCount(0)
    expect(await dates()).toEqual(['2026-03-01'])
  })
})
