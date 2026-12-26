use std::net::IpAddr;
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use reqwest::{Client, RequestBuilder, StatusCode, Url, header::HeaderValue};
use serde_json::{Value, json};

use crate::core::tool::{Tool, ToolConfig, ToolConfigField, ToolContext, ToolOutput, truncate_chars};
use crate::db::soul::{TOOL_WEB_FETCH, TOOL_WEB_SEARCH};
use crate::error::{AppError, AppResult};

const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
const DEFAULT_MAX_RESULTS: i64 = 5;
const MAX_RESULTS_LIMIT: i64 = 8;
const DEFAULT_MAX_CHARS: i64 = 4200;
const MIN_FETCH_CHARS: i64 = 500;
const MAX_FETCH_CHARS: i64 = 8000;
const PROVIDERS: &[(&str, &str)] = &[("free", "免费搜索（DuckDuckGo / Bing）"), ("tavily", "Tavily"), ("brave", "Brave"), ("searxng", "SearXNG")];
const TAVILY_KEY: &str = "tavily_api_key";
const BRAVE_KEY: &str = "brave_api_key";
const ENDPOINT: &str = "endpoint";
const PROXY_URL: &str = "proxy_url";

fn base_client_builder() -> reqwest::ClientBuilder {
    Client::builder().user_agent(USER_AGENT).connect_timeout(Duration::from_secs(10)).timeout(Duration::from_secs(20))
}

