use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::db::Db;
use crate::error::{AppError, AppResult};
use crate::types::{
    FetchProviderModelsResponse, InputModality, ModelCategory, ModelConfigDto, OutputModality,
    ProviderProtocol, ReasoningEffort, ReasoningRequestFormat, format_model_display_name,
};

const MODELS_DEV_URL: &str = "https://models.dev/api.json";
const EMBEDDED_PRESET_JSON: &str = include_str!("models_dev_preset.json");
const SETTINGS_KEY_PRESET_OVERRIDE: &str = "models_dev_preset_json";
const CACHE_TTL: Duration = Duration::from_secs(3600);
const PROVIDER_PRIORITY: [&str; 6] = ["openai", "anthropic", "google", "deepseek", "xai", "openrouter"];
const PROVIDER_SUFFIXES: [&str; 6] = [" (AWS Bedrock)", " (Vertex)", " (Azure)", " (Global)", " (US)", " (EU)"];
/// Trailing date shapes providers append to a model id, most specific first.
const DATE_SUFFIX_PATTERNS: [&str; 5] = ["-dddd-dd-dd", "-dddddddd", "-dd-dd-dddd", "-dddddd", "-dddd"];

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ModelsDevRawEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")] name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] tool_call: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")] reasoning: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")] structured_output: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")] limit: Option<ModelsDevLimit>,
    #[serde(default, skip_serializing_if = "Option::is_none")] modalities: Option<ModelsDevModalities>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ModelsDevLimit {
    #[serde(default, skip_serializing_if = "Option::is_none")] context: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")] output: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ModelsDevModalities {
    #[serde(default, skip_serializing_if = "Vec::is_empty")] input: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")] output: Vec<String>,
}

type Catalog = HashMap<String, ModelsDevRawEntry>;

struct CachedIndex {
    fetched_at: Instant,
    entries: Catalog,
}

static EMBEDDED_INDEX: OnceLock<Catalog> = OnceLock::new();
static ONLINE_CACHE: OnceLock<Mutex<Option<CachedIndex>>> = OnceLock::new();

fn embedded_index() -> &'static Catalog {
    EMBEDDED_INDEX.get_or_init(|| serde_json::from_str(EMBEDDED_PRESET_JSON).unwrap_or_default())
}

fn db_override_index(db: &Db) -> Option<Catalog> {
    let raw = db.get_setting(SETTINGS_KEY_PRESET_OVERRIDE).ok().flatten()?;
    serde_json::from_str(&raw).ok()
}

fn models_endpoint(base_url: &str, protocol: ProviderProtocol) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    match protocol {
        ProviderProtocol::Anthropic if !trimmed.ends_with("/v1") => format!("{trimmed}/v1/models"),
        ProviderProtocol::Gemini if !trimmed.ends_with("/v1beta") && !trimmed.ends_with("/v1") => {
            format!("{trimmed}/v1beta/models")
        }
        _ => format!("{trimmed}/models"),
    }
}

pub async fn fetch_remote_model_ids(
    client: &Client,
    protocol: ProviderProtocol,
    base_url: &str,
    api_key: &str,
) -> AppResult<Vec<String>> {
    let url = models_endpoint(base_url, protocol);
    let resp = super::apply_auth(client.get(&url), protocol, api_key).send().await?;
    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(AppError::Upstream(format!("/models 返回 HTTP {status}: {}", text.chars().take(160).collect::<String>())));
    }
    let val: Value = resp.json().await?;
    let arr = val.get("data").and_then(Value::as_array)
        .or_else(|| val.get("models").and_then(Value::as_array))
        .ok_or_else(|| AppError::Upstream("/models 返回格式无法识别".into()))?;

    let mut ids = Vec::new();
    for item in arr {
        if let Some(raw_id) = item.get("id").or_else(|| item.get("name")).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
            let id = if protocol == ProviderProtocol::Gemini { raw_id.strip_prefix("models/").unwrap_or(raw_id) } else { raw_id };
            if !id.is_empty() && !ids.iter().any(|existing: &String| existing == id) {
                ids.push(id.to_owned());
            }
        }
        if ids.len() >= 100 { break; }
    }
    if ids.is_empty() {
        return Err(AppError::Upstream("/models 返回了空的模型列表".into()));
    }
    Ok(ids)
}

