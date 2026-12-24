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

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ModelsDevRawEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tool_call: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reasoning: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    structured_output: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    limit: Option<ModelsDevLimit>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    modalities: Option<ModelsDevModalities>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ModelsDevLimit {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    context: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    output: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ModelsDevModalities {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    input: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    output: Vec<String>,
}

struct CachedIndex {
    fetched_at: Instant,
    entries: HashMap<String, ModelsDevRawEntry>,
}

static EMBEDDED_INDEX: OnceLock<HashMap<String, ModelsDevRawEntry>> = OnceLock::new();
static ONLINE_CACHE: OnceLock<Mutex<Option<CachedIndex>>> = OnceLock::new();

fn embedded_index() -> &'static HashMap<String, ModelsDevRawEntry> {
    EMBEDDED_INDEX.get_or_init(|| serde_json::from_str(EMBEDDED_PRESET_JSON).unwrap_or_default())
}

fn db_override_index(db: &Db) -> Option<HashMap<String, ModelsDevRawEntry>> {
    let raw = db
        .get_setting(SETTINGS_KEY_PRESET_OVERRIDE)
        .ok()
        .flatten()?;
    serde_json::from_str(&raw).ok()
}

fn models_endpoint(base_url: &str, protocol: ProviderProtocol) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    match protocol {
        ProviderProtocol::Anthropic if !trimmed.ends_with("/v1") => format!("{trimmed}/v1/models"),
        ProviderProtocol::Gemini => {
            if trimmed.ends_with("/v1beta") || trimmed.ends_with("/v1") {
                format!("{trimmed}/models")
            } else {
                format!("{trimmed}/v1beta/models")
            }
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
    let mut builder = client.get(&url);
    let key = api_key.trim();
    if !key.is_empty() {
        match protocol {
            ProviderProtocol::Anthropic => {
                builder = builder
                    .header("x-api-key", key)
                    .header("anthropic-version", "2023-06-01");
            }
            ProviderProtocol::Gemini => {
                builder = builder.header("x-goog-api-key", key);
            }
            ProviderProtocol::OpenaiCompletions | ProviderProtocol::OpenaiResponses => {
                builder = builder.bearer_auth(key);
            }
        }
    }

    let resp = builder.send().await?;
    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(AppError::Upstream(format!(
            "/models 返回 HTTP {status}: {}",
            text.chars().take(160).collect::<String>()
        )));
    }

    let val: Value = resp.json().await?;
    let arr = val
        .get("data")
        .and_then(|v| v.as_array())
        .or_else(|| val.get("models").and_then(|v| v.as_array()))
        .ok_or_else(|| AppError::Upstream("/models 返回格式无法识别".to_string()))?;

    let mut ids = Vec::new();
    for item in arr {
        if let Some(raw_id) = item
            .get("id")
            .or_else(|| item.get("name"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            // Gemini returns `models/gemini-2.5-flash`; strip the `models/` prefix
            let id = if protocol == ProviderProtocol::Gemini {
                raw_id.strip_prefix("models/").unwrap_or(raw_id)
            } else {
                raw_id
            };
            if !id.is_empty() && !ids.iter().any(|existing: &String| existing == id) {
                ids.push(id.to_string());
            }
        }
        if ids.len() >= 100 {
            break;
        }
    }

    if ids.is_empty() {
        return Err(AppError::Upstream("/models 返回了空的模型列表".to_string()));
    }

    Ok(ids)
}

async fn fetch_online_models_dev(
    client: &Client,
    force_refresh: bool,
) -> AppResult<HashMap<String, ModelsDevRawEntry>> {
    let lock = ONLINE_CACHE.get_or_init(|| Mutex::new(None));
    if !force_refresh
        && let Ok(guard) = lock.lock()
        && let Some(cached) = guard.as_ref()
        && cached.fetched_at.elapsed() < CACHE_TTL
    {
        return Ok(cached.entries.clone());
    }

    let resp = client
        .get(MODELS_DEV_URL)
        .header(reqwest::header::USER_AGENT, "BeBot/0.1")
        .timeout(Duration::from_secs(25))
        .send()
        .await?;
    if !resp.status().is_success() {
        return Err(AppError::Upstream(format!(
            "models.dev 返回 HTTP {}",
            resp.status()
        )));
    }

    let raw: HashMap<String, Value> = resp.json().await?;
    let entries = parse_models_dev_catalog(&raw);
    if entries.is_empty() {
        return Err(AppError::Upstream("models.dev 返回内容为空".to_string()));
    }

    if let Ok(mut guard) = lock.lock() {
        *guard = Some(CachedIndex {
            fetched_at: Instant::now(),
            entries: entries.clone(),
        });
    }
    Ok(entries)
}

/// Download latest `models.dev/api.json`, slim it down, and persist it in SQLite `settings`.
pub async fn refresh_local_preset(client: &Client, db: &Db) -> AppResult<usize> {
    let entries = fetch_online_models_dev(client, true).await?;
    let count = entries.len();
    let json = serde_json::to_string(&entries)?;
    db.set_setting(SETTINGS_KEY_PRESET_OVERRIDE, &json)?;
    Ok(count)
}

fn parse_models_dev_catalog(raw: &HashMap<String, Value>) -> HashMap<String, ModelsDevRawEntry> {
    let mut index = HashMap::new();
    // Provider priority decides who wins when two providers expose the same bare model id.
    // The remaining providers are visited in sorted order so the winner never depends on
    // `HashMap` iteration order (same catalog + same input => same result every run).
    let priority = [
        "openai",
        "anthropic",
        "google",
        "deepseek",
        "xai",
        "openrouter",
    ];
    let mut ordered_keys: Vec<&str> = Vec::with_capacity(raw.len());
    for p in priority {
        if let Some((k, _)) = raw.iter().find(|(k, _)| k.as_str() == p) {
            ordered_keys.push(k.as_str());
        }
    }
    let mut rest: Vec<&str> = raw
        .keys()
        .map(String::as_str)
        .filter(|k| !priority.contains(k))
        .collect();
    rest.sort_unstable();
    ordered_keys.extend(rest);

    for pname in ordered_keys {
        let Some(provider_val) = raw.get(pname) else {
            continue;
        };
        let Some(models_obj) = provider_val.get("models").and_then(|v| v.as_object()) else {
            continue;
        };
        // `serde_json::Map` iterates in a stable order (BTreeMap unless `preserve_order` is on),
        // but sorting keeps the first-wins rule independent of that detail too.
        let mut model_keys: Vec<&String> = models_obj.keys().collect();
        model_keys.sort_unstable();
        for model_key in model_keys {
            let Some(entry_val) = models_obj.get(model_key) else {
                continue;
            };
            let Ok(mut entry) = serde_json::from_value::<ModelsDevRawEntry>(entry_val.clone())
            else {
                continue;
            };
            if let Some(name) = entry.name.as_deref() {
                let cleaned = clean_provider_suffix(name);
                if !cleaned.is_empty() {
                    entry.name = Some(cleaned);
                }
            }
            let normalized = model_key.to_ascii_lowercase();
            index
                .entry(normalized.clone())
                .or_insert_with(|| entry.clone());
            if let Some(bare) = normalized.rsplit('/').next() {
                index.entry(bare.to_string()).or_insert(entry);
            }
        }
    }
    index
}

fn clean_provider_suffix(name: &str) -> String {
    let mut out = name.trim().to_string();
    for suffix in [
        " (AWS Bedrock)",
        " (Vertex)",
        " (Azure)",
        " (Global)",
        " (US)",
        " (EU)",
    ] {
        if let Some(stripped) = out.strip_suffix(suffix) {
            out = stripped.trim().to_string();
        }
    }
    out
}

/// Trailing date shapes providers append to a model id, most specific first.
/// `d` matches one ASCII digit, every other byte matches itself. All shapes are pure ASCII,
/// so a match can only end on a char boundary and the base id is never split mid-character.
const DATE_SUFFIX_PATTERNS: [&str; 5] = [
    "-dddd-dd-dd", // -YYYY-MM-DD  (gpt-4o-2024-08-06)
    "-dddddddd",   // -YYYYMMDD    (claude-opus-4-1-20250805)
    "-dd-dd-dddd", // -MM-YYYY     (command-r-08-2024)
    "-dddddd",     // -YYYYMM       (hy3-202608)
    "-dddd",       // -YYMM/-MMDD  (deepseek-r1-0528)
];

fn tail_matches(tail: &[u8], pattern: &str) -> bool {
    tail.len() == pattern.len()
        && pattern.bytes().zip(tail).all(|(p, b)| match p {
            b'd' => b.is_ascii_digit(),
            other => *b == other,
        })
}

/// Base ids left after removing each recognised trailing date, most specific first.
/// Returns an empty vec when the id carries no date suffix. Never slices inside a
/// multi-byte character: the start offset is checked with `str::is_char_boundary`.
fn date_variant_bases(id: &str) -> Vec<&str> {
    let bytes = id.as_bytes();
    let mut bases = Vec::new();
    for pattern in DATE_SUFFIX_PATTERNS {
        let len = pattern.len();
        // Keep at least one byte of the base id so `-2024-08-06` alone has no variant.
        if bytes.len() <= len {
            continue;
        }
        let start = bytes.len() - len;
        if !id.is_char_boundary(start) {
            continue;
        }
        if tail_matches(&bytes[start..], pattern) {
            bases.push(&id[..start]);
        }
    }
    bases
}

/// Whether `id` is a specific enough prefix candidate for fuzzy matching.
fn is_specific_prefix(id: &str) -> bool {
    id.chars().count() >= 5
}

/// Resolution order, deterministic for a given catalog and input:
/// 1. exact id (`openai/gpt-4o`),
/// 2. exact bare id after the provider prefix (`gpt-4o`),
/// 3. the same id with a trailing date removed (`gpt-4o-2024-08-06` -> `gpt-4o`),
/// 4. the only catalog key that is this id plus a trailing date
///    (`claude-opus-4-1` -> `claude-opus-4-1-20250805`),
/// 5. prefix matching, only when the answer is unambiguous.
///
/// The catalog carries no alias table: `provider/model`, `~provider/model` and
/// `provider-model` spellings all exist as their own keys (verified against
/// `models_dev_preset.json`), so steps 1 and 2 already cover them.
///
/// Ambiguity returns `None` instead of picking a candidate: `gpt-4` against a catalog that
/// only holds `gpt-4o` and `gpt-4o-mini` resolves to nothing.
fn lookup_entry<'a>(
    index: &'a HashMap<String, ModelsDevRawEntry>,
    model_id: &str,
) -> Option<&'a ModelsDevRawEntry> {
    let lower = model_id.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return None;
    }
    let bare = lower.rsplit('/').next().unwrap_or(lower.as_str()).trim();
    if bare.is_empty() {
        return None;
    }

    if let Some(hit) = index.get(&lower) {
        return Some(hit);
    }
    if let Some(hit) = index.get(bare) {
        return Some(hit);
    }

    // Step 3: the input carries a date suffix the catalog key does not.
    for base in date_variant_bases(bare)
        .into_iter()
        .chain(date_variant_bases(&lower))
    {
        if let Some(hit) = index.get(base) {
            return Some(hit);
        }
    }

    // Step 4: the catalog key carries a date suffix the input does not.
    let mut dated = unique_dated_key(index, bare);
    if dated.is_none() && lower != bare {
        dated = unique_dated_key(index, &lower);
    }
    if let Some(hit) = dated {
        return Some(hit);
    }

    // Step 5: prefix matching, unambiguous only.
    prefix_match(index, bare)
}