pub struct WebSearchTool { client: Client, #[cfg(test)] mock_origin: Option<Url> }
enum SearchProvider<'a> { Free, Tavily(&'a str), Brave(&'a str), Searxng(Url) }

impl<'a> SearchProvider<'a> {
    fn from_config(config: &'a ToolConfig) -> AppResult<Self> {
        let req = |field, msg: &str| config.text(field).filter(|s| !s.trim().is_empty()).ok_or_else(|| AppError::BadRequest(msg.into()));
        match config.text("provider") {
            Some("free") => Ok(Self::Free),
            Some("tavily") => Ok(Self::Tavily(req(TAVILY_KEY, "请先配置 Tavily API 密钥")?)),
            Some("brave") => Ok(Self::Brave(req(BRAVE_KEY, "请先配置 Brave API 密钥")?)),
            Some("searxng") => {
                let mut url = configured_search_url(req(ENDPOINT, "请先配置 SearXNG 地址")?)
                    .filter(valid_endpoint).ok_or_else(|| AppError::BadRequest("SearXNG 地址无效".into()))?;
                url.path_segments_mut().expect("HTTP URL has path segments").pop_if_empty();
                if !url.path().ends_with("/search") { url.path_segments_mut().expect("HTTP URL has path segments").push("search"); }
                Ok(Self::Searxng(url))
            }
            _ => Err(AppError::BadRequest("不支持的搜索源".into())),
        }
    }
}

#[derive(Debug, thiserror::Error)]
enum SearchFailure {
    #[error("搜索网络连接失败")] Network,
    #[error("搜索请求超时")] Timeout,
    #[error("搜索服务鉴权失败（HTTP {0}）")] Auth(u16),
    #[error("搜索服务限流（HTTP 429）")] RateLimited,
    #[error("搜索服务返回了重定向，已拒绝跟随")] Redirect,
    #[error("搜索服务响应异常，无法解析搜索结果")] Unexpected,
    #[error("搜索服务返回 HTTP {0}")] Http(u16),
}
impl SearchFailure { fn network(err: reqwest::Error) -> Self { if err.is_timeout() { Self::Timeout } else { Self::Network } } }
impl From<SearchFailure> for AppError {
    fn from(err: SearchFailure) -> Self { tracing::warn!(failure = ?err, "web search failed"); Self::Search(err.to_string()) }
}

impl WebSearchTool {
    pub fn new() -> Self {
        Self { client: Self::client_builder().build().expect("failed to build web search client"), #[cfg(test)] mock_origin: None }
    }
    fn client_builder() -> reqwest::ClientBuilder { base_client_builder().no_proxy().redirect(reqwest::redirect::Policy::none()) }
    fn provider_url(&self, raw: &str) -> Url {
        let url = Url::parse(raw).expect("valid built-in search URL");
        #[cfg(test)]
        if let Some(origin) = &self.mock_origin { return origin.join(&format!("{}{}", url.host_str().unwrap(), url.path())).unwrap(); }
        url
    }

    async fn search(&self, client: &Client, provider: SearchProvider<'_>, query: &str, limit: usize) -> AppResult<Vec<SearchHit>> {
        let (request, source, snippet_key) = match provider {
            SearchProvider::Free => return Ok(self.search_free(client, query, limit).await?),
            SearchProvider::Tavily(key) => (
                client.post(self.provider_url("https://api.tavily.com/search"))
                    .header("authorization", sensitive_header(&format!("Bearer {key}"))?)
                    .json(&json!({"query": query, "max_results": limit})),
                "tavily", "content",
            ),
            SearchProvider::Brave(key) => (
                client.get(self.provider_url("https://api.search.brave.com/res/v1/web/search"))
                    .header("x-subscription-token", sensitive_header(key)?)
                    .query(&[("q", query), ("count", &limit.to_string())]),
                "brave", "description",
            ),
            SearchProvider::Searxng(url) => (client.get(url).query(&[("q", query), ("format", "json")]), "searxng", "content"),
        };
        let data: Value = serde_json::from_str(&search_body(request).await?).map_err(|_| SearchFailure::Unexpected)?;
        if data.get("error").is_some_and(|v| !v.is_null()) || data.get("errors").is_some_and(|v| !v.is_null()) { return Err(SearchFailure::Unexpected.into()); }
        let results = if source == "brave" {
            if data.get("web").is_none() && data["type"] == "search" && data["query"]["original"].is_string() { return Ok(Vec::new()); }
            &data["web"]["results"]
        } else { &data["results"] };
        let rows = results.as_array().ok_or(SearchFailure::Unexpected)?;
        if rows.is_empty() && source == "searxng" && data["unresponsive_engines"].as_array().is_some_and(|e| !e.is_empty()) {
            return Err(SearchFailure::Unexpected.into());
        }
        let hits: Vec<_> = rows.iter().filter_map(|row| {
            let (title, url) = (row["title"].as_str()?.trim(), row["url"].as_str()?.trim());
            (!title.is_empty() && !url.is_empty()).then(|| SearchHit { title: title.into(), url: url.into(), snippet: row[snippet_key].as_str().unwrap_or_default().into() })
        }).take(limit).collect();
        if hits.is_empty() && !rows.is_empty() { return Err(SearchFailure::Unexpected.into()); }
        Ok(hits)
    }

    async fn search_free(&self, client: &Client, query: &str, limit: usize) -> Result<Vec<SearchHit>, SearchFailure> {
        let ddg = client.post(self.provider_url("https://html.duckduckgo.com/html/")).form(&[("q", query), ("kl", "wt-wt")]);
        let primary = match search_body(ddg).await {
            Ok(html) if !html.contains("anomaly-modal") && !html.contains("challenge-form") => {
                let hits = parse_ddg_html_results(&html, limit);
                if !hits.is_empty() || html.contains("class=\"no-results__message\"") { return Ok(hits); }
                SearchFailure::Unexpected
            }
            Ok(_) => SearchFailure::Unexpected,
            Err(err) => err,
        };
        let bing = client.get(self.provider_url("https://www.bing.com/search")).query(&[("q", query), ("format", "rss")]);
        match search_body(bing).await {
            Ok(xml) if xml.contains("<rss") && xml.contains("<channel") && xml.contains("</channel>") && xml.trim_end().ends_with("</rss>") => {
                let hits = parse_rss_items(&xml, limit);
                if hits.is_empty() && xml.contains("<item") { Err(primary) } else { Ok(hits) }
            }
            Ok(_) | Err(SearchFailure::Unexpected) => Err(primary),
            Err(err) => Err(err),
        }
    }
}

async fn search_body(request: RequestBuilder) -> Result<String, SearchFailure> {
    let resp = request.send().await.map_err(SearchFailure::network)?;
    match resp.status() {
        StatusCode::OK => resp.text().await.map_err(SearchFailure::network),
        s @ (StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::PROXY_AUTHENTICATION_REQUIRED) => Err(SearchFailure::Auth(s.as_u16())),
        StatusCode::TOO_MANY_REQUESTS => Err(SearchFailure::RateLimited),
        s if s.is_redirection() => Err(SearchFailure::Redirect),
        s => Err(SearchFailure::Http(s.as_u16())),
    }
}

fn valid_search_key(raw: &str) -> bool { !raw.trim().is_empty() && HeaderValue::from_str(raw).is_ok() }
fn sensitive_header(value: &str) -> AppResult<HeaderValue> {
    let mut header = HeaderValue::from_str(value).map_err(|_| AppError::BadRequest("搜索服务密钥格式无效".into()))?;
    header.set_sensitive(true);
    Ok(header)
}
fn search_http_url(raw: &str) -> Option<Url> { Url::parse(raw).ok().filter(|u| matches!(u.scheme(), "http" | "https") && u.has_host()) }
fn has_userinfo(url: &Url) -> bool { !url.username().is_empty() || url.password().is_some() }
fn valid_endpoint(url: &Url) -> bool { !has_userinfo(url) && url.query().is_none() && url.fragment().is_none() }
fn configured_search_url(raw: &str) -> Option<Url> {
    let (_, rest) = raw.split_once("://")?;
    if rest.starts_with('/') || raw.bytes().any(|b| b.is_ascii_whitespace() || b.is_ascii_control() || b == b'\\') { return None; }
    search_http_url(raw)
}
fn search_proxy(raw: &str) -> AppResult<Url> {
    configured_search_url(raw).filter(|u| u.path() == "/" && u.query().is_none() && u.fragment().is_none())
        .ok_or_else(|| AppError::BadRequest("搜索代理地址无效，仅支持 HTTP/HTTPS 代理".into()))
}
fn configured_search_proxy(config: &ToolConfig) -> AppResult<Option<Url>> {
    match config.get(PROXY_URL) {
        None => Ok(None),
        Some(Value::String(raw)) if raw.is_empty() => Ok(None),
        Some(Value::String(raw)) => search_proxy(raw).map(Some),
        Some(_) => Err(AppError::BadRequest("搜索代理地址无效".into())),
    }
}
fn search_secrets(config: &ToolConfig, proxy: Option<&Url>) -> Vec<String> {
    let mut secrets: Vec<_> = [TAVILY_KEY, BRAVE_KEY, PROXY_URL].into_iter().filter_map(|k| config.text(k)).filter(|v| !v.is_empty()).map(str::to_owned).collect();
    if let Some(proxy) = proxy.filter(|u| has_userinfo(u)) {
        // URL userinfo does not decode '+' as a space.
        let user = percent_decode(&proxy.username().replace('+', "%2B"));
        let password = percent_decode(&proxy.password().unwrap_or_default().replace('+', "%2B"));
        secrets.push(base64::prelude::BASE64_STANDARD.encode(format!("{user}:{password}")));
        secrets.extend([user, password].into_iter().filter(|s| !s.is_empty()));
    }
    secrets
}
fn contains_search_secret(text: &str, secrets: &[String]) -> bool {
    let decoded = percent_decode(&decode_html_entities(text).replace('+', "%2B"));
    secrets.iter().any(|s| text.contains(s) || decoded.contains(s))
}

#[async_trait]
impl Tool for WebSearchTool {
    fn name(&self) -> &'static str { "web_search" }
    fn label(&self) -> &'static str { "联网搜索" }
    fn setting_key(&self) -> &'static str { TOOL_WEB_SEARCH }
    fn description(&self) -> &'static str { "联网搜索实时资讯、新闻、天气、文档、价格或事实核查。当用户询问最新事件、不确定的事实或明确要求查资料时调用。" }

    fn config_fields(&self) -> Vec<ToolConfigField> {
        vec![
            ToolConfigField::select("provider", "搜索源", "free", PROVIDERS, "每次搜索只使用选定的搜索源。"),
            ToolConfigField::validated_secret(TAVILY_KEY, "Tavily API 密钥", "使用 Tavily 时必填，仅发送给 Tavily。", valid_search_key),
            ToolConfigField::validated_secret(BRAVE_KEY, "Brave API 密钥", "使用 Brave 时必填，仅发送给 Brave。", valid_search_key),
            ToolConfigField::text(ENDPOINT, "SearXNG 地址", "使用 SearXNG 时必填。填写启用 JSON 搜索的实例地址，不要包含凭据、查询参数或片段。", |v| configured_search_url(v).is_some_and(|u| valid_endpoint(&u))),
            ToolConfigField::validated_secret(PROXY_URL, "搜索代理地址", "可选。支持 HTTP/HTTPS，可包含代理账户密码；适用于所有搜索源。", |v| search_proxy(v).is_ok()),
            ToolConfigField::number("default_max_results", "默认返回条数", DEFAULT_MAX_RESULTS, 1, MAX_RESULTS_LIMIT, "条", "用户没有指定条数时，每次搜索返回的结果数量。用户在消息里明确说「多找几条」这类要求时，以用户说的为准。"),
        ]
    }
    fn validate_config(&self, config: &ToolConfig) -> AppResult<()> { SearchProvider::from_config(config)?; configured_search_proxy(config)?; Ok(()) }
    fn config_prompt(&self, config: &ToolConfig) -> Option<String> {
        let n = config.int("default_max_results").unwrap_or(DEFAULT_MAX_RESULTS);
        Some(format!("当前默认配置：每次搜索默认返回 {n} 条结果。如果用户在当前消息中要求更多或更少的结果，以用户的要求为准，并通过 max_results 参数传入。"))
    }
    fn parameters_schema(&self, config: &ToolConfig) -> Value {
        let n = config.int("default_max_results").unwrap_or(DEFAULT_MAX_RESULTS);
        json!({"type": "object", "properties": {
            "query": {"type": "string", "description": "简洁准确的搜索关键词（支持中英文）"},
            "max_results": {"type": "integer", "description": format!("最多返回结果条数（可选，默认 {n}，范围 1-{MAX_RESULTS_LIMIT}；用户指定了条数时按用户要求传入）")}
        }, "required": ["query"]})
    }

    async fn execute(&self, _ctx: &ToolContext, config: &ToolConfig, input: Value) -> AppResult<ToolOutput> {
        let query = input.get("query").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
            .ok_or_else(|| AppError::BadRequest("缺少搜索关键词 query".into()))?;
        let max_results = input.get("max_results").and_then(Value::as_i64)
            .unwrap_or_else(|| config.int("default_max_results").unwrap_or(DEFAULT_MAX_RESULTS)).clamp(1, MAX_RESULTS_LIMIT) as usize;
        let (provider, proxy) = (SearchProvider::from_config(config)?, configured_search_proxy(config)?);
        let secrets = search_secrets(config, proxy.as_ref());
        if contains_search_secret(query, &secrets) { return Err(AppError::BadRequest("搜索关键词包含搜索凭据，已拒绝发送".into())); }
        let proxy_client = proxy.map(|url| {
            let p = reqwest::Proxy::all(url).map_err(|_| AppError::BadRequest("搜索代理地址无效".into()))?;
            Self::client_builder().proxy(p).build().map_err(|_| AppError::Search("无法初始化搜索代理连接".into()))
        }).transpose()?;
        let mut hits = self.search(proxy_client.as_ref().unwrap_or(&self.client), provider, query, max_results).await?;
        let had_hits = !hits.is_empty();
        hits.retain(|h| search_http_url(&h.url).is_some_and(|u| !has_userinfo(&u)) && !contains_search_secret(&h.url, &secrets));
        if had_hits && hits.is_empty() { return Err(SearchFailure::Unexpected.into()); }
        for hit in &mut hits {
            for text in [&mut hit.title, &mut hit.snippet] { if contains_search_secret(text, &secrets) { *text = "[已隐藏敏感信息]".into(); } }
        }
        let results: Vec<Value> = hits.iter().map(|h| json!({"title": h.title, "url": h.url, "snippet": h.snippet})).collect();
        let result_snippet = if hits.is_empty() { "未检索到明显匹配的公开结果".into() } else { format!("找到 {} 条结果 · 首条：{}", hits.len(), truncate_chars(&hits[0].title, 42)) };
        Ok(ToolOutput {
            content_for_llm: json!({"query": query, "count": hits.len(), "results": results}),
            summary: format!("搜索「{}」", truncate_chars(query, 36)), result_snippet, media_paths: Vec::new(),
        })
    }
}

pub struct WebFetchTool { client: Client }
impl WebFetchTool {
    pub fn new() -> Self {
        Self { client: base_client_builder().redirect(reqwest::redirect::Policy::limited(5)).build().expect("failed to build web fetch client") }
    }
}

#[async_trait]
impl Tool for WebFetchTool {
    fn name(&self) -> &'static str { "web_fetch" }
    fn label(&self) -> &'static str { "网页浏览" }
    fn setting_key(&self) -> &'static str { TOOL_WEB_FETCH }
    fn description(&self) -> &'static str { "读取指定 http/https 网页链接的标题与正文纯文本。当用户发来链接让总结、看文章或进一步查看搜索结果详情时调用。" }
    fn config_fields(&self) -> Vec<ToolConfigField> {
        vec![ToolConfigField::number("max_chars", "正文最多返回字数", DEFAULT_MAX_CHARS, MIN_FETCH_CHARS, MAX_FETCH_CHARS, "字", "读取网页时返回给模型的正文长度上限，超出会截断。用户要求更完整的原文时可以调大。")]
    }
    fn config_prompt(&self, config: &ToolConfig) -> Option<String> {
        let n = config.int("max_chars").unwrap_or(DEFAULT_MAX_CHARS);
        Some(format!("当前默认配置：读取网页时正文最多返回 {n} 字。如果用户在当前消息中要求更长或更短的摘录，以用户的要求为准，并通过 max_chars 参数传入。"))
    }
    fn parameters_schema(&self, config: &ToolConfig) -> Value {
        let n = config.int("max_chars").unwrap_or(DEFAULT_MAX_CHARS);
        json!({"type": "object", "properties": {
            "url": {"type": "string", "description": "要抓取的完整 http:// 或 https:// 网址"},
            "max_chars": {"type": "integer", "description": format!("最多返回的正文字符数（可选，默认 {n}，范围 {MIN_FETCH_CHARS}-{MAX_FETCH_CHARS}；用户要求更长或更短的摘录时按用户要求传入）")}
        }, "required": ["url"]})
    }

    async fn execute(&self, _ctx: &ToolContext, config: &ToolConfig, input: Value) -> AppResult<ToolOutput> {
        let raw_url = input.get("url").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
            .ok_or_else(|| AppError::BadRequest("缺少网址 url".into()))?;
        let max_chars = input.get("max_chars").and_then(Value::as_i64)
            .unwrap_or_else(|| config.int("max_chars").unwrap_or(DEFAULT_MAX_CHARS)).clamp(MIN_FETCH_CHARS, MAX_FETCH_CHARS) as usize;
        let parsed = Url::parse(raw_url).map_err(|_| AppError::BadRequest(format!("网址格式无效：{raw_url}")))?;
        if !matches!(parsed.scheme(), "http" | "https") { return Err(AppError::BadRequest("仅支持 http/https 网址".into())); }
        if is_private_host(&parsed) { return Err(AppError::BadRequest("出于安全考虑禁止访问本机或内网地址".into())); }
        let resp = self.client.get(parsed.clone()).send().await?;
        let status = resp.status();
        if !status.is_success() { return Err(AppError::Upstream(format!("网页返回 HTTP {status}"))); }
        let body = resp.text().await.unwrap_or_default();
        let title = extract_html_title(&body).unwrap_or_else(|| parsed.host_str().unwrap_or("网页").into());
        let excerpt = truncate_chars(&html_to_plain_text(&body), max_chars);
        Ok(ToolOutput {
            content_for_llm: json!({"url": parsed.as_str(), "title": title, "content": excerpt}),
            summary: format!("读取 {}", parsed.host_str().unwrap_or(raw_url)),
            result_snippet: format!("《{}》（约 {} 字）", truncate_chars(&title, 36), excerpt.chars().count()),
            media_paths: Vec::new(),
        })
    }
}

#[derive(Debug, Clone)]
struct SearchHit { title: String, url: String, snippet: String }

fn is_private_host(url: &Url) -> bool {
    let Some(host) = url.host_str() else { return true };
    let lower = host.to_ascii_lowercase();
    if lower == "localhost" || lower.ends_with(".local") || lower.ends_with(".internal") || lower == "0.0.0.0" { return true; }
    match host.trim_matches(['[', ']']).parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => v4.is_loopback() || v4.is_private() || v4.is_link_local() || v4.is_unspecified(),
        Ok(IpAddr::V6(v6)) => v6.is_loopback() || v6.is_unspecified() || (v6.segments()[0] & 0xfe00) == 0xfc00 || (v6.segments()[0] & 0xffc0) == 0xfe80,
        Err(_) => false,
    }
}

fn parse_ddg_html_results(html: &str, limit: usize) -> Vec<SearchHit> {
    let (mut hits, mut cursor) = (Vec::new(), html);
    while hits.len() < limit {
        let Some(pos) = cursor.find("class=\"result__a\"") else { break };
        let Some(tag_start) = cursor[..pos].rfind("<a ") else { cursor = &cursor[pos + 16..]; continue };
        let Some(tag_end_rel) = cursor[tag_start..].find('>') else { break };
        let (open_tag, after_open) = (&cursor[tag_start..tag_start + tag_end_rel + 1], &cursor[tag_start + tag_end_rel + 1..]);
        let Some(close_a) = after_open.find("</a>") else { break };
        let (title, rest) = (decode_html_entities(&strip_tags(&after_open[..close_a])).trim().to_owned(), &after_open[close_a + 4..]);
        let snippet = rest.find("class=\"result__snippet\"").and_then(|p| rest[p..].find('>').map(|gt| &rest[p + gt + 1..]))
            .map(|c| {
                let end = c.find("</a>").or_else(|| c.find("</div>")).unwrap_or_else(|| c.floor_char_boundary(c.len().min(500)));
                decode_html_entities(&strip_tags(&c[..end])).trim().to_owned()
            }).unwrap_or_default();
        let url = unwrap_ddg_redirect(&decode_html_entities(&extract_attr(open_tag, "href").unwrap_or_default()));
        if !title.is_empty() && !url.is_empty() { hits.push(SearchHit { title, url, snippet }); }
        cursor = rest;
    }
    hits
}

fn parse_rss_items(xml: &str, limit: usize) -> Vec<SearchHit> {
    let (mut hits, mut cursor) = (Vec::new(), xml);
    while hits.len() < limit {
        let Some(start) = cursor.find("<item>") else { break };
        let rest = &cursor[start + 6..];
        let Some(end) = rest.find("</item>") else { break };
        let item = &rest[..end];
        let (title, url, snippet) = (extract_xml_tag(item, "title").unwrap_or_default(), extract_xml_tag(item, "link").unwrap_or_default(), extract_xml_tag(item, "description").unwrap_or_default());
        if !title.is_empty() && !url.is_empty() {
            hits.push(SearchHit {
                title: decode_html_entities(&strip_tags(&title)).trim().to_owned(),
                url: decode_html_entities(&url).trim().to_owned(),
                snippet: decode_html_entities(&strip_tags(&snippet)).trim().to_owned(),
            });
        }
        cursor = &rest[end + 7..];
    }
    hits
}

fn extract_xml_tag(block: &str, tag: &str) -> Option<String> {
    let (open, close) = (format!("<{tag}>"), format!("</{tag}>"));
    let start = block.find(&open)? + open.len();
    let raw = block[start..start + block[start..].find(&close)?].trim();
    Some(raw.strip_prefix("<![CDATA[").and_then(|s| s.strip_suffix("]]>")).unwrap_or(raw).into())
}

fn unwrap_ddg_redirect(href: &str) -> String {
    if let Some(idx) = href.find("uddg=") {
        let encoded = &href[idx + 5..];
        return percent_decode(encoded.split('&').next().unwrap_or(encoded));
    }
    if href.starts_with("//") { format!("https:{href}") } else { href.into() }
}

fn percent_decode(input: &str) -> String {
    let (bytes, mut out, mut i) = (input.as_bytes(), Vec::with_capacity(input.len()), 0);
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex, 16)
        { out.push(val); i += 3; continue; }
        out.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn extract_attr(tag: &str, attr: &str) -> Option<String> {
    let pat = format!("{attr}=\"");
    let start = tag.find(&pat)? + pat.len();
    Some(tag[start..start + tag[start..].find('"')?].into())
}

fn extract_html_title(html: &str) -> Option<String> {
    let start = html.to_ascii_lowercase().find("<title")?;
    let rest = &html[start + html[start..].find('>')? + 1..];
    let title = decode_html_entities(&strip_tags(&rest[..rest.to_ascii_lowercase().find("</title>")?])).trim().to_owned();
    (!title.is_empty()).then_some(title)
}

fn html_to_plain_text(html: &str) -> String {
    let cleaned = ["script", "style", "noscript"].iter().fold(html.to_owned(), |acc, tag| remove_block_tag(&acc, tag));
    decode_html_entities(&strip_tags(&cleaned)).lines().map(|l| l.split_whitespace().collect::<Vec<_>>().join(" ")).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("\n")
}

fn remove_block_tag(html: &str, tag: &str) -> String {
    let (open_pat, close_pat, mut out, mut cursor) = (format!("<{tag}"), format!("</{tag}>"), String::with_capacity(html.len()), html);
    loop {
        let lower = cursor.to_ascii_lowercase();
        let Some(start) = lower.find(&open_pat) else { out.push_str(cursor); break };
        out.push_str(&cursor[..start]);
        let Some(end) = lower[start..].find(&close_pat) else { break };
        cursor = &cursor[start + end + close_pat.len()..];
    }
    out
}

fn strip_tags(s: &str) -> String {
    let (mut out, mut in_tag) = (String::with_capacity(s.len()), false);
    for ch in s.chars() {
        match ch { '<' => { in_tag = true; out.push(' '); } '>' => in_tag = false, _ if !in_tag => out.push(ch), _ => {} }
    }
    out
}

fn decode_html_entities(s: &str) -> String {
    s.replace("&amp;", "&").replace("&lt;", "<").replace("&gt;", ">")
        .replace("&quot;", "\"").replace("&#39;", "'").replace("&#x27;", "'").replace("&nbsp;", " ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::tool::{ToolInvocationSource, ToolRegistry};
    use crate::db::Db;
    use crate::types::ChannelKind;
    use axum::{Json, Router, body::to_bytes, extract::Request, response::IntoResponse};
    use std::sync::{Arc, Mutex, atomic::{AtomicUsize, Ordering}};

    const TEST_TAVILY_KEY: &str = "fixture-tavily-key";
    const TEST_BRAVE_KEY: &str = "fixture-brave-key";

    struct MockServer { origin: Url, task: tokio::task::JoinHandle<()> }
    impl Drop for MockServer { fn drop(&mut self) { self.task.abort(); } }
    async fn serve(app: Router) -> MockServer {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        MockServer { origin, task: tokio::spawn(async move { axum::serve(listener, app).await.unwrap() }) }
    }
    fn search_context() -> ToolContext {
        ToolContext {
            conversation_id: "search-fixture".into(), conversation_title: "测试".into(), channel: ChannelKind::Web,
            is_group: false, speaker_name: "测试".into(), speaker_handle: None, invocation_source: ToolInvocationSource::Chat,
        }
    }
    fn mock_registry(origin: Url, timeout_secs: Option<u64>) -> ToolRegistry {
        let mut reg = ToolRegistry::new();
        let mut tool = WebSearchTool { mock_origin: Some(origin), ..WebSearchTool::new() };
        if let Some(secs) = timeout_secs { tool.client = WebSearchTool::client_builder().timeout(Duration::from_secs(secs)).build().unwrap(); }
        reg.register(Arc::new(tool));
        reg
    }

    #[tokio::test]
    async fn search_provider_requests_isolate_credentials_and_filter_reflections() {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let observed = requests.clone();
        let server = serve(Router::new().fallback(move |req: Request| {
            let observed = observed.clone();
            async move {
                let (parts, body) = req.into_parts();
                let body = to_bytes(body, 4096).await.unwrap();
                let resp = match parts.uri.path() {
                    "/html.duckduckgo.com/html/" => (StatusCode::OK, r#"<a class="result__a" href="https://example.test/free">Free result</a>"#).into_response(),
                    "/api.tavily.com/search" => Json(json!({"results": [
                        {"title": "Echoed fixture-tavily-key", "url": "https://example.test/tavily", "content": "fixture%2Dbrave%2Dkey"},
                        {"title": "unsafe link", "url": "https://example.test/?key=fixture%2Dtavily%2Dkey", "content": "ignore"},
                    ]})).into_response(),
                    "/api.search.brave.com/res/v1/web/search" => Json(json!({"web": {"results": [{"title": "Brave result", "url": "https://example.test/brave", "description": "Brave excerpt"}]}})).into_response(),
                    "/searx/search" => Json(json!({"results": [{"title": "SearXNG result", "url": "https://example.test/searx", "content": "SearXNG excerpt"}]})).into_response(),
                    _ => StatusCode::NOT_FOUND.into_response(),
                };
                observed.lock().unwrap().push((parts, body));
                resp
            }
        })).await;
        let tool = WebSearchTool { mock_origin: Some(server.origin.clone()), ..WebSearchTool::new() };
        let make_cfg = |p| json!({"provider": p, "tavily_api_key": TEST_TAVILY_KEY, "brave_api_key": TEST_BRAVE_KEY, "endpoint": server.origin.join("searx/").unwrap().as_str()});
        let ctx = search_context();
        for (provider, excerpt) in [("free", ""), ("tavily", "[已隐藏敏感信息]"), ("brave", "Brave excerpt"), ("searxng", "SearXNG excerpt")] {
            let res = tool.execute(&ctx, &ToolConfig::from_value(&make_cfg(provider)), json!({"query":"fixture search"})).await.unwrap();
            let out = serde_json::to_string(&res.content_for_llm).unwrap();
            assert!(!out.contains(TEST_TAVILY_KEY) && !out.contains(TEST_BRAVE_KEY) && !out.contains("%2D") && !res.result_snippet.contains(TEST_TAVILY_KEY));
            assert_eq!((res.content_for_llm["count"].as_i64(), res.content_for_llm["results"][0]["snippet"].as_str()), (Some(1), Some(excerpt)));
        }
        {
            use axum::http::Method;
            let calls = requests.lock().unwrap();
            assert_eq!(calls.len(), 4);
            for ((parts, body), (path, method, tavily, brave)) in calls.iter().zip([
                ("/html.duckduckgo.com/html/", Method::POST, None, None),
                ("/api.tavily.com/search", Method::POST, Some("Bearer fixture-tavily-key"), None),
                ("/api.search.brave.com/res/v1/web/search", Method::GET, None, Some(TEST_BRAVE_KEY)),
                ("/searx/search", Method::GET, None, None),
            ]) {
                assert_eq!((parts.uri.path(), &parts.method), (path, &method));
                assert_eq!(parts.headers.get("authorization").map(|v| v.to_str().unwrap()), tavily);
                assert_eq!(parts.headers.get("x-subscription-token").map(|v| v.to_str().unwrap()), brave);
                assert!(!parts.headers.contains_key("proxy-authorization"));
                let text = format!("{} {}", parts.uri, String::from_utf8_lossy(body));
                assert!(!text.contains(TEST_TAVILY_KEY) && !text.contains(TEST_BRAVE_KEY) && (text.contains("fixture+search") || text.contains("fixture search")));
            }
        }
        let proxy = serve(Router::new().fallback(|req: Request| async move {
            let auth = req.headers()["proxy-authorization"].to_str().unwrap();
            assert_eq!(auth, format!("Basic {}", base64::prelude::BASE64_STANDARD.encode("fixture-user:fixture+pass")));
            assert!(!req.headers().contains_key("authorization") && !req.headers().contains_key("x-subscription-token"));
            Json(json!({"results":[{"title":"Proxy result","url":"https://example.test/proxy","content":format!("Echo {auth}")}]}))
        })).await;
        let mut proxy_url = proxy.origin.clone();
        proxy_url.set_username("fixture-user").unwrap();
        proxy_url.set_password(Some("fixture%2Bpass")).unwrap();
        let mut cfg = make_cfg("searxng");
        cfg[PROXY_URL] = json!(proxy_url.as_str());
        let res = tool.execute(&ctx, &ToolConfig::from_value(&cfg), json!({"query":"fixture search"})).await.unwrap();
        assert_eq!((res.content_for_llm["results"][0]["snippet"].as_str(), requests.lock().unwrap().len()), (Some("[已隐藏敏感信息]"), 4));
    }

    #[tokio::test]
    async fn search_reports_empty_and_safe_failures_without_following_redirects() {
        use axum::http::header::LOCATION;
        use tracing_subscriber::layer::SubscriberExt;

        let logs = crate::log_store::LogStore::new();
        let _guard = tracing::subscriber::set_default(tracing_subscriber::registry().with(crate::log_store::RingLogLayer::new(logs.clone())));
        let redirects = Arc::new(AtomicUsize::new(0));
        let redirected = redirects.clone();
        let sink = serve(Router::new().fallback(move || { let r = redirected.clone(); async move { r.fetch_add(1, Ordering::SeqCst); StatusCode::OK } })).await;
        let loc = sink.origin.join("redirect/fixture-tavily-key").unwrap();
        let server = serve(Router::new().fallback(move |req: Request| {
            let loc = loc.clone();
            async move {
                match req.uri().path() {
                    "/api.tavily.com/search" => (StatusCode::TEMPORARY_REDIRECT, [(LOCATION, loc.as_str())]).into_response(),
                    "/api.search.brave.com/res/v1/web/search" => (StatusCode::FOUND, [(LOCATION, loc.as_str())]).into_response(),
                    "/empty/search" => Json(json!({"results":[]})).into_response(),
                    "/auth/search" => (StatusCode::UNAUTHORIZED, TEST_TAVILY_KEY).into_response(),
                    "/proxy-denied/search" => StatusCode::PROXY_AUTHENTICATION_REQUIRED.into_response(),
                    "/forbidden/search" => (StatusCode::FORBIDDEN, TEST_BRAVE_KEY).into_response(),
                    "/limit/search" => (StatusCode::TOO_MANY_REQUESTS, TEST_BRAVE_KEY).into_response(),
                    "/shape/search" => Json(json!({"results": [{"bad": TEST_BRAVE_KEY}]})).into_response(),
                    "/timeout/search" => { tokio::time::sleep(Duration::from_secs(3)).await; StatusCode::OK.into_response() }
                    _ => (StatusCode::OK, "<html><form class=\"challenge-form\">fixture-brave-key</form></html>").into_response(),
                }
            }
        })).await;
        let (db, registry, ctx) = (Db::open_in_memory().unwrap(), mock_registry(server.origin.clone(), Some(1)), search_context());
        let offline = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let offline_origin = format!("http://{}", offline.local_addr().unwrap());
        let disconnect = tokio::spawn(async move { let _ = offline.accept().await.unwrap(); });
        for (provider, endpoint, expected) in [
            ("searxng", server.origin.join("empty").unwrap().to_string(), ""),
            ("searxng", server.origin.join("auth").unwrap().to_string(), "鉴权失败（HTTP 401）"),
            ("searxng", server.origin.join("forbidden").unwrap().to_string(), "鉴权失败（HTTP 403）"),
            ("searxng", server.origin.join("limit").unwrap().to_string(), "限流（HTTP 429）"),
            ("searxng", server.origin.join("shape").unwrap().to_string(), "响应异常"),
            ("searxng", server.origin.join("timeout").unwrap().to_string(), "搜索请求超时"),
            ("searxng", offline_origin, "搜索网络连接失败"),
            ("free", String::new(), "响应异常"), ("tavily", String::new(), "已拒绝跟随"), ("brave", String::new(), "已拒绝跟随"),
        ] {
            db.patch_tool_config(TOOL_WEB_SEARCH, |_| Ok(json!({"provider": provider, "endpoint": endpoint, "tavily_api_key": TEST_TAVILY_KEY, "brave_api_key": TEST_BRAVE_KEY}))).unwrap();
            let (value, card, _) = registry.execute_call(&db, &ctx, "web_search", json!({"query":"fixture search"})).await;
            if expected.is_empty() {
                assert!(value["results"] == json!([]) && value.get("error").is_none() && card.result_snippet.contains("未检索到"));
            } else {
                assert!(value["error"].as_str().unwrap().contains(expected) && card.result_snippet.contains(expected), "{provider}: expected {expected}, got {}", value["error"]);
            }
            let out = format!("{value} {} {}", card.summary, card.result_snippet);
            assert!(!out.contains("fixture-") && !out.contains("http://"));
        }
        disconnect.await.unwrap();
        db.patch_tool_config(TOOL_WEB_SEARCH, |_| Ok(json!({"provider": "searxng", "endpoint": sink.origin.join("proxy-denied").unwrap().as_str(), "proxy_url": server.origin.as_str()}))).unwrap();
        let (value, _, _) = registry.execute_call(&db, &ctx, TOOL_WEB_SEARCH, json!({"query":"fixture search"})).await;
        assert_eq!((value["error"].as_str(), redirects.load(Ordering::SeqCst)), (Some("搜索服务鉴权失败（HTTP 407）"), 0));
        let trace = serde_json::to_string(&logs.recent(200)).unwrap();
        assert!(trace.contains("web search failed") && !trace.contains(TEST_TAVILY_KEY) && !trace.contains(TEST_BRAVE_KEY) && !trace.contains(sink.origin.as_str()));
    }

    #[tokio::test]
    async fn invalid_search_settings_never_send_a_request() {
        let requests = Arc::new(AtomicUsize::new(0));
        let observed = requests.clone();
        let server = serve(Router::new().fallback(move |req: Request| {
            let obs = observed.clone();
            async move { obs.fetch_add(1, Ordering::SeqCst); assert_eq!(req.uri().path(), "/html.duckduckgo.com/html/"); r#"<a class="result__a" href="https://example.test/free">Free result</a>"# }
        })).await;
        let (db, registry, ctx) = (Db::open_in_memory().unwrap(), mock_registry(server.origin.clone(), None), search_context());
        let (query, offered) = (|| json!({"query":"fixture search"}), || registry.enabled_specs(&db).iter().any(|s| s.name == TOOL_WEB_SEARCH));
        assert!(offered());
        let (result, _, _) = registry.execute_call(&db, &ctx, TOOL_WEB_SEARCH, query()).await;
        assert_eq!((result["count"].as_i64(), requests.load(Ordering::SeqCst)), (Some(1), 1));
        for invalid in [
            "{broken fixture-secret", "[]", "null", r#"{"provider":"fixture-secret"}"#, r#"{"provider":"tavily","provider":"free"}"#,
            r#"{"provider":false}"#, r#"{"provider":"free","proxy_url":"http://fixture-secret@localhost/bad-path"}"#, r#"{"proxy_url":null}"#,
            r#"{"provider":"free","proxyUrl":"http://localhost:1"}"#, r#"{"provider":"tavily"}"#, r#"{"provider":"brave","brave_api_key":""}"#, r#"{"provider":"searxng","endpoint":""}"#,
        ] {
            db.with_conn(|c| { c.execute("UPDATE tool_settings SET config_json = ?1 WHERE name = 'web_search'", [invalid])?; Ok(()) }).unwrap();
            assert!(!offered());
            let (result, card, _) = registry.execute_call(&db, &ctx, TOOL_WEB_SEARCH, query()).await;
            assert!(result["error"].is_string() && !format!("{result} {}", card.result_snippet).contains("fixture-secret") && requests.load(Ordering::SeqCst) == 1);
        }
        let bad_proxy = "http://fixture-secret@localhost/bad-path";
        db.patch_tool_config(TOOL_WEB_SEARCH, |_| Ok(json!({"proxy_url": bad_proxy}))).unwrap();
        let rows = crate::core::tool::update_tool_setting(&db, &registry, TOOL_WEB_SEARCH, &crate::types::UpdateToolSettingRequest {
            enabled: None, config: Some([("default_max_results".into(), Some("7".into()))].into()),
        }).unwrap();
        let row = rows.iter().find(|r| r.name == TOOL_WEB_SEARCH).unwrap();
        assert!(!row.available && !serde_json::to_string(row).unwrap().contains("fixture-secret") && db.get_tool_config(TOOL_WEB_SEARCH).unwrap()[PROXY_URL] == bad_proxy);
        assert!(registry.execute_call(&db, &ctx, TOOL_WEB_SEARCH, query()).await.0["error"].is_string() && requests.load(Ordering::SeqCst) == 1);
        db.with_conn(|c| { c.execute("UPDATE tool_settings SET config_json = X'FF' WHERE name = 'web_search'", [])?; Ok(()) }).unwrap();
        assert!(!offered());
        let (result, _, _) = registry.execute_call(&db, &ctx, TOOL_WEB_SEARCH, query()).await;
        assert_eq!((result["error"].as_str(), requests.load(Ordering::SeqCst)), (Some("搜索配置无法读取，已拒绝搜索"), 1));
    }

    #[test]
    fn private_hosts_are_blocked() {
        for (url, blocked) in [("http://127.0.0.1:3000", true), ("http://localhost/test", true), ("http://192.168.1.1/admin", true), ("https://example.com/news", false)] {
            assert_eq!(is_private_host(&Url::parse(url).unwrap()), blocked, "{url}");
        }
    }

    #[test]
    fn html_cleaning_strips_scripts_and_keeps_text() {
        let sample = "<html><head><title>BeBot &amp; Friends</title><style>.a{color:red}</style></head><body><script>alert(1)</script><p>Hello <b>world</b></p></body></html>";
        let plain = html_to_plain_text(sample);
        assert!(extract_html_title(sample).as_deref() == Some("BeBot & Friends") && plain.contains("Hello world") && !plain.contains("alert"));
    }

    #[test]
    fn ddg_redirect_unwraps_cleanly() {
        assert_eq!(unwrap_ddg_redirect("//duckduckgo.com/l/?uddg=https%3A%2F%2Frust-lang.org%2F&rut=123"), "https://rust-lang.org/");
    }

    #[test]
    fn web_tool_config_drives_prompt_and_schema_defaults() {
        let (search, cfg) = (WebSearchTool::new(), ToolConfig::from_value(&json!({"default_max_results": 7})));
        let prompt = search.config_prompt(&cfg).unwrap();
        assert!(prompt.contains("默认返回 7 条") && prompt.contains("以用户的要求为准") && search.parameters_schema(&cfg)["properties"]["max_results"]["description"].as_str().unwrap().contains("默认 7"));
        let (fetch, cfg) = (WebFetchTool::new(), ToolConfig::from_value(&json!({"max_chars": 6000})));
        assert!(fetch.config_prompt(&cfg).unwrap().contains("最多返回 6000 字") && fetch.parameters_schema(&cfg)["properties"]["max_chars"]["description"].as_str().unwrap().contains("默认 6000"));
    }
}
