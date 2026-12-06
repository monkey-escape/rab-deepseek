//! `web_search` 后端：SearXNG、Brave、Tavily、Firecrawl。
//!
//! 后端按显式配置或环境变量选择；未配置时返回可操作的错误，而不是
//! 静默退化为网页抓取。Firecrawl 仅通过 HTTP 调用。

use anyhow::{Context, bail};
use reqwest::Client;
use serde_json::{Value, json};
use url::Url;

use crate::settings::Settings;

const DEFAULT_FIRECRAWL_BASE: &str = "https://api.firecrawl.dev";
const BRAVE_ENDPOINT: &str = "https://api.search.brave.com/res/v1/web/search";
const TAVILY_ENDPOINT: &str = "https://api.tavily.com/search";
const MAX_LIMIT: usize = 10;
const SNIPPET_CHARS: usize = 300;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recency {
    Day,
    Week,
    Month,
    Year,
}

impl Recency {
    pub fn parse(value: &str) -> anyhow::Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "day" => Ok(Self::Day),
            "week" => Ok(Self::Week),
            "month" => Ok(Self::Month),
            "year" => Ok(Self::Year),
            other => bail!("未知的时间范围：{other}（可选 day、week、month、year）"),
        }
    }

    fn searchxng(self) -> &'static str {
        match self {
            Self::Day => "day",
            Self::Week => "week",
            Self::Month => "month",
            Self::Year => "year",
        }
    }

    fn brave(self) -> &'static str {
        match self {
            Self::Day => "pd",
            Self::Week => "pw",
            Self::Month => "pm",
            Self::Year => "py",
        }
    }

    fn tavily_days(self) -> u64 {
        match self {
            Self::Day => 1,
            Self::Week => 7,
            Self::Month => 30,
            Self::Year => 365,
        }
    }

    fn firecrawl_tbs(self) -> &'static str {
        match self {
            Self::Day => "qdr:d",
            Self::Week => "qdr:w",
            Self::Month => "qdr:m",
            Self::Year => "qdr:y",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct SearchOptions {
    pub limit: usize,
    pub recency: Option<Recency>,
    pub site: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHit {
    pub title: String,
    pub url: String,
    pub snippet: String,
}

#[derive(Debug, Clone)]
pub enum SearchBackend {
    Searxng {
        base_url: String,
    },
    Brave {
        api_key: String,
    },
    Tavily {
        api_key: String,
    },
    Firecrawl {
        api_key: Option<String>,
        base_url: String,
    },
}

impl SearchBackend {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Searxng { .. } => "searxng",
            Self::Brave { .. } => "brave",
            Self::Tavily { .. } => "tavily",
            Self::Firecrawl { .. } => "firecrawl",
        }
    }
}

/// 进程环境中的 web 相关变量（测试可注入空实现）。
#[derive(Debug, Clone, Default)]
pub struct WebEnv {
    pub searxng_url: Option<String>,
    pub brave_api_key: Option<String>,
    pub tavily_api_key: Option<String>,
    pub firecrawl_api_key: Option<String>,
    pub firecrawl_base_url: Option<String>,
}

impl WebEnv {
    pub fn from_process() -> Self {
        fn non_empty(name: &str) -> Option<String> {
            std::env::var(name).ok().filter(|v| !v.trim().is_empty())
        }
        Self {
            searxng_url: non_empty("SEARXNG_URL"),
            brave_api_key: non_empty("BRAVE_API_KEY"),
            tavily_api_key: non_empty("TAVILY_API_KEY"),
            firecrawl_api_key: non_empty("FIRECRAWL_API_KEY"),
            firecrawl_base_url: non_empty("FIRECRAWL_BASE_URL"),
        }
    }
}

const SETUP_HINT: &str = "未配置 web_search 后端。任选其一：\n\
- 自托管 SearXNG：设置 SEARXNG_URL（需在 settings.yml 启用 json 格式）\n\
- Brave Search：设置 BRAVE_API_KEY\n\
- Tavily：设置 TAVILY_API_KEY\n\
- Firecrawl：设置 FIRECRAWL_API_KEY（自托管时另设 FIRECRAWL_BASE_URL）\n\
也可在 settings.json 的 web.searchBackend / web.searchUrl 中显式配置。";

