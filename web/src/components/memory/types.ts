import type { ChannelKind } from '@/types/domain'

export interface PersonFormValues {
  name: string
  nickname: string
  relationship: string
  summary: string
  traitsText: string
}

export interface PersonMemoryFormValues {
  eventDate: string
  eventText: string
}

export interface IdentityFormValues {
  channel: ChannelKind
  handle: string
  displayName: string
}

export interface LoreFormValues {
  phrase: string
  groupName: string
  channel: ChannelKind
  meaning: string
  origin: string
}

export interface EpisodeFormValues {
  title: string
  scopeLabel: string
  channel: ChannelKind
  summary: string
}
