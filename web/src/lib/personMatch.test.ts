import { describe, expect, test } from 'bun:test'
import type { ChatMessageDto, PersonDto } from '@/types/domain'
import { collectMentionParticipants, findPersonForSender, normalizeHandle, planMention } from './personMatch'

const person = (id: string, name: string, identities: PersonDto['identities'] = [], nickname: string | null = null): PersonDto =>
  ({ id, name, nickname, relationship: '', summary: '', traits: [], identities, lastSeenAt: '' })

const alice = person('p1', '小美', [
  { id: 'i1', channel: 'telegram', handle: 'alice_q', displayName: '小美' },
  { id: 'i2', channel: 'qq', handle: '10001', displayName: '小美' },
])
const otherAlice = person('p2', '小美', [{ id: 'i3', channel: 'qq', handle: '20002', displayName: '小美' }])
const bob = person('p3', '阿强', [{ id: 'i4', channel: 'qq', handle: '30003', displayName: '强哥' }], '大强 / 强子')

describe('normalizeHandle', () => {
  test('strips @ and lowercases', () => {
    expect(normalizeHandle('  @Alice_Q ')).toBe('alice_q')
    expect(normalizeHandle('10001')).toBe('10001')
  })
})

describe('findPersonForSender', () => {
  test('matches a person by channel + handle before any name', () => {
    expect(findPersonForSender([alice, otherAlice, bob], { name: '小美', handle: '@ALICE_Q', channel: 'telegram' })).toEqual({ kind: 'matched', person: alice, matchedBy: 'identity' })
  })
  test('matches a numeric QQ handle', () => {
    expect(findPersonForSender([alice, otherAlice], { name: '小美', handle: '20002', channel: 'qq' })).toEqual({ kind: 'matched', person: otherAlice, matchedBy: 'identity' })
  })
  test('an identity from another channel does not match', () => {
    expect(findPersonForSender([alice, otherAlice], { name: '小美', handle: '20002', channel: 'telegram' }).kind).toBe('ambiguous')
  })
  test('falls back to a unique name match', () => {
    expect(findPersonForSender([alice, bob], { name: '阿强', handle: null })).toEqual({ kind: 'matched', person: bob, matchedBy: 'name' })
  })
  test('matches a nickname alias and an identity display name', () => {
    expect(findPersonForSender([alice, bob], { name: '强子' }).kind).toBe('matched')
    expect(findPersonForSender([alice, bob], { name: '强哥' }).kind).toBe('matched')
  })
  test('same-name people without an identity match are ambiguous, never the first one', () => {
    const lookup = findPersonForSender([alice, otherAlice], { name: '小美' })
    expect(lookup.kind).toBe('ambiguous')
    if (lookup.kind === 'ambiguous') expect(lookup.candidates.map((p) => p.id)).toEqual(['p1', 'p2'])
  })
  test('an unknown handle falls back to the name and reports none when nothing matches', () => {
    expect(findPersonForSender([bob], { name: '路人', handle: '99999' })).toEqual({ kind: 'none' })
  })
})

const msg = (senderName: string, senderHandle: string | null): ChatMessageDto => ({
  id: `m-${senderName}-${senderHandle ?? 'none'}`, conversationId: 'c1', senderRole: 'user', senderName,
  content: 'hi', sentAt: '12:00', memoryRefs: [], toolCalls: [], attachments: [], replyTo: null, senderHandle, deliveryStatus: null,
})

describe('planMention', () => {
  const participants = collectMentionParticipants([msg('小美', 'alice_q'), msg('小美', '20002'), msg('阿强', '30003'), msg('BeBot', null)])

  test('collectMentionParticipants dedupes senders and their handles', () => {
    expect(participants.map((p) => `${p.name}:${p.handle ?? ''}`)).toEqual(['小美:alice_q', '小美:20002', '阿强:30003', 'BeBot:'])
  })
  test('web chat keeps the plain @名字 label', () => {
    expect(planMention(msg('小美', 'alice_q'), { isPlatformChat: false, participants })).toEqual({ kind: 'insert', label: '小美', handle: 'alice_q' })
  })
  test('a unique name inserts the @名字 token the backend maps to a native mention', () => {
    expect(planMention(msg('阿强', '30003'), { isPlatformChat: true, channel: 'qq', participants })).toEqual({ kind: 'insert', label: '阿强', handle: '30003' })
  })
  test('a shared name on QQ is skipped with an explanation instead of guessing', () => {
    const plan = planMention(msg('小美', '20002'), { isPlatformChat: true, channel: 'qq', participants })
    expect(plan.kind).toBe('skip')
    if (plan.kind === 'skip') expect(plan.reason).toContain('无法确定 at 谁')
  })
  test('a shared name on Telegram keeps the display name and selected username handle', () => {
    expect(planMention(msg('小美', '@alice_q'), { isPlatformChat: true, channel: 'telegram', participants })).toEqual({ kind: 'insert', label: '小美', handle: 'alice_q' })
  })
  test('a shared Telegram name without a username handle is skipped', () => {
    expect(planMention(msg('小美', '20002'), { isPlatformChat: true, channel: 'telegram', participants }).kind).toBe('skip')
  })
  test('an empty sender name is skipped', () => {
    expect(planMention(msg('   ', 'x'), { isPlatformChat: true, channel: 'qq', participants }).kind).toBe('skip')
  })
})