pub fn resolve_search_backend(settings: &Settings, env: &WebEnv) -> Result<SearchBackend, String> {
    let web = settings.web.clone().unwrap_or_default();
    let explicit = web
        .search_backend
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty());

    let searxng_url = web.search_url.clone().or_else(|| env.searxng_url.clone());
    let firecrawl_base = web
        .firecrawl_base_url
        .clone()
        .or_else(|| env.firecrawl_base_url.clone())
        .unwrap_or_else(|| DEFAULT_FIRECRAWL_BASE.to_string());

    match explicit {
        Some("searxng") => searxng_url
            .map(|base_url| SearchBackend::Searxng { base_url })
            .ok_or_else(|| {
                "web.searchBackend=searxng 但缺少 web.searchUrl 或 SEARXNG_URL".to_string()
            }),
        Some("brave") => env
            .brave_api_key
            .clone()
            .map(|api_key| SearchBackend::Brave { api_key })
            .ok_or_else(|| "web.searchBackend=brave 但缺少 BRAVE_API_KEY".to_string()),
        Some("tavily") => env
            .tavily_api_key
            .clone()
            .map(|api_key| SearchBackend::Tavily { api_key })
            .ok_or_else(|| "web.searchBackend=tavily 但缺少 TAVILY_API_KEY".to_string()),
        Some("firecrawl") => Ok(SearchBackend::Firecrawl {
            api_key: env.firecrawl_api_key.clone(),
            base_url: firecrawl_base,
        }),
        Some(other) => Err(format!(
            "未知的 web.searchBackend：{other}（可选 searxng、brave、tavily、firecrawl）"
        )),
        None => {
            if let Some(base_url) = searxng_url {
                Ok(SearchBackend::Searxng { base_url })
            } else if let Some(api_key) = env.brave_api_key.clone() {
                Ok(SearchBackend::Brave { api_key })
            } else if let Some(api_key) = env.tavily_api_key.clone() {
                Ok(SearchBackend::Tavily { api_key })
            } else if env.firecrawl_api_key.is_some() || firecrawl_base != DEFAULT_FIRECRAWL_BASE {
                Ok(SearchBackend::Firecrawl {
                    api_key: env.firecrawl_api_key.clone(),
                    base_url: firecrawl_base,
                })
            } else {
                Err(SETUP_HINT.to_string())
            }
        }
    }
}

pub async fn search(
    client: &Client,
    backend: &SearchBackend,
    query: &str,
    options: &SearchOptions,
    max_bytes: usize,
) -> anyhow::Result<Vec<SearchHit>> {
    let query = query.trim();
    if query.is_empty() {
        bail!("搜索关键词不能为空");
    }
    let limit = options.limit.clamp(1, MAX_LIMIT);

    match backend {
        SearchBackend::Searxng { base_url } => {
            search_searxng(client, base_url, query, options, limit, max_bytes).await
        }
        SearchBackend::Brave { api_key } => {
            search_brave(
                client,
                BRAVE_ENDPOINT,
                api_key,
                query,
                options,
                limit,
                max_bytes,
            )
            .await
        }
        SearchBackend::Tavily { api_key } => {
            search_tavily(
                client,
                TAVILY_ENDPOINT,
                api_key,
                query,
                options,
                limit,
                max_bytes,
            )
            .await
        }
        SearchBackend::Firecrawl { api_key, base_url } => {
            search_firecrawl(
                client,
                api_key.as_deref(),
                base_url,
                query,
                options,
                limit,
                max_bytes,
            )
            .await
        }
    }
}

/// 把 `site:` 语法并入查询词；返回查询与是否需要多取结果。
fn query_with_site<'a>(query: &'a str, options: &'a SearchOptions) -> (String, bool) {
    match options
        .site
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(site) => (format!("{query} site:{site}"), true),
        None => (query.to_string(), false),
    }
}

async fn read_search_body(response: reqwest::Response, max_bytes: usize) -> anyhow::Result<String> {
    super::fetch::read_text_capped(response, max_bytes).await
}

