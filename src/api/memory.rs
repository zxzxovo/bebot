use axum::Json;
use axum::extract::{Path, State};

use crate::api::{AppState, ok_true};
use crate::auth::AuthSession;
use crate::error::{AppError, AppResult};
use crate::types::{
    CreatePersonMemoryRequest, EpisodeDto, EpisodeStatus, GroupLoreDto, LinkIdentityRequest,
    MergePeopleRequest, PersonDto, PersonMemoryDto, UpdatePersonMemoryRequest,
    UpsertEpisodeRequest, UpsertGroupLoreRequest, UpsertPersonRequest,
};

fn require_person_name(req: &UpsertPersonRequest) -> AppResult<()> {
    if req.name.trim().is_empty() { return Err(AppError::BadRequest("请填写人物称呼".to_string())); }
    Ok(())
}

pub async fn list_people(_a: AuthSession, State(s): State<AppState>) -> AppResult<Json<Vec<PersonDto>>> {
    Ok(Json(s.db.list_people()?))
}
pub async fn create_person(_a: AuthSession, State(s): State<AppState>, Json(req): Json<UpsertPersonRequest>) -> AppResult<Json<PersonDto>> {
    require_person_name(&req)?;
    Ok(Json(s.db.create_person(&req.name, req.nickname.as_deref(), &req.relationship, &req.summary, &req.traits)?))
}
pub async fn update_person(_a: AuthSession, State(s): State<AppState>, Path(id): Path<String>, Json(req): Json<UpsertPersonRequest>) -> AppResult<Json<PersonDto>> {
    require_person_name(&req)?;
    Ok(Json(s.db.update_person(&id, &req.name, req.nickname.as_deref(), &req.relationship, &req.summary, &req.traits)?))
}
pub async fn delete_person(_a: AuthSession, State(s): State<AppState>, Path(id): Path<String>) -> AppResult<Json<serde_json::Value>> {
    s.db.delete_person(&id)?;
    ok_true()
}
pub async fn link_identity(_a: AuthSession, State(s): State<AppState>, Path(pid): Path<String>, Json(req): Json<LinkIdentityRequest>) -> AppResult<Json<PersonDto>> {
    let person = s.db.get_person(&pid)?.ok_or_else(|| AppError::NotFound("未找到该人物档案".to_string()))?;
    let display = req.display_name.as_deref().map(str::trim).filter(|v| !v.is_empty()).unwrap_or(&person.name);
    Ok(Json(s.db.link_person_identity(&pid, req.channel, &req.handle, display)?))
}
pub async fn list_person_memories(_a: AuthSession, State(s): State<AppState>, Path(pid): Path<String>) -> AppResult<Json<Vec<PersonMemoryDto>>> {
    if s.db.get_person(&pid)?.is_none() { return Err(AppError::NotFound("未找到该人物档案".to_string())); }
    Ok(Json(s.db.list_person_memories(&pid)?))
}
pub async fn create_person_memory(_a: AuthSession, State(s): State<AppState>, Path(pid): Path<String>, Json(req): Json<CreatePersonMemoryRequest>) -> AppResult<Json<PersonMemoryDto>> {
    Ok(Json(s.db.append_person_memory(&pid, &req.event_date, &req.event_text, req.source_label.as_deref(), req.conversation_id.as_deref())?))
}
pub async fn update_person_memory(_a: AuthSession, State(s): State<AppState>, Path((pid, mid)): Path<(String, String)>, Json(req): Json<UpdatePersonMemoryRequest>) -> AppResult<Json<PersonMemoryDto>> {
    Ok(Json(s.db.update_person_memory(&pid, &mid, &req.event_date, &req.event_text)?))
}
pub async fn delete_person_memory(_a: AuthSession, State(s): State<AppState>, Path((pid, mid)): Path<(String, String)>) -> AppResult<Json<serde_json::Value>> {
    s.db.delete_person_memory(&pid, &mid)?;
    ok_true()
}
pub async fn merge_people(_a: AuthSession, State(s): State<AppState>, Path(target_id): Path<String>, Json(req): Json<MergePeopleRequest>) -> AppResult<Json<PersonDto>> {
    Ok(Json(s.db.merge_people(&target_id, req.source_person_id.trim())?))
}
pub async fn unlink_identity(_a: AuthSession, State(s): State<AppState>, Path((pid, iid)): Path<(String, String)>) -> AppResult<Json<PersonDto>> {
    Ok(Json(s.db.unlink_person_identity(&pid, &iid)?))
}

