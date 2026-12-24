import { useEffect, useRef, useState, type FormEvent } from 'react'
import {
  CircleCheck,
  Clock,
  Download,
  LoaderCircle,
  RotateCw,
  TriangleAlert,
} from '@/components/icons'
import { InfoTip } from '@/components/InfoTip'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Field, FieldDescription, FieldGroup, FieldLabel } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { ApiError, api } from '@/lib/api'
import { cn } from '@/lib/utils'
import type { RestorePreviewDto } from '@/types/generated/RestorePreviewDto'
import type { RestoreStatusDto } from '@/types/generated/RestoreStatusDto'

const MAX_BACKUP_BYTES = 1024 ** 3
const PREVIEW_TTL_MS = 15 * 60_000
const EXPIRED_MESSAGE = '预览已过期或失效，请重新选择备份并校验。'
const RESTART_GUIDANCE =
  '重启后请用原服务器（导入目标）的管理员密码重新登录。外部渠道、定时任务和定时记忆提炼将关闭；确认本地旧实例已下线后，再按需手动开启。'

type RestoreAction = 'refresh' | 'preview' | 'confirm' | 'cancel'

function restoreError(action: RestoreAction, error: unknown): string {
  // The server error can contain sensitive details. Use it only to classify
  // known failures; do not display it or log the request/response.
  if (error instanceof ApiError) {
    if (
      action === 'confirm' &&
      /密码.{0,8}(不正确|错误|不匹配|无效)|(?:incorrect|invalid|wrong) (?:current )?password|password (?:is )?(?:incorrect|invalid|wrong)/i.test(
        error.message
      )
    ) {
      return '当前管理员密码不正确，请重新输入。'
    }
    if (error.status === 401 || error.status === 403) {
      return '无法验证登录状态，请重新登录后再试。'
    }
    if (action === 'preview' && error.status === 413) {
      return '上传被拒绝（413）：文件超过服务器或反向代理的上传限制。请检查反向代理的上传大小设置；BeBot 支持的最大文件为 1 GiB。'
    }
    if (action === 'preview' && [400, 415, 422].includes(error.status)) {
      return '无法校验备份。请确认文件未损坏，并使用兼容的 BeBot .db 或 .bebot 备份。'
    }
    if (
      action === 'preview' &&
      error.status === 409 &&
      error.message.includes('同名图片')
    ) {
      return '服务器已有内容不同的同名图片。为避免覆盖原图，本次导入已停止。'
    }
    if (error.status === 409) {
      return '恢复状态已发生变化，请查看最新状态再操作。'
    }
  }
  switch (action) {
    case 'refresh':
      return '无法获取恢复状态，请重试。'
    case 'preview':
      return '上传或校验失败，请检查连接后重试。'
    case 'confirm':
      return '未收到确认结果，请查看最新状态再操作。'
    case 'cancel':
      return '未收到取消结果，请查看最新状态再操作。'
  }
}

function isInvalidPreview(error: unknown): boolean {
  return (
    error instanceof ApiError &&
    (error.status === 404 ||
      error.status === 410 ||
      ([400, 409, 422].includes(error.status) &&
        /过期|失效|不存在|expired|not found/i.test(error.message)))
  )
}

function PreviewCounts({ preview }: { preview: RestorePreviewDto }) {
  const counts = [
    ['对话', preview.conversationsCount],
    ['消息', preview.messagesCount],
    ['人物', preview.peopleCount],
    ['群梗', preview.loreCount],
    ['话题', preview.episodesCount],
    ['定时任务', preview.routinesCount],
    ['可用图片', preview.mediaCount],
    ['缺失图片', preview.missingMediaCount],
  ] as const
  return (
    <dl className="grid grid-cols-2 gap-2 rounded-lg border border-border-subtle bg-background p-3 text-xs sm:grid-cols-4">
      {counts.map(([label, count]) => (
        <div
          key={label}
          className="flex items-baseline justify-between gap-2 rounded-md bg-muted/35 px-2.5 py-1.5"
        >
          <dt className="text-muted-foreground">{label}</dt>
          <dd
            className={cn(
              'font-mono font-medium tabular-nums',
              label === '缺失图片' && count > 0
                ? 'text-status-warn'
                : 'text-foreground'
            )}
          >
            {count}
          </dd>
        </div>
      ))}
    </dl>
  )
}

