import { describe, expect, test } from 'bun:test'
import type { DeliveryStatus } from '@/types/domain'
import {
  describeTrialFailure,
  describeTrialResult,
  trialMessageOf,
  trialPreview,
} from './routineTrial'

const TARGET = '工作群'
const message = (deliveryStatus: DeliveryStatus | null, content = '今晚八点开会') => ({
  content,
  deliveryStatus,
})

describe('trial run wording', () => {
  test('a sent trial reads as a trial, not as a scheduled execution', () => {
    const toast = describeTrialResult(TARGET, message('sent'))

    expect(toast.severity).toBe('success')
    expect(toast.title).toBe('试跑完成：已发送到「工作群」')
    expect(toast.description).toContain('今晚八点开会')
    expect(toast.description).toContain('试跑不消耗一次性任务，也不改变下次运行时间')
  })

  test('a web conversation has no delivery tracking and still succeeds', () => {
    const toast = describeTrialResult(TARGET, message(null))

    expect(toast.severity).toBe('success')
    expect(toast.title).toBe('试跑完成：已发送到「工作群」')
  })

  test('a message that was created but not delivered is a failure', () => {
    const failed = describeTrialResult(TARGET, message('failed'))
    expect(failed.severity).toBe('error')
    expect(failed.title).toBe('试跑已生成消息但发送失败：发送到「工作群」未送达')
    expect(failed.description).toContain('今晚八点开会')

    const partial = describeTrialResult(TARGET, message('partial'))
    expect(partial.severity).toBe('error')
    expect(partial.title).toBe('试跑已生成消息但发送失败：发送到「工作群」未全部送达')
  })

  test('an unconfirmed delivery is neither reported as sent nor as failed', () => {
    for (const status of ['unknown', 'pending'] as const) {
      const toast = describeTrialResult(TARGET, message(status))
      expect(toast.severity).toBe('warning')
      expect(toast.title).toContain('试跑已生成消息')
      expect(toast.description).toContain('今晚八点开会')
    }
  })

  test('without the returned message the toast says delivery is unconfirmed', () => {
    const toast = describeTrialResult(TARGET, null)

    expect(toast.severity).toBe('warning')
    expect(toast.title).toBe('试跑已发出：发送到「工作群」，送达状态未确认')
    expect(toast.description).toBe('试跑不消耗一次性任务，也不改变下次运行时间')
  })

  test('a failed trial request says the formal plan was untouched', () => {
    const toast = describeTrialFailure(new Error('网络错误'))

    expect(toast.severity).toBe('error')
    expect(toast.title).toBe('试跑失败：网络错误（正式计划未受影响）')
  })

  test('an unknown failure reason still reports a trial failure', () => {
    expect(describeTrialFailure('boom').title).toBe(
      '试跑失败：未知错误（正式计划未受影响）'
    )
  })

  test('the preview is one line and bounded', () => {
    expect(trialPreview('  第一行\n第二行  ')).toBe('第一行 第二行')
    expect(trialPreview('   ')).toBe('（空消息）')

    const long = trialPreview('好'.repeat(60))
    expect(long).toBe(`${'好'.repeat(48)}…`)
  })
})

describe('trial run payload', () => {
  test('nothing resolved means no message', () => {
    expect(trialMessageOf(undefined)).toBeNull()
    expect(trialMessageOf(null)).toBeNull()
  })

  test('a message payload keeps its content and delivery status', () => {
    expect(trialMessageOf({ content: '到点了', deliveryStatus: 'failed' })).toEqual({
      content: '到点了',
      deliveryStatus: 'failed',
    })
  })

  test('an unrecognised delivery status counts as untracked', () => {
    expect(trialMessageOf({ content: '到点了', deliveryStatus: 'exploded' })).toEqual({
      content: '到点了',
      deliveryStatus: null,
    })
  })

  test('a payload without content is not a message', () => {
    expect(trialMessageOf({ deliveryStatus: 'sent' })).toBeNull()
  })
})
