import { InfoTip } from '@/components/InfoTip'
import { Field, FieldGroup, FieldLabel } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { Separator } from '@/components/ui/separator'
import { Switch } from '@/components/ui/switch'
import { TabsContent } from '@/components/ui/tabs'
import { Textarea } from '@/components/ui/textarea'

export interface SoulPersonaForm {
  botName: string
  persona: string
  speakingStyle: string
  boundaries: string
  quietEnabled: boolean
  quietStart: string
  quietEnd: string
}

interface SoulPersonaTabProps {
  currentSoulForm: SoulPersonaForm
  updateSoulField: (key: keyof SoulPersonaForm, value: string | boolean) => void
}

export function SoulPersonaTab({
  currentSoulForm,
  updateSoulField,
}: SoulPersonaTabProps) {
  return (
      <TabsContent
        value="persona"
        className="mt-0 min-h-0 flex-1 px-6 py-6 md:px-8"
      >
        <div className="mx-auto flex max-w-5xl flex-col gap-6 pb-4">
            <div className="flex flex-col gap-5 rounded-xl border border-border bg-card p-5">
              <FieldGroup className="gap-5">
                <Field>
                  <div className="flex items-center gap-1">
                    <FieldLabel htmlFor="soul-bot-name">伙伴称呼</FieldLabel>
                    <InfoTip content="群聊「智能插话」模式中，群友直接叫这个名字也会触发自然搭话。" />
                  </div>
                  <Input
                    id="soul-bot-name"
                    value={currentSoulForm.botName}
                    onChange={(e) => updateSoulField('botName', e.target.value)}
                    placeholder="例如：BeBot、小贝"
                    className="max-w-xs bg-background"
                  />
                </Field>

                <Field>
                  <FieldLabel htmlFor="soul-persona">性格与定位</FieldLabel>
                  <Textarea
                    id="soul-persona"
                    value={currentSoulForm.persona}
                    onChange={(e) => updateSoulField('persona', e.target.value)}
                    rows={3}
                    placeholder="描述 BeBot 的性格底色、关注点与相处感…"
                    className="bg-background leading-relaxed"
                  />
                </Field>

                <Field>
                  <FieldLabel htmlFor="soul-style">表达习惯</FieldLabel>
                  <Textarea
                    id="soul-style"
                    value={currentSoulForm.speakingStyle}
                    onChange={(e) =>
                      updateSoulField('speakingStyle', e.target.value)
                    }
                    rows={3}
                    placeholder="例如：简短口语、不写长篇清单、少用敬语…"
                    className="bg-background leading-relaxed"
                  />
                </Field>

                <Field>
                  <FieldLabel htmlFor="soul-boundaries">边界准则</FieldLabel>
                  <Textarea
                    id="soul-boundaries"
                    value={currentSoulForm.boundaries}
                    onChange={(e) =>
                      updateSoulField('boundaries', e.target.value)
                    }
                    rows={2}
                    placeholder="例如：不编造实时事实、不刷屏、保护私聊隐私…"
                    className="bg-background leading-relaxed"
                  />
                </Field>
              </FieldGroup>

              <Separator className="bg-border-subtle" />

              <div className="flex flex-col gap-3">
                <div className="flex items-center justify-between gap-4">
                  <div className="flex items-center gap-1.5">
                    <span className="text-sm font-medium text-foreground">
                      全局免打扰时段
                    </span>
                    <InfoTip content="在此时段内不会在群聊中主动插话（被明确 @ 或私聊不受影响）。" />
                  </div>
                  <Switch
                    checked={currentSoulForm.quietEnabled}
                    onCheckedChange={(v) => updateSoulField('quietEnabled', v)}
                    aria-label="开启全局免打扰时段"
                  />
                </div>

                {currentSoulForm.quietEnabled && (
                  <div className="flex flex-wrap items-center gap-2.5 pt-1">
                    <Input
                      type="time"
                      value={currentSoulForm.quietStart}
                      onChange={(e) =>
                        updateSoulField('quietStart', e.target.value)
                      }
                      className="h-8 w-32 bg-background font-mono text-xs"
                    />
                    <span className="text-xs text-muted-foreground">至</span>
                    <Input
                      type="time"
                      value={currentSoulForm.quietEnd}
                      onChange={(e) =>
                        updateSoulField('quietEnd', e.target.value)
                      }
                      className="h-8 w-32 bg-background font-mono text-xs"
                    />
                  </div>
                )}
              </div>
            </div>
          </div>
      </TabsContent>
  )
}
