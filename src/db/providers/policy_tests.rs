use super::*;
use crate::types::UpdateModelRoleRequest;
use serde_json::json;

fn provider(db: &Db, ids: &[&str]) -> ProviderRecord {
    let models: Vec<_> = ids
        .iter()
        .map(|id| {
            let mut cfg = ModelConfigDto::conservative_gpt56_sol(id, "manual");
            match *id {
                "disabled" => cfg.enabled = false,
                "text" => cfg.input_modalities = vec![InputModality::Text],
                "audio" => cfg.output_modalities = vec![OutputModality::Audio],
                _ => {}
            }
            cfg
        })
        .collect();
    db.create_provider(
        "Test",
        ProviderProtocol::OpenaiCompletions,
        "https://example.com/v1",
        "fixture",
        &models,
    )
    .unwrap()
}

fn target(pid: &str, model: &str) -> ModelTargetDto {
    ModelTargetDto {
        provider_id: pid.into(),
        model: model.into(),
    }
}

#[test]
fn old_request_keeps_policy_and_partial_json_uses_defaults() {
    let db = Db::open_in_memory().unwrap();
    let pid = provider(&db, &["a", "b", "c"]).id;
    let role = ModelRole::Chat;
    let policy: ModelRolePolicyDto = serde_json::from_value(json!({
        "totalTimeoutSecs": 1,
        "fallbacks": [{"providerId": pid, "model": "b"}]
    }))
    .unwrap();
    assert_eq!(
        serde_json::to_value(&policy).unwrap(),
        json!({
            "retryCount": 0, "attemptTimeoutSecs": 120, "totalTimeoutSecs": 1,
            "retryDelayMs": 1000, "fallbacks": [{"providerId": pid, "model": "b"}],
            "visionModel": null
        })
    );
    let roles = db
        .update_model_role_with_policy(role, Some(&pid), Some("a"), Some(&policy))
        .unwrap();
    assert_eq!(roles[0].policy, policy);
    assert_eq!(roles[1].policy, ModelRolePolicyDto::default());
    let req: UpdateModelRoleRequest = serde_json::from_value(json!({
        "role": "chat", "providerId": pid, "model": "c"
    }))
    .unwrap();
    assert!(req.policy.is_none());
    db.update_model_role_with_policy(
        req.role,
        req.provider_id.as_deref(),
        req.model.as_deref(),
        req.policy.as_ref(),
    )
    .unwrap();
    assert_eq!(db.role_policy(role).unwrap(), policy);
    assert!(db.update_model_role(role, Some(&pid), Some("b")).is_err());
    assert_eq!(db.resolve_role_target(role).unwrap().unwrap().1, "c");
    db.update_model_role(role, None, None).unwrap();
    provider(&db, &["other"]);
    assert!(db.resolve_role_target(role).unwrap().is_none());
    assert_eq!(db.role_policy(role).unwrap(), policy);
}

#[test]
fn vision_can_reuse_primary_or_fallback_but_chain_must_be_unique() {
    let db = Db::open_in_memory().unwrap();
    let pid = provider(&db, &["a", "b"]).id;
    let other = provider(&db, &["a"]).id;
    let role = ModelRole::Chat;
    let mut policy = ModelRolePolicyDto {
        fallbacks: vec![target(&pid, "b"), target(&other, "a")],
        ..Default::default()
    };
    for id in ["a", "b"] {
        policy.vision_model = Some(target(&pid, id));
        db.update_model_role_with_policy(role, Some(&pid), Some("a"), Some(&policy))
            .unwrap();
        assert_eq!(db.role_policy(role).unwrap(), policy);
        let resolved = db
            .resolve_policy_target(role, policy.vision_model.as_ref().unwrap(), true)
            .unwrap();
        assert_eq!(
            (resolved.0.id.as_str(), resolved.1.as_str()),
            (pid.as_str(), id)
        );
    }
    let saved = policy.clone();
    for duplicate in [" a ", "b"] {
        policy.fallbacks.push(target(&pid, duplicate));
        let err = db
            .update_model_role_with_policy(role, Some(&pid), Some("a"), Some(&policy))
            .unwrap_err();
        assert!(err.to_string().contains("重复"));
        policy.fallbacks.pop();
    }
    assert_eq!(db.role_policy(role).unwrap(), saved);
}