/// The single catalog key that equals `id` plus a trailing date, if there is exactly one.
fn unique_dated_key<'a>(
    index: &'a HashMap<String, ModelsDevRawEntry>,
    id: &str,
) -> Option<&'a ModelsDevRawEntry> {
    let mut found: Option<&ModelsDevRawEntry> = None;
    for (key, entry) in index {
        let Some(tail) = key.strip_prefix(id) else {
            continue;
        };
        if !DATE_SUFFIX_PATTERNS
            .iter()
            .any(|pattern| tail_matches(tail.as_bytes(), pattern))
        {
            continue;
        }
        if found.is_some() {
            // Two dated snapshots of the same base: which one is meant is a guess.
            return None;
        }
        found = Some(entry);
    }
    found
}

/// Prefix matching in two directions, each of which is unambiguous by construction:
/// a catalog key that is a prefix of the input (the input adds a suffix), or the input as a
/// prefix of exactly one catalog key (the catalog adds a suffix).
fn prefix_match<'a>(
    index: &'a HashMap<String, ModelsDevRawEntry>,
    bare: &str,
) -> Option<&'a ModelsDevRawEntry> {
    if !is_specific_prefix(bare) {
        return None;
    }

    // Direction A: catalog key is a prefix of the input. Prefixes of one string are totally
    // ordered, so the longest match is unique; a same-length tie cannot happen.
    let mut longest: Option<(&str, &ModelsDevRawEntry)> = None;
    for (key, entry) in index {
        if !is_specific_prefix(key) || !bare.starts_with(key.as_str()) {
            continue;
        }
        match longest {
            Some((best, _)) if best.len() >= key.len() => {}
            _ => longest = Some((key.as_str(), entry)),
        }
    }
    if let Some((_, entry)) = longest {
        return Some(entry);
    }

    // Direction B: the input is a prefix of the catalog key. More than one extension means
    // the catalog cannot tell which model is meant.
    let mut unique: Option<&ModelsDevRawEntry> = None;
    for (key, entry) in index {
        if !key.starts_with(bare) {
            continue;
        }
        if unique.is_some() {
            return None;
        }
        unique = Some(entry);
    }
    unique
}

