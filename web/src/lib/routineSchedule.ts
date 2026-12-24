/**
 * Routine schedule form model.
 *
 * The editor keeps one parameter set per schedule kind in a single object, so
 * opening the editor always initialises every kind and switching kind resets
 * the parameters of the kind that is being cancelled. Only the parameters of
 * the selected kind ever reach the request.
 */

import type { RoutineScheduleKind } from '../types/domain'
import { parseIntField } from './intInput'

export interface RoutineScheduleForm {
  kind: RoutineScheduleKind
  /** HH:MM used by `daily` and `weekly`. */
  time: string
  /** Free-form spec used by `once` (YYYY-MM-DD HH:MM or relative +15m). */
  onceSpec: string
  /** Minutes between runs, used by `interval`. */
  intervalMins: string
  /** Weekday codes (MON..SUN), used by `weekly`. */
  weekdays: string[]
}

export const DEFAULT_ROUTINE_TIME = '09:00'
export const DEFAULT_ROUTINE_INTERVAL_MINS = '60'
export const DEFAULT_ROUTINE_WEEKDAYS = ['MON', 'WED', 'FRI']

const HHMM = /^([01]\d|2[0-3]):[0-5]\d$/

export const INTERVAL_MINUTES_BOUNDS = {
  min: 1,
  max: 10080,
  label: '间隔分钟数',
}

/** Clean parameter set for one kind. Other kinds' parameters are reset too. */
export function defaultRoutineScheduleForm(
  kind: RoutineScheduleKind,
  defaultOnceSpec: string
): RoutineScheduleForm {
  return {
    kind,
    time: DEFAULT_ROUTINE_TIME,
    onceSpec: defaultOnceSpec,
    intervalMins: DEFAULT_ROUTINE_INTERVAL_MINS,
    weekdays: [...DEFAULT_ROUTINE_WEEKDAYS],
  }
}

export interface RoutineScheduleSource {
  scheduleKind: RoutineScheduleKind
  scheduleSpec: string
}

/**
 * Builds a complete form from a stored routine: the matching kind's spec is
 * applied and every other kind keeps its clean default, never a value left over
 * from a previously edited routine.
 */
export function routineScheduleFormFrom(
  routine: RoutineScheduleSource,
  defaultOnceSpec: string
): RoutineScheduleForm {
  const form = defaultRoutineScheduleForm(routine.scheduleKind, defaultOnceSpec)
  const spec = routine.scheduleSpec.trim()
  if (spec === '') return form

  switch (routine.scheduleKind) {
    case 'daily':
      return { ...form, time: spec }
    case 'once':
      return { ...form, onceSpec: spec }
    case 'interval':
      return { ...form, intervalMins: spec }
    case 'weekly': {
      const [daysPart, timePart] = spec.split('@')
      const weekdays = (daysPart ?? '')
        .split(',')
        .map((day) => day.trim().toUpperCase())
        .filter((day) => day !== '')
      return {
        ...form,
        weekdays: weekdays.length > 0 ? weekdays : form.weekdays,
        time: timePart?.trim() || form.time,
      }
    }
    default:
      return form
  }
}

/** Weekly weekday toggle that never lets the selection become empty. */
export function toggleWeekdaySelection(weekdays: string[], code: string): string[] {
  if (!weekdays.includes(code)) return [...weekdays, code]
  if (weekdays.length === 1) return weekdays
  return weekdays.filter((day) => day !== code)
}

export type RoutineScheduleSpecResult =
  | { ok: true; spec: string }
  | { ok: false; message: string }

/** Validates and builds the request spec for the selected kind only. */
export function buildRoutineScheduleSpec(
  form: RoutineScheduleForm
): RoutineScheduleSpecResult {
  switch (form.kind) {
    case 'daily': {
      const time = form.time.trim()
      if (!HHMM.test(time)) {
        return { ok: false, message: '每天触发时间格式应为 HH:MM（如 09:00）' }
      }
      return { ok: true, spec: time }
    }
    case 'weekly': {
      const time = form.time.trim()
      if (!HHMM.test(time)) {
        return { ok: false, message: '每周触发时间格式应为 HH:MM（如 09:00）' }
      }
      if (form.weekdays.length === 0) {
        return { ok: false, message: '请至少选择一个星期几' }
      }
      return { ok: true, spec: `${form.weekdays.join(',')}@${time}` }
    }
    case 'interval': {
      const parsed = parseIntField(form.intervalMins, INTERVAL_MINUTES_BOUNDS)
      if (!parsed.ok) return { ok: false, message: parsed.message }
      return { ok: true, spec: String(parsed.value) }
    }
    case 'once': {
      const spec = form.onceSpec.trim()
      if (spec === '') {
        return {
          ok: false,
          message: '请填写单次触发时间（如 2026-12-09 20:30 或 +15m）',
        }
      }
      return { ok: true, spec }
    }
    default:
      return { ok: false, message: '未知的触发频率' }
  }
}
