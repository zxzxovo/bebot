import { useState, type FormEvent } from 'react'
import { ArrowRight, Eye, EyeOff, LoaderCircle, Moon, Sun } from '@/components/icons'
import { Button } from '@/components/ui/button'
import {
  Field,
  FieldDescription,
  FieldError,
  FieldGroup,
  FieldLabel,
} from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { ApiError, api } from '@/lib/api'
import { useTheme } from '@/lib/themeContext'

interface LoginPageProps {
  needsSetup: boolean
  onAuthenticated: () => void
}

export function LoginPage({ needsSetup, onAuthenticated }: LoginPageProps) {
  const { resolvedTheme, toggleTheme } = useTheme()
  const [password, setPassword] = useState('')
  const [confirmPassword, setConfirmPassword] = useState('')
  const [showPassword, setShowPassword] = useState(false)
  const [submitting, setSubmitting] = useState(false)
  const [error, setError] = useState<string | null>(null)

  const handleSubmit = async (e: FormEvent) => {
    e.preventDefault()
    const trimmed = password.trim()
    if (!trimmed) {
      setError('请输入管理员密码')
      return
    }
    if (needsSetup) {
      if (trimmed.length < 4) {
        setError('管理员密码至少需要 4 位')
        return
      }
      if (trimmed !== confirmPassword.trim()) {
        setError('两次输入的密码不一致')
        return
      }
    }

    setError(null)
    setSubmitting(true)
    try {
      if (needsSetup) {
        await api.setupAdmin({ password: trimmed })
      } else {
        await api.login({ password: trimmed })
      }
      onAuthenticated()
    } catch (err) {
      if (err instanceof ApiError) {
        setError(err.status === 401 ? '密码不正确，请重试' : err.message)
      } else {
        setError('无法连接 BeBot 服务，请确认后端已启动')
      }
    } finally {
      setSubmitting(false)
    }
  }

  return (
    <div className="relative flex min-h-dvh flex-col bg-background text-foreground">
      {/* Minimal top-right theme toggle */}
      <div className="flex justify-end p-5">
        <Button
          variant="ghost"
          size="sm"
          onClick={toggleTheme}
          className="text-muted-foreground"
        >
          {resolvedTheme === 'dark' ? (
            <Sun data-icon="inline-start" />
          ) : (
            <Moon data-icon="inline-start" />
          )}
          {resolvedTheme === 'dark' ? '浅色' : '深色'}
        </Button>
      </div>

      {/* Centered login / setup surface */}
      <div className="flex flex-1 items-center justify-center px-6 pb-16">
        <div className="w-full max-w-[360px]">
          <div className="mb-8 flex flex-col gap-3">
            <div className="flex size-9 items-center justify-center rounded-lg border border-border bg-card text-sm font-semibold tracking-tight text-foreground">
              Be
            </div>
            <div className="flex flex-col gap-1">
              <h1 className="text-xl font-medium tracking-tight text-foreground">
                {needsSetup ? '初始化 BeBot' : '登录 BeBot'}
              </h1>
              <p className="text-sm text-muted-foreground">
                {needsSetup
                  ? '首次启动，请设置单管理员访问密码'
                  : '输入单管理员密码进入控制面板'}
              </p>
            </div>
          </div>

          <form
            onSubmit={handleSubmit}
            className="rounded-xl border border-border bg-card p-5"
          >
            <FieldGroup className="gap-4">
              <Field data-invalid={!!error || undefined}>
                <FieldLabel htmlFor="admin-password">管理员密码</FieldLabel>
                <div className="relative">
                  <Input
                    id="admin-password"
                    type={showPassword ? 'text' : 'password'}
                    value={password}
                    onChange={(e) => {
                      setPassword(e.target.value)
                      if (error) setError(null)
                    }}
                    placeholder={needsSetup ? '至少 4 位密码' : '输入访问密码'}
                    aria-invalid={!!error || undefined}
                    autoFocus
                    disabled={submitting}
                    className="pr-9"
                  />
                  <button
                    type="button"
                    onClick={() => setShowPassword((v) => !v)}
                    aria-label={showPassword ? '隐藏密码' : '显示密码'}
                    className="absolute top-1/2 right-2.5 -translate-y-1/2 text-muted-foreground transition-colors hover:text-foreground"
                  >
                    {showPassword ? (
                      <EyeOff className="size-4" />
                    ) : (
                      <Eye className="size-4" />
                    )}
                  </button>
                </div>
              </Field>

              {needsSetup && (
                <Field data-invalid={!!error || undefined}>
                  <FieldLabel htmlFor="admin-password-confirm">
                    确认密码
                  </FieldLabel>
                  <Input
                    id="admin-password-confirm"
                    type={showPassword ? 'text' : 'password'}
                    value={confirmPassword}
                    onChange={(e) => {
                      setConfirmPassword(e.target.value)
                      if (error) setError(null)
                    }}
                    placeholder="再次输入密码"
                    aria-invalid={!!error || undefined}
                    disabled={submitting}
                  />
                </Field>
              )}

              {error ? (
                <FieldError>{error}</FieldError>
              ) : (
                <FieldDescription className="text-xs">
                  使用同源 HttpOnly Cookie 保持登录状态，密码仅以 Argon2 哈希存储。
                </FieldDescription>
              )}

              <div className="pt-1">
                <Button type="submit" disabled={submitting} className="w-full">
                  {submitting ? (
                    <>
                      <LoaderCircle className="animate-spin" data-icon="inline-start" />
                      {needsSetup ? '保存中…' : '验证中…'}
                    </>
                  ) : (
                    <>
                      {needsSetup ? '设置并进入控制台' : '进入控制台'}
                      <ArrowRight data-icon="inline-end" />
                    </>
                  )}
                </Button>
              </div>
            </FieldGroup>
          </form>
        </div>
      </div>
    </div>
  )
}