fn entry_to_model_config(model_id: &str, entry: &ModelsDevRawEntry) -> ModelConfigDto {
    let mut input_modalities = vec![InputModality::Text];
    let mut output_modalities = Vec::new();

    if let Some(mod_info) = &entry.modalities {
        for m in &mod_info.input {
            let mapped = match m.as_str() {
                "image" => Some(InputModality::Image),
                "audio" => Some(InputModality::Audio),
                "video" => Some(InputModality::Video),
                "pdf" => Some(InputModality::Pdf),
                _ => None,
            };
            if let Some(val) = mapped
                && !input_modalities.contains(&val)
            {
                input_modalities.push(val);
            }
        }
        for m in &mod_info.output {
            let mapped = match m.as_str() {
                "text" => Some(OutputModality::Text),
                "image" => Some(OutputModality::Image),
                "audio" => Some(OutputModality::Audio),
                _ => None,
            };
            if let Some(val) = mapped
                && !output_modalities.contains(&val)
            {
                output_modalities.push(val);
            }
        }
    }
    if output_modalities.is_empty() {
        output_modalities.push(OutputModality::Text);
    }

    let is_image = output_modalities.contains(&OutputModality::Image)
        && !output_modalities.contains(&OutputModality::Text);
    let reasoning = entry.reasoning.unwrap_or(false);

    let context_window = entry
        .limit
        .as_ref()
        .and_then(|l| l.context)
        .and_then(|v| i32::try_from(v).ok())
        .or(Some(1_050_000));
    let max_output_tokens = entry
        .limit
        .as_ref()
        .and_then(|l| l.output)
        .and_then(|v| i32::try_from(v).ok())
        .or(Some(128_000));

    ModelConfigDto {
        id: model_id.to_string(),
        display_name: entry
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| format_model_display_name(model_id)),
        description: String::new(),
        category: if is_image {
            ModelCategory::Image
        } else {
            ModelCategory::Chat
        },
        enabled: true,
        input_modalities,
        output_modalities,
        tool_call: entry.tool_call.unwrap_or(true),
        structured_output: entry.structured_output.unwrap_or(true),
        reasoning,
        reasoning_efforts: if reasoning {
            vec![
                ReasoningEffort::Low,
                ReasoningEffort::Medium,
                ReasoningEffort::High,
            ]
        } else {
            Vec::new()
        },
        default_reasoning_effort: if reasoning {
            ReasoningEffort::Medium
        } else {
            ReasoningEffort::None
        },
        can_toggle_reasoning: reasoning,
        reasoning_request_format: ReasoningRequestFormat::Auto,
        reasoning_budget_tokens: None,
        context_window,
        max_output_tokens,
        source: "models.dev".to_string(),
    }
}