#[test]
fn invalid_limits_never_move_the_primary_or_change_policy() {
    let db = Db::open_in_memory().unwrap();
    let pid = provider(&db, &["a", "b", "c", "d", "e", "f", "g"]).id;
    let role = ModelRole::Chat;
    let policy = ModelRolePolicyDto {
        retry_count: 5,
        attempt_timeout_secs: 1,
        total_timeout_secs: 600,
        retry_delay_ms: 10_000,
        fallbacks: ["c", "d", "e", "f", "g"].map(|id| target(&pid, id)).into(),
        vision_model: None,
    };
    db.update_model_role_with_policy(role, Some(&pid), Some("a"), Some(&policy))
        .unwrap();
    for (key, value) in [
        ("retryCount", 6),
        ("attemptTimeoutSecs", 0),
        ("attemptTimeoutSecs", 121),
        ("totalTimeoutSecs", 0),
        ("totalTimeoutSecs", 601),
        ("retryDelayMs", 10001),
    ] {
        let invalid: ModelRolePolicyDto = serde_json::from_value(json!({(key): value})).unwrap();
        assert!(
            db.update_model_role_with_policy(role, Some(&pid), Some("b"), Some(&invalid))
                .is_err(),
            "{key}={value}"
        );
    }
    let mut too_many = policy.clone();
    too_many.fallbacks.push(target(&pid, "a"));
    assert!(
        db.update_model_role_with_policy(role, Some(&pid), Some("b"), Some(&too_many))
            .is_err()
    );
    assert_eq!(db.resolve_role_target(role).unwrap().unwrap().1, "a");
    assert_eq!(db.role_policy(role).unwrap(), policy);
}

#[test]
fn saving_and_resolving_require_enabled_compatible_targets() {
    let db = Db::open_in_memory().unwrap();
    let pid = provider(&db, &["a", "text", "audio", "image", "disabled"]).id;
    let role = ModelRole::Memory;
    for (id, vision) in [
        ("missing", false),
        ("disabled", false),
        ("image", false),
        ("audio", false),
        ("disabled", true),
        ("text", true),
        ("audio", true),
        ("", true),
    ] {
        let bad = target(&pid, id);
        assert!(db.resolve_policy_target(role, &bad, vision).is_err());
        let mut policy = ModelRolePolicyDto::default();
        if vision {
            policy.vision_model = Some(bad);
        } else {
            policy.fallbacks.push(bad);
        }
        assert!(
            db.update_model_role_with_policy(role, Some(&pid), Some("a"), Some(&policy))
                .is_err()
        );
    }
    assert!(
        db.resolve_policy_target(role, &target("unknown", "a"), false)
            .is_err()
    );
    assert!(
        db.resolve_policy_target(ModelRole::Image, &target(&pid, "image"), false)
            .is_ok()
    );
    assert!(
        db.resolve_policy_target(ModelRole::Image, &target(&pid, "text"), false)
            .is_err()
    );
    assert!(db.resolve_role_target(role).unwrap().is_none());
    assert_eq!(db.role_policy(role).unwrap(), ModelRolePolicyDto::default());
}

#[test]
fn provider_changes_cannot_break_or_retarget_policy_references() {
    let db = Db::open_in_memory().unwrap();
    let pid = provider(&db, &["a"]).id;
    let fallback = provider(&db, &["b"]);
    let vision = provider(&db, &["v"]);
    let role = ModelRole::Chat;
    let policy = ModelRolePolicyDto {
        fallbacks: vec![target(&fallback.id, "b")],
        vision_model: Some(target(&vision.id, "v")),
        ..Default::default()
    };
    db.update_model_role_with_policy(role, Some(&pid), Some("a"), Some(&policy))
        .unwrap();
    for id in [&pid, &fallback.id, &vision.id] {
        assert!(db.delete_provider(id).is_err());
    }
    let mut renamed = fallback.model_configs[0].clone();
    renamed.id = "unselected".into();
    let mut disabled = fallback.model_configs[0].clone();
    disabled.enabled = false;
    let mut text = vision.model_configs[0].clone();
    text.input_modalities.clear();
    for (p, changed) in [(&fallback, renamed), (&fallback, disabled), (&vision, text)] {
        assert!(
            db.update_provider(&p.id, "rejected", p.protocol, &p.base_url, None, &[changed])
                .is_err()
        );
        assert_eq!(db.get_provider(&p.id).unwrap().unwrap().name, p.name);
    }
    assert_eq!(db.role_policy(role).unwrap(), policy);
    db.update_model_role_with_policy(role, Some(&pid), Some("a"), Some(&Default::default()))
        .unwrap();
    db.delete_provider(&fallback.id).unwrap();
    db.delete_provider(&vision.id).unwrap();
    assert!(
        db.resolve_policy_target(role, &policy.fallbacks[0], false)
            .is_err()
    );
}