export function SystemMigration() {
  const [status, setStatus] = useState<RestoreStatusDto | null>(null)
  const [preview, setPreview] = useState<{
    data: RestorePreviewDto
    expiresAt: number
  } | null>(null)
  const [file, setFile] = useState<File | null>(null)
  const [busy, setBusy] = useState<RestoreAction | null>(null)
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState('')
  const [notice, setNotice] = useState('')
  const running = useRef(false)
  const fileInput = useRef<HTMLInputElement>(null)
  const passwordInput = useRef<HTMLInputElement>(null)

  useEffect(() => {
    const controller = new AbortController()
    void (async () => {
      try {
        const next = await api.getRestoreStatus(controller.signal)
        if (!controller.signal.aborted) setStatus(next)
      } catch (err) {
        if (!controller.signal.aborted) setError(restoreError('refresh', err))
      } finally {
        if (!controller.signal.aborted) setLoading(false)
      }
    })()
    return () => controller.abort()
  }, [])

  useEffect(() => {
    if (!preview || busy) return
    const timer = window.setTimeout(() => {
      setPreview(null)
      setError(EXPIRED_MESSAGE)
    }, Math.max(0, preview.expiresAt - Date.now()))
    return () => window.clearTimeout(timer)
  }, [preview, busy])

  async function run(action: RestoreAction, work: () => Promise<unknown>) {
    // Lock synchronously as native form submits can arrive before React paints
    // the disabled controls. Reads and writes share the lock to avoid races.
    if (running.current) return
    running.current = true
    setBusy(action)
    setError('')
    setNotice('')
    try {
      await work()
    } finally {
      running.current = false
      setBusy(null)
    }
  }

  async function refreshStatus(): Promise<RestoreStatusDto | null> {
    try {
      const next = await api.getRestoreStatus()
      setStatus(next)
      if (next.pendingId !== null) {
        setPreview(null)
        setFile(null)
      }
      return next
    } catch (err) {
      // If a write lost its response, block retries until status is known again.
      setStatus(null)
      setError(restoreError('refresh', err))
      return null
    }
  }

  async function handlePreview(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    if (!file || !status || status.pendingId !== null || preview) return
    await run('preview', async () => {
      try {
        const data = await api.previewRestore(file)
        setPreview({ data, expiresAt: Date.now() + PREVIEW_TTL_MS })
        setFile(null)
        if (fileInput.current) fileInput.current.value = ''
      } catch (err) {
        if (err instanceof ApiError && err.status === 409) await refreshStatus()
        setError(restoreError('preview', err))
      }
    })
  }

  async function handleConfirm(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    if (running.current || !preview || !status || status.pendingId !== null) return
    if (Date.now() >= preview.expiresAt) {
      setPreview(null)
      setError(EXPIRED_MESSAGE)
      return
    }
    const input = passwordInput.current
    if (!input?.value) return
    const currentPassword = input.value
    input.value = ''
    await run('confirm', async () => {
      try {
        setStatus(
          await api.confirmRestore({ id: preview.data.id, currentPassword })
        )
        setPreview(null)
      } catch (err) {
        const expired = Date.now() >= preview.expiresAt || isInvalidPreview(err)
        if (expired) setPreview(null)
        const next = await refreshStatus()
        if (next?.pendingId !== preview.data.id) {
          setError(expired ? EXPIRED_MESSAGE : restoreError('confirm', err))
        }
      }
    })
  }

  async function handleCancel() {
    const pending = status?.pendingId ?? null
    const id = pending ?? preview?.data.id
    if (!status || !id) return
    if (passwordInput.current) passwordInput.current.value = ''
    await run('cancel', async () => {
      try {
        setStatus(await api.cancelRestore({ id }))
        setPreview(null)
        setNotice(
          pending !== null
            ? '已取消等待重启的恢复，不会应用这次导入。'
            : '已丢弃预览，未安排恢复。'
        )
      } catch (err) {
        const expired = pending === null && isInvalidPreview(err)
        if (expired) setPreview(null)
        await refreshStatus()
        setError(expired ? EXPIRED_MESSAGE : restoreError('cancel', err))
      }
    })
  }

  const pending = status?.pendingId != null
  const blocked = busy !== null || status === null

  return (
    <>
      {/* Row 1: Backup Export */}
      <div className="flex flex-col gap-3 px-5 py-4 sm:flex-row sm:items-center sm:justify-between">
        <div className="flex min-w-0 flex-col gap-1">
          <div className="flex items-center gap-1.5">
            <h3 className="text-sm font-medium text-foreground">下载备份</h3>
            <InfoTip content=".db 仅含 SQLite 数据库；.bebot 迁移包额外打包已引用的媒体图片（上限 1 GiB），适合跨服务器完整迁移。" />
          </div>
          <p className="text-xs leading-relaxed text-muted-foreground">
            备份含聊天记录、配置与凭据，请妥善保管不要分享，仅在本机或可信 HTTPS 连接中传输。
          </p>
        </div>

        <div className="flex shrink-0 flex-col gap-2 sm:flex-row">
          <Button
            asChild
            variant="outline"
            size="sm"
            className="min-h-11 sm:min-h-0"
          >
            <a href="/api/system/backup" target="_blank" rel="noreferrer">
              <Download data-icon="inline-start" />
              下载备份（.db）
            </a>
          </Button>
          <Button
            asChild
            variant="outline"
            size="sm"
            className="min-h-11 sm:min-h-0"
          >
            <a href="/api/system/backup/full" target="_blank" rel="noreferrer">
              <Download data-icon="inline-start" />
              下载迁移包（.bebot）
            </a>
          </Button>
        </div>
      </div>

      {/* Row 2: Cold-Start Restore */}
      <div
        className="flex flex-col gap-3.5 px-5 py-4"
        aria-labelledby="restore-title"
        role="region"
      >
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="flex flex-wrap items-center gap-2">
            <h3 id="restore-title" className="text-sm font-medium text-foreground">
              从备份恢复
            </h3>
            <InfoTip content="确认导入后不会在运行中热替换，而是在下次启动 BeBot 时原子切换，并自动在同目录保留一份旧库回退快照。" />
            {pending && (
              <Badge
                variant="secondary"
                className="h-5 gap-1 rounded bg-status-warn-surface px-1.5 text-[11px] font-normal text-status-warn"
              >
                <Clock className="size-3" />
                等待重启生效
              </Badge>
            )}
          </div>
          <Button
            type="button"
            variant="ghost"
            size="sm"
            className="min-h-11 text-muted-foreground hover:text-foreground sm:min-h-0"
            disabled={loading || busy !== null}
            onClick={() => {
              if (passwordInput.current) passwordInput.current.value = ''
              void run('refresh', refreshStatus)
            }}
          >
            <RotateCw
              className={cn(busy === 'refresh' && 'animate-spin')}
              data-icon="inline-start"
            />
            {busy === 'refresh' ? '刷新中…' : '刷新恢复状态'}
          </Button>
        </div>

        <p className="text-xs leading-relaxed text-muted-foreground">
          仅导入自己可信的备份。确认后将在下次重启时覆盖当前服务器数据（不是合并），当前管理员密码会保留。{RESTART_GUIDANCE}
        </p>

        {/* Status / Alert Surfaces */}
        <div role="status" className="flex flex-col gap-2 text-xs">
          {loading ? (
            <p className="text-muted-foreground">正在读取恢复状态…</p>
          ) : !status ? (
            <p className="text-muted-foreground">恢复状态未知，刷新后可继续。</p>
          ) : pending ? (
            <div className="flex flex-col gap-2.5 rounded-lg border border-status-warn/30 bg-status-warn-surface/60 px-3.5 py-3 sm:flex-row sm:items-center sm:justify-between">
              <div className="flex items-start gap-2 text-foreground">
                <Clock className="mt-0.5 size-3.5 shrink-0 text-status-warn" />
                <span className="leading-relaxed font-medium">
                  恢复已安排，等待重启。请手动重启 BeBot 服务；重启前可以取消。
                </span>
              </div>
              <Button
                type="button"
                variant="outline"
                size="sm"
                className="min-h-11 shrink-0 bg-background sm:min-h-0"
                disabled={blocked}
                onClick={() => void handleCancel()}
              >
                {busy === 'cancel' ? '取消中…' : '取消等待重启的恢复'}
              </Button>
            </div>
          ) : null}

          {status?.lastBackup && (
            <div className="flex items-start gap-2 rounded-lg border border-border-subtle bg-muted/35 px-3 py-2 text-muted-foreground">
              <CircleCheck className="mt-0.5 size-3.5 shrink-0 text-status-ok" />
              <p className="min-w-0 leading-relaxed">
                最近一次导入成功。导入前的旧库回退快照与数据库位于同一目录：
                <code className="ml-1 font-mono text-[11px] break-all text-foreground">
                  {status.lastBackup}
                </code>
              </p>
            </div>
          )}

          {notice && (
            <div className="rounded-lg border border-border-subtle bg-muted/35 px-3 py-2 text-foreground">
              {notice}
            </div>
          )}
        </div>

        {status?.restoreError && (
          <div
            role="alert"
            className="flex items-start gap-2 rounded-lg border border-destructive/30 bg-destructive/5 px-3.5 py-2.5 text-xs leading-relaxed break-words text-destructive"
          >
            <TriangleAlert className="mt-0.5 size-3.5 shrink-0" />
            <span>
              上次启动时应用恢复失败：{status.restoreError}
              {pending && ' 下次重启会重试，也可以在重启前取消恢复。'}
            </span>
          </div>
        )}

        {error && (
          <div
            role="alert"
            className="flex items-start gap-2 rounded-lg border border-destructive/30 bg-destructive/5 px-3.5 py-2.5 text-xs leading-relaxed text-destructive"
          >
            <TriangleAlert className="mt-0.5 size-3.5 shrink-0" />
            <span>{error}</span>
          </div>
        )}

        {/* Interactive Upload or Preview Box */}
        {!pending &&
          (preview ? (
            <form
              className="flex flex-col gap-3.5 rounded-lg border border-border-subtle bg-muted/25 p-4"
              onSubmit={(event) => void handleConfirm(event)}
            >
              <div
                aria-live="polite"
                className="flex flex-col gap-1 text-xs"
              >
                <div className="flex flex-wrap items-center gap-2">
                  <CircleCheck className="size-3.5 text-status-ok" />
                  <span className="font-medium text-foreground">
                    校验通过 ·{' '}
                    {preview.data.withMedia
                      ? '含图片迁移包（.bebot）'
                      : '仅数据库备份（.db）'}
                  </span>
                  <span className="text-muted-foreground">
                    预览在服务器保留 15 分钟，未确认前不会安排恢复。
                  </span>
                </div>
                {!preview.data.withMedia && (
                  <p className="text-muted-foreground">
                    旧 .db 备份不包含图片文件。
                  </p>
                )}
                {preview.data.missingMediaCount > 0 && (
                  <p className="text-status-warn">
                    缺失的图片无法从此备份恢复。
                  </p>
                )}
              </div>

              <PreviewCounts preview={preview.data} />

              <div className="flex flex-col gap-3 pt-1 sm:flex-row sm:items-end">
                <FieldGroup className="flex-1 sm:max-w-xs">
                  <Field data-disabled={blocked}>
                    <FieldLabel htmlFor="restore-password" className="text-xs">
                      当前服务器的管理员密码
                    </FieldLabel>
                    <Input
                      id="restore-password"
                      ref={passwordInput}
                      type="password"
                      autoComplete="current-password"
                      className="min-h-11 bg-background sm:h-8 sm:min-h-0"
                      required
                      disabled={blocked}
                    />
                  </Field>
                </FieldGroup>
                <div className="flex flex-col gap-2 sm:flex-row">
                  <Button
                    type="submit"
                    variant="destructive"
                    size="sm"
                    className="min-h-11 sm:min-h-0"
                    disabled={blocked}
                  >
                    {busy === 'confirm' && (
                      <LoaderCircle
                        className="animate-spin"
                        data-icon="inline-start"
                      />
                    )}
                    {busy === 'confirm' ? '提交中…' : '确认恢复（下次重启生效）'}
                  </Button>
                  <Button
                    type="button"
                    variant="outline"
                    size="sm"
                    className="min-h-11 bg-background sm:min-h-0"
                    disabled={blocked}
                    onClick={() => void handleCancel()}
                  >
                    丢弃预览
                  </Button>
                </div>
              </div>
            </form>
          ) : (
            <form
              className="flex flex-col gap-3 rounded-lg border border-border-subtle bg-muted/25 p-4"
              onSubmit={(event) => void handlePreview(event)}
            >
              <div className="flex flex-col gap-3 sm:flex-row sm:items-end">
                <FieldGroup className="flex-1 sm:max-w-md">
                  <Field data-disabled={blocked}>
                    <FieldLabel htmlFor="restore-file" className="text-xs">
                      选择备份文件
                    </FieldLabel>
                    <Input
                      id="restore-file"
                      ref={fileInput}
                      type="file"
                      accept=".db,.bebot"
                      className="min-h-11 bg-background text-xs file:mr-3 file:rounded-md file:border-0 file:bg-secondary file:px-2.5 file:py-1 file:text-xs file:font-medium file:text-secondary-foreground sm:h-9 sm:min-h-0"
                      aria-describedby="restore-file-hint"
                      disabled={blocked}
                      onChange={(event) => {
                        const selected = event.currentTarget.files?.[0] ?? null
                        setError('')
                        setNotice('')
                        if (
                          selected &&
                          (!/\.(db|bebot)$/i.test(selected.name) ||
                            selected.size === 0 ||
                            selected.size > MAX_BACKUP_BYTES)
                        ) {
                          setError(
                            selected.size > MAX_BACKUP_BYTES
                              ? '备份文件不能超过 1 GiB。'
                              : '请选择非空的 .db 或 .bebot 备份。'
                          )
                          event.currentTarget.value = ''
                          setFile(null)
                        } else {
                          setFile(selected)
                        }
                      }}
                    />
                  </Field>
                </FieldGroup>
                <Button
                  type="submit"
                  variant="outline"
                  size="sm"
                  className="min-h-11 shrink-0 bg-background sm:h-9 sm:min-h-0"
                  disabled={blocked || !file}
                >
                  {busy === 'preview' && (
                    <LoaderCircle
                      className="animate-spin"
                      data-icon="inline-start"
                    />
                  )}
                  {busy === 'preview' ? '上传并校验中…' : '上传并校验'}
                </Button>
              </div>
              <FieldDescription
                id="restore-file-hint"
                className="text-xs leading-relaxed text-muted-foreground"
              >
                支持系统页导出的 .db 和 .bebot，最大 1 GiB。请勿直接复制运行中的数据库文件，最新消息可能还没写入主文件。
              </FieldDescription>
            </form>
          ))}
      </div>
    </>
  )
}