/// Fetch `/models` from the provider and enrich each fetched model:
/// 1) Check local database/embedded `models.dev` preset first (instant, offline-ready).
/// 2) For any model missing locally, try fetching online `https://models.dev/api.json`.
/// 3) If still missing (or online fetch fails), fill that fetched model with conservative GPT-5.6-sol defaults.
/// - If `/models` itself fails, returns `Err` (no models are fabricated).
pub async fn fetch_and_match_models(
    client: &Client,
    db: &Db,
    protocol: ProviderProtocol,
    base_url: &str,
    api_key: &str,
) -> AppResult<FetchProviderModelsResponse> {
    let ids = fetch_remote_model_ids(client, protocol, base_url, api_key).await?;
    let override_idx = db_override_index(db);
    let embedded = embedded_index();

    let mut resolved: Vec<Option<ModelConfigDto>> = Vec::with_capacity(ids.len());
    let mut missing_indices: Vec<usize> = Vec::new();

    for (idx, id) in ids.iter().enumerate() {
        let local_hit = override_idx
            .as_ref()
            .and_then(|map| lookup_entry(map, id))
            .or_else(|| lookup_entry(embedded, id));
        if let Some(hit) = local_hit {
            resolved.push(Some(entry_to_model_config(id, hit)));
        } else {
            resolved.push(None);
            missing_indices.push(idx);
        }
    }

    let mut online_failed = false;
    if !missing_indices.is_empty() {
        match fetch_online_models_dev(client, false).await {
            Ok(online_idx) => {
                for idx in missing_indices {
                    let id = &ids[idx];
                    if let Some(hit) = lookup_entry(&online_idx, id) {
                        resolved[idx] = Some(entry_to_model_config(id, hit));
                    }
                }
            }
            Err(err) => {
                tracing::debug!(error = %err, "online models.dev fallback failed; using GPT-5.6-sol defaults for unmatched models");
                online_failed = true;
            }
        }
    }

    let mut matched_count = 0i32;
    let mut fallback_count = 0i32;
    let mut models = Vec::with_capacity(ids.len());

    for (idx, id) in ids.into_iter().enumerate() {
        if let Some(cfg) = resolved[idx].take() {
            matched_count += 1;
            models.push(cfg);
        } else {
            fallback_count += 1;
            models.push(ModelConfigDto::conservative_gpt56_sol(&id, "gpt-5.6-sol"));
        }
    }

    let note = if fallback_count == 0 {
        format!(
            "已从 /models 拉取 {} 个模型，全部匹配 models.dev 参数。",
            models.len()
        )
    } else if online_failed {
        format!(
            "已从 /models 拉取 {} 个模型：本地预设命中 {} 个，在线 models.dev 暂不可达，其余 {} 个按 GPT-5.6-sol 保守属性填充。",
            models.len(),
            matched_count,
            fallback_count
        )
    } else {
        format!(
            "已从 /models 拉取 {} 个模型：{} 个命中 models.dev，{} 个未命中已按 GPT-5.6-sol 保守属性填充。",
            models.len(),
            matched_count,
            fallback_count
        )
    };

    Ok(FetchProviderModelsResponse {
        models,
        matched_count,
        fallback_count,
        note,
    })
}

