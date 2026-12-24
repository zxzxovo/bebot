use std::net::IpAddr;
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use reqwest::{Client, RequestBuilder, StatusCode, Url, header::HeaderValue};
use serde_json::{Value, json};

use crate::core::tool::{
    Tool, ToolConfig, ToolConfigField, ToolContext, ToolOutput, truncate_chars,
};
use crate::db::soul::{TOOL_WEB_FETCH, TOOL_WEB_SEARCH};
use crate::error::{AppError, AppResult};

const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
const DEFAULT_MAX_RESULTS: i64 = 5;
const MAX_RESULTS_LIMIT: i64 = 8;
const DEFAULT_MAX_CHARS: i64 = 4200;
const MIN_FETCH_CHARS: i64 = 500;
const MAX_FETCH_CHARS: i64 = 8000;

const PROVIDERS: &[(&str, &str)] = &[
    ("free", "免费搜索（DuckDuckGo / Bing）"),
    ("tavily", "Tavily"),
    ("brave", "Brave"),
    ("searxng", "SearXNG"),
];
const TAVILY_KEY: &str = "tavily_api_key";
const BRAVE_KEY: &str = "brave_api_key";
const ENDPOINT: &str = "endpoint";
const PROXY_URL: &str = "proxy_url";

pub struct WebSearchTool {
    client: Client,
    #[cfg(test)]
    mock_origin: Option<Url>,
}

enum SearchProvider<'a> {
    Free,
    Tavily(&'a str),
    Brave(&'a str),
    Searxng(Url),
}

impl<'a> SearchProvider<'a> {
    fn from_config(config: &'a ToolConfig) -> AppResult<Self> {
        let required = |field, message: &str| {
            config.text(field).filter(|s| !s.trim().is_empty())
                .ok_or_else(|| AppError::BadRequest(message.into()))
        };
        match config.text("provider") {
            Some("free") => Ok(Self::Free),
            Some("tavily") => Ok(Self::Tavily(required(TAVILY_KEY, "请先配置 Tavily API 密钥")?)),
            Some("brave") => Ok(Self::Brave(required(BRAVE_KEY, "请先配置 Brave API 密钥")?)),
            Some("searxng") => {
                let raw = required(ENDPOINT, "请先配置 SearXNG 地址")?;
                let mut url = configured_search_url(raw)
                    .filter(valid_endpoint)
                    .ok_or_else(|| AppError::BadRequest("SearXNG 地址无效".into()))?;
                let mut path = url.path_segments_mut().expect("HTTP URL has path segments");
                path.pop_if_empty();
                drop(path);
                if !url.path().ends_with("/search") {
                    url.path_segments_mut().expect("HTTP URL has path segments").push("search");
                }
                Ok(Self::Searxng(url))
            }
            _ => Err(AppError::BadRequest("不支持的搜索源".into())),
        }
    }
}

fn valid_search_key(raw: &str) -> bool {
    !raw.trim().is_empty() && HeaderValue::from_str(raw).is_ok()
}

#[derive(Debug, thiserror::Error)]
enum SearchFailure {
    #[error("搜索网络连接失败")]
    Network,
    #[error("搜索请求超时")]
    Timeout,
    #[error("搜索服务鉴权失败（HTTP {0}）")]
    Auth(u16),
    #[error("搜索服务限流（HTTP 429）")]
    RateLimited,
    #[error("搜索服务返回了重定向，已拒绝跟随")]
    Redirect,
    #[error("搜索服务响应异常，无法解析搜索结果")]
    Unexpected,
    #[error("搜索服务返回 HTTP {0}")]
    Http(u16),
}

impl SearchFailure {
    fn network(err: reqwest::Error) -> Self {
        if err.is_timeout() { Self::Timeout } else { Self::Network }
    }
}

impl From<SearchFailure> for AppError {
    fn from(err: SearchFailure) -> Self {
        tracing::warn!(failure = ?err, "web search failed");
        Self::Search(err.to_string())
    }
}

impl WebSearchTool {
    pub fn new() -> Self {
        Self {
            client: Self::client_builder().build().expect("failed to build web search client"),
            #[cfg(test)]
            mock_origin: None,
        }
    }

    fn client_builder() -> reqwest::ClientBuilder {
        Client::builder()
            .user_agent(USER_AGENT)
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(20))
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
    }

    fn provider_url(&self, raw: &str) -> Url {
        let url = Url::parse(raw).expect("valid built-in search URL");
        #[cfg(test)]
        if let Some(origin) = &self.mock_origin {
            return origin.join(&format!("{}{}", url.host_str().unwrap(), url.path())).unwrap();
        }
        url
    }

    async fn search(
        &self,
        client: &Client,
        provider: SearchProvider<'_>,
        query: &str,
        limit: usize,
    ) -> AppResult<Vec<SearchHit>> {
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
            SearchProvider::Searxng(url) => (
                client.get(url).query(&[("q", query), ("format", "json")]),
                "searxng", "content",
            ),
        };
        let body = search_body(request).await?;
        let data: Value = serde_json::from_str(&body).map_err(|_| SearchFailure::Unexpected)?;
        if data.get("error").is_some_and(|v| !v.is_null()) || data.get("errors").is_some_and(|v| !v.is_null()) {
            return Err(SearchFailure::Unexpected.into());
        }
        let results = if source == "brave" {
            if data.get("web").is_none()
                && data["type"] == "search"
                && data["query"]["original"].is_string()
            {
                return Ok(Vec::new());
            }
            &data["web"]["results"]
        } else {
            &data["results"]
        };
        let rows = results.as_array().ok_or(SearchFailure::Unexpected)?;
        if rows.is_empty() && source == "searxng"
            && data["unresponsive_engines"].as_array().is_some_and(|engines| !engines.is_empty())
        {
            return Err(SearchFailure::Unexpected.into());
        }
        let hits: Vec<_> = rows.iter().filter_map(|row| {
            let title = row["title"].as_str()?.trim();
            let url = row["url"].as_str()?.trim();
            if title.is_empty() || url.is_empty() { return None; }
            Some(SearchHit {
                title: title.into(),
                url: url.into(),
                snippet: row[snippet_key].as_str().unwrap_or_default().into(),
            })
        }).take(limit).collect();
        if hits.is_empty() && !rows.is_empty() {
            return Err(SearchFailure::Unexpected.into());
        }
        Ok(hits)
    }

    async fn search_free(&self, client: &Client, query: &str, limit: usize) -> Result<Vec<SearchHit>, SearchFailure> {
        let ddg = client.post(self.provider_url("https://html.duckduckgo.com/html/"))
            .form(&[("q", query), ("kl", "wt-wt")]);
        let primary = match search_body(ddg).await {
            Ok(html) if !html.contains("anomaly-modal") && !html.contains("challenge-form") => {
                let hits = parse_ddg_html_results(&html, limit);
                if !hits.is_empty() || html.contains("class=\"no-results__message\"") { return Ok(hits); }
                SearchFailure::Unexpected
            }
            Ok(_) => SearchFailure::Unexpected,
            Err(err) => err,
        };
        let bing = client.get(self.provider_url("https://www.bing.com/search"))
            .query(&[("q", query), ("format", "rss")]);
        match search_body(bing).await {
            Ok(xml) if xml.contains("<rss") && xml.contains("<channel")
                && xml.contains("</channel>") && xml.trim_end().ends_with("</rss>") => {
                let hits = parse_rss_items(&xml, limit);
                if hits.is_empty() && xml.contains("<item") { Err(primary) } else { Ok(hits) }
            }
            Ok(_) | Err(SearchFailure::Unexpected) => Err(primary),
            Err(err) => Err(err),
        }
    }
}

