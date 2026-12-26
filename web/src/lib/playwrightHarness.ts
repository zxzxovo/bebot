import { chromium, type Browser, type Route } from 'playwright/test'
import { createServer, type ViteDevServer } from 'vite'

export type MockReply = { body: unknown; status?: number; contentType?: string }
export type RouteHandler = (route: Route) => Promise<void>

export function respondJson(route: Route, reply: MockReply) {
  return route.fulfill({
    status: reply.status ?? 200,
    contentType: reply.contentType ?? 'application/json',
    body: reply.contentType ? String(reply.body) : JSON.stringify(reply.body),
  })
}

export function createGate(queued: Map<string, RouteHandler[]>, key: string) {
  let arrived!: () => void
  let release!: (reply: MockReply) => void
  const started = new Promise<void>((r) => { arrived = r })
  const response = new Promise<MockReply>((r) => { release = r })
  queued.set(key, [...(queued.get(key) ?? []), async (route) => {
    arrived()
    await respondJson(route, await response).catch(() => {})
  }])
  return { started, release }
}

export async function startViteBrowser(opts: {
  name: string
  htmlPath: string
  virtualId: string
  entryCode: string
  port?: number
  blockApi?: boolean
}): Promise<{ server: ViteDevServer; browser: Browser; origin: string }> {
  const resolved = `\0${opts.virtualId.replace(/^\//, '')}`
  const server = await createServer({
    configFile: new URL('../../vite.config.ts', import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, '$1'),
    server: { host: '127.0.0.1', port: opts.port ?? 0 },
    plugins: [{
      name: opts.name,
      resolveId(id) { if (id === opts.virtualId) return resolved },
      load(id) { if (id === resolved) return opts.entryCode },
      configureServer(vite) {
        if (opts.blockApi) vite.middlewares.use('/api', (_req, res) => res.writeHead(503).end())
        vite.middlewares.use(opts.htmlPath, async (_req, res) => {
          res.setHeader('Content-Type', 'text/html')
          res.end(await vite.transformIndexHtml(opts.htmlPath, `<!doctype html><html><body><div id="root"></div><script type="module" src="${opts.virtualId}"></script></body></html>`))
        })
      },
    }],
  })
  await server.listen()
  const origin = server.resolvedUrls!.local[0]!.replace(/\/$/, '')
  const browser = await chromium.launch({ channel: process.env.PLAYWRIGHT_CHANNEL ?? 'msedge', headless: true })
  return { server, browser, origin }
}