async fn fetch_online_models_dev(client: &Client, force_refresh: bool) -> AppResult<Catalog> {
    let lock = ONLINE_CACHE.get_or_init(|| Mutex::new(None));
    if !force_refresh
        && let Ok(guard) = lock.lock()
        && let Some(cached) = guard.as_ref()
        && cached.fetched_at.elapsed() < CACHE_TTL
    {
        return Ok(cached.entries.clone());
    }
    let resp = client.get(MODELS_DEV_URL)
        .header(reqwest::header::USER_AGENT, "BeBot/0.1")
        .timeout(Duration::from_secs(25))
        .send().await?;
    if !resp.status().is_success() {
        return Err(AppError::Upstream(format!("models.dev 返回 HTTP {}", resp.status())));
    }
    let raw: HashMap<String, Value> = resp.json().await?;
    let entries = parse_models_dev_catalog(&raw);
    if entries.is_empty() {
        return Err(AppError::Upstream("models.dev 返回内容为空".into()));
    }
    if let Ok(mut guard) = lock.lock() {
        *guard = Some(CachedIndex { fetched_at: Instant::now(), entries: entries.clone() });
    }
    Ok(entries)
}

/// Download latest `models.dev/api.json`, slim it down, and persist it in SQLite `settings`.
pub async fn refresh_local_preset(client: &Client, db: &Db) -> AppResult<usize> {
    let entries = fetch_online_models_dev(client, true).await?;
    db.set_setting(SETTINGS_KEY_PRESET_OVERRIDE, &serde_json::to_string(&entries)?)?;
    Ok(entries.len())
}

fn parse_models_dev_catalog(raw: &HashMap<String, Value>) -> Catalog {
    let mut index = HashMap::new();
    let mut ordered: Vec<&str> = PROVIDER_PRIORITY.into_iter().filter(|p| raw.contains_key(*p)).collect();
    let mut rest: Vec<&str> = raw.keys().map(String::as_str).filter(|k| !PROVIDER_PRIORITY.contains(k)).collect();
    rest.sort_unstable();
    ordered.extend(rest);

    for pname in ordered {
        let Some(models_obj) = raw.get(pname).and_then(|v| v.get("models")).and_then(Value::as_object) else { continue };
        let mut model_keys: Vec<&String> = models_obj.keys().collect();
        model_keys.sort_unstable();
        for model_key in model_keys {
            let Ok(mut entry) = serde_json::from_value::<ModelsDevRawEntry>(models_obj[model_key].clone()) else { continue };
            if let Some(cleaned) = entry.name.as_deref().map(clean_provider_suffix).filter(|s| !s.is_empty()) {
                entry.name = Some(cleaned);
            }
            let normalized = model_key.to_ascii_lowercase();
            index.entry(normalized.clone()).or_insert_with(|| entry.clone());
            if let Some(bare) = normalized.rsplit('/').next() {
                index.entry(bare.to_owned()).or_insert(entry);
            }
        }
    }
    index
}

fn clean_provider_suffix(name: &str) -> String {
    let mut out = name.trim();
    for suffix in PROVIDER_SUFFIXES {
        if let Some(stripped) = out.strip_suffix(suffix) {
            out = stripped.trim();
        }
    }
    out.to_owned()
}

fn tail_matches(tail: &[u8], pattern: &str) -> bool {
    tail.len() == pattern.len()
        && pattern.bytes().zip(tail).all(|(p, b)| if p == b'd' { b.is_ascii_digit() } else { *b == p })
}

