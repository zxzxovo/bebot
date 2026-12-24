import { useEffect, useRef, useState } from 'react'
import { ChevronDown, ChevronRight, Sparkles } from '@/components/icons'
import { toast } from 'sonner'
import { Button } from '@/components/ui/button'
import { Checkbox } from '@/components/ui/checkbox'
import {
  Collapsible,
  CollapsibleContent,
  CollapsibleTrigger,
} from '@/components/ui/collapsible'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import {
  Field,
  FieldDescription,
  FieldGroup,
  FieldLabel,
} from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import {
  Select,
  SelectContent,
  SelectGroup,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select'
import { Switch } from '@/components/ui/switch'
import { Textarea } from '@/components/ui/textarea'
import { ToggleGroup, ToggleGroupItem } from '@/components/ui/toggle-group'
import { api } from '@/lib/api'
import { errorMessage } from '@/lib/errors'
import {
  createConservativeGpt56SolDefaults,
  INPUT_MODALITY_OPTIONS,
  OUTPUT_MODALITY_OPTIONS,
  REASONING_EFFORT_OPTIONS,
} from '@/lib/modelPresets'
import type {
  InputModality,
  ModelCategory,
  ModelConfigDto,
  OutputModality,
  ReasoningEffort,
} from '@/types/domain'

interface ModelConfigModalProps {
  open: boolean
  mode: 'create' | 'edit'
  initialModel: ModelConfigDto | null
  onOpenChange: (open: boolean) => void
  /** Persisting or staging the model. Rejecting keeps the dialog open with the input intact. */
  onConfirm: (model: ModelConfigDto) => Promise<void>
}

export function ModelConfigModal({
  open,
  mode,
  initialModel,
  onOpenChange,
  onConfirm,
}: ModelConfigModalProps) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      {open && (
        <ModelConfigModalBody
          key={`${mode}-${initialModel?.id ?? 'new'}`}
          mode={mode}
          initialModel={initialModel}
          onClose={() => onOpenChange(false)}
          onConfirm={onConfirm}
        />
      )}
    </Dialog>
  )
}

type SaveState = { status: 'idle' } | { status: 'saving' }

type MatchState =
  | { status: 'idle' }
  | { status: 'matching'; seq: number }

