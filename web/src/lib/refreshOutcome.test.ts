import { describe, expect, test } from 'bun:test'
import { errorMessage } from './errors'
import {
  refreshFailed,
  refreshSucceeded,
  saveConclusion,
} from './refreshOutcome'

describe('saveConclusion', () => {
  test('a refreshed save reports the plain success text', () => {
    expect(saveConclusion('提供商配置已更新', refreshSucceeded([]))).toEqual({
      tone: 'success',
      text: '提供商配置已更新',
    })
  })

  test('a failed refresh keeps the saved wording and adds the refresh error', () => {
    expect(
      saveConclusion(
        '已添加模型提供商',
        refreshFailed(new Error('网络中断'))
      )
    ).toEqual({
      tone: 'warning',
      text: '已添加模型提供商，但列表刷新失败：网络中断',
    })
    // The wording never asks the user to save again.
    expect(
      saveConclusion('已添加模型提供商', refreshFailed(new Error('超时'))).text
    ).not.toMatch(/保存失败|重试/)
  })
})

describe('errorMessage', () => {
  test('prefers the thrown message, then a string, then the fallback', () => {
    expect(errorMessage(new Error(' 重复模型 ID '), '保存失败')).toBe(
      '重复模型 ID'
    )
    expect(errorMessage(' 直接字符串 ', '保存失败')).toBe('直接字符串')
    expect(errorMessage(new Error('   '), '保存失败')).toBe('保存失败')
    expect(errorMessage(undefined, '保存失败')).toBe('保存失败')
  })
})
