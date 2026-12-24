import { Check, ChevronDown, ChevronRight, Download, LoaderCircle, Pencil, Plus, Sliders, Trash } from '@/components/icons'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Switch } from '@/components/ui/switch'
import { summarizeModelCapabilities } from '@/lib/modelPresets'
import { resolveProtocolMeta } from '@/lib/protocolMeta'
import { cn } from '@/lib/utils'
import type { ModelConfigDto, ProviderDto } from '@/types/domain'

interface ProvidersSectionProps {
  providers: readonly ProviderDto[]
  expandedProviders: Record<string, boolean>
  testingProviderId: string | null
  fetchingCardProviders: Record<string, boolean>
  getProviderModels: (provider: ProviderDto) => ModelConfigDto[]
  onToggleExpanded: (providerId: string) => void
  onTestProvider: (provider: ProviderDto) => void
  onEditProvider: (provider: ProviderDto) => void
  onDeleteProvider: (provider: ProviderDto) => void
  onFetchModels: (provider: ProviderDto) => void
  onCreateModel: (provider: ProviderDto) => void
  onEditModel: (provider: ProviderDto, model: ModelConfigDto) => void
  onToggleModel: (provider: ProviderDto, modelId: string, checked: boolean) => void
  onRemoveModel: (provider: ProviderDto, modelId: string) => void
}

export function ProvidersSection({
  providers,
  expandedProviders,
  testingProviderId,
  fetchingCardProviders,
  getProviderModels,
  onToggleExpanded,
  onTestProvider,
  onEditProvider,
  onDeleteProvider,
  onFetchModels,
  onCreateModel,
  onEditModel,
  onToggleModel,
  onRemoveModel,
}: ProvidersSectionProps) {
  if (providers.length === 0) return null
  return (
    <div className="flex flex-col divide-y divide-border-subtle rounded-xl border border-border bg-card">
      {providers.map((provider) => {
        const protocolMeta = resolveProtocolMeta(provider.protocol)
        const connected = provider.status === 'connected'
        const testing = testingProviderId === provider.id
        const fetching = !!fetchingCardProviders[provider.id]
        const expanded = !!expandedProviders[provider.id]
        const models = getProviderModels(provider)
        const enabledCount = models.filter((model) => model.enabled).length
        return (
          <div key={provider.id} className="flex flex-col">
            <div className="flex flex-col gap-3 px-5 py-3.5 sm:flex-row sm:items-center sm:justify-between">
              <div className="flex min-w-0 flex-col gap-1">
                <div className="flex flex-wrap items-center gap-2"><span className="text-sm font-medium text-foreground">{provider.name}</span><Badge variant="outline" className="text-[11px] font-normal">{protocolMeta.shortLabel}</Badge><span className="inline-flex items-center gap-1.5 text-xs text-muted-foreground"><span className={cn('size-1.5 rounded-full', connected ? 'bg-status-ok' : 'bg-status-warn')} />{connected ? '已连通' : '待验证'}</span></div>
                <div className="flex flex-wrap items-center gap-x-3 gap-y-0.5 font-mono text-xs text-muted-foreground"><span className="truncate">{provider.baseUrl}</span><span>{provider.apiKeyMasked || '未设密钥'}</span><span>已启用 {enabledCount} / {models.length} 个模型</span></div>
              </div>
              <div className="flex shrink-0 items-center gap-1.5"><Button variant="ghost" size="sm" onClick={() => onToggleExpanded(provider.id)}>{expanded ? <ChevronDown data-icon="inline-start" /> : <ChevronRight data-icon="inline-start" />}模型 ({models.length})</Button><Button variant="outline" size="sm" disabled={testing} onClick={() => onTestProvider(provider)}>{testing ? <LoaderCircle className="animate-spin" data-icon="inline-start" /> : <Check data-icon="inline-start" />}{testing ? '测试中' : '测试'}</Button><Button variant="ghost" size="icon-sm" onClick={() => onEditProvider(provider)} aria-label={`编辑 ${provider.name}`}><Pencil /></Button><Button variant="ghost" size="icon-sm" onClick={() => onDeleteProvider(provider)} aria-label={`删除 ${provider.name}`} className="text-muted-foreground hover:text-destructive"><Trash /></Button></div>
            </div>
            {expanded && (
              <div className="border-t border-border-subtle bg-muted/25 px-5 py-3.5">
                <div className="mb-2.5 flex flex-wrap items-center justify-between gap-2">
                  <span className="text-xs font-medium text-muted-foreground">可用模型明细与能力配置</span>
                  <div className="flex items-center gap-1.5">
                    <Button
                      variant="outline"
                      size="xs"
                      disabled={fetching}
                      onClick={() => onFetchModels(provider)}
                    >
                      {fetching ? (
                        <LoaderCircle className="animate-spin" data-icon="inline-start" />
                      ) : (
                        <Download data-icon="inline-start" />
                      )}
                      {fetching ? '抓取中…' : '一键抓取 /models'}
                    </Button>
                    <Button variant="outline" size="xs" onClick={() => onCreateModel(provider)}>
                      <Plus data-icon="inline-start" />
                      添加模型
                    </Button>
                  </div>
                </div>
                <div className="flex flex-col divide-y divide-border-subtle rounded-lg border border-border-subtle bg-background">
                  {models.map((model) => (
                    <div key={model.id} className="flex flex-col gap-2 px-3.5 py-2.5 sm:flex-row sm:items-center sm:justify-between">
                      <div className="flex min-w-0 items-center gap-3">
                        <Switch
                          checked={model.enabled}
                          aria-label={`启用模型 ${model.id}`}
                          onCheckedChange={(checked) => onToggleModel(provider, model.id, checked)}
                        />
                        <div className="flex min-w-0 flex-col gap-0.5">
                          <div className="flex flex-wrap items-center gap-1.5">
                            <span className={cn(
                              'truncate text-xs font-medium',
                              model.enabled ? 'text-foreground' : 'text-muted-foreground line-through'
                            )}>
                              {model.displayName || model.id}
                            </span>
                            <span className="truncate font-mono text-[11px] text-muted-foreground">{model.id}</span>
                            <Badge variant="secondary" className="h-4 rounded px-1.5 text-[10px] font-normal">
                              {model.category === 'image' ? 'Image' : 'Chat'}
                            </Badge>
                            {model.source === 'models.dev' && (
                              <Badge variant="outline" className="h-4 rounded px-1.5 text-[10px] font-normal text-muted-foreground">
                                models.dev
                              </Badge>
                            )}
                          </div>
                          <span className="truncate text-[11px] text-muted-foreground">
                            {summarizeModelCapabilities(model)}
                          </span>
                        </div>
                      </div>
                      <div className="flex shrink-0 items-center justify-end gap-1">
                        <Button
                          variant="ghost"
                          size="icon-xs"
                          aria-label={`配置模型 ${model.id}`}
                          onClick={() => onEditModel(provider, model)}
                        >
                          <Sliders />
                        </Button>
                        <Button
                          variant="ghost"
                          size="icon-xs"
                          disabled={models.length <= 1}
                          aria-label={`移除模型 ${model.id}`}
                          onClick={() => onRemoveModel(provider, model.id)}
                          className="text-muted-foreground hover:text-destructive"
                        >
                          <Trash />
                        </Button>
                      </div>
                    </div>
                  ))}
                </div>
              </div>
            )}
          </div>
        )
      })}
    </div>
  )
}
