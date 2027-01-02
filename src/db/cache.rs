use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Instant;

use chrono::{DateTime, Duration, NaiveDate, Utc};
use rusqlite::Connection;

use crate::core::channel::OutboundMention;
use crate::types::{
    ChannelKind, ChatPolicyDto, EpisodeDto, EpisodeStatus, GroupLoreDto, MemoryDigestConfigDto,
    PersonDto, SoulConfigDto,
};

#[derive(Default)]
pub(crate) struct DbVersions {
    pub people: AtomicU64,
    pub lore: AtomicU64,
    pub episodes: AtomicU64,
    pub sessions: AtomicU64,
    pub settings: AtomicU64,
    pub soul: AtomicU64,
    pub policies: AtomicU64,
    pub conversations: AtomicU64,
    pub models: AtomicU64,
    pub messages: AtomicU64,
    pub suppress_people_touch: AtomicBool,
    pub suppress_conv_preview: AtomicBool,
}

impl DbVersions {
    pub fn bump_all(&self) {
        self.people.fetch_add(1, Ordering::Release);
        self.lore.fetch_add(1, Ordering::Release);
        self.episodes.fetch_add(1, Ordering::Release);
        self.sessions.fetch_add(1, Ordering::Release);
        self.settings.fetch_add(1, Ordering::Release);
        self.soul.fetch_add(1, Ordering::Release);
        self.policies.fetch_add(1, Ordering::Release);
        self.conversations.fetch_add(1, Ordering::Release);
        self.messages.fetch_add(1, Ordering::Release);
        self.models.fetch_add(1, Ordering::Release);
    }

    fn bump_table(&self, table: &str, check_suppress: bool) {
        match table {
            "people" => {
                if !check_suppress || !self.suppress_people_touch.load(Ordering::Relaxed) {
                    self.people.fetch_add(1, Ordering::Release);
                }
            }
            "person_identities" => {
                self.people.fetch_add(1, Ordering::Release);
            }
            "group_lore" => {
                self.lore.fetch_add(1, Ordering::Release);
            }
            "episodes" => {
                self.episodes.fetch_add(1, Ordering::Release);
            }
            "conversations" => {
                if !check_suppress || !self.suppress_conv_preview.load(Ordering::Relaxed) {
                    self.conversations.fetch_add(1, Ordering::Release);
                    self.lore.fetch_add(1, Ordering::Release);
                    self.episodes.fetch_add(1, Ordering::Release);
                    self.policies.fetch_add(1, Ordering::Release);
                }
            }
            "providers" | "model_roles" => {
                self.models.fetch_add(1, Ordering::Release);
            }
            "messages" => {
                self.messages.fetch_add(1, Ordering::Release);
            }
            "sessions" => {
                self.sessions.fetch_add(1, Ordering::Release);
            }
            "settings" => {
                self.settings.fetch_add(1, Ordering::Release);
                self.soul.fetch_add(1, Ordering::Release);
                self.policies.fetch_add(1, Ordering::Release);
            }
            "soul_config" => {
                self.soul.fetch_add(1, Ordering::Release);
            }
            "chat_policies" | "chat_access_lists" => {
                self.policies.fetch_add(1, Ordering::Release);
            }
            _ => {}
        }
    }

    pub fn install_hook(self: &Arc<Self>, conn: &Connection) {
        let v = Arc::clone(self);
        conn.update_hook(Some(
            move |_action: rusqlite::hooks::Action, _db: &str, table: &str, _rowid: i64| {
                v.bump_table(table, true);
            },
        ));
        let v_auth = Arc::clone(self);
        conn.authorizer(Some(move |ctx: rusqlite::hooks::AuthContext<'_>| {
            use rusqlite::hooks::{AuthAction, Authorization};
            match ctx.action {
                AuthAction::AlterTable { .. }
                | AuthAction::DropTable { .. }
                | AuthAction::DropTempTable { .. }
                | AuthAction::CreateTable { .. } => v_auth.bump_all(),
                AuthAction::Delete { table_name } => v_auth.bump_table(table_name, false),
                _ => {}
            }
            Authorization::Allow
        }));
    }
}

pub(crate) fn is_cjk(c: char) -> bool {
    matches!(c as u32, 0x4E00..=0x9FFF | 0x3400..=0x4DBF)
}

pub(crate) fn is_stop_bigram(bg: (char, char)) -> bool {
    matches!(
        bg,
        ('什', '么')
            | ('怎', '么')
            | ('今', '天')
            | ('昨', '天')
            | ('明', '天')
            | ('一', '下')
            | ('可', '以')
            | ('不', '是')
            | ('我', '们')
            | ('你', '们')
            | ('他', '们')
            | ('已', '经')
            | ('这', '个')
            | ('那', '个')
            | ('没', '有')
            | ('觉', '得')
    )
}