pub async fn match_single_model(client: &Client, db: &Db, model_id: &str) -> ModelConfigDto {
    let trimmed = model_id.trim();
    if trimmed.is_empty() {
        return ModelConfigDto::conservative_gpt56_sol("gpt-5.6-sol", "gpt-5.6-sol");
    }

    if let Some(override_idx) = db_override_index(db)
        && let Some(hit) = lookup_entry(&override_idx, trimmed)
    {
        return entry_to_model_config(trimmed, hit);
    }
    if let Some(hit) = lookup_entry(embedded_index(), trimmed) {
        return entry_to_model_config(trimmed, hit);
    }
    if let Ok(online_idx) = fetch_online_models_dev(client, false).await
        && let Some(hit) = lookup_entry(&online_idx, trimmed)
    {
        return entry_to_model_config(trimmed, hit);
    }
    ModelConfigDto::conservative_gpt56_sol(trimmed, "gpt-5.6-sol")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn raw_model(name: &str, context: i64) -> Value {
        json!({
            "name": name,
            "tool_call": true,
            "reasoning": false,
            "structured_output": true,
            "limit": { "context": context, "output": 16384 },
            "modalities": { "input": ["text"], "output": ["text"] }
        })
    }

    fn catalog(providers: &[(&str, Value)]) -> HashMap<String, ModelsDevRawEntry> {
        let mut raw = HashMap::new();
        for (name, models) in providers {
            raw.insert((*name).to_string(), json!({ "models": models }));
        }
        parse_models_dev_catalog(&raw)
    }

    /// Fixed catalog used by the lookup tests: exact ids, a dated-only id, two Chinese ids
    /// and two `gpt-4o`/`gpt-4o-mini` siblings for the ambiguity cases.
    fn fixed_catalog() -> HashMap<String, ModelsDevRawEntry> {
        catalog(&[
            (
                "openai",
                json!({
                    "gpt-4o": raw_model("GPT-4o", 128_000),
                    "gpt-4o-mini": raw_model("GPT-4o mini", 128_000),
                    "gpt-4.1-mini": raw_model("GPT-4.1 Mini", 1_047_576),
                }),
            ),
            (
                "anthropic",
                json!({
                    "claude-opus-4-1-20250805": raw_model("Claude Opus 4.1", 200_000),
                    "claude-sonnet-4-5": raw_model("Claude Sonnet 4.5", 200_000),
                }),
            ),
            (
                "zhipu",
                json!({
                    "智谱清言": raw_model("智谱清言", 128_000),
                }),
            ),
            (
                "moonshot",
                json!({
                    "~moonshotai/kimi-k2": raw_model("Kimi K2", 128_000),
                }),
            ),
        ])
    }

    fn hit_name<'a>(index: &'a HashMap<String, ModelsDevRawEntry>, id: &str) -> Option<&'a str> {
        lookup_entry(index, id).map(|entry| entry.name.as_deref().unwrap_or("<unnamed>"))
    }

    #[test]
    fn lookup_resolves_exact_bare_dated_and_unknown_ids() {
        let index = fixed_catalog();

        // 1. exact id
        assert_eq!(hit_name(&index, "gpt-4o"), Some("GPT-4o"));
        assert_eq!(
            hit_name(&index, "  GPT-4O  "),
            Some("GPT-4o"),
            "trim + ascii case fold"
        );
        // 2. bare id after the provider prefix
        assert_eq!(hit_name(&index, "openai/gpt-4o"), Some("GPT-4o"));
        assert_eq!(hit_name(&index, "~moonshotai/kimi-k2"), Some("Kimi K2"));
        assert_eq!(hit_name(&index, "kimi-k2"), Some("Kimi K2"));
        // 3. the input carries a date the catalog key does not
        assert_eq!(hit_name(&index, "gpt-4o-2024-11-20"), Some("GPT-4o"));
        assert_eq!(hit_name(&index, "openai/gpt-4o-2024-11-20"), Some("GPT-4o"));
        assert_eq!(
            hit_name(&index, "claude-sonnet-4-5-20250929"),
            Some("Claude Sonnet 4.5")
        );
        // 4. the catalog key carries a date the input does not
        assert_eq!(hit_name(&index, "claude-opus-4-1"), Some("Claude Opus 4.1"));
        // 5. unknown
        assert_eq!(hit_name(&index, "no-such-model"), None);
        assert_eq!(hit_name(&index, ""), None);
        assert_eq!(hit_name(&index, "   "), None);
        assert_eq!(hit_name(&index, "openai/"), None);
    }

    #[test]
    fn lookup_keeps_chinese_model_ids_on_char_boundaries() {
        let index = fixed_catalog();

        // 8 chars / 24 bytes: byte 13 and 14 are inside characters, the offsets the old
        // byte-slicing date stripper used. It panicked here; this must return `None`.
        assert_eq!(hit_name(&index, "中文模型测试模型"), None);
        // A Chinese id that really carries a date suffix still resolves to its base id.
        assert_eq!(hit_name(&index, "智谱清言-20250101"), Some("智谱清言"));
        assert_eq!(hit_name(&index, "智谱清言"), Some("智谱清言"));
        // Mixed scripts and emoji never split a character either.
        assert_eq!(hit_name(&index, "模型-gpt-😀-2025-01-02"), None);
        assert_eq!(hit_name(&index, "😀😀😀😀😀"), None);
    }

    #[test]
    fn lookup_returns_none_when_similar_ids_are_ambiguous() {
        let index = fixed_catalog();

        // `gpt-4` could be gpt-4o, gpt-4o-mini or gpt-4.1-mini: no random pick.
        assert_eq!(hit_name(&index, "gpt-4"), None);
        assert_eq!(hit_name(&index, "gpt-4.2"), None);
        // The input adds a suffix, so the longest catalog prefix is the only answer.
        assert_eq!(
            hit_name(&index, "claude-sonnet-4-5-thinking"),
            Some("Claude Sonnet 4.5")
        );
        // Too short to be a meaningful prefix.
        assert_eq!(hit_name(&index, "gpt"), None);
    }

    #[test]
    fn lookup_returns_none_when_two_dated_snapshots_share_one_base() {
        let index = catalog(&[(
            "openai",
            json!({
                "gpt-4o-2024-08-06": raw_model("GPT-4o (2024-08-06)", 128_000),
                "gpt-4o-2024-11-20": raw_model("GPT-4o (2024-11-20)", 128_000),
            }),
        )]);
        // Two dated snapshots of `gpt-4o`: which one is meant is a guess, so no match.
        assert_eq!(hit_name(&index, "gpt-4o"), None);
        // Each snapshot still resolves by its own exact id.
        assert_eq!(
            hit_name(&index, "gpt-4o-2024-08-06"),
            Some("GPT-4o (2024-08-06)")
        );
    }

    #[test]
    fn catalog_parsing_prefers_the_fixed_provider_priority() {
        let index = catalog(&[
            (
                "zzz-gateway",
                json!({ "shared-model": raw_model("From Gateway", 1) }),
            ),
            (
                "openai",
                json!({ "shared-model": raw_model("From OpenAI", 2) }),
            ),
        ]);
        assert_eq!(hit_name(&index, "shared-model"), Some("From OpenAI"));
    }

    #[test]
    fn lookup_is_deterministic_across_shuffled_catalogs() {
        // `HashMap` iteration order differs per instance, so rebuilding the catalog many
        // times exercises many orders. Every run must produce the same answer.
        for _ in 0..32 {
            let index = fixed_catalog();
            assert_eq!(hit_name(&index, "gpt-4"), None);
            assert_eq!(hit_name(&index, "gpt-4o-2024-11-20"), Some("GPT-4o"));
            assert_eq!(hit_name(&index, "claude-opus-4-1"), Some("Claude Opus 4.1"));
            assert_eq!(
                hit_name(&index, "claude-sonnet-4-5-thinking"),
                Some("Claude Sonnet 4.5")
            );
            assert_eq!(hit_name(&index, "中文模型测试模型"), None);

            // Two non-priority providers share one bare id: the sorted provider name wins.
            let shared = catalog(&[
                (
                    "zzz-gateway",
                    json!({ "shared-model": raw_model("From Zzz", 1) }),
                ),
                (
                    "aaa-gateway",
                    json!({ "shared-model": raw_model("From Aaa", 2) }),
                ),
            ]);
            assert_eq!(hit_name(&shared, "shared-model"), Some("From Aaa"));
        }
    }

    #[test]
    fn embedded_preset_loads_and_matches_common_models() {
        let idx = embedded_index();
        assert!(idx.len() > 1000);
        let hit = lookup_entry(idx, "gpt-4.1-mini").unwrap();
        let dto = entry_to_model_config("gpt-4.1-mini", hit);
        assert_eq!(dto.context_window, Some(1_047_576));
        assert!(dto.input_modalities.contains(&InputModality::Pdf));

        let img_hit = lookup_entry(idx, "gpt-image-1").unwrap();
        let img_dto = entry_to_model_config("gpt-image-1", img_hit);
        assert_eq!(img_dto.category, ModelCategory::Image);
    }

    #[test]
    fn parses_models_dev_entry_and_strips_dates() {
        let mut raw = HashMap::new();
        raw.insert(
            "openai".to_string(),
            json!({
                "models": {
                    "gpt-4.1-mini": {
                        "name": "GPT-4.1 Mini",
                        "tool_call": true,
                        "reasoning": false,
                        "structured_output": true,
                        "limit": { "context": 1047576, "output": 32768 },
                        "modalities": { "input": ["text", "image", "pdf"], "output": ["text"] }
                    }
                }
            }),
        );
        let index = parse_models_dev_catalog(&raw);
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
        assert!(dto.tool_call);
        assert!(dto.structured_output);
        assert!(dto.reasoning);
        assert_eq!(dto.source, "gpt-5.6-sol");
    }
}
