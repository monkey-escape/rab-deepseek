//! Web 工具扩展：`web_fetch` 与 `web_search`。
//!
//! 抓取默认走本地正文提取；搜索后端可插拔（SearXNG/Brave/Tavily/Firecrawl），
//! 未配置时给出明确提示。Firecrawl 仅通过 HTTP 调用，不内嵌其 AGPL 代码。

mod fetch;
mod search;

use std::borrow::Cow;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use reqwest::Client;
use yoagent::types::{AgentTool, Content, ToolContext, ToolError, ToolResult};

use crate::extension::{Extension, ToolDefinition};
use crate::settings::Settings;
use fetch::{FetchConfig, FetchEngine, FetchedPage, WebFetcher};
use search::{SearchBackend, SearchHit, SearchOptions, WebEnv, resolve_search_backend, search};

const DEFAULT_SEARCH_LIMIT: usize = 5;

pub struct WebExtension {
    fetcher: Arc<WebFetcher>,
    client: Client,
    search_backend: Result<SearchBackend, String>,
}

impl WebExtension {
    pub fn new(settings: &Settings) -> anyhow::Result<Self> {
        let web = settings.web.clone().unwrap_or_default();
        let timeout = Duration::from_secs(web.timeout_seconds.unwrap_or(20).clamp(1, 120));
        let user_agent = format!("rab/{}", env!("CARGO_PKG_VERSION"));
        let client = crate::util::tls::client_builder()
            .timeout(timeout)
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(user_agent.clone())
            .build()?;

        let config = FetchConfig::from_settings(settings)?;
        let search_backend = resolve_search_backend(settings, &WebEnv::from_process());

        Ok(Self {
            fetcher: Arc::new(WebFetcher::new(client.clone(), config, timeout, user_agent)),
            client,
            search_backend,
        })
    }
}

impl WebExtension {
    /// 搜索请求的统一上限（响应体字节数）。
    fn max_bytes(&self) -> usize {
        self.fetcher.max_bytes()
    }
}

impl Extension for WebExtension {
    fn name(&self) -> Cow<'static, str> {
        "web".into()
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn tools(&self) -> Vec<ToolDefinition> {
        let max_bytes = self.max_bytes();
        vec![
            ToolDefinition {
                tool: Box::new(WebFetchTool {
                    fetcher: self.fetcher.clone(),
                }),
                snippet: "抓取网页并提取正文（本地或 Firecrawl）",
                guidelines: &["需要阅读具体网页内容时使用 web_fetch"],
                prepare_arguments: None,
                before_tool_call: None,
                after_tool_call: None,
                renderer: None,
            },
            ToolDefinition {
                tool: Box::new(WebSearchTool {
                    client: self.client.clone(),
                    backend: self.search_backend.clone(),
                    max_bytes,
                }),
                snippet: "搜索网页（SearXNG/Brave/Tavily/Firecrawl）",
                guidelines: &["需要查找资料或发现链接时使用 web_search，再用 web_fetch 阅读"],
                prepare_arguments: None,
                before_tool_call: None,
                after_tool_call: None,
                renderer: None,
            },
        ]
    }
}

struct WebFetchTool {
    fetcher: Arc<WebFetcher>,
}

#[async_trait]
impl AgentTool for WebFetchTool {
    fn name(&self) -> &str {
        "web_fetch"
    }
    fn label(&self) -> &str {
        "web_fetch"
    }
    fn description(&self) -> &str {
        "抓取一个 http/https 网页并提取正文为 Markdown。默认本地解析（readability），可用 engine=firecrawl 处理 JS 重页面或 PDF。禁止访问内网地址；输出上限 50KB。"
    }
    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "required": ["url"],
            "properties": {
                "url": {
                    "type": "string",
                    "description": "要抓取的完整 http/https 地址"
                },
                "engine": {
                    "type": "string",
                    "enum": ["local", "firecrawl"],
                    "description": "抓取引擎；省略时使用配置默认值"
                }
            }
        })
    }

    async fn execute(
        &self,
        params: serde_json::Value,
        ctx: ToolContext,
    ) -> Result<ToolResult, ToolError> {
        let raw_url = params["url"]
            .as_str()
            .ok_or_else(|| ToolError::InvalidArgs("缺少 'url' 参数".into()))?;
        let engine = match params.get("engine").and_then(|v| v.as_str()) {
            Some(value) => Some(
                FetchEngine::parse(Some(value))
                    .map_err(|e| ToolError::InvalidArgs(e.to_string()))?,
            ),
            None => None,
        };

        let page = tokio::select! {
            result = self.fetcher.fetch(raw_url, engine) => result
                .map_err(|e| ToolError::Failed(format!("抓取失败：{e}")))?,
            _ = ctx.cancel.cancelled() => return Err(ToolError::Cancelled),
        };

        Ok(ToolResult {
            content: vec![Content::Text {
                text: format_page(&page),
            }],
            details: serde_json::json!({
                "url": page.url,
                "status": page.status,
                "contentType": page.content_type,
                "title": page.title,
                "truncated": page.truncated,
            }),
        })
    }
}

