import { useEffect, useRef, useState } from 'react'
import {
  ArrowUp,
  CircleCheck,
  KeyRound,
  LoaderCircle,
  RotateCw,
} from '@/components/icons'
import { toast } from 'sonner'
import { InfoTip } from '@/components/InfoTip'
import { PageShell } from '@/components/layout/PageShell'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import {
  Dialog,
  DialogContent,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { Field, FieldGroup, FieldLabel } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { Separator } from '@/components/ui/separator'
import { api } from '@/lib/api'
import { cn } from '@/lib/utils'
import { SessionTokens } from '@/lib/sessionTokens'
import type {
  ChangePasswordRequest,
  SystemStatusDto,
  UpdateCheckDto,
} from '@/types/domain'
import { SystemMigration } from './SystemMigration'

const PW_DIALOG = 'dialog:admin-password'

interface SystemPageProps {
  status: SystemStatusDto | null
  onRefresh: () => Promise<void>
  onChangePassword: (req: ChangePasswordRequest) => Promise<void>
}

export function SystemPage({
  status,
  onRefresh,
  onChangePassword,
}: SystemPageProps) {
  const [refreshing, setRefreshing] = useState(false)
  const [logFilter, setLogFilter] = useState<'all' | 'issues'>('all')

  const [checkingUpdate, setCheckingUpdate] = useState(false)
  const [applyingUpdate, setApplyingUpdate] = useState(false)
  const [restartingAfterUpdate, setRestartingAfterUpdate] = useState(false)
  const [updateInfo, setUpdateInfo] = useState<UpdateCheckDto | null>(null)
  const mountedRef = useRef(true)

  useEffect(() => {
    mountedRef.current = true
    return () => {
      mountedRef.current = false
    }
  }, [])

  const handleCheckUpdate = async () => {
    if (checkingUpdate || applyingUpdate || restartingAfterUpdate) return
    setCheckingUpdate(true)
    try {
      const info = await api.checkSystemUpdate()
      if (!mountedRef.current) return
      setUpdateInfo(info)
      if (!info.hasUpdate) {
        toast.success(`当前已是最新版本 v${info.currentVersion}`)
      }
    } catch (err) {
      if (mountedRef.current) {
        toast.error(err instanceof Error ? err.message : '检查更新失败')
      }
    } finally {
      if (mountedRef.current) setCheckingUpdate(false)
    }
  }

  const waitForRestartAndReload = async () => {
    const deadline = Date.now() + 45_000
    // Give the server a moment to begin graceful shutdown before polling.
    await new Promise((resolve) => window.setTimeout(resolve, 2000))
    while (mountedRef.current && Date.now() < deadline) {
      try {
        const resp = await fetch('/api/auth/me', {
          credentials: 'same-origin',
          cache: 'no-store',
        })
        if (resp.ok) {
          window.location.reload()
          return
        }
      } catch {
        // Server is still restarting.
      }
      await new Promise((resolve) => window.setTimeout(resolve, 1500))
    }
    if (mountedRef.current) {
      setRestartingAfterUpdate(false)
      toast.info('服务重启耗时较长，请稍后手动刷新页面。')
    }
  }

  const handleApplyUpdate = async () => {
    if (applyingUpdate || restartingAfterUpdate || !updateInfo?.canAutoUpdate) return
    setApplyingUpdate(true)
    try {
      const res = await api.applySystemUpdate()
      if (!mountedRef.current) return
      toast.success(res.message)
      if (res.restarted) {
        setRestartingAfterUpdate(true)
        void waitForRestartAndReload()
      } else {
        setUpdateInfo(null)
      }
    } catch (err) {
      if (mountedRef.current) {
        toast.error(err instanceof Error ? err.message : '自动更新失败')
      }
    } finally {
      if (mountedRef.current) setApplyingUpdate(false)
    }
  }

  const [pwDialogOpen, setPwDialogOpen] = useState(false)
  const [currentPassword, setCurrentPassword] = useState('')
  const [newPassword, setNewPassword] = useState('')
  const [confirmPassword, setConfirmPassword] = useState('')
  const [savingPw, setSavingPw] = useState(false)
  // One token per dialog session, so a save that outlives the dialog is dropped.
  const [tokens] = useState(() => new SessionTokens())

  const resetPasswordForm = () => {
    setCurrentPassword('')
    setNewPassword('')
    setConfirmPassword('')
  }

  const openPwDialog = () => {
    tokens.begin(PW_DIALOG)
    resetPasswordForm()
    setSavingPw(false)
    setPwDialogOpen(true)
  }

  // Cancel, ESC, overlay click and a finished save all go through here: the
  // sensitive inputs are cleared and any in-flight save is made stale.
  const closePwDialog = () => {
    tokens.invalidate(PW_DIALOG)
    resetPasswordForm()
    setSavingPw(false)
    setPwDialogOpen(false)
  }

  const handleRefresh = async () => {
    setRefreshing(true)
    try {
      await onRefresh()
    } catch (err) {
      toast.error(err instanceof Error ? err.message : '刷新系统状态失败')
    } finally {
      setRefreshing(false)
    }
  }

  const handleSubmitPassword = async () => {
    if (savingPw) return
    if (!currentPassword.trim() || !newPassword.trim()) {
      toast.error('请填写当前密码和新密码')
      return
    }
    if (newPassword.trim().length < 4) {
      toast.error('新密码至少需要 4 位')
      return
    }
    if (newPassword !== confirmPassword) {
      toast.error('两次输入的新密码不一致')
      return
    }

    const session = tokens.current(PW_DIALOG)
    setSavingPw(true)
    try {
      await onChangePassword({
        currentPassword,
        newPassword,
      })
      // A save that settles after the dialog was closed must not clear input
      // typed in a reopened dialog or close it.
      if (tokens.isCurrent(PW_DIALOG, session)) closePwDialog()
      toast.success('管理员密码已修改，旧会话已全部注销')
    } catch (err) {
      toast.error(err instanceof Error ? err.message : '修改密码失败')
    } finally {
      if (tokens.isCurrent(PW_DIALOG, session)) setSavingPw(false)
    }
  }

  const logs = (status?.recentLogs ?? []).filter((entry) =>
    logFilter === 'issues'
      ? entry.level === 'warn' || entry.level === 'error'
      : true
  )

  return (
    <PageShell
      title="系统"
      tip="查看服务运行状态、备份和迁移数据、修改管理员密码与浏览近期运行日志。"
      actions={
        <Button
          variant="outline"
          size="sm"
          disabled={refreshing}
          onClick={() => void handleRefresh()}
        >
          <RotateCw
            className={cn(refreshing && 'animate-spin')}
            data-icon="inline-start"
          />
          刷新
        </Button>
      }
    >
      {/* Section 1: Runtime & Channel Status */}
        <section className="flex flex-col gap-3">
          <h2 className="text-xs font-medium tracking-wide text-muted-foreground">
            运行状态
          </h2>

          <div className="flex flex-col divide-y divide-border-subtle rounded-xl border border-border bg-card">
            <div className="flex flex-wrap items-center justify-between gap-x-6 gap-y-2 px-5 py-3.5">
              <div className="flex items-center gap-2">
                <span className="size-2 rounded-full bg-status-ok" />
                <span className="text-sm font-medium text-foreground">
                  服务运行中
                </span>
                {status?.startedAt && (
                  <span className="text-xs text-muted-foreground">
                    · 启动于 {status.startedAt}
                  </span>
                )}
              </div>

              <div className="flex flex-wrap items-center gap-x-5 gap-y-1 text-xs">
                <span className="text-muted-foreground">
                  已运行{' '}
                  <span className="font-mono font-medium tabular-nums text-foreground">
                    {status?.uptimeLabel ?? '—'}
                  </span>
                </span>
                <span className="text-muted-foreground">
                  数据库{' '}
                  <span className="font-mono font-medium tabular-nums text-foreground">
                    {status?.dbSizeLabel ?? '—'}
                  </span>
                </span>
                <span className="text-muted-foreground">
                  媒体{' '}
                  <span className="font-mono font-medium tabular-nums text-foreground">
                    {status?.mediaCount ?? 0}
                  </span>
                </span>
              </div>
            </div>

            <dl className="grid grid-cols-2 divide-y divide-border-subtle sm:grid-cols-3 md:grid-cols-6 md:divide-x md:divide-y-0">
              {(
                [
                  ['会话', status?.conversationsCount ?? 0],
                  ['消息', status?.messagesCount ?? 0],
                  ['人物', status?.peopleCount ?? 0],
                  ['群梗', status?.loreCount ?? 0],
                  ['话题', status?.episodesCount ?? 0],
                  ['定时任务', status?.routinesCount ?? 0],
                ] as const
              ).map(([label, value]) => (
                <div
                  key={label}
                  className="flex flex-col gap-0.5 px-5 py-3.5"
                >
                  <dt className="text-[11px] text-muted-foreground">{label}</dt>
                  <dd className="font-mono text-base font-medium tabular-nums text-foreground">
                    {value}
                  </dd>
                </div>
              ))}
            </dl>

            {status?.channels.map((ch, idx) => {
              const online = ch.enabled && ch.status === 'connected'
              return (
                <div
                  key={`${ch.kind}-${ch.name}-${idx}`}
                  className="flex items-center justify-between gap-4 px-5 py-3 text-xs"
                >
                  <div className="flex items-center gap-2.5">
                    <span
                      className={cn(
                        'size-1.5 rounded-full',
                        online
                          ? 'bg-status-ok'
                          : ch.enabled
                            ? 'bg-status-warn'
                            : 'bg-muted-foreground/40'
                      )}
                    />
                    <span className="font-medium text-foreground">
                      {ch.name}
                    </span>
                    <span className="font-mono text-muted-foreground">
                      {ch.accountLabel}
                    </span>
                  </div>
                  <Badge
                    variant="secondary"
                    className="h-5 rounded px-1.5 font-normal"
                  >
                    {online ? '在线' : ch.enabled ? '重连中' : '未启用'}
                  </Badge>
                </div>
              )
            })}
          </div>
        </section>

        {/* Section 2: Backup & Security */}
        <section className="flex flex-col gap-3">
          <h2 className="text-xs font-medium tracking-wide text-muted-foreground">
            数据与安全
          </h2>

          <div className="flex flex-col divide-y divide-border-subtle rounded-xl border border-border bg-card">
            <SystemMigration />

            <div className="flex items-center justify-between gap-4 px-5 py-3.5">
              <div className="flex items-center gap-1.5">
                <span className="text-sm font-medium text-foreground">
                  管理员密码
                </span>
                <InfoTip content="忘记当前密码时，在运行 BeBot 的服务器上执行 bebot reset-admin-password <新密码>。命令会重置密码并让所有已登录会话失效。数据库不在默认 data/bebot.db 时，先设置 BEBOT_DB_PATH。" />
              </div>
              <Button
                variant="outline"
                size="sm"
                className="shrink-0"
                onClick={openPwDialog}
              >
                <KeyRound data-icon="inline-start" />
                修改密码
              </Button>
            </div>
          </div>
        </section>

        <Separator />

        {/* Section 3: Compact Runtime Logs */}
        <section className="flex flex-col gap-3">
          <div className="flex items-center justify-between gap-4">
            <div className="flex items-center gap-1.5">
              <h2 className="text-xs font-medium tracking-wide text-muted-foreground">
                精简运行日志
              </h2>
              <InfoTip content="仅保留近期关键事件（敏感凭据自动脱敏），重启后重置。" />
            </div>

            <div className="flex items-center gap-1 rounded-lg border border-border bg-card p-0.5 text-xs">
              <button
                type="button"
                onClick={() => setLogFilter('all')}
                className={cn(
                  'rounded-md px-2.5 py-1 transition-colors',
                  logFilter === 'all'
                    ? 'bg-accent font-medium text-foreground'
                    : 'text-muted-foreground hover:text-foreground'
                )}
              >
                全部
              </button>
              <button
                type="button"
                onClick={() => setLogFilter('issues')}
                className={cn(
                  'rounded-md px-2.5 py-1 transition-colors',
                  logFilter === 'issues'
                    ? 'bg-accent font-medium text-foreground'
                    : 'text-muted-foreground hover:text-foreground'
                )}
              >
                仅警告与错误
              </button>
            </div>
          </div>

          <div className="max-h-72 overflow-y-auto rounded-xl border border-border bg-card">
            {logs.length === 0 ? (
              <div className="px-5 py-10 text-center text-xs text-muted-foreground">
                {logFilter === 'issues' ? '近期没有警告或错误记录' : '暂无日志记录'}
              </div>
            ) : (
              <div className="divide-y divide-border-subtle font-mono text-[11px]">
                {logs.map((entry, idx) => (
                  <div
                    key={`${entry.timestamp}-${idx}`}
                    className="grid grid-cols-[64px_52px_1fr] items-baseline gap-2.5 px-4 py-2"
                  >
                    <span className="tabular-nums text-muted-foreground">
                      {entry.timestamp}
                    </span>
                    <span
                      className={cn(
                        'uppercase',
                        entry.level === 'error'
                          ? 'font-medium text-destructive'
                          : entry.level === 'warn'
                            ? 'font-medium text-status-warn'
                            : 'text-muted-foreground'
                      )}
                    >
                      {entry.level}
                    </span>
                    <span className="min-w-0 break-all text-foreground">
                      <span className="mr-2 text-muted-foreground">
                        [{entry.target}]
                      </span>
                      {entry.message}
                    </span>
                  </div>
                ))}
              </div>
            )}
          </div>
        </section>

        {/* Section 4: About & Updates */}
        <section className="flex flex-col gap-3">
          <h2 className="text-xs font-medium tracking-wide text-muted-foreground">
            关于
          </h2>

          <div className="flex flex-col divide-y divide-border-subtle rounded-xl border border-border bg-card">
            <div className="flex flex-wrap items-center justify-between gap-4 px-5 py-3.5">
              <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
                <span className="text-sm font-medium text-foreground">
                  BeBot
                </span>
                <Badge
                  variant="secondary"
                  className="h-5 rounded px-1.5 font-mono text-[11px] font-normal text-foreground"
                >
                  v{status?.version ?? '0.1.3'}
                </Badge>
                <a
                  href="https://github.com/zxzxovo/bebot"
                  target="_blank"
                  rel="noreferrer"
                  className="text-xs text-muted-foreground underline-offset-4 hover:text-foreground hover:underline"
                >
                  GitHub · MIT
                </a>
              </div>

              <div className="flex items-center gap-2">
                {updateInfo && !updateInfo.hasUpdate && (
                  <Badge
                    variant="secondary"
                    className="h-5 gap-1 rounded px-1.5 text-[11px] font-normal text-muted-foreground"
                  >
                    <CircleCheck className="size-3 text-status-ok" />
                    已是最新
                  </Badge>
                )}
                <Button
                  type="button"
                  variant="outline"
                  size="sm"
                  disabled={checkingUpdate || applyingUpdate || restartingAfterUpdate}
                  onClick={() => void handleCheckUpdate()}
                >
                  {checkingUpdate && (
                    <LoaderCircle
                      className="animate-spin"
                      data-icon="inline-start"
                    />
                  )}
                  {checkingUpdate ? '检查中…' : '检查更新'}
                </Button>
              </div>
            </div>

            {updateInfo?.hasUpdate && (
              <div className="flex flex-col gap-2.5 bg-muted/25 px-5 py-3 text-xs sm:flex-row sm:items-center sm:justify-between">
                <div className="flex min-w-0 flex-col gap-0.5">
                  <div className="flex flex-wrap items-center gap-2">
                    <span className="font-medium text-foreground">
                      发现新版本 v{updateInfo.latestVersion}
                    </span>
                    <a
                      href={updateInfo.releaseUrl}
                      target="_blank"
                      rel="noreferrer"
                      className="text-muted-foreground underline-offset-4 hover:text-foreground hover:underline"
                    >
                      查看更新说明
                    </a>
                  </div>
                  {!updateInfo.canAutoUpdate && updateInfo.autoUpdateReason && (
                    <span className="text-muted-foreground">
                      {updateInfo.autoUpdateReason}
                    </span>
                  )}
                </div>

                <div className="flex shrink-0 items-center gap-2">
                  {updateInfo.canAutoUpdate ? (
                    <Button
                      type="button"
                      size="sm"
                      disabled={applyingUpdate || restartingAfterUpdate}
                      onClick={() => void handleApplyUpdate()}
                    >
                      {applyingUpdate || restartingAfterUpdate ? (
                        <LoaderCircle
                          className="animate-spin"
                          data-icon="inline-start"
                        />
                      ) : (
                        <ArrowUp data-icon="inline-start" />
                      )}
                      {restartingAfterUpdate
                        ? '重启中…'
                        : applyingUpdate
                          ? '下载更新中…'
                          : '立即更新并重启'}
                    </Button>
                  ) : (
                    <Button asChild variant="outline" size="sm">
                      <a
                        href={updateInfo.releaseUrl}
                        target="_blank"
                        rel="noreferrer"
                      >
                        前往下载
                      </a>
                    </Button>
                  )}
                </div>
              </div>
            )}
          </div>
        </section>
      {/* Change Admin Password Dialog */}
      <Dialog
        open={pwDialogOpen}
        onOpenChange={(open) => {
          if (open) openPwDialog()
          else closePwDialog()
        }}
      >
        <DialogContent className="sm:max-w-sm">
          <DialogHeader>
            <DialogTitle>修改管理员密码</DialogTitle>
          </DialogHeader>

          <FieldGroup className="gap-4">
            <Field>
              <FieldLabel htmlFor="pw-current">当前密码</FieldLabel>
              <Input
                id="pw-current"
                type="password"
                value={currentPassword}
                onChange={(e) => setCurrentPassword(e.target.value)}
                autoComplete="current-password"
              />
            </Field>
            <Field>
              <FieldLabel htmlFor="pw-new">新密码（至少 4 位）</FieldLabel>
              <Input
                id="pw-new"
                type="password"
                value={newPassword}
                onChange={(e) => setNewPassword(e.target.value)}
                autoComplete="new-password"
              />
            </Field>
            <Field>
              <FieldLabel htmlFor="pw-confirm">确认新密码</FieldLabel>
              <Input
                id="pw-confirm"
                type="password"
                value={confirmPassword}
                onChange={(e) => setConfirmPassword(e.target.value)}
                autoComplete="new-password"
              />
            </Field>
          </FieldGroup>

          <DialogFooter>
            <Button variant="outline" onClick={closePwDialog}>
              取消
            </Button>
            <Button
              disabled={savingPw}
              onClick={() => void handleSubmitPassword()}
            >
              {savingPw ? '保存中…' : '确认修改'}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </PageShell>
  )
}
