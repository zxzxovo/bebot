import type { ChannelKind, ChatMessageDto, PersonDto } from '@/types/domain'

export type SenderLookup = { name: string; handle?: string | null; channel?: ChannelKind | null }
export type PersonLookup =
  | { kind: 'matched'; person: PersonDto; matchedBy: 'identity' | 'name' }
  | { kind: 'ambiguous'; candidates: PersonDto[] }
  | { kind: 'none' }
export interface MentionParticipant { name: string; handle: string | null }
export type MentionPlan = { kind: 'insert'; label: string; handle: string | null } | { kind: 'skip'; reason: string }

const TELEGRAM_USERNAME = /^[A-Za-z][A-Za-z0-9_]{3,31}$/
export const normalizeHandle = (raw: string) => raw.trim().toLowerCase().replace(/^@+/, '').replace(/\s+/g, '')
const normalizeName = (raw: string) => raw.trim().toLowerCase()

function matchesName(person: PersonDto, name: string): boolean {
  if (normalizeName(person.name) === name) return true
  if (person.nickname?.split(/[/、,]/).some((a) => normalizeName(a) === name)) return true
  return person.identities.some((id) => normalizeName(id.displayName) === name)
}

function pickMatch(candidates: PersonDto[], matchedBy: 'identity' | 'name'): PersonLookup | null {
  const [first, ...rest] = candidates
  if (!first) return null
  return rest.length === 0 ? { kind: 'matched', person: first, matchedBy } : { kind: 'ambiguous', candidates }
}

export function findPersonForSender(people: readonly PersonDto[], sender: SenderLookup): PersonLookup {
  const handle = sender.handle ? normalizeHandle(sender.handle) : ''
  if (handle) {
    const res = pickMatch(
      people.filter((p) => p.identities.some((id) => (!sender.channel || id.channel === sender.channel) && normalizeHandle(id.handle) === handle)),
      'identity'
    )
    if (res) return res
  }
  const name = normalizeName(sender.name)
  if (!name) return { kind: 'none' }
  return pickMatch(people.filter((p) => matchesName(p, name)), 'name') ?? { kind: 'none' }
}

export function collectMentionParticipants(messages: readonly ChatMessageDto[]): MentionParticipant[] {
  const seen = new Set<string>()
  const out: MentionParticipant[] = []
  for (const msg of messages) {
    if (msg.senderRole === 'assistant') continue
    const name = msg.senderName.trim()
    if (!name) continue
    const handle = msg.senderHandle?.trim() || null
    const key = `${normalizeName(name)}|${handle ? normalizeHandle(handle) : ''}`
    if (!seen.has(key)) { seen.add(key); out.push({ name, handle }) }
  }
  return out
}

export function planMention(
  message: Pick<ChatMessageDto, 'senderName' | 'senderHandle'>,
  options: { isPlatformChat: boolean; channel?: ChannelKind | null; participants: readonly MentionParticipant[] }
): MentionPlan {
  const name = message.senderName.trim()
  const handle = message.senderHandle?.trim() ?? ''
  if (!name) return { kind: 'skip', reason: '无法确定要 at 谁' }
  if (!options.isPlatformChat) return { kind: 'insert', label: name, handle: handle || null }
  const nameKey = normalizeName(name)
  const handles = new Set(
    options.participants.filter((p) => normalizeName(p.name) === nameKey && p.handle).map((p) => normalizeHandle(p.handle!))
  )
  if (handles.size > 1) {
    const own = handle ? normalizeHandle(handle) : ''
    if (options.channel === 'telegram' && TELEGRAM_USERNAME.test(own)) return { kind: 'insert', label: name, handle: own }
    return { kind: 'skip', reason: `本会话有 ${handles.size} 位「${name}」，无法确定 at 谁，请手动输入 @ 并核对` }
  }
  return { kind: 'insert', label: name, handle: handle || null }
}