async fn search_body(request: RequestBuilder) -> Result<String, SearchFailure> {
    let response = request.send().await.map_err(SearchFailure::network)?;
    let status = response.status();
    match status {
        StatusCode::OK => response.text().await.map_err(SearchFailure::network),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::PROXY_AUTHENTICATION_REQUIRED => {
            Err(SearchFailure::Auth(status.as_u16()))
        }
        StatusCode::TOO_MANY_REQUESTS => Err(SearchFailure::RateLimited),
        _ if status.is_redirection() => Err(SearchFailure::Redirect),
        _ => Err(SearchFailure::Http(status.as_u16())),
    }
}

fn sensitive_header(value: &str) -> AppResult<HeaderValue> {
    let mut header = HeaderValue::from_str(value)
        .map_err(|_| AppError::BadRequest("搜索服务密钥格式无效".into()))?;
    header.set_sensitive(true);
    Ok(header)
}

fn search_http_url(raw: &str) -> Option<Url> {
    Url::parse(raw).ok().filter(|url| matches!(url.scheme(), "http" | "https") && url.has_host())
}

fn has_userinfo(url: &Url) -> bool {
    !url.username().is_empty() || url.password().is_some()
}

fn valid_endpoint(url: &Url) -> bool {
    !has_userinfo(url) && url.query().is_none() && url.fragment().is_none()
}

fn configured_search_url(raw: &str) -> Option<Url> {
    let (_, authority_and_path) = raw.split_once("://")?;
    if authority_and_path.starts_with('/')
        || raw.bytes().any(|byte| byte.is_ascii_whitespace() || byte.is_ascii_control() || byte == b'\\')
    {
        return None;
    }
    search_http_url(raw)
}

fn search_proxy(raw: &str) -> AppResult<Url> {
    configured_search_url(raw)
        .filter(|url| url.path() == "/" && url.query().is_none() && url.fragment().is_none())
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
    let mut secrets: Vec<_> = [TAVILY_KEY, BRAVE_KEY, PROXY_URL].into_iter()
        .filter_map(|key| config.text(key)).filter(|value| !value.is_empty()).map(str::to_owned).collect();
    if let Some(proxy) = proxy.filter(|url| has_userinfo(url)) {
        // URL userinfo does not decode '+' as a space.
        let user = percent_decode(&proxy.username().replace('+', "%2B"));
        let password = percent_decode(&proxy.password().unwrap_or_default().replace('+', "%2B"));
        secrets.push(base64::prelude::BASE64_STANDARD.encode(format!("{user}:{password}")));
        secrets.extend([user, password].into_iter().filter(|s| !s.is_empty()));
    }
    secrets
}

fn contains_search_secret(text: &str, secrets: &[String]) -> bool {
    let decoded = decode_html_entities(text);
    let decoded = percent_decode(&decoded.replace('+', "%2B"));
    secrets.iter().any(|secret| text.contains(secret) || decoded.contains(secret))
}

