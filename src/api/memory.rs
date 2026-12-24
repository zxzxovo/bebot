use axum::Json;
use axum::extract::{Path, State};

use crate::api::AppState;
use crate::auth::AuthSession;
use crate::error::{AppError, AppResult};
use crate::types::{
    CreatePersonMemoryRequest, EpisodeDto, EpisodeStatus, GroupLoreDto, LinkIdentityRequest,
    MergePeopleRequest, PersonDto, PersonMemoryDto, UpdatePersonMemoryRequest,
    UpsertEpisodeRequest, UpsertGroupLoreRequest, UpsertPersonRequest,
};

// ── People & Cross-Platform Identities ───────────────────────────────────────

pub async fn list_people(
    _auth: AuthSession,
    State(state): State<AppState>,
) -> AppResult<Json<Vec<PersonDto>>> {
    Ok(Json(state.db.list_people()?))
}

pub async fn create_person(
    _auth: AuthSession,
    State(state): State<AppState>,
    Json(req): Json<UpsertPersonRequest>,
) -> AppResult<Json<PersonDto>> {
    if req.name.trim().is_empty() {
        return Err(AppError::BadRequest("请填写人物称呼".to_string()));
    }
    let created = state.db.create_person(
        &req.name,
        req.nickname.as_deref(),
        &req.relationship,
        &req.summary,
        &req.traits,
    )?;
    Ok(Json(created))
}

pub async fn update_person(
    _auth: AuthSession,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<UpsertPersonRequest>,
) -> AppResult<Json<PersonDto>> {
    if req.name.trim().is_empty() {
        return Err(AppError::BadRequest("请填写人物称呼".to_string()));
    }
    let updated = state.db.update_person(
        &id,
        &req.name,
        req.nickname.as_deref(),
        &req.relationship,
        &req.summary,
        &req.traits,
    )?;
    Ok(Json(updated))
}

