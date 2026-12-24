import type {
  InputModality,
  ModelConfigDto,
  OutputModality,
  ProviderProtocol,
  ReasoningEffort,
} from '@/types/domain'

export const PROTOCOL_OPTIONS: Array<{
  value: ProviderProtocol
  label: string
  shortLabel: string
  defaultBaseUrl: string
  endpointHint: string
}> = [
  {
    value: 'openai_completions',
    label: 'OpenAI Chat Completions',
    shortLabel: 'OpenAI Completions',
    defaultBaseUrl: 'https://api.openai.com/v1',
    endpointHint: 'POST /chat/completions · 通用标准接口',
  },
  {
    value: 'openai_responses',
    label: 'OpenAI Responses',
    shortLabel: 'OpenAI Responses',
    defaultBaseUrl: 'https://api.openai.com/v1',
    endpointHint: 'POST /responses · 新版推理与多模态响应接口',
  },
  {
    value: 'anthropic',
    label: 'Anthropic Messages',
    shortLabel: 'Anthropic',
    defaultBaseUrl: 'https://api.anthropic.com',
    endpointHint: 'POST /v1/messages · Claude 原生协议',
  },
  {
    value: 'gemini',
    label: 'Google Gemini',
    shortLabel: 'Gemini',
    defaultBaseUrl: 'https://generativelanguage.googleapis.com/v1beta',
    endpointHint: 'POST /models/{model}:generateContent · 原生聊天与生图接口',
  },
]

export const INPUT_MODALITY_OPTIONS: Array<{
  value: InputModality
  label: string
}> = [
  { value: 'text', label: '文本' },
  { value: 'image', label: '图片' },
  { value: 'audio', label: '音频' },
  { value: 'video', label: '视频' },
  { value: 'pdf', label: 'PDF' },
]

export const OUTPUT_MODALITY_OPTIONS: Array<{
  value: OutputModality
  label: string
}> = [
  { value: 'text', label: '文本' },
  { value: 'image', label: '图片' },
  { value: 'audio', label: '音频' },
]

export const REASONING_EFFORT_OPTIONS: Array<{
  value: ReasoningEffort
  label: string
}> = [
  { value: 'none', label: '关' },
  { value: 'low', label: '低' },
  { value: 'medium', label: '中' },
  { value: 'high', label: '高' },
  { value: 'xhigh', label: '极高' },
  { value: 'max', label: '最大' },
]

export function getProtocolMeta(protocol: ProviderProtocol) {
  return (
    PROTOCOL_OPTIONS.find((item) => item.value === protocol) ??
    PROTOCOL_OPTIONS[0]
  )
}

export function createConservativeGpt56SolDefaults(
  modelId = 'gpt-5.6-sol',
  source = 'gpt-5.6-sol'
): ModelConfigDto {
  const lower = modelId.toLowerCase()
  const isImage =
    lower.includes('image') ||
    lower.includes('dall-e') ||
    lower.includes('flux') ||
    lower.includes('imagen')

  if (isImage) {
    return {
      id: modelId,
      displayName: formatDisplayName(modelId),
      description: '',
      category: 'image',
      enabled: true,
      inputModalities: ['text'],
      outputModalities: ['image'],
      toolCall: false,
      structuredOutput: false,
      reasoning: false,
      reasoningEfforts: [],
      defaultReasoningEffort: 'none',
      canToggleReasoning: false,
      reasoningRequestFormat: 'auto',
      reasoningBudgetTokens: null,
      contextWindow: 32768,
      maxOutputTokens: 4096,
      source,
    }
  }

  return {
    id: modelId,
    displayName:
      modelId === 'gpt-5.6-sol' ? 'GPT-5.6 Sol' : formatDisplayName(modelId),
    description: '',
    category: 'chat',
    enabled: true,
    inputModalities: ['text', 'image', 'pdf'],
    outputModalities: ['text'],
    toolCall: true,
    structuredOutput: true,
    reasoning: true,
    reasoningEfforts: ['low', 'medium', 'high'],
    defaultReasoningEffort: 'medium',
    canToggleReasoning: true,
    reasoningRequestFormat: 'auto',
    reasoningBudgetTokens: null,
    contextWindow: 1050000,
    maxOutputTokens: 128000,
    source,
  }
}

function formatDisplayName(modelId: string): string {
  const raw = modelId.includes('/') ? modelId.split('/').pop() ?? modelId : modelId
  return raw
    .split(/[-_]+/)
    .filter(Boolean)
    .map((seg) => {
      if (/^(gpt|o\d|deepseek|glm|qwen|claude|gemini|grok|llama)$/i.test(seg)) {
        return seg.toUpperCase()
      }
      return seg.charAt(0).toUpperCase() + seg.slice(1)
    })
    .join(' ')
    .replace(/\bGpt\b/g, 'GPT')
}

export function formatTokenCount(tokens: number | null): string {
  if (!tokens || tokens <= 0) return '默认'
  if (tokens >= 1000000) {
    const m = tokens / 1000000
    return Number.isInteger(m) ? `${m}M` : `${m.toFixed(1)}M`
  }
  if (tokens >= 1000) {
    return `${Math.round(tokens / 1000)}K`
  }
  return String(tokens)
}

export function formatReasoningEfforts(efforts: ReasoningEffort[]): string {
  if (efforts.length === 0) return '未设置'
  return efforts
    .map(
      (e) => REASONING_EFFORT_OPTIONS.find((opt) => opt.value === e)?.label ?? e
    )
    .join('、')
}

export function summarizeModelCapabilities(model: ModelConfigDto): string {
  const parts = [
    `${formatTokenCount(model.contextWindow)} 上下文`,
    `${formatTokenCount(model.maxOutputTokens)} 输出`,
  ]
  if (model.toolCall) parts.push('工具')
  if (model.structuredOutput) parts.push('结构化')
  if (model.reasoning) {
    parts.push(`推理(${formatReasoningEfforts(model.reasoningEfforts)})`)
  }
  return parts.join(' · ')
}