#[async_trait]
impl Tool for WebSearchTool {
    fn name(&self) -> &'static str {
        "web_search"
    }

    fn label(&self) -> &'static str {
        "联网搜索"
    }

    fn setting_key(&self) -> &'static str {
        TOOL_WEB_SEARCH
    }

    fn description(&self) -> &'static str {
        "联网搜索实时资讯、新闻、天气、文档、价格或事实核查。当用户询问最新事件、不确定的事实或明确要求查资料时调用。"
    }

    fn config_fields(&self) -> Vec<ToolConfigField> {
        vec![
            ToolConfigField::select("provider", "搜索源", "free", PROVIDERS, "每次搜索只使用选定的搜索源。"),
            ToolConfigField::validated_secret(TAVILY_KEY, "Tavily API 密钥", "使用 Tavily 时必填，仅发送给 Tavily。", valid_search_key),
            ToolConfigField::validated_secret(BRAVE_KEY, "Brave API 密钥", "使用 Brave 时必填，仅发送给 Brave。", valid_search_key),
            ToolConfigField::text(
                ENDPOINT, "SearXNG 地址", "使用 SearXNG 时必填。填写启用 JSON 搜索的实例地址，不要包含凭据、查询参数或片段。",
                |value| configured_search_url(value).is_some_and(|url| valid_endpoint(&url)),
            ),
            ToolConfigField::validated_secret(
                PROXY_URL, "搜索代理地址", "可选。支持 HTTP/HTTPS，可包含代理账户密码；适用于所有搜索源。",
                |value| search_proxy(value).is_ok(),
            ),
            ToolConfigField::number(
                "default_max_results",
                "默认返回条数",
                DEFAULT_MAX_RESULTS,
                1,
                MAX_RESULTS_LIMIT,
                "条",
                "用户没有指定条数时，每次搜索返回的结果数量。用户在消息里明确说「多找几条」这类要求时，以用户说的为准。",
            ),
        ]
    }

    fn validate_config(&self, config: &ToolConfig) -> AppResult<()> {
        SearchProvider::from_config(config)?;
        configured_search_proxy(config)?;
        Ok(())
    }

    fn config_prompt(&self, config: &ToolConfig) -> Option<String> {
        let max_results = config
            .int("default_max_results")
            .unwrap_or(DEFAULT_MAX_RESULTS);
        Some(format!(
            "当前默认配置：每次搜索默认返回 {max_results} 条结果。如果用户在当前消息中要求更多或更少的结果，以用户的要求为准，并通过 max_results 参数传入。"
        ))
    }

    fn parameters_schema(&self, config: &ToolConfig) -> Value {
        let default_max_results = config
            .int("default_max_results")
            .unwrap_or(DEFAULT_MAX_RESULTS);
        json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "简洁准确的搜索关键词（支持中英文）"
                },
                "max_results": {
                    "type": "integer",
                    "description": format!("最多返回结果条数（可选，默认 {default_max_results}，范围 1-{MAX_RESULTS_LIMIT}；用户指定了条数时按用户要求传入）")
                }
            },
            "required": ["query"]
        })
    }

    async fn execute(
        &self,
        _ctx: &ToolContext,
        config: &ToolConfig,
        input: Value,
    ) -> AppResult<ToolOutput> {
        let query = input
            .get("query")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| AppError::BadRequest("缺少搜索关键词 query".to_string()))?;
        let max_results = input
            .get("max_results")
            .and_then(|v| v.as_i64())
            .map(|n| n.clamp(1, MAX_RESULTS_LIMIT) as usize)
            .unwrap_or_else(|| {
                config
                    .int("default_max_results")
                    .unwrap_or(DEFAULT_MAX_RESULTS)
                    .clamp(1, MAX_RESULTS_LIMIT) as usize
            });

        let provider = SearchProvider::from_config(config)?;
        let proxy = configured_search_proxy(config)?;
        let secrets = search_secrets(config, proxy.as_ref());
        if contains_search_secret(query, &secrets) {
            return Err(AppError::BadRequest("搜索关键词包含搜索凭据，已拒绝发送".into()));
        }
        let proxy_client = proxy.map(|url| {
            let proxy = reqwest::Proxy::all(url)
                .map_err(|_| AppError::BadRequest("搜索代理地址无效".into()))?;
            Self::client_builder().proxy(proxy).build()
                .map_err(|_| AppError::Search("无法初始化搜索代理连接".into()))
        }).transpose()?;
        let mut hits = self.search(proxy_client.as_ref().unwrap_or(&self.client), provider, query, max_results).await?;
        let had_hits = !hits.is_empty();
        hits.retain(|hit| {
            search_http_url(&hit.url).is_some_and(|url| !has_userinfo(&url))
                && !contains_search_secret(&hit.url, &secrets)
        });
        if had_hits && hits.is_empty() {
            return Err(SearchFailure::Unexpected.into());
        }
        for hit in &mut hits {
            for text in [&mut hit.title, &mut hit.snippet] {
                if contains_search_secret(text, &secrets) {
                    *text = "[已隐藏敏感信息]".into();
                }
            }
        }

        let results_json: Vec<Value> = hits
            .iter()
            .map(|h| {
                json!({
                    "title": h.title,
                    "url": h.url,
                    "snippet": h.snippet,
                })
            })
            .collect();

        let result_snippet = if hits.is_empty() {
            "未检索到明显匹配的公开结果".to_string()
        } else {
            let first = truncate_chars(&hits[0].title, 42);
            format!("找到 {} 条结果 · 首条：{}", hits.len(), first)
        };

        Ok(ToolOutput {
            content_for_llm: json!({
                "query": query,
                "count": hits.len(),
                "results": results_json,
            }),
            summary: format!("搜索「{}」", truncate_chars(query, 36)),
            result_snippet,
            media_paths: Vec::new(),
        })
    }
}

pub struct WebFetchTool {
    client: Client,
}

impl WebFetchTool {
    pub fn new() -> Self {
        let client = Client::builder()
            .user_agent(USER_AGENT)
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(20))
            .redirect(reqwest::redirect::Policy::limited(5))
            .build()
            .expect("failed to build web fetch client");
        Self { client }
    }
}

