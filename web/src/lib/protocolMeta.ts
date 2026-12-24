import type { ProviderProtocol } from '@/types/generated/ProviderProtocol'
import { getProtocolMeta } from './modelPresets'

export interface ProtocolMeta {
  value: ProviderProtocol
  label: string
  shortLabel: string
  defaultBaseUrl: string
  endpointHint: string
}

const UNKNOWN_PROTOCOL_META: ProtocolMeta = {
  value: 'openai_completions',
  label: '未知协议',
  shortLabel: '未知',
  defaultBaseUrl: '',
  endpointHint: '未识别的接口协议，请检查提供商配置',
}

/**
 * `getProtocolMeta` falls back to the first option, which is `undefined` when the
 * option table is empty. UI code always needs a renderable label.
 */
export function resolveProtocolMeta(protocol: ProviderProtocol): ProtocolMeta {
  return getProtocolMeta(protocol) ?? UNKNOWN_PROTOCOL_META
}