fn date_variant_bases(id: &str) -> Vec<&str> {
    let bytes = id.as_bytes();
    DATE_SUFFIX_PATTERNS.into_iter().filter_map(|pat| {
        let start = bytes.len().checked_sub(pat.len()).filter(|&s| s > 0 && id.is_char_boundary(s))?;
        tail_matches(&bytes[start..], pat).then_some(&id[..start])
    }).collect()
}

fn is_specific_prefix(id: &str) -> bool {
    id.chars().count() >= 5
}

/// Resolution order: exact id -> bare id -> stripped date suffix -> unique dated catalog key -> unambiguous prefix.
fn lookup_entry<'a>(index: &'a Catalog, model_id: &str) -> Option<&'a ModelsDevRawEntry> {
    let lower = model_id.trim().to_ascii_lowercase();
    let bare = lower.rsplit('/').next().unwrap_or(&lower).trim();
    if bare.is_empty() { return None; }

    index.get(&lower)
        .or_else(|| index.get(bare))
        .or_else(|| date_variant_bases(bare).into_iter().chain(date_variant_bases(&lower)).find_map(|b| index.get(b)))
        .or_else(|| unique_dated_key(index, bare).or_else(|| (lower != bare).then(|| unique_dated_key(index, &lower)).flatten()))
        .or_else(|| prefix_match(index, bare))
}

fn unique_dated_key<'a>(index: &'a Catalog, id: &str) -> Option<&'a ModelsDevRawEntry> {
    let mut found = None;
    for (key, entry) in index {
        let Some(tail) = key.strip_prefix(id) else { continue };
        if !DATE_SUFFIX_PATTERNS.iter().any(|pat| tail_matches(tail.as_bytes(), pat)) { continue; }
        if found.replace(entry).is_some() { return None; }
    }
    found
}

fn prefix_match<'a>(index: &'a Catalog, bare: &str) -> Option<&'a ModelsDevRawEntry> {
    if !is_specific_prefix(bare) { return None; }
    if let Some((_, entry)) = index.iter()
        .filter(|(k, _)| is_specific_prefix(k) && bare.starts_with(k.as_str()))
        .max_by_key(|(k, _)| k.len())
    {
        return Some(entry);
    }
    let mut unique = None;
    for (key, entry) in index {
        if key.starts_with(bare) && unique.replace(entry).is_some() {
            return None;
        }
    }
    unique
}

fn entry_to_model_config(model_id: &str, entry: &ModelsDevRawEntry) -> ModelConfigDto {
    let mut input_modalities = vec![InputModality::Text];
    let mut output_modalities = Vec::new();
    if let Some(m) = &entry.modalities {
        for raw in &m.input {
            let val = match raw.as_str() {
                "image" => Some(InputModality::Image), "audio" => Some(InputModality::Audio),
                "video" => Some(InputModality::Video), "pdf" => Some(InputModality::Pdf),
                _ => None,
            };
            if let Some(v) = val && !input_modalities.contains(&v) { input_modalities.push(v); }
        }
        for raw in &m.output {
            let val = match raw.as_str() {
                "text" => Some(OutputModality::Text), "image" => Some(OutputModality::Image),
                "audio" => Some(OutputModality::Audio), _ => None,
            };
            if let Some(v) = val && !output_modalities.contains(&v) { output_modalities.push(v); }
        }
    }
    if output_modalities.is_empty() { output_modalities.push(OutputModality::Text); }

    let is_image = output_modalities.contains(&OutputModality::Image) && !output_modalities.contains(&OutputModality::Text);
    let reasoning = entry.reasoning.unwrap_or(false);
    ModelConfigDto {
        id: model_id.into(),
        display_name: entry.name.as_deref().map(str::trim).filter(|s| !s.is_empty())
            .map(str::to_owned).unwrap_or_else(|| format_model_display_name(model_id)),
        description: String::new(),
        category: if is_image { ModelCategory::Image } else { ModelCategory::Chat },
        enabled: true,
        input_modalities,
        output_modalities,
        tool_call: entry.tool_call.unwrap_or(true),
        structured_output: entry.structured_output.unwrap_or(true),
        reasoning,
        reasoning_efforts: if reasoning { vec![ReasoningEffort::Low, ReasoningEffort::Medium, ReasoningEffort::High] } else { Vec::new() },
        default_reasoning_effort: if reasoning { ReasoningEffort::Medium } else { ReasoningEffort::None },
        can_toggle_reasoning: reasoning,
        reasoning_request_format: ReasoningRequestFormat::Auto,
        reasoning_budget_tokens: None,
        context_window: entry.limit.as_ref().and_then(|l| l.context).and_then(|v| i32::try_from(v).ok()).or(Some(1_050_000)),
        max_output_tokens: entry.limit.as_ref().and_then(|l| l.output).and_then(|v| i32::try_from(v).ok()).or(Some(128_000)),
        source: "models.dev".into(),
    }
}