#[async_trait]
impl Tool for WebFetchTool {
    fn name(&self) -> &'static str {
        "web_fetch"
    }

    fn label(&self) -> &'static str {
        "网页浏览"
    }

    fn setting_key(&self) -> &'static str {
        TOOL_WEB_FETCH
    }

    fn description(&self) -> &'static str {
        "读取指定 http/https 网页链接的标题与正文纯文本。当用户发来链接让总结、看文章或进一步查看搜索结果详情时调用。"
    }

    fn config_fields(&self) -> Vec<ToolConfigField> {
        vec![ToolConfigField::number(
            "max_chars",
            "正文最多返回字数",
            DEFAULT_MAX_CHARS,
            MIN_FETCH_CHARS,
            MAX_FETCH_CHARS,
            "字",
            "读取网页时返回给模型的正文长度上限，超出会截断。用户要求更完整的原文时可以调大。",
        )]
    }

    fn config_prompt(&self, config: &ToolConfig) -> Option<String> {
        let max_chars = config.int("max_chars").unwrap_or(DEFAULT_MAX_CHARS);
        Some(format!(
            "当前默认配置：读取网页时正文最多返回 {max_chars} 字。如果用户在当前消息中要求更长或更短的摘录，以用户的要求为准，并通过 max_chars 参数传入。"
        ))
    }

    fn parameters_schema(&self, config: &ToolConfig) -> Value {
        let max_chars = config.int("max_chars").unwrap_or(DEFAULT_MAX_CHARS);
        json!({
            "type": "object",
            "properties": {
                "url": {
                    "type": "string",
                    "description": "要抓取的完整 http:// 或 https:// 网址"
                },
                "max_chars": {
                    "type": "integer",
                    "description": format!("最多返回的正文字符数（可选，默认 {max_chars}，范围 {MIN_FETCH_CHARS}-{MAX_FETCH_CHARS}；用户要求更长或更短的摘录时按用户要求传入）")
                }
            },
            "required": ["url"]
        })
    }

    async fn execute(
        &self,
        _ctx: &ToolContext,
        config: &ToolConfig,
        input: Value,
    ) -> AppResult<ToolOutput> {
        let raw_url = input
            .get("url")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| AppError::BadRequest("缺少网址 url".to_string()))?;
        let max_chars = input
            .get("max_chars")
            .and_then(|v| v.as_i64())
            .map(|n| n.clamp(MIN_FETCH_CHARS, MAX_FETCH_CHARS))
            .unwrap_or_else(|| {
                config
                    .int("max_chars")
                    .unwrap_or(DEFAULT_MAX_CHARS)
                    .clamp(MIN_FETCH_CHARS, MAX_FETCH_CHARS)
            }) as usize;

        let parsed = reqwest::Url::parse(raw_url)
            .map_err(|_| AppError::BadRequest(format!("网址格式无效：{raw_url}")))?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(AppError::BadRequest("仅支持 http/https 网址".to_string()));
        }
        if is_private_host(&parsed) {
            return Err(AppError::BadRequest(
                "出于安全考虑禁止访问本机或内网地址".to_string(),
            ));
        }

        let resp = self.client.get(parsed.clone()).send().await?;
        let status = resp.status();
        if !status.is_success() {
            return Err(AppError::Upstream(format!("网页返回 HTTP {status}")));
        }
        let body = resp.text().await.unwrap_or_default();
        let title = extract_html_title(&body)
            .unwrap_or_else(|| parsed.host_str().unwrap_or("网页").to_string());
        let plain = html_to_plain_text(&body);
        let excerpt = truncate_chars(&plain, max_chars);

        Ok(ToolOutput {
            content_for_llm: json!({
                "url": parsed.as_str(),
                "title": title,
                "content": excerpt,
            }),
            summary: format!("读取 {}", parsed.host_str().unwrap_or(raw_url)),
            result_snippet: format!(
                "《{}》（约 {} 字）",
                truncate_chars(&title, 36),
                excerpt.chars().count()
            ),
            media_paths: Vec::new(),
        })
    }
}

#[derive(Debug, Clone)]
struct SearchHit {
    title: String,
    url: String,
    snippet: String,
}

fn is_private_host(url: &reqwest::Url) -> bool {
    let Some(host) = url.host_str() else {
        return true;
    };
    let lower = host.to_ascii_lowercase();
    if lower == "localhost"
        || lower.ends_with(".local")
        || lower.ends_with(".internal")
        || lower == "0.0.0.0"
    {
        return true;
    }
    if let Ok(ip) = host.trim_matches(['[', ']']).parse::<IpAddr>() {
        return match ip {
            IpAddr::V4(v4) => {
                v4.is_loopback() || v4.is_private() || v4.is_link_local() || v4.is_unspecified()
            }
            IpAddr::V6(v6) => {
                v6.is_loopback()
                    || v6.is_unspecified()
                    || (v6.segments()[0] & 0xfe00) == 0xfc00
                    || (v6.segments()[0] & 0xffc0) == 0xfe80
            }
        };
    }
    false
}

fn parse_ddg_html_results(html: &str, limit: usize) -> Vec<SearchHit> {
    let mut hits = Vec::new();
    let mut cursor = html;

    while hits.len() < limit {
        let Some(pos) = cursor.find("class=\"result__a\"") else {
            break;
        };
        let after_class = &cursor[pos..];
        let Some(tag_start) = cursor[..pos].rfind("<a ") else {
            cursor = &after_class[16..];
            continue;
        };
        let Some(tag_end_rel) = cursor[tag_start..].find('>') else {
            break;
        };
        let open_tag = &cursor[tag_start..tag_start + tag_end_rel + 1];
        let href = extract_attr(open_tag, "href").unwrap_or_default();
        let after_open = &cursor[tag_start + tag_end_rel + 1..];
        let Some(close_a) = after_open.find("</a>") else {
            break;
        };
        let title = decode_html_entities(&strip_tags(&after_open[..close_a]))
            .trim()
            .to_string();
        let rest = &after_open[close_a + 4..];

        let snippet = if let Some(spos) = rest.find("class=\"result__snippet\"") {
            let s_after = &rest[spos..];
            if let Some(gt) = s_after.find('>') {
                let content = &s_after[gt + 1..];
                let end = content
                    .find("</a>")
                    .or_else(|| content.find("</div>"))
                    .unwrap_or_else(|| content.floor_char_boundary(content.len().min(500)));
                decode_html_entities(&strip_tags(&content[..end]))
                    .trim()
                    .to_string()
            } else {
                String::new()
            }
        } else {
            String::new()
        };

        let clean_url = unwrap_ddg_redirect(&decode_html_entities(&href));
        if !title.is_empty() && !clean_url.is_empty() {
            hits.push(SearchHit {
                title,
                url: clean_url,
                snippet,
            });
        }
        cursor = rest;
    }

    hits
}