pub async fn delete_person(
    _auth: AuthSession,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> AppResult<Json<serde_json::Value>> {
    state.db.delete_person(&id)?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

pub async fn link_identity(
    _auth: AuthSession,
    State(state): State<AppState>,
    Path(person_id): Path<String>,
    Json(req): Json<LinkIdentityRequest>,
) -> AppResult<Json<PersonDto>> {
    let person = state
        .db
        .get_person(&person_id)?
        .ok_or_else(|| AppError::NotFound("未找到该人物档案".to_string()))?;
    let display = req
        .display_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&person.name);
    let updated = state
        .db
        .link_person_identity(&person_id, req.channel, &req.handle, display)?;
    Ok(Json(updated))
}

pub async fn list_person_memories(
    _auth: AuthSession,
    State(state): State<AppState>,
    Path(person_id): Path<String>,
) -> AppResult<Json<Vec<PersonMemoryDto>>> {
    if state.db.get_person(&person_id)?.is_none() {
        return Err(AppError::NotFound("未找到该人物档案".to_string()));
    }
    Ok(Json(state.db.list_person_memories(&person_id)?))
}

pub async fn create_person_memory(
    _auth: AuthSession,
    State(state): State<AppState>,
    Path(person_id): Path<String>,
    Json(req): Json<CreatePersonMemoryRequest>,
) -> AppResult<Json<PersonMemoryDto>> {
    let created = state.db.append_person_memory(
        &person_id,
        &req.event_date,
        &req.event_text,
        req.source_label.as_deref(),
        req.conversation_id.as_deref(),
    )?;
    Ok(Json(created))
}

pub async fn update_person_memory(
    _auth: AuthSession,
    State(state): State<AppState>,
    Path((person_id, memory_id)): Path<(String, String)>,
    Json(req): Json<UpdatePersonMemoryRequest>,
) -> AppResult<Json<PersonMemoryDto>> {
    let updated = state.db.update_person_memory(
        &person_id,
        &memory_id,
        &req.event_date,
        &req.event_text,
    )?;
    Ok(Json(updated))
}

pub async fn delete_person_memory(
    _auth: AuthSession,
    State(state): State<AppState>,
    Path((person_id, memory_id)): Path<(String, String)>,
) -> AppResult<Json<serde_json::Value>> {
    state.db.delete_person_memory(&person_id, &memory_id)?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

pub async fn merge_people(
    _auth: AuthSession,
    State(state): State<AppState>,
    Path(target_id): Path<String>,
    Json(req): Json<MergePeopleRequest>,
) -> AppResult<Json<PersonDto>> {
    let merged = state
        .db
        .merge_people(&target_id, req.source_person_id.trim())?;
    Ok(Json(merged))
}

pub async fn unlink_identity(
    _auth: AuthSession,
    State(state): State<AppState>,
    Path((person_id, identity_id)): Path<(String, String)>,
) -> AppResult<Json<PersonDto>> {
    let updated = state.db.unlink_person_identity(&person_id, &identity_id)?;
    Ok(Json(updated))
}

fn validate_memory_conversation(
    db: &crate::db::Db,
    conversation_id: Option<&str>,
    channel: crate::types::ChannelKind,
    require_group: bool,
    existing_source: Option<&str>,
) -> AppResult<()> {
    let Some(id) = conversation_id.map(str::trim).filter(|id| !id.is_empty()) else {
        return Ok(());
    };
    let Some(conversation) = db.get_conversation(id)? else {
        if existing_source == Some(id) {
            return Ok(());
        }
        return Err(AppError::BadRequest("来源会话不存在".to_string()));
    };
    if conversation.channel != channel || (require_group && !conversation.is_group) {
        return Err(AppError::BadRequest(
            "来源会话与渠道或记忆类型不匹配".to_string(),
        ));
    }
    Ok(())
}

pub async fn list_lore(
    _auth: AuthSession,
    State(state): State<AppState>,
) -> AppResult<Json<Vec<GroupLoreDto>>> {
    Ok(Json(state.db.list_lore()?))
}

pub async fn create_lore(
    _auth: AuthSession,
    State(state): State<AppState>,
    Json(req): Json<UpsertGroupLoreRequest>,
) -> AppResult<Json<GroupLoreDto>> {
    if req.phrase.trim().is_empty() || req.meaning.trim().is_empty() {
        return Err(AppError::BadRequest("请填写梗词与含义说明".to_string()));
    }
    let group_name = if req.group_name.trim().is_empty() {
        "未分组群聊"
    } else {
        req.group_name.trim()
    };
    validate_memory_conversation(
        &state.db,
        req.conversation_id.as_deref(),
        req.channel,
        true,
        None,
    )?;
    let created = state.db.create_lore(
        group_name,
        req.channel,
        &req.phrase,
        &req.meaning,
        req.origin.as_deref(),
        req.conversation_id.as_deref(),
    )?;
    Ok(Json(created))
}

pub async fn update_lore(
    _auth: AuthSession,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<UpsertGroupLoreRequest>,
) -> AppResult<Json<GroupLoreDto>> {
    if req.phrase.trim().is_empty() || req.meaning.trim().is_empty() {
        return Err(AppError::BadRequest("请填写梗词与含义说明".to_string()));
    }
    let group_name = if req.group_name.trim().is_empty() {
        "未分组群聊"
    } else {
        req.group_name.trim()
    };
    let existing_source = state
        .db
        .get_lore(&id)?
        .and_then(|item| item.conversation_id);
    validate_memory_conversation(
        &state.db,
        req.conversation_id.as_deref(),
        req.channel,
        true,
        existing_source.as_deref(),
    )?;
    let updated = state.db.update_lore(
        &id,
        group_name,
        req.channel,
        &req.phrase,
        &req.meaning,
        req.origin.as_deref(),
        req.conversation_id.as_deref(),
    )?;
    Ok(Json(updated))
}

pub async fn delete_lore(
    _auth: AuthSession,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> AppResult<Json<serde_json::Value>> {
    state.db.delete_lore(&id)?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

// ── Topic Episodes ───────────────────────────────────────────────────────────

fn episode_source(
    db: &crate::db::Db,
    req: &UpsertEpisodeRequest,
    existing_source: Option<&str>,
) -> AppResult<(Option<String>, crate::types::ChannelKind)> {
    let conversation_id = req.conversation_id.as_deref().map(str::trim).filter(|id| !id.is_empty());
    if let Some(person_id) = req.person_id.as_deref() {
        if conversation_id.is_some() {
            return Err(AppError::BadRequest("不能同时选择来源会话和人物".into()));
        }
        let (id, channel) = db.unique_private_conversation_for_person(person_id.trim())?;
        return Ok((Some(id), channel));
    }
    validate_memory_conversation(db, conversation_id, req.channel, false, existing_source)?;
    Ok((conversation_id.map(str::to_owned), req.channel))
}

pub async fn list_episodes(
    _auth: AuthSession,
    State(state): State<AppState>,
) -> AppResult<Json<Vec<EpisodeDto>>> {
    Ok(Json(state.db.list_episodes()?))
}

pub async fn create_episode(
    _auth: AuthSession,
    State(state): State<AppState>,
    Json(req): Json<UpsertEpisodeRequest>,
) -> AppResult<Json<EpisodeDto>> {
    if req.title.trim().is_empty() {
        return Err(AppError::BadRequest("请填写话题标题".to_string()));
    }
    let scope = if req.scope_label.trim().is_empty() {
        "私聊"
    } else {
        req.scope_label.trim()
    };
    let (source, channel) = episode_source(&state.db, &req, None)?;
    let created = state.db.create_episode(
        &req.title,
        scope,
        channel,
        req.status.unwrap_or(EpisodeStatus::Open),
        &req.summary,
        source.as_deref(),
    )?;
    Ok(Json(created))
}

pub async fn update_episode(
    _auth: AuthSession,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<UpsertEpisodeRequest>,
) -> AppResult<Json<EpisodeDto>> {
    if req.title.trim().is_empty() {
        return Err(AppError::BadRequest("请填写话题标题".to_string()));
    }
    let scope = if req.scope_label.trim().is_empty() {
        "私聊"
    } else {
        req.scope_label.trim()
    };
    let existing_source = state
        .db
        .get_episode(&id)?
        .and_then(|item| item.conversation_id);
    let (source, channel) = episode_source(&state.db, &req, existing_source.as_deref())?;
    let updated = state.db.update_episode(
        &id,
        &req.title,
        scope,
        channel,
        req.status,
        &req.summary,
        source.as_deref(),
    )?;
    Ok(Json(updated))
}

pub async fn delete_episode(
    _auth: AuthSession,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> AppResult<Json<serde_json::Value>> {
    state.db.delete_episode(&id)?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    use crate::channels::ChannelManager;
    use crate::core::Brain;
    use crate::core::media::MediaStore;
    use crate::db::Db;

    fn memory_state() -> AppState {
        let db = Db::open_in_memory().unwrap();
        let llm = std::sync::Arc::new(crate::llm::HttpLlmGateway::new(db.clone()));
        let media = MediaStore::new(std::env::temp_dir().join(format!(
            "bebot-api-memory-{}",
            uuid::Uuid::new_v4().simple()
        )));
        let brain = Brain::new(
            db.clone(),
            llm.clone(),
            crate::core::tool::ToolRegistry::new(),
            media,
        );
        AppState {
            db: db.clone(),
            db_path: PathBuf::new(),
            channels: ChannelManager::new(db, brain.clone()),
            brain,
            media_dir: PathBuf::new(),
            log_store: crate::log_store::LogStore::new(),
            http_client: llm.http_client().clone(),
        }
    }

    #[tokio::test]
    async fn manual_person_episode_uses_the_unique_verified_dm_not_its_title() {
        use crate::core::memory::{MemoryScope, retrieve_hot_context};
        use crate::types::ChannelKind;

        let state = memory_state();
        let db = &state.db;
        let ch = ChannelKind::Telegram;
        let person = db.create_person("Sam", None, "Friend", "", &[]).unwrap();
        let namesake = db.create_person("Sam", None, "Friend", "", &[]).unwrap();
        db.link_person_identity(&person.id, ch, "101", "Sam").unwrap();
        db.link_person_identity(&namesake.id, ch, "@sam", "Sam").unwrap();
        let dm = |id, title| db.upsert_external_conversation(ch, id, title, false, "Sam").unwrap();
        let own = dm("101", "Actual private title");
        let other = dm("102", "Sam");
        let unrelated = dm("103", "Other private title");
        let request = |person_id: Option<String>, conversation_id| UpsertEpisodeRequest {
            title: "Follow up on the appointment".into(),
            scope_label: "Sam".into(),
            channel: ch,
            conversation_id,
            person_id,
            status: None,
            summary: "Appointment confirmation".into(),
        };
        let Json(manual) = create_episode(AuthSession, State(state.clone()), Json(request(None, None)))
            .await.unwrap();
        assert_eq!(manual.conversation_id, None);
        assert!(matches!(
            create_episode(AuthSession, State(state.clone()), Json(request(Some(namesake.id), None))).await,
            Err(AppError::BadRequest(_))
        ));
        assert!(matches!(
            create_episode(AuthSession, State(state.clone()), Json(request(Some(person.id.clone()), Some(other.id.clone())))).await,
            Err(AppError::BadRequest(_))
        ));
        let Json(bound) = update_episode(
            AuthSession, State(state.clone()), Path(manual.id), Json(request(Some(person.id.clone()), None)),
        ).await.unwrap();
        assert_eq!(bound.conversation_id.as_deref(), Some(own.id.as_str()));
        let Json(created) = create_episode(
            AuthSession, State(state.clone()), Json(request(Some(person.id.clone()), None)),
        ).await.unwrap();
        assert_eq!(created.conversation_id, bound.conversation_id);
        let renamed = dm("101", "Renamed to a different title");
        assert_eq!(renamed.id, own.id);
        for (chat, expected) in [(own, true), (renamed, true), (other, false), (unrelated, false)] {
            let scope = MemoryScope::new(db, &chat, false).unwrap();
            let recalled = retrieve_hot_context(db, &chat, "Sam", None, "Appointment confirmation", &scope).unwrap();
            assert_eq!(recalled.refs.iter().any(|r| r.title == bound.title), expected, "{}", chat.title);
        }
        db.upsert_external_conversation_for_account(ch, Some("another-bot"), "101", "Second DM", false, "Sam")
            .unwrap();
        assert!(matches!(
            create_episode(AuthSession, State(state), Json(request(Some(person.id), None))).await,
            Err(AppError::BadRequest(_))
        ));
    }

    #[tokio::test]
    async fn lore_routes_reject_private_sources_and_keep_group_writes() {
        use crate::types::ChannelKind;

        let state = memory_state();
        let db = &state.db;
        let ch = ChannelKind::Qq;
        let private = db.upsert_external_conversation(ch, "private:101", "Private room", false, "Peer").unwrap();
        let group = db.upsert_external_conversation(ch, "group:101", "Group room", true, "Peer").unwrap();
        let request = |group_name: &str, conversation_id| UpsertGroupLoreRequest {
            group_name: group_name.into(),
            channel: ch,
            phrase: "test phrase".into(),
            meaning: "group detail".into(),
            origin: None,
            conversation_id,
        };
        for req in [
            request("Unrelated name", Some(format!(" {} ", private.id))),
            request(" private ROOM ", None),
        ] {
            assert!(matches!(create_lore(AuthSession, State(state.clone()), Json(req)).await, Err(AppError::BadRequest(_))));
        }
        let Json(lore) = create_lore(
            AuthSession, State(state.clone()), Json(request("Group room", Some(group.id.clone()))),
        ).await.unwrap();
        assert!(matches!(update_lore(
            AuthSession, State(state.clone()), Path(lore.id.clone()), Json(request("Private room", Some(private.id.clone()))),
        ).await, Err(AppError::BadRequest(_))));
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO group_lore (id, group_name, channel, phrase, meaning, conversation_id, created_at, updated_at)
                 VALUES ('old-private', 'Former title', 'qq', 'old phrase', 'private detail', ?1, '2026-01-01', '2026-01-01')",
                [&private.id],
            )?;
            Ok(())
        }).unwrap();
        for source in [None, Some(group.id.clone())] {
            assert!(matches!(update_lore(
                AuthSession, State(state.clone()), Path("old-private".into()), Json(request("Group room", source)),
            ).await, Err(AppError::BadRequest(_))));
        }
        let Json(updated) = update_lore(
            AuthSession, State(state.clone()), Path(lore.id), Json(request("Display label", Some(group.id))),
        ).await.unwrap();
        assert_eq!(updated.group_name, "Display label");
        let Json(listed) = list_lore(AuthSession, State(state)).await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, updated.id);
    }

    #[tokio::test]
    async fn person_memory_routes_only_touch_the_owning_person() {
        let state = memory_state();
        let owner = state
            .db
            .create_person("记忆主人", None, "常驻群友", "", &[])
            .unwrap();
        let other = state
            .db
            .create_person("另一个人", None, "常驻群友", "", &[])
            .unwrap();
        let entry = state
            .db
            .append_person_memory(&owner.id, "2026-03-01", "一起熬夜", None, None)
            .unwrap();

        // Another person's route cannot rewrite or remove this entry.
        let err = update_person_memory(
            AuthSession,
            State(state.clone()),
            Path((other.id.clone(), entry.id.clone())),
            Json(UpdatePersonMemoryRequest {
                event_date: "2026-03-02".to_string(),
                event_text: "被改掉".to_string(),
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, AppError::NotFound(_)));
        let err = delete_person_memory(
            AuthSession,
            State(state.clone()),
            Path((other.id.clone(), entry.id.clone())),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, AppError::NotFound(_)));

        let Json(updated) = update_person_memory(
            AuthSession,
            State(state.clone()),
            Path((owner.id.clone(), entry.id.clone())),
            Json(UpdatePersonMemoryRequest {
                event_date: "2026-02-02".to_string(),
                event_text: "改成早睡".to_string(),
            }),
        )
        .await
        .unwrap();
        assert_eq!(updated.id, entry.id);
        assert_eq!(updated.person_id, owner.id);
        assert_eq!(updated.event_date, "2026-02-02");
        assert_eq!(updated.event_text, "改成早睡");

        let Json(listed) = list_person_memories(AuthSession, State(state.clone()), Path(owner.id.clone()))
            .await
            .unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].event_text, "改成早睡");

        let Json(deleted) = delete_person_memory(
            AuthSession,
            State(state.clone()),
            Path((owner.id.clone(), entry.id.clone())),
        )
        .await
        .unwrap();
        assert_eq!(deleted["ok"], true);
        let Json(listed) =
            list_person_memories(AuthSession, State(state.clone()), Path(owner.id.clone()))
                .await
                .unwrap();
        assert!(listed.is_empty());
    }
}
