import { useCallback, useEffect, useState } from 'react'
import { toast } from 'sonner'
import { api } from '@/lib/api'
import {
  WORKSPACE_RESOURCES,
  createWorkspaceLoader,
  failureNotice,
  workspaceReaders,
  type ResourceFailure,
} from '@/lib/workspaceLoad'
import type {
  AppStateController,
  WorkspaceController,
} from './types'

export function useWorkspaceController(
  state: AppStateController
): WorkspaceController {
  const { authStatus, applyResource, setAuthStatus, refs } = state

  const onResourceFailure = useCallback(
    (failure: ResourceFailure) => {
      if (failure.unauthorized) {
        setAuthStatus({ authenticated: false, needsSetup: false })
        return
      }
      toast.error(failureNotice([failure]) ?? failure.message)
    },
    [setAuthStatus]
  )

  // oxlint-disable-next-line react/refs -- Construction stores callbacks; only later reads invoke them.
  const [workspace] = useState(() =>
    createWorkspaceLoader({
      reads: workspaceReaders(api),
      apply: applyResource,
      onFailure: onResourceFailure,
    })
  )

  const scheduleAfter = useCallback(
    (ms: number, task: () => void) => {
      if (!refs.mountedRef.current) return
      const id = window.setTimeout(() => {
        refs.timersRef.current.delete(id)
        if (refs.mountedRef.current) task()
      }, ms)
      refs.timersRef.current.add(id)
    },
    [refs.mountedRef, refs.timersRef]
  )

  const refreshSystemStatus = useCallback(async () => {
    const report = await workspace.load(['systemStatus'], { silent: true })
    const failure = report.failures[0]
    if (failure) throw new Error(failure.message)
  }, [workspace])

  useEffect(() => {
    if (!authStatus?.authenticated) return
    const timer = window.setTimeout(() => {
      void workspace.load(WORKSPACE_RESOURCES)
    }, 0)
    return () => window.clearTimeout(timer)
  }, [authStatus?.authenticated, workspace])

  const mountedRef = refs.mountedRef
  const timers = refs.timersRef.current
  useEffect(() => {
    // oxlint-disable-next-line react/immutability -- This ref is owned by useAppState.
    mountedRef.current = true
    return () => {
      // oxlint-disable-next-line react-hooks/exhaustive-deps -- The cleanup closes over the stable ref owner.
      mountedRef.current = false
      for (const id of timers) window.clearTimeout(id)
      timers.clear()
    }
  }, [mountedRef, timers])

  return { workspace, scheduleAfter, refreshSystemStatus }
}
