import type { ModelRoleDto } from '@/types/generated/ModelRoleDto'
import { errorMessage } from './errors'

/**
 * Outcome of the list refresh that follows a successful remote write. Keeping it
 * separate from the write means a flaky refresh never reads as a failed save.
 */
export type RefreshOutcome =
  | { refreshed: true; roles: ModelRoleDto[] | null }
  | { refreshed: false; error: string }

export type CreateOutcome<T> = { value: T; refresh: RefreshOutcome }
export type WriteOutcome = { refresh: RefreshOutcome }

export interface SaveConclusion {
  tone: 'success' | 'warning'
  text: string
}

export function refreshSucceeded(
  roles: ModelRoleDto[] | null = null
): RefreshOutcome {
  return { refreshed: true, roles }
}

export function refreshFailed(
  error: unknown,
  fallback = '刷新列表失败'
): RefreshOutcome {
  return { refreshed: false, error: errorMessage(error, fallback) }
}

/** The single toast wording for a save, including a refresh that failed afterwards. */
export function saveConclusion(
  successText: string,
  refresh: RefreshOutcome
): SaveConclusion {
  if (refresh.refreshed) return { tone: 'success', text: successText }
  return {
    tone: 'warning',
    text: `${successText}，但列表刷新失败：${refresh.error}`,
  }
}