fn validate_memory_conversation(
    db: &crate::db::Db,
    conversation_id: Option<&str>,
    channel: crate::types::ChannelKind,
    require_group: bool,
    existing_source: Option<&str>,
) -> AppResult<()> {
    let Some(id) = conversation_id.map(str::trim).filter(|id| !id.is_empty()) else { return Ok(()); };
    let Some(conv) = db.get_conversation(id)? else {
        return if existing_source == Some(id) { Ok(()) } else { Err(AppError::BadRequest("来源会话不存在".to_string())) };
    };
    if conv.channel != channel || (require_group && !conv.is_group) {
        return Err(AppError::BadRequest("来源会话与渠道或记忆类型不匹配".to_string()));
    }
    Ok(())
}

fn validate_lore<'a>(req: &'a UpsertGroupLoreRequest) -> AppResult<&'a str> {
    if req.phrase.trim().is_empty() || req.meaning.trim().is_empty() {
        return Err(AppError::BadRequest("请填写梗词与含义说明".to_string()));
    }
    Ok(if req.group_name.trim().is_empty() { "未分组群聊" } else { req.group_name.trim() })
}

pub async fn list_lore(_a: AuthSession, State(s): State<AppState>) -> AppResult<Json<Vec<GroupLoreDto>>> {
    Ok(Json(s.db.list_lore()?))
}
pub async fn create_lore(_a: AuthSession, State(s): State<AppState>, Json(req): Json<UpsertGroupLoreRequest>) -> AppResult<Json<GroupLoreDto>> {
    let group_name = validate_lore(&req)?;
    validate_memory_conversation(&s.db, req.conversation_id.as_deref(), req.channel, true, None)?;
    Ok(Json(s.db.create_lore(group_name, req.channel, &req.phrase, &req.meaning, req.origin.as_deref(), req.conversation_id.as_deref())?))
}
pub async fn update_lore(_a: AuthSession, State(s): State<AppState>, Path(id): Path<String>, Json(req): Json<UpsertGroupLoreRequest>) -> AppResult<Json<GroupLoreDto>> {
    let group_name = validate_lore(&req)?;
    let existing = s.db.get_lore(&id)?.and_then(|item| item.conversation_id);
    validate_memory_conversation(&s.db, req.conversation_id.as_deref(), req.channel, true, existing.as_deref())?;
    Ok(Json(s.db.update_lore(&id, group_name, req.channel, &req.phrase, &req.meaning, req.origin.as_deref(), req.conversation_id.as_deref())?))
}
pub async fn delete_lore(_a: AuthSession, State(s): State<AppState>, Path(id): Path<String>) -> AppResult<Json<serde_json::Value>> {
    s.db.delete_lore(&id)?;
    ok_true()
}

fn episode_source(db: &crate::db::Db, req: &UpsertEpisodeRequest, existing: Option<&str>) -> AppResult<(Option<String>, crate::types::ChannelKind)> {
    if req.title.trim().is_empty() { return Err(AppError::BadRequest("请填写话题标题".to_string())); }
    let cid = req.conversation_id.as_deref().map(str::trim).filter(|id| !id.is_empty());
    if let Some(pid) = req.person_id.as_deref() {
        if cid.is_some() { return Err(AppError::BadRequest("不能同时选择来源会话和人物".into())); }
        let (id, ch) = db.unique_private_conversation_for_person(pid.trim())?;
        return Ok((Some(id), ch));
    }
    validate_memory_conversation(db, cid, req.channel, false, existing)?;
    Ok((cid.map(str::to_owned), req.channel))
}

