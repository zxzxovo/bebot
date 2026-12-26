import type { InputModality, ModelConfigDto, OutputModality, ProviderProtocol, ReasoningEffort } from '@/types/domain'

export const PROTOCOL_OPTIONS: Array<{
  value: ProviderProtocol; label: string; shortLabel: string; defaultBaseUrl: string; endpointHint: string
}> = [
  { value: 'openai_completions', label: 'OpenAI Chat Completions', shortLabel: 'OpenAI Completions', defaultBaseUrl: 'https://api.openai.com/v1', endpointHint: 'POST /chat/completions · 通用标准接口' },
  { value: 'openai_responses', label: 'OpenAI Responses', shortLabel: 'OpenAI Responses', defaultBaseUrl: 'https://api.openai.com/v1', endpointHint: 'POST /responses · 新版推理与多模态响应接口' },
  { value: 'anthropic', label: 'Anthropic Messages', shortLabel: 'Anthropic', defaultBaseUrl: 'https://api.anthropic.com', endpointHint: 'POST /v1/messages · Claude 原生协议' },
  { value: 'gemini', label: 'Google Gemini', shortLabel: 'Gemini', defaultBaseUrl: 'https://generativelanguage.googleapis.com/v1beta', endpointHint: 'POST /models/{model}:generateContent · 原生聊天与生图接口' },
]

export const INPUT_MODALITY_OPTIONS: Array<{ value: InputModality; label: string }> = [
  { value: 'text', label: '文本' }, { value: 'image', label: '图片' },
  { value: 'audio', label: '音频' }, { value: 'video', label: '视频' }, { value: 'pdf', label: 'PDF' },
]

export const OUTPUT_MODALITY_OPTIONS: Array<{ value: OutputModality; label: string }> = [
  { value: 'text', label: '文本' }, { value: 'image', label: '图片' }, { value: 'audio', label: '音频' },
]

export const REASONING_EFFORT_OPTIONS: Array<{ value: ReasoningEffort; label: string }> = [
  { value: 'none', label: '关' }, { value: 'low', label: '低' }, { value: 'medium', label: '中' },
  { value: 'high', label: '高' }, { value: 'xhigh', label: '极高' }, { value: 'max', label: '最大' },
]

export const getProtocolMeta = (protocol: ProviderProtocol) =>
  PROTOCOL_OPTIONS.find((item) => item.value === protocol) ?? PROTOCOL_OPTIONS[0]

function formatDisplayName(modelId: string): string {
  const raw = modelId.includes('/') ? modelId.split('/').pop() ?? modelId : modelId
  return raw.split(/[-_]+/).filter(Boolean)
    .map((s) => (/^(gpt|o\d|deepseek|glm|qwen|claude|gemini|grok|llama)$/i.test(s) ? s.toUpperCase() : s.charAt(0).toUpperCase() + s.slice(1)))
    .join(' ')
    .replace(/\bGpt\b/g, 'GPT')
}

export function createConservativeGpt56SolDefaults(modelId = 'gpt-5.6-sol', source = 'gpt-5.6-sol'): ModelConfigDto {
  const isImage = /image|dall-e|flux|imagen/i.test(modelId)
  return {
    id: modelId,
    displayName: !isImage && modelId === 'gpt-5.6-sol' ? 'GPT-5.6 Sol' : formatDisplayName(modelId),
    description: '', category: isImage ? 'image' : 'chat', enabled: true,
    inputModalities: isImage ? ['text'] : ['text', 'image', 'pdf'],
    outputModalities: [isImage ? 'image' : 'text'],
    toolCall: !isImage, structuredOutput: !isImage, reasoning: !isImage,
    reasoningEfforts: isImage ? [] : ['low', 'medium', 'high'],
    defaultReasoningEffort: isImage ? 'none' : 'medium',
    canToggleReasoning: !isImage, reasoningRequestFormat: 'auto', reasoningBudgetTokens: null,
    contextWindow: isImage ? 32768 : 1050000, maxOutputTokens: isImage ? 4096 : 128000, source,
  }
}

export function formatTokenCount(tokens: number | null): string {
  if (!tokens || tokens <= 0) return '默认'
  if (tokens >= 1_000_000) { const m = tokens / 1_000_000; return Number.isInteger(m) ? `${m}M` : `${m.toFixed(1)}M` }
  return tokens >= 1000 ? `${Math.round(tokens / 1000)}K` : String(tokens)
}

export function formatReasoningEfforts(efforts: ReasoningEffort[]): string {
  return efforts.length ? efforts.map((e) => REASONING_EFFORT_OPTIONS.find((o) => o.value === e)?.label ?? e).join('、') : '未设置'
}

export function summarizeModelCapabilities(model: ModelConfigDto): string {
  return [
    `${formatTokenCount(model.contextWindow)} 上下文`,
    `${formatTokenCount(model.maxOutputTokens)} 输出`,
    model.toolCall && '工具',
    model.structuredOutput && '结构化',
    model.reasoning && `推理(${formatReasoningEfforts(model.reasoningEfforts)})`,
  ].filter(Boolean).join(' · ')
}