struct WebSearchTool {
    client: Client,
    backend: Result<SearchBackend, String>,
    max_bytes: usize,
}

#[async_trait]
impl AgentTool for WebSearchTool {
    fn name(&self) -> &str {
        "web_search"
    }
    fn label(&self) -> &str {
        "web_search"
    }
    fn description(&self) -> &str {
        "搜索网页并返回标题、链接与摘要。后端由配置或环境变量决定（SearXNG/Brave/Tavily/Firecrawl）；需要正文时再用 web_fetch 抓取链接。"
    }
    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "required": ["query"],
            "properties": {
                "query": {
                    "type": "string",
                    "description": "搜索关键词"
                },
                "limit": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 10,
                    "description": "结果数量，默认 5"
                },
                "recency": {
                    "type": "string",
                    "enum": ["day", "week", "month", "year"],
                    "description": "限制时间范围（可选）"
                },
                "site": {
                    "type": "string",
                    "description": "只搜索指定域名，例如 github.com（可选）"
                }
            }
        })
    }

    async fn execute(
        &self,
        params: serde_json::Value,
        ctx: ToolContext,
    ) -> Result<ToolResult, ToolError> {
        let query = params["query"]
            .as_str()
            .ok_or_else(|| ToolError::InvalidArgs("缺少 'query' 参数".into()))?;
        let backend = self
            .backend
            .as_ref()
            .map_err(|e| ToolError::Failed(e.clone()))?;

        let limit = params
            .get("limit")
            .and_then(|v| v.as_u64())
            .map(|v| v as usize)
            .unwrap_or(DEFAULT_SEARCH_LIMIT);
        let recency = match params.get("recency").and_then(|v| v.as_str()) {
            Some(value) => Some(
                search::Recency::parse(value).map_err(|e| ToolError::InvalidArgs(e.to_string()))?,
            ),
            None => None,
        };
        let site = params
            .get("site")
            .and_then(|v| v.as_str())
            .map(str::to_string);

        let options = SearchOptions {
            limit,
            recency,
            site,
        };
        let hits = tokio::select! {
            result = search(
                &self.client,
                backend,
                query,
                &options,
                self.max_bytes,
            ) => result.map_err(|e| ToolError::Failed(format!("搜索失败：{e}")))?,
            _ = ctx.cancel.cancelled() => return Err(ToolError::Cancelled),
        };

        Ok(ToolResult {
            content: vec![Content::Text {
                text: format_search(&hits),
            }],
            details: serde_json::json!({
                "backend": backend.name(),
                "count": hits.len(),
            }),
        })
    }
}

fn format_page(page: &FetchedPage) -> String {
    let mut out = String::new();
    if let Some(title) = page.title.as_deref().filter(|t| !t.trim().is_empty()) {
        out.push_str("# ");
        out.push_str(title.trim());
        out.push('\n');
    }
    out.push_str("来源：");
    out.push_str(&page.url);
    out.push_str("\n\n");

    let body = page.markdown.trim();
    if body.is_empty() {
        out.push_str("（页面没有可提取的正文）");
    } else {
        out.push_str(body);
    }
    if page.truncated {
        out.push_str("\n\n[内容已截断]");
    }
    out
}

fn format_search(hits: &[SearchHit]) -> String {
    if hits.is_empty() {
        return "未找到搜索结果。".to_string();
    }
    let mut out = String::new();
    for (index, hit) in hits.iter().enumerate() {
        out.push_str(&format!("{}. {}\n   {}\n", index + 1, hit.title, hit.url));
        if !hit.snippet.is_empty() {
            out.push_str(&format!("   {}\n", hit.snippet));
        }
        out.push('\n');
    }
    out.push_str("需要使用正文时，用 web_fetch 抓取上面的链接。");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_search_results() {
        let hits = vec![
            SearchHit {
                title: "Rust".into(),
                url: "https://rust-lang.org".into(),
                snippet: "官网".into(),
            },
            SearchHit {
                title: "Docs".into(),
                url: "https://doc.rust-lang.org".into(),
                snippet: String::new(),
            },
        ];
        let text = format_search(&hits);
        assert!(text.contains("1. Rust"));
        assert!(text.contains("https://doc.rust-lang.org"));
        assert!(text.contains("web_fetch"));
    }

    #[test]
    fn empty_search_result_message() {
        assert_eq!(format_search(&[]), "未找到搜索结果。");
    }
}
