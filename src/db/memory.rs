use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use chrono::{DateTime, Duration, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use uuid::Uuid;

use crate::db::cache::{EpisodesIndex, IndexedEpisode, IndexedLore, LoreIndex, PeopleIndex};
use crate::db::soul::memory_dedupe_key;
use crate::db::{Db, format_display_time, now_iso};
use crate::error::{AppError, AppResult};
use crate::types::{
    ChannelKind, EpisodeDto, EpisodeStatus, GroupLoreDto, PersonDto, PersonMemoryDto,
    PlatformIdentityDto,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DigestWrite {
    Created,
    Updated,
    Skipped,
}

impl Db {
    // ── People & Cross-Platform Identities ───────────────────────────────────

    /// Row shape of one `people` row without identities; used by both the list and the
    /// single-row read so the two can never drift.
    fn person_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<PersonDto> {
        #[cfg(test)]
        crate::db::bench::bump_rows();
        let traits_json: String = row.get(5)?;
        let last_seen_raw: String = row.get(6)?;
        let traits: Vec<String> = serde_json::from_str(&traits_json).unwrap_or_default();
        Ok(PersonDto {
            id: row.get(0)?,
            name: row.get(1)?,
            nickname: row.get(2)?,
            relationship: row.get(3)?,
            summary: row.get(4)?,
            traits,
            identities: Vec::new(),
            last_seen_at: format_display_time(&last_seen_raw),
        })
    }

    fn identity_from_row(
        row: &rusqlite::Row<'_>,
    ) -> rusqlite::Result<(String, PlatformIdentityDto)> {
        #[cfg(test)]
        crate::db::bench::bump_rows();
        let ch_str: String = row.get(2)?;
        Ok((
            row.get::<_, String>(1)?,
            PlatformIdentityDto {
                id: row.get(0)?,
                channel: ChannelKind::from_db(&ch_str),
                handle: row.get(3)?,
                display_name: row.get(4)?,
            },
        ))
    }

    pub(crate) fn list_people_conn(conn: &Connection) -> AppResult<Vec<PersonDto>> {
        let mut id_stmt = conn.prepare(
            "SELECT id, person_id, channel, handle, display_name
             FROM person_identities
             ORDER BY created_at ASC",
        )?;
        let id_rows = id_stmt.query_map([], Self::identity_from_row)?;

        let mut ident_map: HashMap<String, Vec<PlatformIdentityDto>> = HashMap::new();
        for row in id_rows {
            let (pid, ident) = row?;
            ident_map.entry(pid).or_default().push(ident);
        }

        let mut stmt = conn.prepare(
            "SELECT id, name, nickname, relationship, summary, traits_json, last_seen_at
             FROM people
             ORDER BY last_seen_at DESC",
        )?;
        let rows = stmt.query_map([], Self::person_from_row)?;

        let mut out = Vec::new();
        for item in rows {
            let mut person = item?;
            person.identities = ident_map.remove(&person.id).unwrap_or_default();
            out.push(person);
        }
        Ok(out)
    }

    pub fn list_people(&self) -> AppResult<Vec<PersonDto>> {
        self.with_conn(Self::list_people_conn)
    }

    /// Cached, pre-indexed people snapshot for hot-path retrieval and mention resolution.
    pub(crate) fn people_index(&self) -> AppResult<Arc<PeopleIndex>> {
        let ver = self.versions.people.load(Ordering::Acquire);
        if let Ok(guard) = self.cache.read()
            && guard.people.0 == ver
            && let Some(idx) = &guard.people.1
        {
            return Ok(Arc::clone(idx));
        }

        let (loaded_ver, idx) = self.with_conn(|conn| {
            let v = self.versions.people.load(Ordering::Acquire);
            let mut id_stmt = conn.prepare_cached(
                "SELECT id, person_id, channel, handle, display_name
                 FROM person_identities
                 ORDER BY created_at ASC",
            )?;
            let mut ident_map: HashMap<String, Vec<PlatformIdentityDto>> = HashMap::new();
            for row in id_stmt.query_map([], Self::identity_from_row)? {
                let (pid, ident) = row?;
                ident_map.entry(pid).or_default().push(ident);
            }

            let mut stmt = conn.prepare_cached(
                "SELECT id, name, nickname, relationship, summary, traits_json
                 FROM people
                 ORDER BY last_seen_at DESC",
            )?;
            let rows = stmt.query_map([], |row| {
                let traits_json: String = row.get(5)?;
                Ok(PersonDto {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    nickname: row.get(2)?,
                    relationship: row.get(3)?,
                    summary: row.get(4)?,
                    traits: serde_json::from_str(&traits_json).unwrap_or_default(),
                    identities: Vec::new(),
                    last_seen_at: String::new(),
                })
            })?;
            let mut people = Vec::new();
            for item in rows {
                let mut p = item?;
                p.identities = ident_map.remove(&p.id).unwrap_or_default();
                people.push(p);
            }
            Ok((v, Arc::new(PeopleIndex::build(people))))
        })?;

        if let Ok(mut guard) = self.cache.write()
            && self.versions.people.load(Ordering::Acquire) == loaded_ver
        {
            guard.people = (loaded_ver, Some(Arc::clone(&idx)));
        }
        Ok(idx)
    }

    /// Identities of one person, in the same `created_at` order the list read gives them.
    fn list_person_identities_conn(
        conn: &Connection,
        person_id: &str,
    ) -> AppResult<Vec<PlatformIdentityDto>> {
        let mut stmt = conn.prepare(
            "SELECT id, person_id, channel, handle, display_name
             FROM person_identities
             WHERE person_id = ?1
             ORDER BY created_at ASC, rowid ASC",
        )?;
        let rows = stmt.query_map(params![person_id], Self::identity_from_row)?;
        let mut out = Vec::new();
        for item in rows {
            out.push(item?.1);
        }
        Ok(out)
    }

    /// One person by primary key: profile row plus that person's identities only.
    pub(crate) fn get_person_conn(conn: &Connection, id: &str) -> AppResult<Option<PersonDto>> {
        let person = conn
            .query_row(
                "SELECT id, name, nickname, relationship, summary, traits_json, last_seen_at
                 FROM people
                 WHERE id = ?1",
                params![id],
                Self::person_from_row,
            )
            .optional()?;
        let Some(mut person) = person else {
            return Ok(None);
        };
        person.identities = Self::list_person_identities_conn(conn, id)?;
        Ok(Some(person))
    }

    /// Names and aliases are collision checks, never authority to update a profile.
    pub(crate) fn person_name_exists_conn(conn: &Connection, name: &str) -> AppResult<bool> {
        let needle = name.trim().to_lowercase();
        if needle.is_empty() {
            return Ok(false);
        }
        let mut stmt = conn.prepare(
            "SELECT name, nickname FROM people
             UNION ALL
             SELECT display_name, NULL FROM person_identities",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            #[cfg(test)]
            crate::db::bench::bump_rows();
            let name: String = row.get(0)?;
            let nickname: Option<String> = row.get(1)?;
            if name.trim().to_lowercase() == needle
                || nickname.is_some_and(|n| n.trim().to_lowercase() == needle)
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Only platform accounts from user-message metadata establish local presence.
    pub(crate) fn memory_conversation_handles(&self, conversation_id: &str) -> AppResult<Vec<String>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT DISTINCT trim(sender_handle) FROM messages
                 WHERE conversation_id = ?1 AND sender_role = 'user'
                   AND trim(sender_handle) <> ''",
            )?;
            let rows = stmt.query_map(params![conversation_id], |row| row.get(0))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    pub fn get_person(&self, id: &str) -> AppResult<Option<PersonDto>> {
        self.with_conn(|conn| Self::get_person_conn(conn, id))
    }

    pub(crate) fn find_person_by_identity_conn(
        conn: &Connection,
        channel: ChannelKind,
        handle: &str,
    ) -> AppResult<Option<PersonDto>> {
        let mut stmt = conn.prepare(
            "SELECT DISTINCT person_id FROM person_identities
             WHERE channel = ?1 AND lower(handle) = lower(?2) LIMIT 2",
        )?;
        let mut rows = stmt.query(params![channel.as_str(), handle.trim()])?;
        let Some(row) = rows.next()? else {
            return Ok(None);
        };
        let id: String = row.get(0)?;
        if rows.next()?.is_some() {
            return Err(AppError::BadRequest("账号关联了多个档案，无法确认人物身份".into()));
        }
        Self::get_person_conn(conn, &id)
    }

    pub fn find_person_by_identity(
        &self,
        channel: ChannelKind,
        handle: &str,
    ) -> AppResult<Option<PersonDto>> {
        self.with_conn(|conn| Self::find_person_by_identity_conn(conn, channel, handle))
    }

    pub(crate) fn create_person_conn(
        conn: &Connection,
        name: &str,
        nickname: Option<&str>,
        relationship: &str,
        summary: &str,
        traits: &[String],
    ) -> AppResult<PersonDto> {
        let id = format!("person-{}", Uuid::new_v4().simple());
        let now = now_iso();
        let traits_json = serde_json::to_string(traits)?;
        let clean_nick = nickname.map(str::trim).filter(|s| !s.is_empty());
        let clean_rel = if relationship.trim().is_empty() {
            "新认识的朋友"
        } else {
            relationship.trim()
        };

        conn.execute(
            "INSERT INTO people
             (id, name, nickname, relationship, summary, traits_json, last_seen_at, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7, ?7)",
            params![id, name.trim(), clean_nick, clean_rel, summary.trim(), traits_json, now],
        )?;

        Self::get_person_conn(conn, &id)?
            .ok_or_else(|| AppError::Internal("创建人物档案失败".to_string()))
    }

    pub fn create_person(
        &self,
        name: &str,
        nickname: Option<&str>,
        relationship: &str,
        summary: &str,
        traits: &[String],
    ) -> AppResult<PersonDto> {
        self.with_conn(|conn| {
            Self::create_person_conn(conn, name, nickname, relationship, summary, traits)
        })
    }

    pub(crate) fn update_person_conn(
        conn: &Connection,
        id: &str,
        name: &str,
        nickname: Option<&str>,
        relationship: &str,
        summary: &str,
        traits: &[String],
    ) -> AppResult<PersonDto> {
        let now = now_iso();
        let traits_json = serde_json::to_string(traits)?;
        let clean_nick = nickname.map(str::trim).filter(|s| !s.is_empty());
        let clean_rel = if relationship.trim().is_empty() {
            "常驻群友"
        } else {
            relationship.trim()
        };

        let changed = conn.execute(
            "UPDATE people
             SET name = ?2, nickname = ?3, relationship = ?4, summary = ?5,
                 traits_json = ?6, updated_at = ?7
             WHERE id = ?1",
            params![
                id,
                name.trim(),
                clean_nick,
                clean_rel,
                summary.trim(),
                traits_json,
                now
            ],
        )?;
        if changed == 0 {
            return Err(AppError::NotFound("未找到该人物档案".to_string()));
        }

        Self::get_person_conn(conn, id)?
            .ok_or_else(|| AppError::NotFound("未找到该人物档案".to_string()))
    }

    pub fn update_person(
        &self,
        id: &str,
        name: &str,
        nickname: Option<&str>,
        relationship: &str,
        summary: &str,
        traits: &[String],
    ) -> AppResult<PersonDto> {
        self.with_conn(|conn| {
            Self::update_person_conn(conn, id, name, nickname, relationship, summary, traits)
        })
    }

    pub(crate) fn touch_person_seen_conn(conn: &Connection, id: &str) -> AppResult<()> {
        let now = now_iso();
        let mut stmt = conn.prepare_cached("UPDATE people SET last_seen_at = ?2 WHERE id = ?1")?;
        stmt.execute(params![id, now])?;
        Ok(())
    }

    pub fn touch_person_seen(&self, id: &str) -> AppResult<()> {
        if let Ok(guard) = self.cache.read()
            && let Some((last_id, at)) = &guard.last_touched_person
            && last_id == id
            && at.elapsed() < std::time::Duration::from_secs(1)
        {
            return Ok(());
        }
        // Keep the people index warm when touching the same speaker's timestamp; ordering changes
        // only matter when a different person becomes most recent, and display resolution is 1 min.
        let prev_same = self
            .cache
            .read()
            .ok()
            .and_then(|g| g.last_touched_person.as_ref().map(|(lid, _)| lid == id))
            .unwrap_or(false);
        if prev_same {
            self.versions
                .suppress_people_touch
                .store(true, Ordering::Relaxed);
        }
        let res = self.with_conn(|conn| Self::touch_person_seen_conn(conn, id));
        if prev_same {
            self.versions
                .suppress_people_touch
                .store(false, Ordering::Relaxed);
        }
        if res.is_ok()
            && let Ok(mut guard) = self.cache.write()
        {
            guard.last_touched_person = Some((id.to_string(), Instant::now()));
        }
        res
    }

    pub fn delete_person(&self, id: &str) -> AppResult<()> {
        self.with_conn(|conn| {
            let changed = conn.execute("DELETE FROM people WHERE id = ?1", params![id])?;
            if changed == 0 {
                return Err(AppError::NotFound("未找到该人物档案".to_string()));
            }
            Ok(())
        })
    }

    pub(crate) fn link_person_identity_conn(
        conn: &Connection,
        person_id: &str,
        channel: ChannelKind,
        handle: &str,
        display_name: &str,
    ) -> AppResult<PersonDto> {
        if Self::get_person_conn(conn, person_id)?.is_none() {
            return Err(AppError::NotFound("未找到该人物档案".to_string()));
        }
        let clean_handle = handle.trim();
        if clean_handle.is_empty() {
            return Err(AppError::BadRequest("请填写平台账号或 ID".to_string()));
        }
        let id = format!("ident-{}", Uuid::new_v4().simple());
        let now = now_iso();
        // Re-assign identity cleanly if it already existed on another person
        conn.execute(
            "INSERT INTO person_identities (id, person_id, channel, handle, display_name, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(channel, handle) DO UPDATE
             SET person_id = excluded.person_id, display_name = excluded.display_name",
            params![id, person_id, channel.as_str(), clean_handle, display_name.trim(), now],
        )?;
        Self::get_person_conn(conn, person_id)?
            .ok_or_else(|| AppError::NotFound("未找到该人物档案".to_string()))
    }

    pub fn link_person_identity(
        &self,
        person_id: &str,
        channel: ChannelKind,
        handle: &str,
        display_name: &str,
    ) -> AppResult<PersonDto> {
        self.with_conn(|conn| {
            Self::link_person_identity_conn(conn, person_id, channel, handle, display_name)
        })
    }

    /// Keep the target profile, fold the source into it, then delete the source — all in one
    /// transaction so profile updates, identities, event memories and timestamps never diverge.
    /// Conflicting profile fields stay visible with their source name instead of being overwritten.
    pub fn merge_people(&self, target_id: &str, source_id: &str) -> AppResult<PersonDto> {
        if target_id == source_id {
            return Err(AppError::BadRequest("不能把人物档案和自己合并".to_string()));
        }

        self.with_conn(|conn| {
            let tx = conn.unchecked_transaction()?;

            let target = Self::get_person_conn(&tx, target_id)?
                .ok_or_else(|| AppError::NotFound("未找到目标人物档案".to_string()))?;
            let source = Self::get_person_conn(&tx, source_id)?
                .ok_or_else(|| AppError::NotFound("未找到来源人物档案".to_string()))?;

            let mut traits = target.traits.clone();
            for trait_item in &source.traits {
                let clean = trait_item.trim();
                if !clean.is_empty()
                    && !traits
                        .iter()
                        .any(|existing| existing.eq_ignore_ascii_case(clean))
                {
                    traits.push(clean.to_string());
                }
            }
            if traits.len() > 10 {
                let extra = traits.len() - 10;
                traits.drain(0..extra);
            }

            let nickname = match (target.nickname.as_deref(), source.nickname.as_deref()) {
                (Some(current), Some(other)) if !current.eq_ignore_ascii_case(other) => {
                    Some(format!("{current} / {other}"))
                }
                (Some(current), _) => Some(current.to_string()),
                (None, other) => other.map(ToString::to_string),
            };
            let relationship = if target
                .relationship
                .trim()
                .eq_ignore_ascii_case(source.relationship.trim())
                || source.relationship.trim().is_empty()
            {
                target.relationship.clone()
            } else if target.relationship.trim().is_empty() {
                source.relationship.clone()
            } else {
                format!(
                    "{}；{}：{}",
                    target.relationship, source.name, source.relationship
                )
            };

            let mut summary_parts = Vec::new();
            if !target.summary.trim().is_empty() {
                summary_parts.push(target.summary.trim().to_string());
            }
            if !source.summary.trim().is_empty()
                && !source
                    .summary
                    .trim()
                    .eq_ignore_ascii_case(target.summary.trim())
            {
                summary_parts.push(format!(
                    "来自「{}」：{}",
                    source.name,
                    source.summary.trim()
                ));
            }
            if !target.name.trim().eq_ignore_ascii_case(source.name.trim()) {
                summary_parts.push(format!(
                    "合并备注：原档案称呼「{}」与「{}」不同，已保留在同一人物下。",
                    source.name, target.name
                ));
            }
            let summary = summary_parts.join("\n");
            let traits_json = serde_json::to_string(&traits)?;
            let now = now_iso();
            let source_seen: String = tx.query_row(
                "SELECT last_seen_at FROM people WHERE id = ?1",
                params![source_id],
                |row| row.get(0),
            )?;

            // 1. Fold profile fields into the target, keeping the most recent seen time.
            let changed = tx.execute(
                "UPDATE people
                 SET name = ?2, nickname = ?3, relationship = ?4, summary = ?5,
                     traits_json = ?6, updated_at = ?7,
                     last_seen_at = CASE WHEN last_seen_at > ?8 THEN last_seen_at ELSE ?8 END
                 WHERE id = ?1",
                params![
                    target_id,
                    target.name.trim(),
                    nickname.as_deref().map(str::trim),
                    relationship.trim(),
                    summary.trim(),
                    traits_json,
                    now,
                    source_seen
                ],
            )?;
            if changed == 0 {
                return Err(AppError::NotFound("未找到目标人物档案".to_string()));
            }

            // 2. Re-home identities before the source row disappears.
            tx.execute(
                "UPDATE person_identities SET person_id = ?1 WHERE person_id = ?2",
                params![target_id, source_id],
            )?;

            // 3. Re-home every event memory intact. Identical texts from different sources are
            //    separate rows and both are kept; nothing is deduplicated or dropped here.
            tx.execute(
                "UPDATE person_memories SET person_id = ?1 WHERE person_id = ?2",
                params![target_id, source_id],
            )?;

            // 4. Delete the source profile last; any failure above rolls everything back.
            let deleted = tx.execute("DELETE FROM people WHERE id = ?1", params![source_id])?;
            if deleted == 0 {
                return Err(AppError::NotFound("未找到来源人物档案".to_string()));
            }

            let merged = Self::get_person_conn(&tx, target_id)?
                .ok_or_else(|| AppError::Internal("合并后读取目标人物档案失败".to_string()))?;
            tx.commit()?;
            Ok(merged)
        })
    }

    pub fn unlink_person_identity(
        &self,
        person_id: &str,
        identity_id: &str,
    ) -> AppResult<PersonDto> {
        self.with_conn(|conn| {
            let changed = conn.execute(
                "DELETE FROM person_identities WHERE id = ?1 AND person_id = ?2",
                params![identity_id, person_id],
            )?;
            if changed == 0 {
                return Err(AppError::NotFound("未找到该身份关联".to_string()));
            }
            Ok(())
        })?;
        self.get_person(person_id)?
            .ok_or_else(|| AppError::NotFound("未找到该人物档案".to_string()))
    }

    pub(crate) fn list_person_memories_conn(
        conn: &Connection,
        person_id: &str,
    ) -> AppResult<Vec<PersonMemoryDto>> {
        let mut stmt = conn.prepare(
            "SELECT id, person_id, event_date, event_text, source_label, conversation_id, created_at
             FROM person_memories
             WHERE person_id = ?1
             ORDER BY event_date ASC, created_at ASC",
        )?;
        let rows = stmt.query_map(params![person_id], |row| {
            #[cfg(test)]
            crate::db::bench::bump_rows();
            Ok(PersonMemoryDto {
                id: row.get(0)?,
                person_id: row.get(1)?,
                event_date: row.get(2)?,
                event_text: row.get(3)?,
                source_label: row.get(4)?,
                conversation_id: row.get(5)?,
                created_at: row.get(6)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    pub fn list_person_memories(&self, person_id: &str) -> AppResult<Vec<PersonMemoryDto>> {
        self.with_conn(|conn| Self::list_person_memories_conn(conn, person_id))
    }

    /// Newest events of one person, limited so a hot-path prompt build never loads a long
    /// event history in full.
    pub(crate) fn list_recent_person_memories_conn(
        conn: &Connection,
        person_id: &str,
        limit: usize,
    ) -> AppResult<Vec<PersonMemoryDto>> {
        let mut stmt = conn.prepare_cached(
            "SELECT id, person_id, event_date, event_text, source_label, conversation_id, created_at
             FROM person_memories
             WHERE person_id = ?1
             ORDER BY event_date DESC, created_at DESC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![person_id, limit as i64], |row| {
            Ok(PersonMemoryDto {
                id: row.get(0)?,
                person_id: row.get(1)?,
                event_date: row.get(2)?,
                event_text: row.get(3)?,
                source_label: row.get(4)?,
                conversation_id: row.get(5)?,
                created_at: row.get(6)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    pub fn list_recent_person_memories(
        &self,
        person_id: &str,
        limit: usize,
    ) -> AppResult<Vec<PersonMemoryDto>> {
        self.with_conn(|conn| Self::list_recent_person_memories_conn(conn, person_id, limit))
    }

    pub(crate) fn append_person_memory_conn(
        conn: &Connection,
        person_id: &str,
        event_date: &str,
        event_text: &str,
        source_label: Option<&str>,
        conversation_id: Option<&str>,
    ) -> AppResult<PersonMemoryDto> {
        let text = event_text.trim();
        if text.is_empty() {
            return Err(AppError::BadRequest("请填写人物记忆".to_string()));
        }
        let person_exists: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM people WHERE id = ?1)",
            params![person_id],
            |row| row.get::<_, i64>(0),
        )? != 0;
        if !person_exists {
            return Err(AppError::NotFound("未找到该人物档案".to_string()));
        }
        let date = if event_date.trim().is_empty() {
            now_iso().chars().take(10).collect()
        } else {
            event_date.trim().to_string()
        };
        let id = Uuid::new_v4().to_string();
        let now = now_iso();
        // `RETURNING` hands back the row just written, so the new record is never looked up
        // by scanning the person's whole event history.
        conn.query_row(
            "INSERT INTO person_memories
             (id, person_id, event_date, event_text, source_label, conversation_id, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             RETURNING id, person_id, event_date, event_text, source_label, conversation_id, created_at",
            params![
                id,
                person_id,
                date,
                text,
                source_label
                    .map(str::trim)
                    .filter(|value| !value.is_empty()),
                conversation_id
                    .map(str::trim)
                    .filter(|value| !value.is_empty()),
                now
            ],
            |row| {
                #[cfg(test)]
                crate::db::bench::bump_rows();
                Ok(PersonMemoryDto {
                    id: row.get(0)?,
                    person_id: row.get(1)?,
                    event_date: row.get(2)?,
                    event_text: row.get(3)?,
                    source_label: row.get(4)?,
                    conversation_id: row.get(5)?,
                    created_at: row.get(6)?,
                })
            },
        )
        .map_err(Into::into)
    }

    pub fn append_person_memory(
        &self,
        person_id: &str,
        event_date: &str,
        event_text: &str,
        source_label: Option<&str>,
        conversation_id: Option<&str>,
    ) -> AppResult<PersonMemoryDto> {
        self.with_conn(|conn| {
            Self::append_person_memory_conn(
                conn,
                person_id,
                event_date,
                event_text,
                source_label,
                conversation_id,
            )
        })
    }

    /// Corrects one timeline entry. `person_id` is part of the WHERE clause, so a memory id
    /// that belongs to somebody else reads as missing instead of being silently rewritten.
    pub fn update_person_memory(
        &self,
        person_id: &str,
        memory_id: &str,
        event_date: &str,
        event_text: &str,
    ) -> AppResult<PersonMemoryDto> {
        let text = event_text.trim();
        if text.is_empty() {
            return Err(AppError::BadRequest("请填写人物记忆".to_string()));
        }
        let date = if event_date.trim().is_empty() {
            now_iso().chars().take(10).collect()
        } else {
            event_date.trim().to_string()
        };
        self.with_conn(|conn| {
            let updated = conn
                .query_row(
                    "UPDATE person_memories
                     SET event_date = ?3, event_text = ?4
                     WHERE id = ?1 AND person_id = ?2
                     RETURNING id, person_id, event_date, event_text, source_label,
                               conversation_id, created_at",
                    params![memory_id, person_id, date, text],
                    |row| {
                        #[cfg(test)]
                        crate::db::bench::bump_rows();
                        Ok(PersonMemoryDto {
                            id: row.get(0)?,
                            person_id: row.get(1)?,
                            event_date: row.get(2)?,
                            event_text: row.get(3)?,
                            source_label: row.get(4)?,
                            conversation_id: row.get(5)?,
                            created_at: row.get(6)?,
                        })
                    },
                )
                .optional()?;
            updated.ok_or_else(|| AppError::NotFound("未找到该人物记忆".to_string()))
        })
    }

    /// Removes one timeline entry for good. The same ownership clause keeps another person's
    /// memory out of reach, and the deleted row leaves every retrieval path behind it.
    pub fn delete_person_memory(&self, person_id: &str, memory_id: &str) -> AppResult<()> {
        self.with_conn(|conn| {
            let changed = conn.execute(
                "DELETE FROM person_memories WHERE id = ?1 AND person_id = ?2",
                params![memory_id, person_id],
            )?;
            if changed == 0 {
                return Err(AppError::NotFound("未找到该人物记忆".to_string()));
            }
            Ok(())
        })
    }

    /// Resolve an account only by its platform identity. A name match cannot prove ownership.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn save_digest_person_conn(
        conn: &Connection,
        existing: Option<PersonDto>,
        name: &str,
        nickname: Option<&str>,
        relationship: Option<&str>,
        summary: Option<&str>,
        new_traits: &[String],
        identity: Option<(ChannelKind, &str, &str)>,
    ) -> AppResult<(PersonDto, DigestWrite)> {
        if let Some(prev) = existing {
            let mut merged_traits = prev.traits.clone();
            for t in new_traits {
                let clean = t.trim();
                if !clean.is_empty()
                    && !merged_traits
                        .iter()
                        .any(|existing_t| existing_t.eq_ignore_ascii_case(clean))
                {
                    merged_traits.push(clean.to_string());
                }
            }
            // Keep trait list crisp and bounded
            if merged_traits.len() > 10 && merged_traits.len() > prev.traits.len() {
                let drain_count = merged_traits.len() - 10;
                merged_traits.drain(0..drain_count);
            }

            let final_nick = nickname
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or(prev.nickname.as_deref());
            let final_rel = relationship
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&prev.relationship);
            let final_summary = summary
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&prev.summary);

            if final_nick == prev.nickname.as_deref()
                && final_rel == prev.relationship
                && final_summary == prev.summary
                && merged_traits == prev.traits
            {
                return Ok((prev, DigestWrite::Skipped));
            }
            let person = Self::update_person_conn(
                conn,
                &prev.id,
                &prev.name,
                final_nick,
                final_rel,
                final_summary,
                &merged_traits,
            )?;
            Self::touch_person_seen_conn(conn, &prev.id)?;
            Ok((person, DigestWrite::Updated))
        } else {
            let clean_traits: Vec<String> = new_traits
                .iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .take(10)
                .collect();
            let mut person = Self::create_person_conn(
                conn,
                name,
                nickname,
                relationship.unwrap_or("对话伙伴"),
                summary.unwrap_or(""),
                &clean_traits,
            )?;
            if let Some((ch, handle, display_name)) = identity {
                person =
                    Self::link_person_identity_conn(conn, &person.id, ch, handle, display_name)?;
            }
            Ok((person, DigestWrite::Created))
        }
    }

    pub fn upsert_person_from_digest(
        &self,
        name: &str,
        nickname: Option<&str>,
        relationship: Option<&str>,
        summary: Option<&str>,
        new_traits: &[String],
        identity: Option<(ChannelKind, &str, &str)>,
    ) -> AppResult<PersonDto> {
        self.with_conn(|conn| {
            let tx = conn.unchecked_transaction()?;
            let identity = identity.filter(|(_, handle, _)| !handle.trim().is_empty());
            let existing = match identity {
                Some((ch, handle, _)) => Self::find_person_by_identity_conn(&tx, ch, handle)?,
                None if Self::person_name_exists_conn(&tx, name)? => {
                    return Err(AppError::BadRequest("无法仅凭姓名更新已有的人物档案".into()));
                }
                None => None,
            };
            let (person, _) = Self::save_digest_person_conn(
                &tx,
                existing,
                name,
                nickname,
                relationship,
                summary,
                new_traits,
                identity,
            )?;
            tx.commit()?;
            Ok(person)
        })
    }

    // ── Group Lore ───────────────────────────────────────────────────────────

    pub(crate) fn conversation_exists_conn(conn: &Connection, id: &str) -> AppResult<bool> {
        let exists: i64 = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM conversations WHERE id = ?1)",
            params![id],
            |r| r.get(0),
        )?;
        Ok(exists != 0)
    }

    fn source_missing_conn(conn: &Connection, conversation_id: Option<&str>) -> AppResult<bool> {
        match conversation_id {
            Some(id) => Ok(!Self::conversation_exists_conn(conn, id).unwrap_or(false)),
            None => Ok(false),
        }
    }

    /// One `group_lore` row in the DTO shape both the list and the single-row read return.
    fn lore_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<GroupLoreDto> {
        #[cfg(test)]
        crate::db::bench::bump_rows();
        let ch_str: String = row.get(2)?;
        let updated: String = row.get(8)?;
        Ok(GroupLoreDto {
            id: row.get(0)?,
            group_name: row.get(1)?,
            channel: ChannelKind::from_db(&ch_str),
            conversation_id: row.get(3)?,
            source_missing: row.get::<_, i64>(4)? != 0,
            phrase: row.get(5)?,
            meaning: row.get(6)?,
            origin: row.get(7)?,
            updated_at: format_display_time(&updated),
        })
    }

    // A linked group is authoritative. Legacy label-only lore is unsafe when it can
    // be attributed to a private chat. A deleted group's stable source remains valid.
    const PRIVATE_LORE_SOURCE: &str = "EXISTS (
        SELECT 1 FROM conversations c
        WHERE c.is_group = 0 AND (
            c.id = NULLIF(trim(l.conversation_id), '') OR (
                NULLIF(trim(l.conversation_id), '') IS NULL AND c.channel = l.channel
                AND lower(trim(c.title)) = lower(trim(l.group_name))
            )
        )
    )";

    pub(crate) fn list_lore_conn(conn: &Connection) -> AppResult<Vec<GroupLoreDto>> {
        let mut stmt = conn.prepare(&format!(
            "SELECT id, group_name, channel, conversation_id,
                   CASE WHEN conversation_id IS NOT NULL AND NOT EXISTS (
                       SELECT 1 FROM conversations c WHERE c.id = l.conversation_id
                   ) THEN 1 ELSE 0 END,
                   phrase, meaning, origin, updated_at
             FROM group_lore l
             WHERE NOT l.private_source AND NOT {}
             ORDER BY updated_at DESC",
            Self::PRIVATE_LORE_SOURCE,
        ))?;
        let rows = stmt.query_map([], Self::lore_from_row)?;
        let mut out = Vec::new();
        for item in rows {
            out.push(item?);
        }
        Ok(out)
    }

    pub fn list_lore(&self) -> AppResult<Vec<GroupLoreDto>> {
        self.with_conn(Self::list_lore_conn)
    }

    /// Cached, pre-lowercased lore snapshot with inverted token index for hot-path retrieval.
    pub(crate) fn lore_index(&self) -> AppResult<Arc<LoreIndex>> {
        let ver = self.versions.lore.load(Ordering::Acquire);
        if let Ok(guard) = self.cache.read()
            && guard.lore.0 == ver
            && let Some(idx) = &guard.lore.1
        {
            return Ok(Arc::clone(idx));
        }

        let (loaded_ver, idx) = self.with_conn(|conn| {
            let v = self.versions.lore.load(Ordering::Acquire);
            let sql = format!(
                "SELECT id, group_name, channel, conversation_id,
                        phrase, meaning, origin
                 FROM group_lore l
                 WHERE NOT l.private_source AND NOT {}
                 ORDER BY updated_at DESC",
                Self::PRIVATE_LORE_SOURCE,
            );
            let mut stmt = conn.prepare_cached(&sql)?;
            let rows = stmt.query_map([], |row| {
                let group_name: String = row.get(1)?;
                let ch_str: String = row.get(2)?;
                let phrase: String = row.get(4)?;
                let meaning: String = row.get(5)?;
                let phrase_lower = phrase.trim().to_lowercase();
                let search_text_lower = format!("{phrase} {meaning}").to_lowercase();
                let group_name_lower = group_name.trim().to_lowercase();
                Ok(IndexedLore {
                    dto: GroupLoreDto {
                        id: row.get(0)?,
                        group_name,
                        channel: ChannelKind::from_db(&ch_str),
                        conversation_id: row.get(3)?,
                        source_missing: false,
                        phrase,
                        meaning,
                        origin: row.get(6)?,
                        updated_at: String::new(),
                    },
                    phrase_lower,
                    search_text_lower,
                    group_name_lower,
                })
            })?;
            let mut out = Vec::new();
            for item in rows {
                out.push(item?);
            }
            Ok((v, Arc::new(LoreIndex::build(out))))
        })?;

        if let Ok(mut guard) = self.cache.write()
            && self.versions.lore.load(Ordering::Acquire) == loaded_ver
        {
            guard.lore = (loaded_ver, Some(Arc::clone(&idx)));
        }
        Ok(idx)
    }

    /// One lore row by primary key: the edit path's source lookup reads that row instead of
    /// building every lore DTO in the table.
    pub(crate) fn get_lore_conn(conn: &Connection, id: &str) -> AppResult<Option<GroupLoreDto>> {
        conn.query_row(
            "SELECT id, group_name, channel, conversation_id,
                    CASE WHEN conversation_id IS NOT NULL AND NOT EXISTS (
                        SELECT 1 FROM conversations c WHERE c.id = group_lore.conversation_id
                    ) THEN 1 ELSE 0 END,
                    phrase, meaning, origin, updated_at
             FROM group_lore
             WHERE id = ?1",
            params![id],
            Self::lore_from_row,
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn get_lore(&self, id: &str) -> AppResult<Option<GroupLoreDto>> {
        self.with_conn(|conn| Self::get_lore_conn(conn, id))
    }

    fn reject_private_lore_conn(
        conn: &Connection,
        conversation_id: Option<&str>,
        channel: ChannelKind,
        group_name: &str,
    ) -> AppResult<()> {
        let is_private: bool = conn.query_row(
            &format!(
                "SELECT {} FROM (SELECT ?1 AS conversation_id, ?2 AS channel, ?3 AS group_name) l",
                Self::PRIVATE_LORE_SOURCE,
            ),
            params![conversation_id, channel.as_str(), group_name],
            |row| row.get(0),
        )?;
        if is_private {
            return Err(AppError::BadRequest("私聊不能写入群梗".into()));
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn create_lore_conn(
        conn: &Connection,
        group_name: &str,
        channel: ChannelKind,
        phrase: &str,
        meaning: &str,
        origin: Option<&str>,
        conversation_id: Option<&str>,
    ) -> AppResult<GroupLoreDto> {
        let conversation_id = conversation_id.map(str::trim).filter(|id| !id.is_empty());
        Self::reject_private_lore_conn(conn, conversation_id, channel, group_name)?;
        let id = format!("lore-{}", Uuid::new_v4().simple());
        let now = now_iso();
        let clean_origin = origin.map(str::trim).filter(|s| !s.is_empty());

        conn.execute(
            "INSERT INTO group_lore (id, group_name, channel, phrase, meaning, origin, created_at, updated_at, conversation_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7, ?8)",
            params![id, group_name.trim(), channel.as_str(), phrase.trim(), meaning.trim(), clean_origin, now, conversation_id],
        )?;

        Ok(GroupLoreDto {
            id,
            group_name: group_name.trim().to_string(),
            channel,
            conversation_id: conversation_id.map(ToString::to_string),
            source_missing: Self::source_missing_conn(conn, conversation_id)?,
            phrase: phrase.trim().to_string(),
            meaning: meaning.trim().to_string(),
            origin: clean_origin.map(ToString::to_string),
            updated_at: format_display_time(&now),
        })
    }

    pub fn create_lore(
        &self,
        group_name: &str,
        channel: ChannelKind,
        phrase: &str,
        meaning: &str,
        origin: Option<&str>,
        conversation_id: Option<&str>,
    ) -> AppResult<GroupLoreDto> {
        self.with_conn(|conn| {
            Self::create_lore_conn(
                conn,
                group_name,
                channel,
                phrase,
                meaning,
                origin,
                conversation_id,
            )
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn update_lore_conn(
        conn: &Connection,
        id: &str,
        group_name: &str,
        channel: ChannelKind,
        phrase: &str,
        meaning: &str,
        origin: Option<&str>,
        conversation_id: Option<&str>,
    ) -> AppResult<GroupLoreDto> {
        let conversation_id = conversation_id.map(str::trim).filter(|id| !id.is_empty());
        Self::reject_private_lore_conn(conn, conversation_id, channel, group_name)?;
        let was_private: bool = conn.query_row(
            &format!(
                "SELECT EXISTS (SELECT 1 FROM group_lore l WHERE id = ?1 AND (private_source OR {}))",
                Self::PRIVATE_LORE_SOURCE,
            ),
            [id],
            |row| row.get(0),
        )?;
        if was_private {
            return Err(AppError::BadRequest("不能重新归属私聊群梗".into()));
        }
        let now = now_iso();
        let clean_origin = origin.map(str::trim).filter(|s| !s.is_empty());

        let changed = conn.execute(
            "UPDATE group_lore
             SET group_name = ?2, channel = ?3, phrase = ?4, meaning = ?5, origin = ?6, updated_at = ?7, conversation_id = ?8
             WHERE id = ?1",
            params![id, group_name.trim(), channel.as_str(), phrase.trim(), meaning.trim(), clean_origin, now, conversation_id],
        )?;
        if changed == 0 {
            return Err(AppError::NotFound("未找到该群梗".to_string()));
        }

        Ok(GroupLoreDto {
            id: id.to_string(),
            group_name: group_name.trim().to_string(),
            channel,
            conversation_id: conversation_id.map(ToString::to_string),
            source_missing: Self::source_missing_conn(conn, conversation_id)?,
            phrase: phrase.trim().to_string(),
            meaning: meaning.trim().to_string(),
            origin: clean_origin.map(ToString::to_string),
            updated_at: format_display_time(&now),
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_lore(
        &self,
        id: &str,
        group_name: &str,
        channel: ChannelKind,
        phrase: &str,
        meaning: &str,
        origin: Option<&str>,
        conversation_id: Option<&str>,
    ) -> AppResult<GroupLoreDto> {
        self.with_conn(|conn| {
            Self::update_lore_conn(
                conn,
                id,
                group_name,
                channel,
                phrase,
                meaning,
                origin,
                conversation_id,
            )
        })
    }

    pub fn delete_lore(&self, id: &str) -> AppResult<()> {
        self.with_conn(|conn| {
            let changed = conn.execute("DELETE FROM group_lore WHERE id = ?1", params![id])?;
            if changed == 0 {
                return Err(AppError::NotFound("未找到该群梗".to_string()));
            }
            Ok(())
        })
    }

    pub(crate) fn has_unique_memory_scope_title(
        &self,
        channel: ChannelKind,
        title_lower: &str,
        conversation_id: &str,
    ) -> AppResult<bool> {
        if title_lower.is_empty() {
            return Ok(false);
        }
        let ver = self.versions.conversations.load(Ordering::Acquire);
        if let Ok(guard) = self.cache.read()
            && guard.scope_titles.0 == ver
            && let Some(map) = &guard.scope_titles.1
        {
            return Ok(map
                .get(&(channel, title_lower.to_string()))
                .and_then(Option::as_deref)
                == Some(conversation_id));
        }

        let (loaded_ver, map) = self.with_conn(|conn| {
            let v = self.versions.conversations.load(Ordering::Acquire);
            let mut stmt =
                conn.prepare_cached("SELECT id, channel, title FROM conversations")?;
            let mut rows = stmt.query([])?;
            let mut map: HashMap<(ChannelKind, String), Option<String>> = HashMap::new();
            while let Some(row) = rows.next()? {
                let id: String = row.get(0)?;
                let ch = ChannelKind::from_db(&row.get::<_, String>(1)?);
                let title = row.get::<_, String>(2)?.trim().to_lowercase();
                if title.is_empty() {
                    continue;
                }
                let entry = map.entry((ch, title)).or_insert_with(|| Some(id.clone()));
                if entry.as_deref() != Some(id.as_str()) {
                    *entry = None;
                }
            }
            Ok((v, map))
        })?;
        let out = map
            .get(&(channel, title_lower.to_string()))
            .and_then(Option::as_deref)
            == Some(conversation_id);
        if let Ok(mut guard) = self.cache.write()
            && self.versions.conversations.load(Ordering::Acquire) == loaded_ver
        {
            guard.scope_titles = (loaded_ver, Some(map));
        }
        Ok(out)
    }

    pub(crate) fn upsert_lore_from_digest_conn(
        conn: &Connection,
        group_name: &str,
        channel: ChannelKind,
        phrase: &str,
        meaning: &str,
        origin: Option<&str>,
        conversation_id: &str,
    ) -> AppResult<(GroupLoreDto, DigestWrite)> {
        let current_title: String = conn
            .query_row(
                "SELECT title FROM conversations WHERE id = ?1 AND channel = ?2 AND is_group = 1",
                params![conversation_id, channel.as_str()],
                |row| row.get(0),
            )
            .optional()?
            .ok_or_else(|| AppError::BadRequest("群梗必须来自现有群聊".into()))?;
        let group_name = if current_title.trim().is_empty() {
            group_name
        } else {
            &current_title
        };
        let needle_phrase = memory_dedupe_key(phrase);
        let existing: Option<String> = {
            let mut stmt = conn.prepare(
                "SELECT id, phrase
                 FROM group_lore
                 WHERE conversation_id = ?1 AND NOT private_source
                 ORDER BY updated_at DESC",
            )?;
            let mut rows = stmt.query(params![conversation_id])?;
            let mut found = None;
            while let Some(row) = rows.next()? {
                #[cfg(test)]
                crate::db::bench::bump_rows();
                let candidate_phrase: String = row.get(1)?;
                if memory_dedupe_key(&candidate_phrase) == needle_phrase {
                    found = Some(row.get(0)?);
                    break;
                }
            }
            found
        };
        let origin = origin.map(str::trim).filter(|s| !s.is_empty());
        if let Some(id) = existing {
            let prev = Self::get_lore_conn(conn, &id)?
                .ok_or_else(|| AppError::NotFound("未找到该群梗".to_string()))?;
            let origin = origin.or(prev.origin.as_deref());
            if prev.channel == channel
                && prev.group_name == group_name.trim()
                && prev.meaning == meaning.trim()
                && prev.origin.as_deref() == origin
            {
                return Ok((prev, DigestWrite::Skipped));
            }
            let saved = Self::update_lore_conn(
                conn,
                &id,
                group_name,
                channel,
                phrase,
                meaning,
                origin,
                Some(conversation_id),
            )?;
            return Ok((saved, DigestWrite::Updated));
        }
        Self::create_lore_conn(
            conn,
            group_name,
            channel,
            phrase,
            meaning,
            origin,
            Some(conversation_id),
        )
        .map(|saved| (saved, DigestWrite::Created))
    }

    pub fn upsert_lore_from_digest(
        &self,
        group_name: &str,
        channel: ChannelKind,
        phrase: &str,
        meaning: &str,
        origin: Option<&str>,
        conversation_id: &str,
    ) -> AppResult<GroupLoreDto> {
        self.with_conn(|conn| {
            Self::upsert_lore_from_digest_conn(
                conn,
                group_name,
                channel,
                phrase,
                meaning,
                origin,
                conversation_id,
            )
            .map(|(lore, _)| lore)
        })
    }

    // ── Topic Episodes ───────────────────────────────────────────────────────

    pub(crate) fn refresh_stale_episodes_conn(
        conn: &Connection,
        now: DateTime<Utc>,
    ) -> AppResult<usize> {
        let cutoff = now - Duration::days(crate::types::EPISODE_STALE_AFTER_DAYS);
        Ok(conn.execute(
            "UPDATE episodes
             SET status = 'stale'
             WHERE status = 'open'
               AND datetime(updated_at) < datetime(?1)",
            params![cutoff.to_rfc3339()],
        )?)
    }

    pub(crate) fn list_episodes_conn(conn: &Connection) -> AppResult<Vec<EpisodeDto>> {
        Self::refresh_stale_episodes_conn(conn, Utc::now())?;
        let mut stmt = conn.prepare(
            "SELECT id, title, scope_label, channel, conversation_id,
                   CASE WHEN conversation_id IS NOT NULL AND NOT EXISTS (
                       SELECT 1 FROM conversations c WHERE c.id = episodes.conversation_id
                   ) THEN 1 ELSE 0 END,
                   status, summary, updated_at
             FROM episodes
             ORDER BY CASE status WHEN 'open' THEN 0 WHEN 'stale' THEN 1 ELSE 2 END,
                      updated_at DESC",
        )?;
        let rows = stmt.query_map([], Self::episode_from_row)?;
        let mut out = Vec::new();
        for item in rows {
            out.push(item?);
        }
        Ok(out)
    }

    pub fn list_episodes(&self) -> AppResult<Vec<EpisodeDto>> {
        self.with_conn(Self::list_episodes_conn)
    }

    /// Cached, pre-lowercased episodes snapshot with inverted token index for hot-path retrieval.
    /// Avoids executing a write `UPDATE` on read by computing stale status lazily in memory.
    pub(crate) fn episodes_index(&self) -> AppResult<Arc<EpisodesIndex>> {
        let ver = self.versions.episodes.load(Ordering::Acquire);
        if let Ok(guard) = self.cache.read()
            && guard.episodes.0 == ver
            && let Some(idx) = &guard.episodes.1
        {
            return Ok(Arc::clone(idx));
        }

        let (loaded_ver, idx) = self.with_conn(|conn| {
            let v = self.versions.episodes.load(Ordering::Acquire);
            let mut stmt = conn.prepare_cached(
                "SELECT id, title, scope_label, channel, conversation_id,
                        status, summary, updated_at
                 FROM episodes
                 ORDER BY CASE status WHEN 'open' THEN 0 WHEN 'stale' THEN 1 ELSE 2 END,
                          updated_at DESC",
            )?;
            let rows = stmt.query_map([], |row| {
                let title: String = row.get(1)?;
                let scope_label: String = row.get(2)?;
                let ch_str: String = row.get(3)?;
                let status_str: String = row.get(5)?;
                let summary: String = row.get(6)?;
                let updated: String = row.get(7)?;
                let updated_at_utc = DateTime::parse_from_rfc3339(&updated)
                    .ok()
                    .map(|dt| dt.with_timezone(&Utc));
                let scope_label_lower = scope_label.trim().to_lowercase();
                let search_text_lower = format!("{title} {summary}").to_lowercase();
                Ok(IndexedEpisode {
                    dto: EpisodeDto {
                        id: row.get(0)?,
                        title,
                        scope_label,
                        channel: ChannelKind::from_db(&ch_str),
                        conversation_id: row.get(4)?,
                        source_missing: false,
                        status: EpisodeStatus::from_db(&status_str),
                        summary,
                        updated_at: String::new(),
                    },
                    updated_at_utc,
                    scope_label_lower,
                    search_text_lower,
                })
            })?;
            let mut out = Vec::new();
            for item in rows {
                out.push(item?);
            }
            Ok((v, Arc::new(EpisodesIndex::build(out))))
        })?;

        if let Ok(mut guard) = self.cache.write()
            && self.versions.episodes.load(Ordering::Acquire) == loaded_ver
        {
            guard.episodes = (loaded_ver, Some(Arc::clone(&idx)));
        }
        Ok(idx)
    }

    /// One `episodes` row in the DTO shape both the list and the single-row read return.
    fn episode_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<EpisodeDto> {
        #[cfg(test)]
        crate::db::bench::bump_rows();
        let ch_str: String = row.get(3)?;
        let status_str: String = row.get(6)?;
        let updated: String = row.get(8)?;
        Ok(EpisodeDto {
            id: row.get(0)?,
            title: row.get(1)?,
            scope_label: row.get(2)?,
            channel: ChannelKind::from_db(&ch_str),
            conversation_id: row.get(4)?,
            source_missing: row.get::<_, i64>(5)? != 0,
            status: EpisodeStatus::from_db(&status_str),
            summary: row.get(7)?,
            updated_at: format_display_time(&updated),
        })
    }

    /// One episode by primary key: the edit path's source lookup reads that row instead of
    /// building every episode DTO in the table.
    pub(crate) fn get_episode_conn(conn: &Connection, id: &str) -> AppResult<Option<EpisodeDto>> {
        Self::refresh_stale_episodes_conn(conn, Utc::now())?;
        conn.query_row(
            "SELECT id, title, scope_label, channel, conversation_id,
                    CASE WHEN conversation_id IS NOT NULL AND NOT EXISTS (
                        SELECT 1 FROM conversations c WHERE c.id = episodes.conversation_id
                    ) THEN 1 ELSE 0 END,
                    status, summary, updated_at
             FROM episodes
             WHERE id = ?1",
            params![id],
            Self::episode_from_row,
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn get_episode(&self, id: &str) -> AppResult<Option<EpisodeDto>> {
        self.with_conn(|conn| Self::get_episode_conn(conn, id))
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn create_episode_conn(
        conn: &Connection,
        title: &str,
        scope_label: &str,
        channel: ChannelKind,
        status: EpisodeStatus,
        summary: &str,
        conversation_id: Option<&str>,
    ) -> AppResult<EpisodeDto> {
        let id = format!("ep-{}", Uuid::new_v4().simple());
        let now = now_iso();
        conn.execute(
            "INSERT INTO episodes (id, title, scope_label, channel, status, summary, created_at, updated_at, conversation_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7, ?8)",
            params![id, title.trim(), scope_label.trim(), channel.as_str(), status.as_str(), summary.trim(), now, conversation_id],
        )?;
        Ok(EpisodeDto {
            id,
            title: title.trim().to_string(),
            scope_label: scope_label.trim().to_string(),
            channel,
            conversation_id: conversation_id.map(ToString::to_string),
            source_missing: Self::source_missing_conn(conn, conversation_id)?,
            status,
            summary: summary.trim().to_string(),
            updated_at: format_display_time(&now),
        })
    }

    pub fn create_episode(
        &self,
        title: &str,
        scope_label: &str,
        channel: ChannelKind,
        status: EpisodeStatus,
        summary: &str,
        conversation_id: Option<&str>,
    ) -> AppResult<EpisodeDto> {
        self.with_conn(|conn| {
            Self::create_episode_conn(
                conn,
                title,
                scope_label,
                channel,
                status,
                summary,
                conversation_id,
            )
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn update_episode_conn(
        conn: &Connection,
        id: &str,
        title: &str,
        scope_label: &str,
        channel: ChannelKind,
        status: Option<EpisodeStatus>,
        summary: &str,
        conversation_id: Option<&str>,
    ) -> AppResult<EpisodeDto> {
        let now = now_iso();
        let existing_status: String = conn
            .query_row(
                "SELECT status FROM episodes WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .optional()?
            .ok_or_else(|| AppError::NotFound("未找到该话题线索".to_string()))?;
        let final_status = status.unwrap_or_else(|| EpisodeStatus::from_db(&existing_status));

        conn.execute(
            "UPDATE episodes
             SET title = ?2, scope_label = ?3, channel = ?4, status = ?5, summary = ?6, updated_at = ?7, conversation_id = ?8
             WHERE id = ?1",
            params![
                id,
                title.trim(),
                scope_label.trim(),
                channel.as_str(),
                final_status.as_str(),
                summary.trim(),
                now,
                conversation_id
            ],
        )?;

        Ok(EpisodeDto {
            id: id.to_string(),
            title: title.trim().to_string(),
            scope_label: scope_label.trim().to_string(),
            channel,
            conversation_id: conversation_id.map(ToString::to_string),
            source_missing: Self::source_missing_conn(conn, conversation_id)?,
            status: final_status,
            summary: summary.trim().to_string(),
            updated_at: format_display_time(&now),
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_episode(
        &self,
        id: &str,
        title: &str,
        scope_label: &str,
        channel: ChannelKind,
        status: Option<EpisodeStatus>,
        summary: &str,
        conversation_id: Option<&str>,
    ) -> AppResult<EpisodeDto> {
        self.with_conn(|conn| {
            Self::update_episode_conn(
                conn,
                id,
                title,
                scope_label,
                channel,
                status,
                summary,
                conversation_id,
            )
        })
    }

    pub fn delete_episode(&self, id: &str) -> AppResult<()> {
        self.with_conn(|conn| {
            let changed = conn.execute("DELETE FROM episodes WHERE id = ?1", params![id])?;
            if changed == 0 {
                return Err(AppError::NotFound("未找到该话题线索".to_string()));
            }
            Ok(())
        })
    }

    pub(crate) fn upsert_episode_from_digest_conn_with_reopen(
        conn: &Connection,
        title: &str,
        scope_label: &str,
        (channel, conversation_id): (ChannelKind, &str),
        status: EpisodeStatus,
        summary: &str,
        allow_reopen_resolved: bool,
    ) -> AppResult<EpisodeDto> {
        let needle = memory_dedupe_key(title);
        // Only this conversation's episodes can match, so the dedupe scan is scoped to it and
        // keeps the same open-first / newest-first order the whole-table list used to return.
        let existing_id: Option<(String, EpisodeStatus)> = {
            let mut stmt = conn.prepare(
                "SELECT id, title, status
                 FROM episodes
                 WHERE conversation_id = ?1
                 ORDER BY CASE status WHEN 'open' THEN 0 WHEN 'stale' THEN 1 ELSE 2 END,
                          updated_at DESC",
            )?;
            let mut rows = stmt.query(params![conversation_id])?;
            let mut found = None;
            while let Some(row) = rows.next()? {
                #[cfg(test)]
                crate::db::bench::bump_rows();
                let candidate_title: String = row.get(1)?;
                if memory_dedupe_key(&candidate_title) == needle {
                    let status: String = row.get(2)?;
                    found = Some((row.get(0)?, EpisodeStatus::from_db(&status)));
                    break;
                }
            }
            found
        };
        if let Some((existing_id, existing_status)) = existing_id {
            // A normal digest may refresh a stale topic, but it cannot reopen a topic that
            // was explicitly completed. The model must opt into a new plan via `reopen`.
            let final_status = if existing_status == EpisodeStatus::Resolved
                && status != EpisodeStatus::Resolved
                && !allow_reopen_resolved
            {
                EpisodeStatus::Resolved
            } else {
                status
            };
            return Self::update_episode_conn(
                conn,
                &existing_id,
                title,
                scope_label,
                channel,
                Some(final_status),
                summary,
                Some(conversation_id),
            );
        }
        Self::create_episode_conn(
            conn,
            title,
            scope_label,
            channel,
            status,
            summary,
            Some(conversation_id),
        )
    }

    pub fn upsert_episode_from_digest(
        &self,
        title: &str,
        scope_label: &str,
        channel: ChannelKind,
        status: EpisodeStatus,
        summary: &str,
        conversation_id: &str,
    ) -> AppResult<EpisodeDto> {
        self.with_conn(|conn| {
            Self::upsert_episode_from_digest_conn_with_reopen(
                conn,
                title,
                scope_label,
                (channel, conversation_id),
                status,
                summary,
                true,
            )
        })
    }
}