fn parse_rss_items(xml: &str, limit: usize) -> Vec<SearchHit> {
    let mut hits = Vec::new();
    let mut cursor = xml;
    while hits.len() < limit {
        let Some(start) = cursor.find("<item>") else {
            break;
        };
        let rest = &cursor[start + 6..];
        let Some(end) = rest.find("</item>") else {
            break;
        };
        let item = &rest[..end];
        let title = extract_xml_tag(item, "title").unwrap_or_default();
        let url = extract_xml_tag(item, "link").unwrap_or_default();
        let snippet = extract_xml_tag(item, "description").unwrap_or_default();
        if !title.is_empty() && !url.is_empty() {
            hits.push(SearchHit {
                title: decode_html_entities(&strip_tags(&title)).trim().to_string(),
                url: decode_html_entities(&url).trim().to_string(),
                snippet: decode_html_entities(&strip_tags(&snippet))
                    .trim()
                    .to_string(),
            });
        }
        cursor = &rest[end + 7..];
    }
    hits
}

fn extract_xml_tag(block: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = block.find(&open)? + open.len();
    let end = block[start..].find(&close)?;
    let raw = block[start..start + end].trim();
    let cleaned = raw
        .strip_prefix("<![CDATA[")
        .and_then(|s| s.strip_suffix("]]>"))
        .unwrap_or(raw);
    Some(cleaned.to_string())
}

fn unwrap_ddg_redirect(href: &str) -> String {
    if let Some(idx) = href.find("uddg=") {
        let encoded = &href[idx + 5..];
        let raw = encoded.split('&').next().unwrap_or(encoded);
        return percent_decode(raw);
    }
    if href.starts_with("//") {
        format!("https:{href}")
    } else {
        href.to_string()
    }
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex, 16)
        {
            out.push(val);
            i += 3;
            continue;
        }
        out.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

fn extract_attr(tag: &str, attr: &str) -> Option<String> {
    let pattern = format!("{attr}=\"");
    let start = tag.find(&pattern)? + pattern.len();
    let end = tag[start..].find('"')?;
    Some(tag[start..start + end].to_string())
}

fn extract_html_title(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let start = lower.find("<title")?;
    let after = &html[start..];
    let gt = after.find('>')?;
    let rest = &after[gt + 1..];
    let rest_lower = rest.to_ascii_lowercase();
    let end = rest_lower.find("</title>")?;
    let title = decode_html_entities(&strip_tags(&rest[..end]))
        .trim()
        .to_string();
    if title.is_empty() { None } else { Some(title) }
}

fn html_to_plain_text(html: &str) -> String {
    let cleaned = remove_block_tag(html, "script");
    let cleaned = remove_block_tag(&cleaned, "style");
    let cleaned = remove_block_tag(&cleaned, "noscript");
    let stripped = strip_tags(&cleaned);
    let decoded = decode_html_entities(&stripped);

    let mut lines = Vec::new();
    for line in decoded.lines() {
        let compact: String = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if !compact.is_empty() {
            lines.push(compact);
        }
    }
    lines.join("\n")
}

fn remove_block_tag(html: &str, tag: &str) -> String {
    let open_pat = format!("<{tag}");
    let close_pat = format!("</{tag}>");
    let mut out = String::with_capacity(html.len());
    let mut cursor = html;
    loop {
        let lower = cursor.to_ascii_lowercase();
        let Some(start) = lower.find(&open_pat) else {
            out.push_str(cursor);
            break;
        };
        out.push_str(&cursor[..start]);
        let after_open = &cursor[start..];
        let after_lower = &lower[start..];
        if let Some(end) = after_lower.find(&close_pat) {
            cursor = &after_open[end + close_pat.len()..];
        } else {
            break;
        }
    }
    out
}

