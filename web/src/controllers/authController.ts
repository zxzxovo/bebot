import { useCallback, useEffect } from 'react'
import { api } from '@/lib/api'
import type { AuthController, AppStateController } from './types'

export function useAuthController(state: AppStateController): AuthController {
  const { setAuthStatus } = state

  useEffect(() => {
    let active = true
    api
      .getAuthStatus()
      .then((status) => {
        if (active) setAuthStatus(status)
      })
      .catch(() => {
        if (active) setAuthStatus({ authenticated: false, needsSetup: false })
      })
    return () => {
      active = false
    }
  }, [setAuthStatus])

  const logout = useCallback(async () => {
    try {
      const next = await api.logout()
      setAuthStatus(next)
    } catch {
      setAuthStatus({ authenticated: false, needsSetup: false })
    }
  }, [setAuthStatus])

  return { logout }
}
