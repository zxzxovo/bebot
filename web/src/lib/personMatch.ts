import type { ChannelKind, PersonDto } from '@/types/domain'
import type { ChatMessageDto } from '@/types/generated/ChatMessageDto'

/** Fields of a message needed to resolve its sender against the people list. */
export type SenderLookup = {
  name: string
  handle?: string | null
  /** Channel of the conversation the message belongs to; scopes identity matching. */
  channel?: ChannelKind | null
}

export type PersonLookup =
  | { kind: 'matched'; person: PersonDto; matchedBy: 'identity' | 'name' }
  | { kind: 'ambiguous'; candidates: PersonDto[] }
  | { kind: 'none' }

/** Handles compare case-insensitively and without the platform's leading `@`. */
export function normalizeHandle(raw: string): string {
  return raw.trim().toLowerCase().replace(/^@+/, '').replace(/\s+/g, '')
}

function normalizeName(raw: string): string {
  return raw.trim().toLowerCase()
}

function nicknameAliases(nickname: string | null): string[] {
  if (!nickname) return []
  return nickname
    .split(/[/、,]/)
    .map((alias) => normalizeName(alias))
    .filter((alias) => alias.length > 0)
}

function matchesName(person: PersonDto, name: string): boolean {
  if (normalizeName(person.name) === name) return true
  if (nicknameAliases(person.nickname).includes(name)) return true
  return person.identities.some(
    (identity) => normalizeName(identity.displayName) === name
  )
}

/**
 * Resolves a message sender to a person profile.
 *
 * 1. Identity first: channel + handle of one identity, so display-name collisions
 *    never send the user to the wrong profile.
 * 2. Name / nickname / identity display name only when exactly one person matches.
 * 3. Several name matches without an identity match is reported as ambiguous rather
 *    than silently picking the first candidate.
 */
export function findPersonForSender(
  people: readonly PersonDto[],
  sender: SenderLookup
): PersonLookup {
  const handle = sender.handle ? normalizeHandle(sender.handle) : ''
  if (handle) {
    const byIdentity = people.filter((person) =>
      person.identities.some(
        (identity) =>
          (!sender.channel || identity.channel === sender.channel) &&
          normalizeHandle(identity.handle) === handle
      )
    )
    const [firstIdentity, ...restIdentity] = byIdentity
    if (firstIdentity) {
      if (restIdentity.length === 0) {
        return { kind: 'matched', person: firstIdentity, matchedBy: 'identity' }
      }
      return { kind: 'ambiguous', candidates: byIdentity }
    }
  }

  const name = normalizeName(sender.name)
  if (!name) return { kind: 'none' }
  const byName = people.filter((person) => matchesName(person, name))
  const [firstByName, ...restByName] = byName
  if (firstByName) {
    if (restByName.length === 0) {
      return { kind: 'matched', person: firstByName, matchedBy: 'name' }
    }
    return { kind: 'ambiguous', candidates: byName }
  }
  return { kind: 'none' }
}

export interface MentionParticipant {
  name: string
  handle: string | null
}

export type MentionPlan =
  | { kind: 'insert'; label: string; handle: string | null }
  | { kind: 'skip'; reason: string }

/** Telegram usernames that clients link natively even without the backend mapping. */
const TELEGRAM_USERNAME = /^[A-Za-z][A-Za-z0-9_]{3,31}$/

/** Distinct senders of one conversation, used to detect display-name collisions. */
export function collectMentionParticipants(
  messages: readonly ChatMessageDto[]
): MentionParticipant[] {
  const seen = new Set<string>()
  const out: MentionParticipant[] = []
  for (const msg of messages) {
    if (msg.senderRole === 'assistant') continue
    const name = msg.senderName.trim()
    if (!name) continue
    const handle = msg.senderHandle?.trim() || null
    const key = `${normalizeName(name)}|${handle ? normalizeHandle(handle) : ''}`
    if (seen.has(key)) continue
    seen.add(key)
    out.push({ name, handle })
  }
  return out
}

/**
 * Decides what the context menu's "at 该人" inserts.
 *
 * The outbound wire format stays `@名字`: the backend maps that token to a QQ at
 * segment / Telegram mention through the conversation's sender handles. When two
 * participants share one display name the token would mention both, so the plan:
 * - Telegram: use the sender's own `@username`, which Telegram links natively.
 * - otherwise: skip and tell the user, instead of mentioning the wrong person.
 * Web conversations keep the plain `@名字` text.
 */
export function planMention(
  message: Pick<ChatMessageDto, 'senderName' | 'senderHandle'>,
  options: {
    isPlatformChat: boolean
    channel?: ChannelKind | null
    participants: readonly MentionParticipant[]
  }
): MentionPlan {
  const name = message.senderName.trim()
  const handle = message.senderHandle?.trim() ?? ''
  if (!name) return { kind: 'skip', reason: '无法确定要 at 谁' }
  if (!options.isPlatformChat) {
    return { kind: 'insert', label: name, handle: handle || null }
  }

  const nameKey = normalizeName(name)
  const handles = new Set<string>()
  for (const participant of options.participants) {
    if (normalizeName(participant.name) !== nameKey) continue
    if (participant.handle) handles.add(normalizeHandle(participant.handle))
  }
  if (handles.size > 1) {
    const own = handle ? normalizeHandle(handle) : ''
    if (options.channel === 'telegram' && TELEGRAM_USERNAME.test(own)) {
      return { kind: 'insert', label: name, handle: own }
    }
    return {
      kind: 'skip',
      reason: `本会话有 ${handles.size} 位「${name}」，无法确定 at 谁，请手动输入 @ 并核对`,
    }
  }
  return { kind: 'insert', label: name, handle: handle || null }
}
