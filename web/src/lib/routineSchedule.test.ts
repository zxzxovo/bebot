import { describe, expect, test } from 'bun:test'
import {
  buildRoutineScheduleSpec,
  defaultRoutineScheduleForm,
  DEFAULT_ROUTINE_INTERVAL_MINS,
  DEFAULT_ROUTINE_TIME,
  routineScheduleFormFrom,
  toggleWeekdaySelection,
} from './routineSchedule'

const ONCE_FALLBACK = '2026-05-01 09:30'

describe('routineScheduleFormFrom', () => {
  test('editing a daily routine resets the other kinds to clean defaults', () => {
    const form = routineScheduleFormFrom(
      { scheduleKind: 'daily', scheduleSpec: '07:45' },
      ONCE_FALLBACK
    )

    expect(form).toEqual({
      kind: 'daily',
      time: '07:45',
      onceSpec: ONCE_FALLBACK,
      intervalMins: DEFAULT_ROUTINE_INTERVAL_MINS,
      weekdays: ['MON', 'WED', 'FRI'],
    })
  })

  test('editing a weekly routine parses days and time, leaving time/day defaults elsewhere', () => {
    const form = routineScheduleFormFrom(
      { scheduleKind: 'weekly', scheduleSpec: 'mon,Friday@18:30' },
      ONCE_FALLBACK
    )

    expect(form.kind).toBe('weekly')
    expect(form.time).toBe('18:30')
    expect(form.weekdays).toEqual(['MON', 'FRIDAY'])
    expect(form.intervalMins).toBe(DEFAULT_ROUTINE_INTERVAL_MINS)
    expect(form.onceSpec).toBe(ONCE_FALLBACK)
  })

  test('weekly spec without days keeps a usable selection', () => {
    const form = routineScheduleFormFrom(
      { scheduleKind: 'weekly', scheduleSpec: '@08:00' },
      ONCE_FALLBACK
    )
    expect(form.weekdays).toEqual(['MON', 'WED', 'FRI'])
    expect(form.time).toBe('08:00')
  })

  test('interval and once routines fill only their own parameter', () => {
    const interval = routineScheduleFormFrom(
      { scheduleKind: 'interval', scheduleSpec: '120' },
      ONCE_FALLBACK
    )
    expect(interval.intervalMins).toBe('120')
    expect(interval.time).toBe(DEFAULT_ROUTINE_TIME)
    expect(interval.onceSpec).toBe(ONCE_FALLBACK)

    const once = routineScheduleFormFrom(
      { scheduleKind: 'once', scheduleSpec: '+15m' },
      ONCE_FALLBACK
    )
    expect(once.onceSpec).toBe('+15m')
    expect(once.intervalMins).toBe(DEFAULT_ROUTINE_INTERVAL_MINS)
    expect(once.time).toBe(DEFAULT_ROUTINE_TIME)
  })
})

describe('defaultRoutineScheduleForm', () => {
  test('switching kind resets the cancelled kind parameters', () => {
    const edited = {
      kind: 'daily' as const,
      time: '07:45',
      onceSpec: '+2h',
      intervalMins: '15',
      weekdays: ['SUN'],
    }
    // What the editor does when the user switches the schedule kind.
    const switched = defaultRoutineScheduleForm('interval', ONCE_FALLBACK)

    expect(switched).toEqual({
      kind: 'interval',
      time: DEFAULT_ROUTINE_TIME,
      onceSpec: ONCE_FALLBACK,
      intervalMins: DEFAULT_ROUTINE_INTERVAL_MINS,
      weekdays: ['MON', 'WED', 'FRI'],
    })
    // Nothing from the daily form leaks into the interval form.
    expect(switched.time).not.toBe(edited.time)
    expect(switched.weekdays).not.toEqual(edited.weekdays)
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
    expect(buildRoutineScheduleSpec({ ...base, time: '09:00' })).toEqual({
      ok: true,
      spec: '09:00',
    })
    expect(
      buildRoutineScheduleSpec({ ...base, time: '07:30', intervalMins: 'abc' })
    ).toEqual({ ok: true, spec: '07:30' })
    expect(
      buildRoutineScheduleSpec({
        ...base,
        kind: 'weekly',
        weekdays: ['MON', 'FRI'],
        time: '18:30',
      })
    ).toEqual({ ok: true, spec: 'MON,FRI@18:30' })
    expect(
      buildRoutineScheduleSpec({ ...base, kind: 'interval', intervalMins: ' 60 ' })
    ).toEqual({ ok: true, spec: '60' })
    expect(
      buildRoutineScheduleSpec({ ...base, kind: 'once', onceSpec: ' +15m ' })
    ).toEqual({ ok: true, spec: '+15m' })
  })

  test('rejects invalid values for the selected kind', () => {
    expect(
      buildRoutineScheduleSpec({ ...base, kind: 'interval', intervalMins: '' })
    ).toMatchObject({ ok: false })
    expect(
      buildRoutineScheduleSpec({ ...base, kind: 'interval', intervalMins: '1.5' })
    ).toMatchObject({ ok: false })
    expect(
      buildRoutineScheduleSpec({
        ...base,
        kind: 'interval',
        intervalMins: '10081',
      })
    ).toMatchObject({ ok: false })
    expect(
      buildRoutineScheduleSpec({ ...base, kind: 'interval', intervalMins: '0' })
    ).toMatchObject({ ok: false })
    expect(
      buildRoutineScheduleSpec({ ...base, kind: 'weekly', weekdays: [] })
    ).toMatchObject({ ok: false })
    expect(
      buildRoutineScheduleSpec({ ...base, kind: 'daily', time: '25:00' })
    ).toMatchObject({ ok: false })
    expect(
      buildRoutineScheduleSpec({ ...base, kind: 'once', onceSpec: '  ' })
    ).toMatchObject({ ok: false })
  })
})