async fn search_searxng(
    client: &Client,
    base_url: &str,
    query: &str,
    options: &SearchOptions,
    limit: usize,
    max_bytes: usize,
) -> anyhow::Result<Vec<SearchHit>> {
    let (query, overfetch) = query_with_site(query, options);
    // 站点过滤在本地执行，先多取一些再截断，避免命中被过滤成 0 条。
    let fetch_limit = if overfetch {
        (limit * 3).min(MAX_LIMIT * 3)
    } else {
        limit
    };
    let mut url = Url::parse(&format!("{}/search", base_url.trim_end_matches('/')))
        .with_context(|| format!("无效的 SearXNG 地址：{base_url}"))?;
    {
        let mut pairs = url.query_pairs_mut();
        pairs
            .append_pair("q", &query)
            .append_pair("format", "json")
            .append_pair("pageno", "1");
        if let Some(recency) = options.recency {
            pairs.append_pair("time_range", recency.searchxng());
        }
    }

    let response = client.get(url).send().await.context("SearXNG 请求失败")?;
    let status = response.status();
    let raw = read_search_body(response, max_bytes)
        .await
        .unwrap_or_default();
    if !status.is_success() {
        bail!(
            "SearXNG HTTP {}：{}（确认实例已启用 json 格式）",
            status.as_u16(),
            truncate_error(&raw)
        );
    }
    let json: Value = serde_json::from_str(&raw).context("SearXNG 返回了无效 JSON")?;
    let mut hits = parse_hits(&json, "results", fetch_limit);
    filter_site(&mut hits, options.site.as_deref());
    hits.truncate(limit);
    Ok(hits)
}

async fn search_brave(
    client: &Client,
    endpoint: &str,
    api_key: &str,
    query: &str,
    options: &SearchOptions,
    limit: usize,
    max_bytes: usize,
) -> anyhow::Result<Vec<SearchHit>> {
    let (query, _) = query_with_site(query, options);
    let mut params = vec![("q", query), ("count", limit.to_string())];
    if let Some(recency) = options.recency {
        params.push(("freshness", recency.brave().to_string()));
    }

    let response = client
        .get(endpoint)
        .header("X-Subscription-Token", api_key)
        .header("Accept", "application/json")
        .query(&params)
        .send()
        .await
        .context("Brave Search 请求失败")?;
    let status = response.status();
    let raw = read_search_body(response, max_bytes)
        .await
        .unwrap_or_default();
    if !status.is_success() {
        bail!("Brave HTTP {}：{}", status.as_u16(), truncate_error(&raw));
    }
    let json: Value = serde_json::from_str(&raw).context("Brave 返回了无效 JSON")?;
    let hits = json
        .pointer("/web/results")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|item| SearchHit {
                    title: item
                        .get("title")
                        .and_then(Value::as_str)
                        .unwrap_or("(无标题)")
                        .to_string(),
                    url: item
                        .get("url")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    snippet: clean_snippet(
                        item.get("description")
                            .and_then(Value::as_str)
                            .unwrap_or(""),
                    ),
                })
                .filter(|hit| !hit.url.is_empty())
                .take(limit)
                .collect()
        })
        .unwrap_or_default();
    Ok(hits)
}

async fn search_tavily(
    client: &Client,
    endpoint: &str,
    api_key: &str,
    query: &str,
    options: &SearchOptions,
    limit: usize,
    max_bytes: usize,
) -> anyhow::Result<Vec<SearchHit>> {
    let mut body = json!({
        "api_key": api_key,
        "query": query,
        "max_results": limit,
        "search_depth": "basic",
        "include_answer": false,
    });
    if let Some(recency) = options.recency {
        body["days"] = json!(recency.tavily_days());
    }
    if let Some(site) = options.site.as_deref().filter(|s| !s.trim().is_empty()) {
        body["include_domains"] = json!([site.trim()]);
    }

    let response = client
        .post(endpoint)
        .json(&body)
        .send()
        .await
        .context("Tavily 请求失败")?;
    let status = response.status();
    let raw = read_search_body(response, max_bytes)
        .await
        .unwrap_or_default();
    if !status.is_success() {
        bail!("Tavily HTTP {}：{}", status.as_u16(), truncate_error(&raw));
    }
    let json: Value = serde_json::from_str(&raw).context("Tavily 返回了无效 JSON")?;
    Ok(parse_hits(&json, "results", limit))
}

