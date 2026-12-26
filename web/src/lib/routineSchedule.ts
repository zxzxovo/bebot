import type { RoutineScheduleKind } from '../types/domain'
import { parseIntField } from './intInput'

export interface RoutineScheduleForm {
  kind: RoutineScheduleKind; time: string; onceSpec: string; intervalMins: string; weekdays: string[]
}
export interface RoutineScheduleSource { scheduleKind: RoutineScheduleKind; scheduleSpec: string }
export type RoutineScheduleSpecResult = { ok: true; spec: string } | { ok: false; message: string }

export const DEFAULT_ROUTINE_TIME = '09:00'
export const DEFAULT_ROUTINE_INTERVAL_MINS = '60'
export const DEFAULT_ROUTINE_WEEKDAYS = ['MON', 'WED', 'FRI']
export const INTERVAL_MINUTES_BOUNDS = { min: 1, max: 10080, label: '间隔分钟数' }
const HHMM = /^([01]\d|2[0-3]):[0-5]\d$/

export const defaultRoutineScheduleForm = (kind: RoutineScheduleKind, defaultOnceSpec: string): RoutineScheduleForm => ({
  kind, time: DEFAULT_ROUTINE_TIME, onceSpec: defaultOnceSpec,
  intervalMins: DEFAULT_ROUTINE_INTERVAL_MINS, weekdays: [...DEFAULT_ROUTINE_WEEKDAYS],
})

export function routineScheduleFormFrom(routine: RoutineScheduleSource, defaultOnceSpec: string): RoutineScheduleForm {
  const form = defaultRoutineScheduleForm(routine.scheduleKind, defaultOnceSpec)
  const spec = routine.scheduleSpec.trim()
  if (!spec) return form
  if (routine.scheduleKind === 'daily') return { ...form, time: spec }
  if (routine.scheduleKind === 'once') return { ...form, onceSpec: spec }
  if (routine.scheduleKind === 'interval') return { ...form, intervalMins: spec }
  if (routine.scheduleKind === 'weekly') {
    const [daysPart, timePart] = spec.split('@')
    const weekdays = (daysPart ?? '').split(',').map((d) => d.trim().toUpperCase()).filter(Boolean)
    return { ...form, weekdays: weekdays.length ? weekdays : form.weekdays, time: timePart?.trim() || form.time }
  }
  return form
}

export const toggleWeekdaySelection = (weekdays: string[], code: string) =>
  !weekdays.includes(code) ? [...weekdays, code] : weekdays.length === 1 ? weekdays : weekdays.filter((d) => d !== code)

export function buildRoutineScheduleSpec(form: RoutineScheduleForm): RoutineScheduleSpecResult {
  if (form.kind === 'daily') {
    const time = form.time.trim()
    return HHMM.test(time) ? { ok: true, spec: time } : { ok: false, message: '每天触发时间格式应为 HH:MM（如 09:00）' }
  }
  if (form.kind === 'weekly') {
    const time = form.time.trim()
    if (!HHMM.test(time)) return { ok: false, message: '每周触发时间格式应为 HH:MM（如 09:00）' }
    if (!form.weekdays.length) return { ok: false, message: '请至少选择一个星期几' }
    return { ok: true, spec: `${form.weekdays.join(',')}@${time}` }
  }
  if (form.kind === 'interval') {
    const parsed = parseIntField(form.intervalMins, INTERVAL_MINUTES_BOUNDS)
    return parsed.ok ? { ok: true, spec: String(parsed.value) } : { ok: false, message: parsed.message }
  }
  if (form.kind === 'once') {
    const spec = form.onceSpec.trim()
    return spec ? { ok: true, spec } : { ok: false, message: '请填写单次触发时间（如 2026-12-09 20:30 或 +15m）' }
  }
  return { ok: false, message: '未知的触发频率' }
}