pub async fn fetch_and_match_models(
    client: &Client,
    db: &Db,
    protocol: ProviderProtocol,
    base_url: &str,
    api_key: &str,
) -> AppResult<FetchProviderModelsResponse> {
    let ids = fetch_remote_model_ids(client, protocol, base_url, api_key).await?;
    let (override_idx, embedded) = (db_override_index(db), embedded_index());
    let mut resolved: Vec<Option<ModelConfigDto>> = ids.iter().map(|id| {
        override_idx.as_ref().and_then(|m| lookup_entry(m, id))
            .or_else(|| lookup_entry(embedded, id))
            .map(|hit| entry_to_model_config(id, hit))
    }).collect();

    let mut online_failed = false;
    if resolved.iter().any(Option::is_none) {
        match fetch_online_models_dev(client, false).await {
            Ok(online_idx) => {
                for (id, slot) in ids.iter().zip(&mut resolved) {
                    if slot.is_none() && let Some(hit) = lookup_entry(&online_idx, id) {
                        *slot = Some(entry_to_model_config(id, hit));
                    }
                }
            }
            Err(err) => {
                tracing::debug!(error = %err, "online models.dev fallback failed; using GPT-5.6-sol defaults for unmatched models");
                online_failed = true;
            }
        }
    }

    let (mut matched_count, mut fallback_count) = (0i32, 0i32);
    let models: Vec<ModelConfigDto> = ids.into_iter().zip(resolved).map(|(id, slot)| match slot {
        Some(cfg) => { matched_count += 1; cfg }
        None => { fallback_count += 1; ModelConfigDto::conservative_gpt56_sol(&id, "gpt-5.6-sol") }
    }).collect();

    let note = if fallback_count == 0 {
        format!("已从 /models 拉取 {} 个模型，全部匹配 models.dev 参数。", models.len())
    } else if online_failed {
        format!("已从 /models 拉取 {} 个模型：本地预设命中 {} 个，在线 models.dev 暂不可达，其余 {} 个按 GPT-5.6-sol 保守属性填充。", models.len(), matched_count, fallback_count)
    } else {
        format!("已从 /models 拉取 {} 个模型：{} 个命中 models.dev，{} 个未命中已按 GPT-5.6-sol 保守属性填充。", models.len(), matched_count, fallback_count)
    };
    Ok(FetchProviderModelsResponse { models, matched_count, fallback_count, note })
}