async fn search_firecrawl(
    client: &Client,
    api_key: Option<&str>,
    base_url: &str,
    query: &str,
    options: &SearchOptions,
    limit: usize,
    max_bytes: usize,
) -> anyhow::Result<Vec<SearchHit>> {
    let base = base_url.trim_end_matches('/');
    let endpoint = if base.ends_with("/v1") || base.ends_with("/v2") {
        format!("{base}/search")
    } else {
        format!("{base}/v2/search")
    };

    let mut body = json!({
        "query": query,
        "limit": limit,
        "sources": ["web"],
    });
    if let Some(recency) = options.recency {
        body["tbs"] = json!(recency.firecrawl_tbs());
    }
    if let Some(site) = options.site.as_deref().filter(|s| !s.trim().is_empty()) {
        body["includeDomains"] = json!([site.trim()]);
    }

    let mut request = client.post(endpoint).json(&body);
    if let Some(key) = api_key.filter(|k| !k.is_empty()) {
        request = request.bearer_auth(key);
    }
    let response = request.send().await.context("Firecrawl 搜索请求失败")?;
    let status = response.status();
    let raw = read_search_body(response, max_bytes)
        .await
        .unwrap_or_default();
    if !status.is_success() {
        bail!(
            "Firecrawl HTTP {}：{}",
            status.as_u16(),
            truncate_error(&raw)
        );
    }
    let json: Value = serde_json::from_str(&raw).context("Firecrawl 返回了无效 JSON")?;
    if json.get("success").and_then(Value::as_bool) == Some(false) {
        bail!(
            "Firecrawl 搜索失败：{}",
            json.get("error")
                .and_then(Value::as_str)
                .unwrap_or("未知错误")
        );
    }

    let items = json
        .pointer("/data/web")
        .and_then(Value::as_array)
        .or_else(|| json.get("data").and_then(Value::as_array));
    Ok(items
        .map(|items| {
            items
                .iter()
                .map(|item| SearchHit {
                    title: item
                        .get("title")
                        .and_then(Value::as_str)
                        .unwrap_or("(无标题)")
                        .to_string(),
                    url: item
                        .get("url")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    snippet: clean_snippet(
                        item.get("description")
                            .and_then(Value::as_str)
                            .unwrap_or(""),
                    ),
                })
                .filter(|hit| !hit.url.is_empty())
                .take(limit)
                .collect()
        })
        .unwrap_or_default())
}

/// 解析 `{"<field>": [{title,url,content/description}]}` 形式的结果。
fn parse_hits(json: &Value, field: &str, limit: usize) -> Vec<SearchHit> {
    json.get(field)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|item| SearchHit {
                    title: item
                        .get("title")
                        .and_then(Value::as_str)
                        .unwrap_or("(无标题)")
                        .to_string(),
                    url: item
                        .get("url")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    snippet: clean_snippet(
                        item.get("content")
                            .or_else(|| item.get("description"))
                            .and_then(Value::as_str)
                            .unwrap_or(""),
                    ),
                })
                .filter(|hit| !hit.url.is_empty())
                .take(limit)
                .collect()
        })
        .unwrap_or_default()
}

/// 有些后端不支持域名参数，统一在结果侧过滤一次。
fn filter_site(hits: &mut Vec<SearchHit>, site: Option<&str>) {
    let Some(site) = site.map(str::trim).filter(|s| !s.is_empty()) else {
        return;
    };
    hits.retain(|hit| {
        Url::parse(&hit.url)
            .ok()
            .and_then(|url| url.host_str().map(str::to_string))
            .is_some_and(|host| host == site || host.ends_with(&format!(".{site}")))
    });
}

fn clean_snippet(text: &str) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = collapsed.chars();
    let snippet: String = chars.by_ref().take(SNIPPET_CHARS).collect();
    if chars.next().is_some() {
        format!("{snippet}…")
    } else {
        snippet
    }
}

