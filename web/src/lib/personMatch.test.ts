import { describe, expect, test } from 'bun:test'
import {
  collectMentionParticipants,
  findPersonForSender,
  normalizeHandle,
  planMention,
} from './personMatch'
import type { PersonDto } from '@/types/domain'
import type { ChatMessageDto } from '@/types/generated/ChatMessageDto'

function person(
  id: string,
  name: string,
  identities: PersonDto['identities'] = [],
  nickname: string | null = null
): PersonDto {
  return {
    id,
    name,
    nickname,
    relationship: '',
    summary: '',
    traits: [],
    identities,
    lastSeenAt: '',
  }
}

const alice = person('p1', '小美', [
  { id: 'i1', channel: 'telegram', handle: 'alice_q', displayName: '小美' },
  { id: 'i2', channel: 'qq', handle: '10001', displayName: '小美' },
])
const otherAlice = person('p2', '小美', [
  { id: 'i3', channel: 'qq', handle: '20002', displayName: '小美' },
])
const bob = person('p3', '阿强', [
  { id: 'i4', channel: 'qq', handle: '30003', displayName: '强哥' },
], '大强 / 强子')

describe('normalizeHandle', () => {
  test('strips @ and lowercases', () => {
    expect(normalizeHandle('  @Alice_Q ')).toBe('alice_q')
    expect(normalizeHandle('10001')).toBe('10001')
  })
})

describe('findPersonForSender', () => {
  test('matches a person by channel + handle before any name', () => {
    const lookup = findPersonForSender([alice, otherAlice, bob], {
      name: '小美',
      handle: '@ALICE_Q',
      channel: 'telegram',
    })
    expect(lookup.kind).toBe('matched')
    if (lookup.kind === 'matched') {
      expect(lookup.person.id).toBe('p1')
      expect(lookup.matchedBy).toBe('identity')
    }
  })

  test('matches a numeric QQ handle', () => {
    const lookup = findPersonForSender([alice, otherAlice], {
      name: '小美',
      handle: '20002',
      channel: 'qq',
    })
    expect(lookup.kind).toBe('matched')
    if (lookup.kind === 'matched') expect(lookup.person.id).toBe('p2')
  })

  test('an identity from another channel does not match', () => {
    const lookup = findPersonForSender([alice, otherAlice], {
      name: '小美',
      handle: '20002',
      channel: 'telegram',
    })
    expect(lookup.kind).toBe('ambiguous')
  })

  test('falls back to a unique name match', () => {
    const lookup = findPersonForSender([alice, bob], { name: '阿强', handle: null })
    expect(lookup.kind).toBe('matched')
    if (lookup.kind === 'matched') {
      expect(lookup.person.id).toBe('p3')
      expect(lookup.matchedBy).toBe('name')
    }
  })

  test('matches a nickname alias and an identity display name', () => {
    const byNickname = findPersonForSender([alice, bob], { name: '强子' })
    expect(byNickname.kind).toBe('matched')
    const byDisplayName = findPersonForSender([alice, bob], { name: '强哥' })
    expect(byDisplayName.kind).toBe('matched')
  })

  test('same-name people without an identity match are ambiguous, never the first one', () => {
    const lookup = findPersonForSender([alice, otherAlice], { name: '小美' })
    expect(lookup.kind).toBe('ambiguous')
    if (lookup.kind === 'ambiguous') {
      expect(lookup.candidates.map((p) => p.id)).toEqual(['p1', 'p2'])
    }
  })

  test('an unknown handle falls back to the name and reports none when nothing matches', () => {
    const lookup = findPersonForSender([bob], { name: '路人', handle: '99999' })
    expect(lookup).toEqual({ kind: 'none' })
  })
})

function platformMessage(
  senderName: string,
  senderHandle: string | null
): ChatMessageDto {
  return {
    id: `m-${senderName}-${senderHandle ?? 'none'}`,
    conversationId: 'c1',
    senderRole: 'user',
    senderName,
    content: 'hi',
    sentAt: '12:00',
    memoryRefs: [],
    toolCalls: [],
    attachments: [],
    replyTo: null,
    senderHandle,
    deliveryStatus: null,
  }
}

describe('planMention', () => {
  const participants = collectMentionParticipants([
    platformMessage('小美', 'alice_q'),
    platformMessage('小美', '20002'),
    platformMessage('阿强', '30003'),
    platformMessage('BeBot', null),
  ])

  test('collectMentionParticipants dedupes senders and their handles', () => {
    expect(participants.map((p) => `${p.name}:${p.handle ?? ''}`)).toEqual([
      '小美:alice_q',
      '小美:20002',
      '阿强:30003',
      'BeBot:',
    ])
  })

  test('web chat keeps the plain @名字 label', () => {
    const plan = planMention(platformMessage('小美', 'alice_q'), {
      isPlatformChat: false,
      participants,
    })
    expect(plan).toEqual({ kind: 'insert', label: '小美', handle: 'alice_q' })
  })

  test('a unique name inserts the @名字 token the backend maps to a native mention', () => {
    const plan = planMention(platformMessage('阿强', '30003'), {
      isPlatformChat: true,
      channel: 'qq',
      participants,
    })
    expect(plan).toEqual({ kind: 'insert', label: '阿强', handle: '30003' })
  })

  test('a shared name on QQ is skipped with an explanation instead of guessing', () => {
    const plan = planMention(platformMessage('小美', '20002'), {
      isPlatformChat: true,
      channel: 'qq',
      participants,
    })
    expect(plan.kind).toBe('skip')
    if (plan.kind === 'skip') expect(plan.reason).toContain('无法确定 at 谁')
  })

  test('a shared name on Telegram keeps the display name and selected username handle', () => {
    const plan = planMention(platformMessage('小美', '@alice_q'), {
      isPlatformChat: true,
      channel: 'telegram',
      participants,
    })
    expect(plan).toEqual({ kind: 'insert', label: '小美', handle: 'alice_q' })
  })

  test('a shared Telegram name without a username handle is skipped', () => {
    const plan = planMention(platformMessage('小美', '20002'), {
      isPlatformChat: true,
      channel: 'telegram',
      participants,
    })
    expect(plan.kind).toBe('skip')
  })

  test('an empty sender name is skipped', () => {
    expect(
      planMention(platformMessage('   ', 'x'), {
        isPlatformChat: true,
        channel: 'qq',
        participants,
      }).kind
    ).toBe('skip')
  })
})