pub async fn match_single_model(client: &Client, db: &Db, model_id: &str) -> ModelConfigDto {
    let trimmed = model_id.trim();
    if trimmed.is_empty() {
        return ModelConfigDto::conservative_gpt56_sol("gpt-5.6-sol", "gpt-5.6-sol");
    }
    if let Some(hit) = db_override_index(db).as_ref().and_then(|m| lookup_entry(m, trimmed)) {
        return entry_to_model_config(trimmed, hit);
    }
    if let Some(hit) = lookup_entry(embedded_index(), trimmed) {
        return entry_to_model_config(trimmed, hit);
    }
    if let Ok(online) = fetch_online_models_dev(client, false).await && let Some(hit) = lookup_entry(&online, trimmed) {
        return entry_to_model_config(trimmed, hit);
    }
    ModelConfigDto::conservative_gpt56_sol(trimmed, "gpt-5.6-sol")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn raw_model(name: &str, context: i64) -> Value {
        json!({"name": name, "tool_call": true, "reasoning": false, "structured_output": true,
            "limit": {"context": context, "output": 16384}, "modalities": {"input": ["text"], "output": ["text"]}})
    }

    fn catalog(providers: &[(&str, Value)]) -> Catalog {
        let raw = providers.iter().map(|(n, m)| ((*n).into(), json!({"models": m}))).collect();
        parse_models_dev_catalog(&raw)
    }

    fn fixed_catalog() -> Catalog {
        catalog(&[
            ("openai", json!({"gpt-4o": raw_model("GPT-4o", 128_000), "gpt-4o-mini": raw_model("GPT-4o mini", 128_000), "gpt-4.1-mini": raw_model("GPT-4.1 Mini", 1_047_576)})),
            ("anthropic", json!({"claude-opus-4-1-20250805": raw_model("Claude Opus 4.1", 200_000), "claude-sonnet-4-5": raw_model("Claude Sonnet 4.5", 200_000)})),
            ("zhipu", json!({"智谱清言": raw_model("智谱清言", 128_000)})),
            ("moonshot", json!({"~moonshotai/kimi-k2": raw_model("Kimi K2", 128_000)})),
        ])
    }

    fn hit_name<'a>(index: &'a Catalog, id: &str) -> Option<&'a str> {
        lookup_entry(index, id).map(|e| e.name.as_deref().unwrap_or("<unnamed>"))
    }

    #[test]
    fn lookup_resolves_exact_bare_dated_and_unknown_ids() {
        let index = fixed_catalog();
        for (id, expected) in [
            ("gpt-4o", Some("GPT-4o")),
            ("  GPT-4O  ", Some("GPT-4o")),
            ("openai/gpt-4o", Some("GPT-4o")),
            ("~moonshotai/kimi-k2", Some("Kimi K2")),
            ("kimi-k2", Some("Kimi K2")),
            ("gpt-4o-2024-11-20", Some("GPT-4o")),
            ("openai/gpt-4o-2024-11-20", Some("GPT-4o")),
            ("claude-sonnet-4-5-20250929", Some("Claude Sonnet 4.5")),
            ("claude-opus-4-1", Some("Claude Opus 4.1")),
            ("no-such-model", None),
            ("", None),
            ("   ", None),
            ("openai/", None),
        ] {
            assert_eq!(hit_name(&index, id), expected, "id={id:?}");
        }
    }

    #[test]
    fn lookup_keeps_chinese_model_ids_on_char_boundaries() {
        let index = fixed_catalog();
        for (id, expected) in [
            ("中文模型测试模型", None),
            ("智谱清言-20250101", Some("智谱清言")),
            ("智谱清言", Some("智谱清言")),
            ("模型-gpt-😀-2025-01-02", None),
            ("😀😀😀😀😀", None),
        ] {
            assert_eq!(hit_name(&index, id), expected, "id={id:?}");
        }
    }

    #[test]
    fn lookup_returns_none_when_similar_ids_are_ambiguous() {
        let index = fixed_catalog();
        for (id, expected) in [
            ("gpt-4", None), ("gpt-4.2", None),
            ("claude-sonnet-4-5-thinking", Some("Claude Sonnet 4.5")),
            ("gpt", None),
        ] {
            assert_eq!(hit_name(&index, id), expected, "id={id:?}");
        }
    }

    #[test]
    fn lookup_returns_none_when_two_dated_snapshots_share_one_base() {
        let index = catalog(&[("openai", json!({
            "gpt-4o-2024-08-06": raw_model("GPT-4o (2024-08-06)", 128_000),
            "gpt-4o-2024-11-20": raw_model("GPT-4o (2024-11-20)", 128_000),
        }))]);
        assert_eq!(hit_name(&index, "gpt-4o"), None);
        assert_eq!(hit_name(&index, "gpt-4o-2024-08-06"), Some("GPT-4o (2024-08-06)"));
    }

    #[test]
    fn catalog_parsing_prefers_the_fixed_provider_priority() {
        let index = catalog(&[
            ("zzz-gateway", json!({"shared-model": raw_model("From Gateway", 1)})),
            ("openai", json!({"shared-model": raw_model("From OpenAI", 2)})),
        ]);
        assert_eq!(hit_name(&index, "shared-model"), Some("From OpenAI"));
    }

    #[test]
    fn lookup_is_deterministic_across_shuffled_catalogs() {
        for _ in 0..32 {
            let index = fixed_catalog();
            for (id, expected) in [
                ("gpt-4", None), ("gpt-4o-2024-11-20", Some("GPT-4o")),
                ("claude-opus-4-1", Some("Claude Opus 4.1")),
                ("claude-sonnet-4-5-thinking", Some("Claude Sonnet 4.5")),
                ("中文模型测试模型", None),
            ] {
                assert_eq!(hit_name(&index, id), expected);
            }
            let shared = catalog(&[
                ("zzz-gateway", json!({"shared-model": raw_model("From Zzz", 1)})),
                ("aaa-gateway", json!({"shared-model": raw_model("From Aaa", 2)})),
            ]);
            assert_eq!(hit_name(&shared, "shared-model"), Some("From Aaa"));
        }
    }

    #[test]
    fn embedded_preset_loads_and_matches_common_models() {
        let idx = embedded_index();
        assert!(idx.len() > 1000);
        let dto = entry_to_model_config("gpt-4.1-mini", lookup_entry(idx, "gpt-4.1-mini").unwrap());
        assert_eq!(dto.context_window, Some(1_047_576));
        assert!(dto.input_modalities.contains(&InputModality::Pdf));
        let img_dto = entry_to_model_config("gpt-image-1", lookup_entry(idx, "gpt-image-1").unwrap());
        assert_eq!(img_dto.category, ModelCategory::Image);
    }

    #[test]
    fn parses_models_dev_entry_and_strips_dates() {
        let index = catalog(&[("openai", json!({"gpt-4.1-mini": {
            "name": "GPT-4.1 Mini", "tool_call": true, "reasoning": false, "structured_output": true,
            "limit": {"context": 1047576, "output": 32768},
            "modalities": {"input": ["text", "image", "pdf"], "output": ["text"]}
        }}))]);
        let hit = lookup_entry(&index, "openai/gpt-4.1-mini-2025-04-14").unwrap();
        let dto = entry_to_model_config("openai/gpt-4.1-mini-2025-04-14", hit);
        assert_eq!(dto.display_name, "GPT-4.1 Mini");
        assert_eq!(dto.context_window, Some(1047576));
        assert_eq!(dto.max_output_tokens, Some(32768));
        assert!(dto.input_modalities.contains(&InputModality::Pdf));
        assert!(!dto.reasoning);
        assert_eq!(dto.source, "models.dev");
    }

    #[test]
    fn unmatched_model_uses_conservative_gpt56_sol_defaults() {
        let dto = ModelConfigDto::conservative_gpt56_sol("custom-private-v1", "gpt-5.6-sol");
        assert_eq!(dto.id, "custom-private-v1");
        assert_eq!(dto.context_window, Some(1_050_000));
        assert_eq!(dto.max_output_tokens, Some(128_000));
        assert!(dto.tool_call && dto.structured_output && dto.reasoning);
        assert_eq!(dto.source, "gpt-5.6-sol");
    }
}