fn truncate_error(text: &str) -> String {
    let text = text.trim();
    if text.chars().count() <= 200 {
        text.to_string()
    } else {
        format!("{}…", text.chars().take(200).collect::<String>())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(title: &str, url: &str, snippet: &str) -> SearchHit {
        SearchHit {
            title: title.to_string(),
            url: url.to_string(),
            snippet: snippet.to_string(),
        }
    }

    #[test]
    fn parses_searxng_results() {
        let json = json!({
            "results": [
                {"title": "Rust", "url": "https://www.rust-lang.org/", "content": "Rust 官网"},
                {"title": "Docs", "url": "https://doc.rust-lang.org/", "content": "文档"}
            ]
        });
        let hits = parse_hits(&json, "results", 10);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].title, "Rust");
        assert_eq!(hits[0].snippet, "Rust 官网");
    }

    #[test]
    fn parses_brave_and_tavily_shapes() {
        let brave = json!({"web": {"results": [
            {"title": "B", "url": "https://example.com/b", "description": "desc"}
        ]}});
        let hits = brave
            .pointer("/web/results")
            .and_then(Value::as_array)
            .map(|items| items.len())
            .unwrap();
        assert_eq!(hits, 1);

        let tavily = json!({"results": [
            {"title": "T", "url": "https://example.com/t", "content": "content"}
        ]});
        let parsed = parse_hits(&tavily, "results", 10);
        assert_eq!(parsed[0].snippet, "content");
    }

    #[test]
    fn parses_firecrawl_grouped_and_flat_shapes() {
        let grouped = json!({"success": true, "data": {"web": [
            {"title": "F", "url": "https://example.com/f", "description": "d"}
        ]}});
        let items = grouped
            .pointer("/data/web")
            .and_then(Value::as_array)
            .unwrap();
        assert_eq!(items.len(), 1);

        let flat = json!({"success": true, "data": [
            {"title": "A", "url": "https://example.com/a", "description": "d"}
        ]});
        assert!(flat.get("data").and_then(Value::as_array).is_some());
    }

    #[test]
    fn site_filter_keeps_subdomains() {
        let mut hits = vec![
            hit("a", "https://docs.example.com/a", "x"),
            hit("b", "https://evil-example.com/b", "x"),
            hit("c", "https://example.com/c", "x"),
        ];
        filter_site(&mut hits, Some("example.com"));
        assert_eq!(hits.len(), 2);
    }

    #[test]
    fn site_option_is_folded_into_query() {
        let options = SearchOptions {
            limit: 5,
            recency: None,
            site: Some(" github.com ".into()),
        };
        let (query, overfetch) = query_with_site("rab 前缀缓存", &options);
        assert_eq!(query, "rab 前缀缓存 site:github.com");
        assert!(overfetch);

        let (query, overfetch) = query_with_site("rust", &SearchOptions::default());
        assert_eq!(query, "rust");
        assert!(!overfetch);
    }

    #[test]
    fn resolves_backend_from_env_without_explicit_setting() {
        let env = WebEnv {
            searxng_url: Some("http://127.0.0.1:8080".into()),
            brave_api_key: Some("brave".into()),
            ..WebEnv::default()
        };
        let backend = resolve_search_backend(&Settings::default(), &env).unwrap();
        assert!(matches!(backend, SearchBackend::Searxng { .. }));

        let env = WebEnv {
            brave_api_key: Some("brave".into()),
            ..WebEnv::default()
        };
        let backend = resolve_search_backend(&Settings::default(), &env).unwrap();
        assert!(matches!(backend, SearchBackend::Brave { .. }));
    }

    #[test]
    fn explicit_backend_requires_its_config() {
        let mut settings = Settings::default();
        settings.web = Some(crate::settings::WebConfig {
            search_backend: Some("brave".into()),
            ..Default::default()
        });
        let err = resolve_search_backend(&settings, &WebEnv::default()).unwrap_err();
        assert!(err.contains("BRAVE_API_KEY"));
    }

    #[test]
    fn missing_backend_gives_setup_hint() {
        let err = resolve_search_backend(&Settings::default(), &WebEnv::default()).unwrap_err();
        assert!(err.contains("SEARXNG_URL"));
        assert!(err.contains("FIRECRAWL_API_KEY"));
    }

    #[test]
    fn recency_mappings() {
        assert_eq!(Recency::parse("week").unwrap().searchxng(), "week");
        assert_eq!(Recency::parse("day").unwrap().brave(), "pd");
        assert_eq!(Recency::parse("month").unwrap().tavily_days(), 30);
        assert_eq!(Recency::parse("year").unwrap().firecrawl_tbs(), "qdr:y");
    }

    #[test]
    fn snippet_is_collapsed_and_truncated() {
        assert_eq!(clean_snippet("a\n\t b   c"), "a b c");
        let long = "字".repeat(SNIPPET_CHARS + 5);
        let snippet = clean_snippet(&long);
        assert_eq!(snippet.chars().count(), SNIPPET_CHARS + 1);
        assert!(snippet.ends_with('…'));
    }

    #[tokio::test]
    async fn searxng_backend_folds_site_and_parses_results() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let n = socket.read(&mut buf).await.unwrap();
            let _ = tx.send(String::from_utf8_lossy(&buf[..n]).to_string());
            let body = r#"{"results":[{"title":"Rust","url":"https://github.com/rust-lang/rust","content":"repo"}]}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{body}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
        });

        let client = Client::builder()
            .timeout(std::time::Duration::from_secs(5))
            .build()
            .unwrap();
        let backend = SearchBackend::Searxng {
            base_url: format!("http://{addr}"),
        };
        let options = SearchOptions {
            limit: 5,
            recency: None,
            site: Some("github.com".into()),
        };
        let hits = search(&client, &backend, "rust", &options, 4096)
            .await
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].url, "https://github.com/rust-lang/rust");

        let request = rx.await.unwrap();
        assert!(
            request.contains("site%3Agithub.com"),
            "request must carry site filter: {request}"
        );
    }

    async fn serve_json_once(body: &'static str) -> (u16, tokio::sync::oneshot::Receiver<String>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 8192];
            let n = socket.read(&mut buf).await.unwrap();
            let _ = tx.send(String::from_utf8_lossy(&buf[..n]).to_string());
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{body}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
        });
        (port, rx)
    }

    fn test_client() -> Client {
        Client::builder()
            .timeout(std::time::Duration::from_secs(5))
            .build()
            .unwrap()
    }

    fn no_filters(limit: usize) -> SearchOptions {
        SearchOptions {
            limit,
            recency: None,
            site: None,
        }
    }

    #[tokio::test]
    async fn brave_backend_sends_key_and_parses_results() {
        let (port, rx) = serve_json_once(
            r#"{"web":{"results":[{"title":"Rust","url":"https://www.rust-lang.org/","description":"lang"}]}}"#,
        )
        .await;
        let client = test_client();
        let hits = search_brave(
            &client,
            &format!("http://127.0.0.1:{port}/search"),
            "KEY",
            "rust",
            &no_filters(3),
            3,
            4096,
        )
        .await
        .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].url, "https://www.rust-lang.org/");

        let request = rx.await.unwrap().to_ascii_lowercase();
        assert!(
            request.contains("x-subscription-token: key"),
            "brave 必须携带 API key：{request}"
        );
        assert!(request.contains("q=rust"), "{request}");
    }

    #[tokio::test]
    async fn tavily_backend_posts_query_and_parses_results() {
        let (port, rx) = serve_json_once(
            r#"{"results":[{"title":"T","url":"https://t.example","content":"snip"}]}"#,
        )
        .await;
        let client = test_client();
        let hits = search_tavily(
            &client,
            &format!("http://127.0.0.1:{port}/search"),
            "KEY",
            "rust",
            &no_filters(3),
            3,
            4096,
        )
        .await
        .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].snippet, "snip");

        let request = rx.await.unwrap();
        assert!(request.starts_with("POST "), "{request}");
        assert!(request.contains("\"query\":\"rust\""), "{request}");
    }

    #[tokio::test]
    async fn firecrawl_backend_uses_v2_search_and_parses_results() {
        let (port, rx) = serve_json_once(
            r#"{"success":true,"data":{"web":[{"title":"F","url":"https://f.example","description":"d"}]}}"#,
        )
        .await;
        let client = test_client();
        let hits = search_firecrawl(
            &client,
            None,
            &format!("http://127.0.0.1:{port}"),
            "rust",
            &no_filters(3),
            3,
            4096,
        )
        .await
        .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].title, "F");

        let request = rx.await.unwrap();
        assert!(request.starts_with("POST /v2/search "), "{request}");
        assert!(request.contains("\"query\":\"rust\""), "{request}");
    }
}