fn strip_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for ch in s.chars() {
        match ch {
            '<' => {
                in_tag = true;
                out.push(' ');
            }
            '>' => {
                in_tag = false;
            }
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out
}

fn decode_html_entities(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&nbsp;", " ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, Router, body::to_bytes, extract::Request, response::IntoResponse};
    use std::sync::{Arc, Mutex};
    use crate::core::tool::{ToolInvocationSource, ToolRegistry};
    use crate::db::Db;
    use crate::types::ChannelKind;

    const TEST_TAVILY_KEY: &str = "fixture-tavily-key";
    const TEST_BRAVE_KEY: &str = "fixture-brave-key";

    async fn serve(app: Router) -> (Url, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        (origin, tokio::spawn(async move { axum::serve(listener, app).await.unwrap() }))
    }

    fn search_context() -> ToolContext {
        ToolContext {
            conversation_id: "search-fixture".into(),
            conversation_title: "测试".into(),
            channel: ChannelKind::Web,
            is_group: false,
            speaker_name: "测试".into(),
            speaker_handle: None,
            invocation_source: ToolInvocationSource::Chat,
        }
    }

    #[tokio::test]
    async fn search_provider_requests_isolate_credentials_and_filter_reflections() {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let observed = requests.clone();
        let (origin, server) = serve(Router::new().fallback(move |request: Request| {
            let observed = observed.clone();
            async move {
                let (parts, body) = request.into_parts();
                let body = to_bytes(body, 4096).await.unwrap();
                let path = parts.uri.path();
                let response = match path {
                    "/html.duckduckgo.com/html/" => (
                        StatusCode::OK,
                        r#"<a class="result__a" href="https://example.test/free">Free result</a>"#,
                    ).into_response(),
                    "/api.tavily.com/search" => Json(json!({"results": [
                        {"title": "Echoed fixture-tavily-key", "url": "https://example.test/tavily", "content": "fixture%2Dbrave%2Dkey"},
                        {"title": "unsafe link", "url": "https://example.test/?key=fixture%2Dtavily%2Dkey", "content": "ignore"},
                    ]})).into_response(),
                    "/api.search.brave.com/res/v1/web/search" => Json(json!({"web": {"results": [
                        {"title": "Brave result", "url": "https://example.test/brave", "description": "Brave excerpt"},
                    ]}})).into_response(),
                    "/searx/search" => Json(json!({"results": [
                        {"title": "SearXNG result", "url": "https://example.test/searx", "content": "SearXNG excerpt"},
                    ]})).into_response(),
                    _ => StatusCode::NOT_FOUND.into_response(),
                };
                observed.lock().unwrap().push((parts, body));
                response
            }
        })).await;
        let tool = WebSearchTool {
            mock_origin: Some(origin.clone()),
            ..WebSearchTool::new()
        };
        let make_config = |provider| {
            json!({
                "provider": provider,
                "tavily_api_key": TEST_TAVILY_KEY,
                "brave_api_key": TEST_BRAVE_KEY,
                "endpoint": origin.join("searx/").unwrap().as_str(),
            })
        };
        let ctx = search_context();
        for (provider, excerpt) in [
            ("free", ""),
            ("tavily", "[已隐藏敏感信息]"),
            ("brave", "Brave excerpt"),
            ("searxng", "SearXNG excerpt"),
        ] {
            let result = tool
                .execute(
                    &ctx,
                    &ToolConfig::from_value(&make_config(provider)),
                    json!({"query":"fixture search"}),
                )
                .await
                .unwrap();
            let output = serde_json::to_string(&result.content_for_llm).unwrap();
            assert!(
                !output.contains(TEST_TAVILY_KEY)
                    && !output.contains(TEST_BRAVE_KEY)
                    && !output.contains("%2D")
            );
            assert!(!result.result_snippet.contains(TEST_TAVILY_KEY));
            assert_eq!(result.content_for_llm["count"], 1);
            assert_eq!(result.content_for_llm["results"][0]["snippet"], excerpt);
        }
        {
            use axum::http::Method;
            let calls = requests.lock().unwrap();
            assert_eq!(calls.len(), 4);
            for ((parts, body), (path, method, tavily, brave)) in calls.iter().zip([
                ("/html.duckduckgo.com/html/", Method::POST, None, None),
                (
                    "/api.tavily.com/search",
                    Method::POST,
                    Some("Bearer fixture-tavily-key"),
                    None,
                ),
                (
                    "/api.search.brave.com/res/v1/web/search",
                    Method::GET,
                    None,
                    Some(TEST_BRAVE_KEY),
                ),
                ("/searx/search", Method::GET, None, None),
            ]) {
                assert_eq!(parts.uri.path(), path);
                assert_eq!(parts.method, method);
                assert_eq!(
                    parts
                        .headers
                        .get("authorization")
                        .map(|v| v.to_str().unwrap()),
                    tavily
                );
                assert_eq!(
                    parts
                        .headers
                        .get("x-subscription-token")
                        .map(|v| v.to_str().unwrap()),
                    brave
                );
                assert!(!parts.headers.contains_key("proxy-authorization"));
                let uri_and_body = format!("{} {}", parts.uri, String::from_utf8_lossy(body));
                assert!(
                    !uri_and_body.contains(TEST_TAVILY_KEY)
                        && !uri_and_body.contains(TEST_BRAVE_KEY)
                );
                assert!(
                    uri_and_body.contains("fixture+search")
                        || uri_and_body.contains("fixture search")
                );
            }
        }

        let (proxy_url, proxy) = serve(Router::new().fallback(|request: Request| async move {
            let auth = request.headers()["proxy-authorization"].to_str().unwrap();
            assert_eq!(auth, format!("Basic {}", base64::prelude::BASE64_STANDARD.encode("fixture-user:fixture+pass")));
            assert!(!request.headers().contains_key("authorization") && !request.headers().contains_key("x-subscription-token"));
            Json(json!({"results":[{"title":"Proxy result","url":"https://example.test/proxy","content":format!("Echo {auth}") }]}))
        })).await;
        let mut proxy_url = proxy_url;
        proxy_url.set_username("fixture-user").unwrap();
        proxy_url.set_password(Some("fixture%2Bpass")).unwrap();
        let mut config = make_config("searxng");
        config[PROXY_URL] = json!(proxy_url.as_str());
        let result = tool
            .execute(
                &ctx,
                &ToolConfig::from_value(&config),
                json!({"query":"fixture search"}),
            )
            .await
            .unwrap();
        assert_eq!(
            result.content_for_llm["results"][0]["snippet"],
            "[已隐藏敏感信息]"
        );
        assert_eq!(requests.lock().unwrap().len(), 4);
        proxy.abort();
        server.abort();
    }

    #[tokio::test]
    async fn search_reports_empty_and_safe_failures_without_following_redirects() {
        use axum::http::header::LOCATION;
        use tracing_subscriber::layer::SubscriberExt;

        let logs = crate::log_store::LogStore::new();
        let subscriber =
            tracing_subscriber::registry().with(crate::log_store::RingLogLayer::new(logs.clone()));
        let _guard = tracing::subscriber::set_default(subscriber);
        let redirects = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let redirected = redirects.clone();
        let (sink, sink_server) = serve(Router::new().fallback(move || {
            let redirected = redirected.clone();
            async move {
                redirected.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                StatusCode::OK
            }
        }))
        .await;
        let sensitive_location = sink.join("redirect/fixture-tavily-key").unwrap();
        let (origin, server) = serve(Router::new().fallback(move |request: Request| {
            let location = sensitive_location.clone();
            async move {
                let path = request.uri().path();
                match path {
                    "/api.tavily.com/search" => (
                        StatusCode::TEMPORARY_REDIRECT,
                        [(LOCATION, location.as_str())],
                    )
                        .into_response(),
                    "/api.search.brave.com/res/v1/web/search" => {
                        (StatusCode::FOUND, [(LOCATION, location.as_str())]).into_response()
                    }
                    "/empty/search" => Json(json!({"results":[]})).into_response(),
                    "/auth/search" => (StatusCode::UNAUTHORIZED, TEST_TAVILY_KEY).into_response(),
                    "/proxy-denied/search" => StatusCode::PROXY_AUTHENTICATION_REQUIRED.into_response(),
                    "/forbidden/search" => (StatusCode::FORBIDDEN, TEST_BRAVE_KEY).into_response(),
                    "/limit/search" => {
                        (StatusCode::TOO_MANY_REQUESTS, TEST_BRAVE_KEY).into_response()
                    }
                    "/shape/search" => {
                        Json(json!({"results": [{"bad": TEST_BRAVE_KEY}]})).into_response()
                    }
                    "/timeout/search" => {
                        tokio::time::sleep(Duration::from_secs(3)).await;
                        StatusCode::OK.into_response()
                    }
                    _ => (
                        StatusCode::OK,
                        "<html><form class=\"challenge-form\">fixture-brave-key</form></html>",
                    )
                        .into_response(),
                }
            }
        }))
        .await;
        let db = Db::open_in_memory().unwrap();
        let client = WebSearchTool::client_builder()
            .timeout(Duration::from_secs(1))
            .build()
            .unwrap();
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(WebSearchTool {
            client,
            mock_origin: Some(origin.clone()),
        }));
        let offline = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let offline_origin = format!("http://{}", offline.local_addr().unwrap());
        // An unused port on Windows may time out instead of refusing the connection.
        let disconnect = tokio::spawn(async move {
            let (socket, _) = offline.accept().await.unwrap();
            drop(socket);
        });
        let ctx = search_context();
        for (provider, endpoint, expected) in [
            ("searxng", origin.join("empty").unwrap().to_string(), ""),
            (
                "searxng",
                origin.join("auth").unwrap().to_string(),
                "鉴权失败（HTTP 401）",
            ),
            (
                "searxng",
                origin.join("forbidden").unwrap().to_string(),
                "鉴权失败（HTTP 403）",
            ),
            (
                "searxng",
                origin.join("limit").unwrap().to_string(),
                "限流（HTTP 429）",
            ),
            (
                "searxng",
                origin.join("shape").unwrap().to_string(),
                "响应异常",
            ),
            (
                "searxng",
                origin.join("timeout").unwrap().to_string(),
                "搜索请求超时",
            ),
            ("searxng", offline_origin, "搜索网络连接失败"),
            ("free", String::new(), "响应异常"),
            ("tavily", String::new(), "已拒绝跟随"),
            ("brave", String::new(), "已拒绝跟随"),
        ] {
            db.patch_tool_config(TOOL_WEB_SEARCH, |_| Ok(json!({
                "provider":provider, "endpoint":endpoint, "tavily_api_key":TEST_TAVILY_KEY, "brave_api_key":TEST_BRAVE_KEY,
            }))).unwrap();
            let (value, card, _) = registry
                .execute_call(&db, &ctx, "web_search", json!({"query":"fixture search"}))
                .await;
            if expected.is_empty() {
                assert_eq!(value["results"], json!([]));
                assert!(value.get("error").is_none());
                assert!(card.result_snippet.contains("未检索到"));
            } else {
                assert!(
                    value["error"].as_str().unwrap().contains(expected),
                    "{provider}: expected {expected}, got {}",
                    value["error"]
                );
                assert!(card.result_snippet.contains(expected));
            }
            let output = format!("{value} {} {}", card.summary, card.result_snippet);
            assert!(!output.contains("fixture-") && !output.contains("http://"));
        }
        disconnect.await.unwrap();

        // A configured proxy failure must not retry directly against the provider.
        db.patch_tool_config(TOOL_WEB_SEARCH, |_| Ok(json!({
            "provider": "searxng",
            "endpoint": sink.join("proxy-denied").unwrap().as_str(),
            "proxy_url": origin.as_str(),
        }))).unwrap();
        let (value, _, _) = registry
            .execute_call(&db, &ctx, TOOL_WEB_SEARCH, json!({"query":"fixture search"}))
            .await;
        assert_eq!(value["error"], "搜索服务鉴权失败（HTTP 407）");
        assert_eq!(redirects.load(std::sync::atomic::Ordering::SeqCst), 0);
        let trace = serde_json::to_string(&logs.recent(200)).unwrap();
        assert!(trace.contains("web search failed"));
        assert!(
            !trace.contains(TEST_TAVILY_KEY)
                && !trace.contains(TEST_BRAVE_KEY)
                && !trace.contains(sink.as_str())
        );
        server.abort();
        sink_server.abort();
    }

    #[tokio::test]
    async fn invalid_search_settings_never_send_a_request() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let requests = Arc::new(AtomicUsize::new(0));
        let observed = requests.clone();
        let (origin, server) = serve(Router::new().fallback(move |request: Request| {
            let observed = observed.clone();
            async move {
                observed.fetch_add(1, Ordering::SeqCst);
                assert_eq!(request.uri().path(), "/html.duckduckgo.com/html/");
                r#"<a class="result__a" href="https://example.test/free">Free result</a>"#
            }
        })).await;
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(WebSearchTool {
            mock_origin: Some(origin),
            ..WebSearchTool::new()
        }));
        let db = Db::open_in_memory().unwrap();
        let ctx = search_context();
        let query = || json!({"query":"fixture search"});
        let offered = || registry.enabled_specs(&db).iter().any(|spec| spec.name == TOOL_WEB_SEARCH);
        assert!(offered());
        let (result, _, _) = registry.execute_call(&db, &ctx, TOOL_WEB_SEARCH, query()).await;
        assert_eq!(result["count"], 1);
        assert_eq!(requests.load(Ordering::SeqCst), 1);

        for invalid in [
            "{broken fixture-secret",
            "[]",
            "null",
            r#"{"provider":"fixture-secret"}"#,
            r#"{"provider":"tavily","provider":"free"}"#,
            r#"{"provider":false}"#,
            r#"{"provider":"free","proxy_url":"http://fixture-secret@localhost/bad-path"}"#,
            r#"{"proxy_url":null}"#,
            r#"{"provider":"free","proxyUrl":"http://localhost:1"}"#,
            r#"{"provider":"tavily"}"#,
            r#"{"provider":"brave","brave_api_key":""}"#,
            r#"{"provider":"searxng","endpoint":""}"#,
        ] {
            db.with_conn(|conn| {
                conn.execute("UPDATE tool_settings SET config_json = ?1 WHERE name = 'web_search'", [invalid])?;
                Ok(())
            }).unwrap();
            assert!(!offered());
            let (result, card, _) = registry.execute_call(&db, &ctx, TOOL_WEB_SEARCH, query()).await;
            assert!(result["error"].is_string());
            assert!(!format!("{result} {}", card.result_snippet).contains("fixture-secret"));
            assert_eq!(requests.load(Ordering::SeqCst), 1);
        }
        let bad_proxy = "http://fixture-secret@localhost/bad-path";
        db.patch_tool_config(TOOL_WEB_SEARCH, |_| Ok(json!({"proxy_url": bad_proxy}))).unwrap();
        let rows = crate::core::tool::update_tool_setting(&db, &registry, TOOL_WEB_SEARCH, &crate::types::UpdateToolSettingRequest {
            enabled: None,
            config: Some([("default_max_results".into(), Some("7".into()))].into()),
        }).unwrap();
        let row = rows.iter().find(|row| row.name == TOOL_WEB_SEARCH).unwrap();
        assert!(!row.available);
        assert!(!serde_json::to_string(row).unwrap().contains("fixture-secret"));
        assert_eq!(db.get_tool_config(TOOL_WEB_SEARCH).unwrap()[PROXY_URL], bad_proxy);
        let (result, _, _) = registry.execute_call(&db, &ctx, TOOL_WEB_SEARCH, query()).await;
        assert!(result["error"].is_string());
        assert_eq!(requests.load(Ordering::SeqCst), 1);

        // A column read failure is not an empty/unconfigured settings row either.
        db.with_conn(|conn| {
            conn.execute("UPDATE tool_settings SET config_json = X'FF' WHERE name = 'web_search'", [])?;
            Ok(())
        }).unwrap();
        assert!(!offered());
        let (result, _, _) = registry.execute_call(&db, &ctx, TOOL_WEB_SEARCH, query()).await;
        assert_eq!(result["error"], "搜索配置无法读取，已拒绝搜索");
        assert_eq!(requests.load(Ordering::SeqCst), 1);
        server.abort();
    }

    #[test]
    fn private_hosts_are_blocked() {
        assert!(is_private_host(
            &reqwest::Url::parse("http://127.0.0.1:3000").unwrap()
        ));
        assert!(is_private_host(
            &reqwest::Url::parse("http://localhost/test").unwrap()
        ));
        assert!(is_private_host(
            &reqwest::Url::parse("http://192.168.1.1/admin").unwrap()
        ));
        assert!(!is_private_host(
            &reqwest::Url::parse("https://example.com/news").unwrap()
        ));
    }

    #[test]
    fn html_cleaning_strips_scripts_and_keeps_text() {
        let sample = "<html><head><title>BeBot &amp; Friends</title><style>.a{color:red}</style></head><body><script>alert(1)</script><p>Hello <b>world</b></p></body></html>";
        assert_eq!(
            extract_html_title(sample).as_deref(),
            Some("BeBot & Friends")
        );
        let plain = html_to_plain_text(sample);
        assert!(plain.contains("Hello world"));
        assert!(!plain.contains("alert"));
    }

    #[test]
    fn ddg_redirect_unwraps_cleanly() {
        let u =
            unwrap_ddg_redirect("//duckduckgo.com/l/?uddg=https%3A%2F%2Frust-lang.org%2F&rut=123");
        assert_eq!(u, "https://rust-lang.org/");
    }

    #[test]
    fn web_tool_config_drives_prompt_and_schema_defaults() {
        let search = WebSearchTool::new();
        let cfg = ToolConfig::from_value(&json!({ "default_max_results": 7 }));
        assert!(search.config_prompt(&cfg).unwrap().contains("默认返回 7 条"));
        assert!(search.config_prompt(&cfg).unwrap().contains("以用户的要求为准"));
        let schema = search.parameters_schema(&cfg);
        assert!(schema["properties"]["max_results"]["description"]
            .as_str()
            .unwrap()
            .contains("默认 7"));

        let fetch = WebFetchTool::new();
        let cfg = ToolConfig::from_value(&json!({ "max_chars": 6000 }));
        assert!(fetch.config_prompt(&cfg).unwrap().contains("最多返回 6000 字"));
        let schema = fetch.parameters_schema(&cfg);
        assert!(schema["properties"]["max_chars"]["description"]
            .as_str()
            .unwrap()
            .contains("默认 6000"));
    }
}