function ModelConfigModalBody({
  mode,
  initialModel,
  onClose,
  onConfirm,
}: {
  mode: 'create' | 'edit'
  initialModel: ModelConfigDto | null
  onClose: () => void
  onConfirm: (model: ModelConfigDto) => Promise<void>
}) {
  const [form, setForm] = useState<ModelConfigDto>(
    () => initialModel ?? createConservativeGpt56SolDefaults('gpt-5.6-sol', 'manual')
  )
  const [advancedOpen, setAdvancedOpen] = useState(false)
  const [saveState, setSaveState] = useState<SaveState>({ status: 'idle' })
  const [matchState, setMatchState] = useState<MatchState>({ status: 'idle' })

  // Bumped on every local edit so a late remote result cannot overwrite newer input.
  const editVersionRef = useRef(0)
  const matchSeqRef = useRef(0)
  const savingRef = useRef(false)
  const mountedRef = useRef(true)

  useEffect(() => {
    mountedRef.current = true
    return () => {
      mountedRef.current = false
    }
  }, [])

  /** Local draft edit: never touches remote state, invalidates in-flight auto-match. */
  const editForm = (updater: (prev: ModelConfigDto) => ModelConfigDto) => {
    if (savingRef.current) return
    editVersionRef.current += 1
    matchSeqRef.current += 1
    setMatchState({ status: 'idle' })
    setForm(updater)
  }

  const toggleInput = (modality: InputModality, checked: boolean) => {
    editForm((prev) => {
      const next = checked
        ? Array.from(new Set([...prev.inputModalities, modality]))
        : prev.inputModalities.filter((item) => item !== modality)
      return {
        ...prev,
        inputModalities: next.length > 0 ? next : ['text'],
      }
    })
  }

  const toggleOutput = (modality: OutputModality, checked: boolean) => {
    editForm((prev) => {
      const next = checked
        ? Array.from(new Set([...prev.outputModalities, modality]))
        : prev.outputModalities.filter((item) => item !== modality)
      return {
        ...prev,
        outputModalities: next.length > 0 ? next : ['text'],
      }
    })
  }

  const handleAutoMatch = async () => {
    const modelId = form.id.trim()
    if (!modelId) {
      toast.error('请先填写模型 ID')
      return
    }
    if (matchState.status === 'matching' || savingRef.current) return
    const versionAtRequest = editVersionRef.current
    matchSeqRef.current += 1
    const seq = matchSeqRef.current
    setMatchState({ status: 'matching', seq })
    try {
      const matched = await api.matchModelMetadata({ modelId })
      if (!mountedRef.current || matchSeqRef.current !== seq || savingRef.current) return
      if (editVersionRef.current !== versionAtRequest) return
      setForm((prev) => ({
        ...matched,
        enabled: prev.enabled,
        description: prev.description,
      }))
      toast.success(
        matched.source === 'models.dev'
          ? `已从 models.dev 匹配「${matched.id}」参数`
          : '未在 models.dev 找到唯一匹配，已按 GPT-5.6-sol 保守属性填充'
      )
    } catch (err) {
      if (!mountedRef.current || matchSeqRef.current !== seq || savingRef.current) return
      toast.error(errorMessage(err, '匹配 models.dev 失败'))
    } finally {
      if (mountedRef.current) {
        setMatchState((prev) =>
          prev.status === 'matching' && prev.seq === seq
            ? { status: 'idle' }
            : prev
        )
      }
    }
  }

  const handleSubmit = async () => {
    if (savingRef.current) return
    const id = form.id.trim()
    if (!id) {
      toast.error('请填写模型 ID')
      return
    }
    matchSeqRef.current += 1
    setMatchState({ status: 'idle' })
    savingRef.current = true
    setSaveState({ status: 'saving' })
    try {
      await onConfirm({
        ...form,
        id,
        displayName: form.displayName.trim(),
        description: form.description.trim(),
        reasoningEfforts: form.reasoning ? form.reasoningEfforts : [],
      })
    } catch (err) {
      if (mountedRef.current) {
        toast.error(errorMessage(err, '保存模型失败'))
        savingRef.current = false
        setSaveState({ status: 'idle' })
      }
      return
    }
    // Only a successful save closes the dialog; a closed dialog ignores the result.
    if (mountedRef.current) {
      savingRef.current = false
      setSaveState({ status: 'idle' })
      onClose()
    }
  }

  return (
    <DialogContent className="flex max-h-[88vh] flex-col gap-0 overflow-hidden p-0 sm:max-w-lg">
      <DialogHeader className="border-b border-border-subtle px-6 py-4">
        <div className="flex items-center justify-between gap-3 pr-6">
          <DialogTitle className="text-base font-medium">
            {mode === 'create' ? '添加模型' : '编辑模型'}
          </DialogTitle>
          <div className="flex items-center gap-2">
            <span className="text-xs text-muted-foreground">
              {form.enabled ? '已启用' : '已停用'}
            </span>
            <Switch
              disabled={saveState.status === 'saving'}
              checked={form.enabled}
              onCheckedChange={(checked) =>
                editForm((prev) => ({ ...prev, enabled: checked }))
              }
              aria-label="是否启用此模型"
            />
          </div>
        </div>
        <DialogDescription className="sr-only">
          配置模型 ID、输入输出模态、工具调用与推理能力参数
        </DialogDescription>
      </DialogHeader>

      <fieldset disabled={saveState.status === 'saving'} className="min-w-0 flex-1 overflow-y-auto px-6 py-5">
        <FieldGroup className="gap-4">
          <Field>
            <FieldLabel>类型</FieldLabel>
            <Select
              value={form.category}
              onValueChange={(v) =>
                editForm((prev) => ({
                  ...prev,
                  category: v as ModelCategory,
                  outputModalities:
                    v === 'image' && !prev.outputModalities.includes('image')
                      ? ['image']
                      : v === 'chat' &&
                          prev.outputModalities.length === 1 &&
                          prev.outputModalities[0] === 'image'
                        ? ['text']
                        : prev.outputModalities,
                }))
              }
            >
              <SelectTrigger className="w-full bg-background">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                <SelectGroup>
                  <SelectItem value="chat">Chat（对话 / 记忆 / 推理）</SelectItem>
                  <SelectItem value="image">Image（图片生成）</SelectItem>
                </SelectGroup>
              </SelectContent>
            </Select>
          </Field>

          <Field>
            <div className="flex items-center justify-between gap-2">
              <FieldLabel htmlFor="mc-id">模型 ID</FieldLabel>
              <Button
                type="button"
                variant="ghost"
                size="xs"
                disabled={matchState.status === 'matching' || saveState.status === 'saving'}
                onClick={() => void handleAutoMatch()}
                className="h-6 px-2 text-xs text-muted-foreground hover:text-foreground"
              >
                <Sparkles data-icon="inline-start" />
                {matchState.status === 'matching' ? '匹配中…' : '匹配 models.dev'}
              </Button>
            </div>
            <Input
              id="mc-id"
              value={form.id}
              onChange={(e) =>
                editForm((prev) => ({
                  ...prev,
                  id: e.target.value,
                  source: 'manual',
                }))
              }
              placeholder="gpt-5.6-sol"
              className="bg-background font-mono text-xs"
            />
          </Field>

          <Field>
            <FieldLabel htmlFor="mc-name">
              显示名称
              <span className="font-normal text-muted-foreground">（可选）</span>
            </FieldLabel>
            <Input
              id="mc-name"
              value={form.displayName}
              onChange={(e) =>
                editForm((prev) => ({ ...prev, displayName: e.target.value }))
              }
              placeholder="例如：GPT-5.6 Sol"
              className="bg-background"
            />
          </Field>

          <Field>
            <FieldLabel htmlFor="mc-desc">
              模型说明
              <span className="font-normal text-muted-foreground">（可选）</span>
            </FieldLabel>
            <Textarea
              id="mc-desc"
              value={form.description}
              onChange={(e) =>
                editForm((prev) => ({ ...prev, description: e.target.value }))
              }
              rows={2}
              placeholder="简要说明模型的用途或特点"
              className="bg-background resize-none"
            />
          </Field>

          {/* Input modalities */}
          <Field>
            <FieldLabel>输入</FieldLabel>
            <div className="flex flex-wrap items-center gap-x-4 gap-y-2 pt-0.5">
              {INPUT_MODALITY_OPTIONS.map((item) => {
                const checked = form.inputModalities.includes(item.value)
                const id = `mc-in-${item.value}`
                return (
                  <label
                    key={item.value}
                    htmlFor={id}
                    className="flex cursor-pointer items-center gap-2 text-xs text-foreground"
                  >
                    <Checkbox
                      id={id}
                      checked={checked}
                      onCheckedChange={(v) => toggleInput(item.value, v === true)}
                    />
                    <span>{item.label}</span>
                  </label>
                )
              })}
            </div>
          </Field>

          {/* Output modalities */}
          <Field>
            <FieldLabel>输出</FieldLabel>
            <div className="flex flex-wrap items-center gap-x-4 gap-y-2 pt-0.5">
              {OUTPUT_MODALITY_OPTIONS.map((item) => {
                const checked = form.outputModalities.includes(item.value)
                const id = `mc-out-${item.value}`
                return (
                  <label
                    key={item.value}
                    htmlFor={id}
                    className="flex cursor-pointer items-center gap-2 text-xs text-foreground"
                  >
                    <Checkbox
                      id={id}
                      checked={checked}
                      onCheckedChange={(v) => toggleOutput(item.value, v === true)}
                    />
                    <span>{item.label}</span>
                  </label>
                )
              })}
            </div>
          </Field>

          {/* Capabilities */}
          <Field>
            <FieldLabel>能力</FieldLabel>
            <div className="flex flex-wrap items-center gap-x-5 gap-y-2 pt-0.5">
              <label
                htmlFor="mc-cap-tools"
                className="flex cursor-pointer items-center gap-2 text-xs text-foreground"
              >
                <Checkbox
                  id="mc-cap-tools"
                  checked={form.toolCall}
                  onCheckedChange={(v) =>
                    editForm((prev) => ({ ...prev, toolCall: v === true }))
                  }
                />
                <span>工具调用</span>
              </label>

              <label
                htmlFor="mc-cap-structured"
                className="flex cursor-pointer items-center gap-2 text-xs text-foreground"
              >
                <Checkbox
                  id="mc-cap-structured"
                  checked={form.structuredOutput}
                  onCheckedChange={(v) =>
                    editForm((prev) => ({
                      ...prev,
                      structuredOutput: v === true,
                    }))
                  }
                />
                <span>结构化输出</span>
              </label>

              <label
                htmlFor="mc-cap-reasoning"
                className="flex cursor-pointer items-center gap-2 text-xs text-foreground"
              >
                <Checkbox
                  id="mc-cap-reasoning"
                  checked={form.reasoning}
                  onCheckedChange={(v) =>
                    editForm((prev) => ({
                      ...prev,
                      reasoning: v === true,
                      reasoningEfforts:
                        v === true && prev.reasoningEfforts.length === 0
                          ? ['low', 'medium', 'high']
                          : prev.reasoningEfforts,
                    }))
                  }
                />
                <span>推理</span>
              </label>
            </div>
          </Field>

          {/* Reasoning details */}
          {form.reasoning && (
            <>
              <Field>
                <FieldLabel>支持的推理强度</FieldLabel>
                <ToggleGroup
                  type="multiple"
                  variant="outline"
                  size="sm"
                  spacing={1}
                  value={form.reasoningEfforts}
                  onValueChange={(vals) => {
                    const next = vals as ReasoningEffort[]
                    editForm((prev) => ({
                      ...prev,
                      reasoningEfforts: next,
                      defaultReasoningEffort: next.includes(
                        prev.defaultReasoningEffort
                      )
                        ? prev.defaultReasoningEffort
                        : (next[0] ?? 'medium'),
                    }))
                  }}
                  className="flex-wrap"
                >
                  {REASONING_EFFORT_OPTIONS.map((opt) => (
                    <ToggleGroupItem
                      key={opt.value}
                      value={opt.value}
                      className="px-2.5 text-xs"
                    >
                      {opt.label}
                    </ToggleGroupItem>
                  ))}
                </ToggleGroup>
              </Field>

              <label
                htmlFor="mc-toggle-reasoning"
                className="flex cursor-pointer items-center gap-2 text-xs text-foreground"
              >
                <Checkbox
                  id="mc-toggle-reasoning"
                  checked={form.canToggleReasoning}
                  onCheckedChange={(v) =>
                    editForm((prev) => ({
                      ...prev,
                      canToggleReasoning: v === true,
                    }))
                  }
                />
                <span>可以开关推理</span>
              </label>

              <Collapsible open={advancedOpen} onOpenChange={setAdvancedOpen}>
                <CollapsibleTrigger asChild>
                  <button
                    type="button"
                    className="inline-flex items-center gap-1.5 text-xs text-muted-foreground transition-colors hover:text-foreground"
                  >
                    {advancedOpen ? (
                      <ChevronDown className="size-3.5" />
                    ) : (
                      <ChevronRight className="size-3.5" />
                    )}
                    <span>更多推理设置</span>
                  </button>
                </CollapsibleTrigger>
                <CollapsibleContent className="mt-3 rounded-lg border border-border-subtle bg-muted/40 p-3.5">
                  <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
                    <Field>
                      <FieldLabel>默认推理强度</FieldLabel>
                      <Select
                        value={form.defaultReasoningEffort}
                        onValueChange={(v) =>
                          editForm((prev) => ({
                            ...prev,
                            defaultReasoningEffort: v as ReasoningEffort,
                          }))
                        }
                      >
                        <SelectTrigger className="h-8 bg-background text-xs">
                          <SelectValue />
                        </SelectTrigger>
                        <SelectContent>
                          <SelectGroup>
                            {REASONING_EFFORT_OPTIONS.filter(
                              (opt) =>
                                form.reasoningEfforts.length === 0 ||
                                form.reasoningEfforts.includes(opt.value)
                            ).map((opt) => (
                              <SelectItem key={opt.value} value={opt.value}>
                                {opt.label}
                              </SelectItem>
                            ))}
                          </SelectGroup>
                        </SelectContent>
                      </Select>
                    </Field>

                    <Field>
                      <FieldLabel htmlFor="mc-budget">
                        思考 Token 上限
                        <span className="font-normal text-muted-foreground">
                          （可选）
                        </span>
                      </FieldLabel>
                      <Input
                        id="mc-budget"
                        type="number"
                        min={0}
                        value={form.reasoningBudgetTokens ?? ''}
                        onChange={(e) => {
                          const val = Number.parseInt(e.target.value, 10)
                          editForm((prev) => ({
                            ...prev,
                            reasoningBudgetTokens: Number.isFinite(val)
                              ? val
                              : null,
                          }))
                        }}
                        placeholder="例如 16384"
                        className="h-8 bg-background font-mono text-xs"
                      />
                      <FieldDescription className="text-xs">
                        仅 Anthropic 与 Gemini 读取（thinking.budget_tokens /
                        thinkingConfig.thinkingBudget）。OpenAI 协议改用「默认推理强度」。
                      </FieldDescription>
                    </Field>
                  </div>
                </CollapsibleContent>
              </Collapsible>
            </>
          )}

          {/* Context window & Max output tokens */}
          <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
            <Field>
              <FieldLabel htmlFor="mc-ctx">
                上下文窗口
                <span className="font-normal text-muted-foreground">（可选）</span>
              </FieldLabel>
              <Input
                id="mc-ctx"
                type="number"
                min={1024}
                value={form.contextWindow ?? ''}
                onChange={(e) => {
                  const val = Number.parseInt(e.target.value, 10)
                  editForm((prev) => ({
                    ...prev,
                    contextWindow: Number.isFinite(val) ? val : null,
                  }))
                }}
                placeholder="1050000"
                className="bg-background font-mono text-xs"
              />
            </Field>

            <Field>
              <FieldLabel htmlFor="mc-max-out">
                最大输出 Token
                <span className="font-normal text-muted-foreground">（可选）</span>
              </FieldLabel>
              <Input
                id="mc-max-out"
                type="number"
                min={256}
                value={form.maxOutputTokens ?? ''}
                onChange={(e) => {
                  const val = Number.parseInt(e.target.value, 10)
                  editForm((prev) => ({
                    ...prev,
                    maxOutputTokens: Number.isFinite(val) ? val : null,
                  }))
                }}
                placeholder="例如 8192"
                className="bg-background font-mono text-xs"
              />
            </Field>
          </div>

          <FieldDescription className="text-xs">
            来源：
            {form.source === 'models.dev'
              ? 'models.dev 自动匹配（可按需微调）'
              : form.source === 'gpt-5.6-sol'
                ? 'GPT-5.6-sol 保守默认模板'
                : '手动编辑'}
          </FieldDescription>
        </FieldGroup>
      </fieldset>

      <DialogFooter className="mx-0 mb-0 shrink-0 border-t border-border-subtle px-6 py-3.5">
        <Button type="button" variant="outline" onClick={onClose}>
          取消
        </Button>
        <Button
          type="button"
          disabled={saveState.status === 'saving'}
          onClick={() => void handleSubmit()}
        >
          {saveState.status === 'saving' ? '保存中…' : '确认'}
        </Button>
      </DialogFooter>
    </DialogContent>
  )
}