/// Index all CJK bigrams and 3-char ASCII trigrams from `text_lower` for O(1) candidate lookup.
/// Because `cand_lower.contains(word)` matches substrings (not just whole words), indexing
/// 3-byte ASCII trigrams guarantees every matching `word.len() >= 3` hits its first 3 bytes!
fn index_doc_tokens(
    text_lower: &str,
    idx: usize,
    trigrams: &mut HashMap<[u8; 3], Vec<usize>>,
    bigrams: &mut HashMap<(char, char), Vec<usize>>,
) {
    let mut seen_tri: HashSet<[u8; 3]> = HashSet::new();
    let bytes = text_lower.as_bytes();
    for w in bytes.windows(3) {
        if w[0].is_ascii_alphanumeric()
            && w[1].is_ascii_alphanumeric()
            && w[2].is_ascii_alphanumeric()
        {
            let key = [w[0], w[1], w[2]];
            if seen_tri.insert(key) {
                trigrams.entry(key).or_default().push(idx);
            }
        }
    }
    let mut seen_bg: HashSet<(char, char)> = HashSet::new();
    let mut prev_cjk: Option<char> = None;
    for c in text_lower.chars() {
        if is_cjk(c) {
            if let Some(p) = prev_cjk {
                let bg = (p, c);
                if !is_stop_bigram(bg) && seen_bg.insert(bg) {
                    bigrams.entry(bg).or_default().push(idx);
                }
            }
            prev_cjk = Some(c);
        } else {
            prev_cjk = None;
        }
    }
}

pub(crate) struct IndexedPerson {
    pub dto: PersonDto,
    pub aliases_lower: Vec<String>,
}

pub(crate) struct PeopleIndex {
    pub people: Vec<IndexedPerson>,
    pub by_channel_handle: HashMap<(ChannelKind, String), Option<(usize, String)>>,
    /// Unique-owner aliases (len >= 2 chars) bucketed by first char for O(|query|) matching.
    pub discoverable_by_first_char: HashMap<char, Vec<(String, usize)>>,
}

impl PeopleIndex {
    pub fn build(people: Vec<PersonDto>) -> Self {
        let mut by_channel_handle: HashMap<(ChannelKind, String), Option<(usize, String)>> =
            HashMap::with_capacity(people.len() * 2);
        let mut alias_owners: HashMap<String, Option<usize>> =
            HashMap::with_capacity(people.len() * 3);
        let mut indexed = Vec::with_capacity(people.len());

        for (idx, dto) in people.into_iter().enumerate() {
            for ident in &dto.identities {
                let key = (ident.channel, ident.handle.to_ascii_lowercase());
                let entry = by_channel_handle
                    .entry(key)
                    .or_insert_with(|| Some((idx, ident.handle.clone())));
                if entry.as_ref().is_some_and(|(owner, _)| *owner != idx) {
                    *entry = None;
                }
            }
            let mut aliases_lower = Vec::with_capacity(2 + dto.identities.len());
            for raw in std::iter::once(dto.name.as_str())
                .chain(dto.nickname.as_deref())
                .chain(dto.identities.iter().map(|id| id.display_name.as_str()))
            {
                let norm = raw.trim().to_lowercase();
                if norm.is_empty() {
                    continue;
                }
                let owner = alias_owners.entry(norm.clone()).or_insert(Some(idx));
                if *owner != Some(idx) {
                    *owner = None;
                }
                if !aliases_lower.contains(&norm) {
                    aliases_lower.push(norm);
                }
            }
            indexed.push(IndexedPerson { dto, aliases_lower });
        }

        let mut discoverable_by_first_char: HashMap<char, Vec<(String, usize)>> = HashMap::new();
        for (idx, person) in indexed.iter().enumerate() {
            for alias in &person.aliases_lower {
                if alias.chars().count() >= 2
                    && alias_owners.get(alias.as_str()) == Some(&Some(idx))
                    && let Some(first) = alias.chars().next()
                {
                    discoverable_by_first_char
                        .entry(first)
                        .or_default()
                        .push((alias.clone(), idx));
                }
            }
        }

        Self {
            people: indexed,
            by_channel_handle,
            discoverable_by_first_char,
        }
    }

    pub fn find_unique_by_identity(
        &self,
        channel: ChannelKind,
        handle: &str,
    ) -> Result<Option<&PersonDto>, &'static str> {
        let key = (channel, handle.trim().to_ascii_lowercase());
        match self.by_channel_handle.get(&key) {
            None => Ok(None),
            Some(Some((idx, _))) => Ok(Some(&self.people[*idx].dto)),
            Some(None) => Err("账号关联了多个档案，无法确认人物身份"),
        }
    }
}

pub(crate) struct IndexedLore {
    pub dto: GroupLoreDto,
    pub phrase_lower: String,
    pub search_text_lower: String,
    pub group_name_lower: String,
}

pub(crate) struct LoreIndex {
    pub items: Vec<IndexedLore>,
    pub trigrams: HashMap<[u8; 3], Vec<usize>>,
    pub bigrams: HashMap<(char, char), Vec<usize>>,
    pub phrase_by_first_char: HashMap<char, Vec<usize>>,
    pub by_conv: HashMap<String, Vec<usize>>,
    pub legacy_by_group: HashMap<(ChannelKind, String), Vec<usize>>,
}