pub async fn list_episodes(_a: AuthSession, State(s): State<AppState>) -> AppResult<Json<Vec<EpisodeDto>>> {
    Ok(Json(s.db.list_episodes()?))
}
pub async fn create_episode(_a: AuthSession, State(s): State<AppState>, Json(req): Json<UpsertEpisodeRequest>) -> AppResult<Json<EpisodeDto>> {
    let (source, ch) = episode_source(&s.db, &req, None)?;
    let scope = if req.scope_label.trim().is_empty() { "私聊" } else { req.scope_label.trim() };
    Ok(Json(s.db.create_episode(&req.title, scope, ch, req.status.unwrap_or(EpisodeStatus::Open), &req.summary, source.as_deref())?))
}
pub async fn update_episode(_a: AuthSession, State(s): State<AppState>, Path(id): Path<String>, Json(req): Json<UpsertEpisodeRequest>) -> AppResult<Json<EpisodeDto>> {
    let existing = s.db.get_episode(&id)?.and_then(|item| item.conversation_id);
    let (source, ch) = episode_source(&s.db, &req, existing.as_deref())?;
    let scope = if req.scope_label.trim().is_empty() { "私聊" } else { req.scope_label.trim() };
    Ok(Json(s.db.update_episode(&id, &req.title, scope, ch, req.status, &req.summary, source.as_deref())?))
}
pub async fn delete_episode(_a: AuthSession, State(s): State<AppState>, Path(id): Path<String>) -> AppResult<Json<serde_json::Value>> {
    s.db.delete_episode(&id)?;
    ok_true()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;
    use std::path::PathBuf;

    fn memory_state() -> AppState {
        let media = std::env::temp_dir().join(format!("bebot-api-memory-{}", uuid::Uuid::new_v4().simple()));
        crate::api::test_state(Db::open_in_memory().unwrap(), PathBuf::new(), media, false, false)
    }

    #[tokio::test]
    async fn manual_person_episode_uses_the_unique_verified_dm_not_its_title() {
        use crate::core::memory::{MemoryScope, retrieve_hot_context};
        use crate::types::ChannelKind;

        let state = memory_state();
        let (db, ch) = (&state.db, ChannelKind::Telegram);
        let person = db.create_person("Sam", None, "Friend", "", &[]).unwrap();
        let namesake = db.create_person("Sam", None, "Friend", "", &[]).unwrap();
        db.link_person_identity(&person.id, ch, "101", "Sam").unwrap();
        db.link_person_identity(&namesake.id, ch, "@sam", "Sam").unwrap();
        let dm = |id, title| db.upsert_external_conversation(ch, id, title, false, "Sam").unwrap();
        let (own, other, unrelated) = (dm("101", "Actual private title"), dm("102", "Sam"), dm("103", "Other private title"));
        let req = |person_id: Option<String>, conversation_id| UpsertEpisodeRequest {
            title: "Follow up on the appointment".into(), scope_label: "Sam".into(), channel: ch,
            conversation_id, person_id, status: None, summary: "Appointment confirmation".into(),
        };
        let Json(manual) = create_episode(AuthSession, State(state.clone()), Json(req(None, None))).await.unwrap();
        assert_eq!(manual.conversation_id, None);
        assert!(matches!(create_episode(AuthSession, State(state.clone()), Json(req(Some(namesake.id), None))).await, Err(AppError::BadRequest(_))));
        assert!(matches!(create_episode(AuthSession, State(state.clone()), Json(req(Some(person.id.clone()), Some(other.id.clone())))).await, Err(AppError::BadRequest(_))));
        let Json(bound) = update_episode(AuthSession, State(state.clone()), Path(manual.id), Json(req(Some(person.id.clone()), None))).await.unwrap();
        assert_eq!(bound.conversation_id.as_deref(), Some(own.id.as_str()));
        let Json(created) = create_episode(AuthSession, State(state.clone()), Json(req(Some(person.id.clone()), None))).await.unwrap();
        assert_eq!(created.conversation_id, bound.conversation_id);
        let renamed = dm("101", "Renamed to a different title");
        assert_eq!(renamed.id, own.id);
        for (chat, expected) in [(own, true), (renamed, true), (other, false), (unrelated, false)] {
            let scope = MemoryScope::new(db, &chat, false).unwrap();
            let recalled = retrieve_hot_context(db, &chat, "Sam", None, "Appointment confirmation", &scope).unwrap();
            assert_eq!(recalled.refs.iter().any(|r| r.title == bound.title), expected, "{}", chat.title);
        }
        db.upsert_external_conversation_for_account(ch, Some("another-bot"), "101", "Second DM", false, "Sam").unwrap();
        assert!(matches!(create_episode(AuthSession, State(state), Json(req(Some(person.id), None))).await, Err(AppError::BadRequest(_))));
    }

    #[tokio::test]
    async fn lore_routes_reject_private_sources_and_keep_group_writes() {
        use crate::types::ChannelKind;

        let state = memory_state();
        let (db, ch) = (&state.db, ChannelKind::Qq);
        let private = db.upsert_external_conversation(ch, "private:101", "Private room", false, "Peer").unwrap();
        let group = db.upsert_external_conversation(ch, "group:101", "Group room", true, "Peer").unwrap();
        let req = |group_name: &str, conversation_id| UpsertGroupLoreRequest {
            group_name: group_name.into(), channel: ch, phrase: "test phrase".into(),
            meaning: "group detail".into(), origin: None, conversation_id,
        };
        for r in [req("Unrelated name", Some(format!(" {} ", private.id))), req(" private ROOM ", None)] {
            assert!(matches!(create_lore(AuthSession, State(state.clone()), Json(r)).await, Err(AppError::BadRequest(_))));
        }
        let Json(lore) = create_lore(AuthSession, State(state.clone()), Json(req("Group room", Some(group.id.clone())))).await.unwrap();
        assert!(matches!(update_lore(AuthSession, State(state.clone()), Path(lore.id.clone()), Json(req("Private room", Some(private.id.clone())))).await, Err(AppError::BadRequest(_))));
        db.with_conn(|c| {
            c.execute("INSERT INTO group_lore (id, group_name, channel, phrase, meaning, conversation_id, created_at, updated_at) VALUES ('old-private', 'Former title', 'qq', 'old phrase', 'private detail', ?1, '2026-01-01', '2026-01-01')", [&private.id])?;
            Ok(())
        }).unwrap();
        for source in [None, Some(group.id.clone())] {
            assert!(matches!(update_lore(AuthSession, State(state.clone()), Path("old-private".into()), Json(req("Group room", source))).await, Err(AppError::BadRequest(_))));
        }
        let Json(updated) = update_lore(AuthSession, State(state.clone()), Path(lore.id), Json(req("Display label", Some(group.id)))).await.unwrap();
        assert_eq!(updated.group_name, "Display label");
        let Json(listed) = list_lore(AuthSession, State(state)).await.unwrap();
        assert_eq!((listed.len(), listed[0].id.as_str()), (1, updated.id.as_str()));
    }

    #[tokio::test]
    async fn person_memory_routes_only_touch_the_owning_person() {
        let state = memory_state();
        let owner = state.db.create_person("记忆主人", None, "常驻群友", "", &[]).unwrap();
        let other = state.db.create_person("另一个人", None, "常驻群友", "", &[]).unwrap();
        let entry = state.db.append_person_memory(&owner.id, "2026-03-01", "一起熬夜", None, None).unwrap();

        assert!(matches!(update_person_memory(AuthSession, State(state.clone()), Path((other.id.clone(), entry.id.clone())), Json(UpdatePersonMemoryRequest { event_date: "2026-03-02".into(), event_text: "被改掉".into() })).await, Err(AppError::NotFound(_))));
        assert!(matches!(delete_person_memory(AuthSession, State(state.clone()), Path((other.id.clone(), entry.id.clone()))).await, Err(AppError::NotFound(_))));

        let Json(updated) = update_person_memory(AuthSession, State(state.clone()), Path((owner.id.clone(), entry.id.clone())), Json(UpdatePersonMemoryRequest { event_date: "2026-02-02".into(), event_text: "改成早睡".into() })).await.unwrap();
        assert_eq!((updated.id, updated.person_id, updated.event_date, updated.event_text), (entry.id.clone(), owner.id.clone(), "2026-02-02".into(), "改成早睡".into()));
        let Json(listed) = list_person_memories(AuthSession, State(state.clone()), Path(owner.id.clone())).await.unwrap();
        assert_eq!((listed.len(), listed[0].event_text.as_str()), (1, "改成早睡"));
        let Json(deleted) = delete_person_memory(AuthSession, State(state.clone()), Path((owner.id.clone(), entry.id))).await.unwrap();
        assert_eq!(deleted["ok"], true);
        assert!(list_person_memories(AuthSession, State(state), Path(owner.id)).await.unwrap().0.is_empty());
    }
}
