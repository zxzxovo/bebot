import { describe, expect, test } from 'bun:test'
import {
  buildRoutineScheduleSpec, defaultRoutineScheduleForm, DEFAULT_ROUTINE_INTERVAL_MINS,
  DEFAULT_ROUTINE_TIME, routineScheduleFormFrom, toggleWeekdaySelection,
} from './routineSchedule'

const ONCE_FALLBACK = '2026-05-01 09:30'

describe('routineScheduleFormFrom', () => {
  test('editing a daily routine resets the other kinds to clean defaults', () => {
    expect(routineScheduleFormFrom({ scheduleKind: 'daily', scheduleSpec: '07:45' }, ONCE_FALLBACK)).toEqual({
      kind: 'daily', time: '07:45', onceSpec: ONCE_FALLBACK, intervalMins: DEFAULT_ROUTINE_INTERVAL_MINS, weekdays: ['MON', 'WED', 'FRI'],
    })
  })
  test('editing a weekly routine parses days and time, leaving time/day defaults elsewhere', () => {
    expect(routineScheduleFormFrom({ scheduleKind: 'weekly', scheduleSpec: 'mon,Friday@18:30' }, ONCE_FALLBACK)).toEqual({
      kind: 'weekly', time: '18:30', weekdays: ['MON', 'FRIDAY'], intervalMins: DEFAULT_ROUTINE_INTERVAL_MINS, onceSpec: ONCE_FALLBACK,
    })
  })
  test('weekly spec without days keeps a usable selection', () => {
    const form = routineScheduleFormFrom({ scheduleKind: 'weekly', scheduleSpec: '@08:00' }, ONCE_FALLBACK)
    expect(form.weekdays).toEqual(['MON', 'WED', 'FRI'])
    expect(form.time).toBe('08:00')
  })
  test('interval and once routines fill only their own parameter', () => {
    const interval = routineScheduleFormFrom({ scheduleKind: 'interval', scheduleSpec: '120' }, ONCE_FALLBACK)
    expect([interval.intervalMins, interval.time, interval.onceSpec]).toEqual(['120', DEFAULT_ROUTINE_TIME, ONCE_FALLBACK])
    const once = routineScheduleFormFrom({ scheduleKind: 'once', scheduleSpec: '+15m' }, ONCE_FALLBACK)
    expect([once.onceSpec, once.intervalMins, once.time]).toEqual(['+15m', DEFAULT_ROUTINE_INTERVAL_MINS, DEFAULT_ROUTINE_TIME])
  })
})

describe('defaultRoutineScheduleForm', () => {
  test('switching kind resets the cancelled kind parameters', () => {
    const switched = defaultRoutineScheduleForm('interval', ONCE_FALLBACK)
    expect(switched).toEqual({ kind: 'interval', time: DEFAULT_ROUTINE_TIME, onceSpec: ONCE_FALLBACK, intervalMins: DEFAULT_ROUTINE_INTERVAL_MINS, weekdays: ['MON', 'WED', 'FRI'] })
    expect(switched.time).not.toBe('07:45')
    expect(switched.weekdays).not.toEqual(['SUN'])
  })
})

describe('toggleWeekdaySelection', () => {
  test('adds, removes, and never removes the last weekday', () => {
    expect(toggleWeekdaySelection(['MON'], 'TUE')).toEqual(['MON', 'TUE'])
    expect(toggleWeekdaySelection(['MON', 'TUE'], 'MON')).toEqual(['TUE'])
    expect(toggleWeekdaySelection(['MON'], 'MON')).toEqual(['MON'])
  })
})

describe('buildRoutineScheduleSpec', () => {
  const base = defaultRoutineScheduleForm('daily', ONCE_FALLBACK)
  test('submits only the selected kind parameters', () => {
    expect(buildRoutineScheduleSpec({ ...base, time: '09:00' })).toEqual({ ok: true, spec: '09:00' })
    expect(buildRoutineScheduleSpec({ ...base, time: '07:30', intervalMins: 'abc' })).toEqual({ ok: true, spec: '07:30' })
    expect(buildRoutineScheduleSpec({ ...base, kind: 'weekly', weekdays: ['MON', 'FRI'], time: '18:30' })).toEqual({ ok: true, spec: 'MON,FRI@18:30' })
    expect(buildRoutineScheduleSpec({ ...base, kind: 'interval', intervalMins: ' 60 ' })).toEqual({ ok: true, spec: '60' })
    expect(buildRoutineScheduleSpec({ ...base, kind: 'once', onceSpec: ' +15m ' })).toEqual({ ok: true, spec: '+15m' })
  })
  test('rejects invalid values for the selected kind', () => {
    for (const patch of [
      { kind: 'interval', intervalMins: '' }, { kind: 'interval', intervalMins: '1.5' },
      { kind: 'interval', intervalMins: '10081' }, { kind: 'interval', intervalMins: '0' },
      { kind: 'weekly', weekdays: [] }, { kind: 'daily', time: '25:00' }, { kind: 'once', onceSpec: '  ' },
    ] as const) {
      expect(buildRoutineScheduleSpec({ ...base, ...patch })).toMatchObject({ ok: false })
    }
  })
})