impl LoreIndex {
    pub fn build(items: Vec<IndexedLore>) -> Self {
        let mut trigrams = HashMap::new();
        let mut bigrams = HashMap::new();
        let mut phrase_by_first_char: HashMap<char, Vec<usize>> = HashMap::new();
        let mut by_conv: HashMap<String, Vec<usize>> = HashMap::new();
        let mut legacy_by_group: HashMap<(ChannelKind, String), Vec<usize>> = HashMap::new();

        for (idx, item) in items.iter().enumerate() {
            index_doc_tokens(&item.search_text_lower, idx, &mut trigrams, &mut bigrams);
            if let Some(ch) = item.phrase_lower.chars().next() {
                phrase_by_first_char.entry(ch).or_default().push(idx);
            }
            match item.dto.conversation_id.as_deref() {
                Some(cid) => by_conv.entry(cid.to_string()).or_default().push(idx),
                None => legacy_by_group
                    .entry((item.dto.channel, item.group_name_lower.clone()))
                    .or_default()
                    .push(idx),
            }
        }
        Self {
            items,
            trigrams,
            bigrams,
            phrase_by_first_char,
            by_conv,
            legacy_by_group,
        }
    }
}

pub(crate) struct IndexedEpisode {
    pub dto: EpisodeDto,
    pub updated_at_utc: Option<DateTime<Utc>>,
    pub scope_label_lower: String,
    pub search_text_lower: String,
}

impl IndexedEpisode {
    pub fn effective_status(&self, cutoff: DateTime<Utc>) -> EpisodeStatus {
        if self.dto.status == EpisodeStatus::Open
            && self.updated_at_utc.is_some_and(|dt| dt < cutoff)
        {
            EpisodeStatus::Stale
        } else {
            self.dto.status
        }
    }
}

pub(crate) struct EpisodesIndex {
    pub items: Vec<IndexedEpisode>,
    pub trigrams: HashMap<[u8; 3], Vec<usize>>,
    pub bigrams: HashMap<(char, char), Vec<usize>>,
    pub by_conv: HashMap<String, Vec<usize>>,
    pub legacy_by_scope: HashMap<(ChannelKind, String), Vec<usize>>,
}

impl EpisodesIndex {
    pub fn build(items: Vec<IndexedEpisode>) -> Self {
        let mut trigrams = HashMap::new();
        let mut bigrams = HashMap::new();
        let mut by_conv: HashMap<String, Vec<usize>> = HashMap::new();
        let mut legacy_by_scope: HashMap<(ChannelKind, String), Vec<usize>> = HashMap::new();

        for (idx, item) in items.iter().enumerate() {
            index_doc_tokens(&item.search_text_lower, idx, &mut trigrams, &mut bigrams);
            match item.dto.conversation_id.as_deref() {
                Some(cid) => by_conv.entry(cid.to_string()).or_default().push(idx),
                None => legacy_by_scope
                    .entry((item.dto.channel, item.scope_label_lower.clone()))
                    .or_default()
                    .push(idx),
            }
        }
        Self {
            items,
            trigrams,
            bigrams,
            by_conv,
            legacy_by_scope,
        }
    }
}

pub(crate) fn episode_stale_cutoff() -> DateTime<Utc> {
    Utc::now() - Duration::days(crate::types::EPISODE_STALE_AFTER_DAYS)
}

#[derive(Hash, PartialEq, Eq)]
pub(crate) struct ChatPolicyCacheKey {
    pub channel: ChannelKind,
    pub external_id_lower: String,
    pub is_group: bool,
    pub fallback_title: String,
}

#[derive(Clone, Default)]
pub(crate) struct CachedMentionsData {
    pub prompt_labels: Vec<String>,
    pub outbound_candidates: Vec<OutboundMention>,
}

#[derive(Default)]
pub(crate) struct DbCache {
    pub sessions: (u64, Option<HashMap<String, (String, Option<DateTime<Utc>>)>>),
    pub settings: (u64, Option<HashMap<String, String>>),
    pub soul: (u64, Option<(SoulConfigDto, NaiveDate)>),
    pub digest_config: (u64, Option<MemoryDigestConfigDto>),
    pub chat_policies: (u64, HashMap<ChatPolicyCacheKey, (ChatPolicyDto, NaiveDate)>),
    pub scope_titles: (u64, Option<HashMap<(ChannelKind, String), Option<String>>>),
    pub people: (u64, Option<Arc<PeopleIndex>>),
    pub lore: (u64, Option<Arc<LoreIndex>>),
    pub episodes: (u64, Option<Arc<EpisodesIndex>>),
    pub sender_identities: (u64, HashMap<String, Arc<Vec<(String, String)>>>),
    pub mentions: (
        u64,
        u64,
        HashMap<(String, Option<(String, String)>), Arc<CachedMentionsData>>,
    ),
    pub history_chunks: HashMap<[u8; 32], (Instant, String)>,
    pub last_touched_person: Option<(String, Instant)>,
}

pub(crate) type SharedDbCache = Arc<RwLock<DbCache>>;
