//! MCP (Model Context Protocol) extension.
//!
//! Provides:
//! - A unified `mcp` proxy tool (status, list, search, describe, connect, call, auth)
//! - Direct tool adapters for servers with `directTools` enabled
//! - Tool renderers for both proxy and direct MCP tools
//!
//! Mirrors pi-mcp-adapter's architecture but adapted to Rust/yoagent patterns.

mod cache;
mod config;
mod renderer;
pub mod server;
pub mod types;

use crate::extension::{Extension, ToolDefinition};
use cache::{has_valid_cache, load_cache, update_cache_entry};
use renderer::{McpProxyToolRenderer, McpToolRenderer};
use server::ServerManager;
use std::borrow::Cow;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::Mutex;
use types::format_tool_name;
use yoagent::mcp::types::{McpContent, McpToolInfo};
use yoagent::types::{AgentTool, Content, ToolContext, ToolError, ToolResult};

// ── Re-exports for external use ────────────────────────────────────
pub use cache::{load_cache as load_metadata_cache, save_cache as save_metadata_cache};
pub use config::load_mcp_config;
pub use types::{CachedTool, McpConfig, McpSettings, MetadataCache, ServerCacheEntry, ServerEntry};

/// Maximum number of results returned by `mcp search`.
const MAX_SEARCH_RESULTS: usize = 30;

// ═══════════════════════════════════════════════════════════════════
// MCP Extension
// ═══════════════════════════════════════════════════════════════════

/// MCP Extension that provides MCP server management.
///
/// Provides:
/// - `mcp` proxy tool (gateway to all configured servers)
/// - Direct tools for servers with `directTools` enabled (optional)
/// - Tool renderers for MCP tool calls/results
pub struct McpExtension {
    /// Protected by a std Mutex so it can be hot-reloaded via `on_session_start(&self)`.
    /// Shared via Arc with McpProxyTool instances so all see config updates.
    config: Arc<std::sync::Mutex<McpConfig>>,
    manager: Arc<Mutex<ServerManager>>,
    /// Cached tool metadata by server name.
    tool_cache: Arc<Mutex<HashMap<String, Vec<McpToolInfo>>>>,
    /// 项目作用域 cwd：`on_session_start("reload")` 从这个目录重新读取
    /// `.rab/mcp.json`，而不是进程 cwd（跨项目 `--session` / 会话切换）。
    cwd: std::sync::Mutex<PathBuf>,
}

impl McpExtension {
    /// Create a new MCP extension from a loaded config.
    pub fn new(config: McpConfig) -> Self {
        let idle_timeout = config
            .settings
            .as_ref()
            .map(|s| s.idle_timeout)
            .unwrap_or(10);

        let mut manager = ServerManager::new(idle_timeout);

        // Register all servers from config
        for (name, entry) in &config.mcp_servers {
            let config_hash = config::compute_server_config_hash(entry);
            manager.register(name, entry.clone(), config_hash);
        }

        let config = Arc::new(std::sync::Mutex::new(config));

        Self {
            config,
            manager: Arc::new(Mutex::new(manager)),
            tool_cache: Arc::new(Mutex::new(HashMap::new())),
            cwd: std::sync::Mutex::new(PathBuf::from(".")),
        }
    }

    /// Create from config loaded from disk at the given working directory.
    pub fn from_cwd(cwd: &Path) -> Self {
        let config = load_mcp_config(cwd);
        let ext = Self::new(config);
        if let Ok(mut guard) = ext.cwd.lock() {
            *guard = cwd.to_path_buf();
        }
        ext
    }

    /// 当前项目作用域 cwd（reload 时读取配置的目录）。
    fn project_cwd(&self) -> PathBuf {
        self.cwd
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_else(|_| PathBuf::from("."))
    }

    #[cfg(test)]
    fn server_names(&self) -> Vec<String> {
        self.config
            .lock()
            .unwrap()
            .mcp_servers
            .keys()
            .cloned()
            .collect()
    }
}

impl McpExtension {
    /// Restore cached tool metadata from the on-disk cache.
    /// Should be called once at startup to prime the cache without connecting.
    pub async fn restore_cache(&self) {
        let cache = load_cache();

        // Snapshot config hashes so we don't hold the config lock across await.
        let config_hashes: HashMap<String, u64> = {
            let config = self.config.lock().unwrap();
            config
                .mcp_servers
                .iter()
                .map(|(name, entry)| (name.clone(), config::compute_server_config_hash(entry)))
                .collect()
        };

        let mut tool_cache = self.tool_cache.lock().await;
        for (server_name, entry) in &cache.servers {
            let ch = config_hashes.get(server_name).copied().unwrap_or(0);
            if entry.config_hash != ch {
                continue;
            }
            let tools: Vec<McpToolInfo> = entry
                .tools
                .iter()
                .map(|t| McpToolInfo {
                    name: t.name.clone(),
                    description: t.description.clone(),
                    input_schema: if t.input_schema.is_null() {
                        serde_json::json!({"type": "object", "properties": {}})
                    } else {
                        t.input_schema.clone()
                    },
                })
                .collect();
            if !tools.is_empty() {
                tool_cache.insert(server_name.clone(), tools);
            }
        }
    }

    /// Bootstrap direct tools — checks which servers have directTools configured
    /// but no cached metadata yet, and logs a hint. Does NOT block startup on
    /// network connections. The first connection (via `mcp({{ connect: ... }})`
    /// or `mcp({{ server: ... }})`) populates the cache; on subsequent startups
    /// direct tools are available automatically.
    pub async fn bootstrap_direct_tools(&self) {
        let config = self.config.lock().unwrap();
        let global_direct_tools = config.settings.as_ref().is_some_and(|s| s.direct_tools);
        let missing_cache: Vec<String> = config
            .mcp_servers
            .iter()
            .filter(|(server_name, entry)| {
                let has_direct = match entry.direct_tools.as_ref() {
                    Some(v) if v.is_boolean() => v.as_bool().unwrap_or(false),
                    Some(v) if v.is_array() => true,
                    None => global_direct_tools,
                    Some(_) => false,
                };
                if !has_direct {
                    return false;
                }
                let config_hash = config::compute_server_config_hash(entry);
                !has_valid_cache(server_name, config_hash)
            })
            .map(|(name, _)| name.clone())
            .collect();
        drop(config);

        if !missing_cache.is_empty() {
            eprintln!(
                "MCP: direct tools configured for {} but no cached metadata yet. \
                 Connect once via the mcp proxy tool, then restart.",
                missing_cache.join(", ")
            );
        }
    }
}

impl Extension for McpExtension {
    fn name(&self) -> Cow<'static, str> {
        "mcp".into()
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn set_cwd(&mut self, cwd: &Path) {
        if let Ok(mut guard) = self.cwd.lock() {
            *guard = cwd.to_path_buf();
        }
    }

    fn tools(&self) -> Vec<ToolDefinition> {
        // Snapshot the current config settings for direct-tool registration.
        // The proxy tool gets a shared Arc<Mutex> so it sees live config updates.
        let cfg = self.config.lock().unwrap().clone();
        drop(self.config.lock());

        let mut tools: Vec<ToolDefinition> = Vec::new();

        // The proxy mcp tool is always available
        tools.push(ToolDefinition {
            tool: Box::new(McpProxyTool {
                config: self.config.clone(),
                manager: self.manager.clone(),
                tool_cache: self.tool_cache.clone(),
            }),
            snippet: "MCP 网关：连接 MCP 服务器并调用其工具。非 MCP 工具请直接调用，不要经由 mcp。",
            guidelines: &[
                "使用 mcp 连接外部 MCP 工具服务器",
                "已配置直连的服务器工具可直接调用，无需经由 mcp",
                "代理工具负责 connect、list、search、describe 与 call 操作",
            ],
            prepare_arguments: None,
            before_tool_call: None,
            after_tool_call: None,
            renderer: Some(std::sync::Arc::new(McpProxyToolRenderer)),
        });

        // Add direct tools for servers with directTools enabled.
        // Per-server directTools takes precedence; falls back to global setting.
        let global_direct_tools = cfg.settings.as_ref().is_some_and(|s| s.direct_tools);
        let cache = load_cache();
        let prefix_mode = cfg
            .settings
            .as_ref()
            .map(|s| s.tool_prefix.as_str())
            .unwrap_or("server");

        // Sort servers by name: `mcp_servers` is a HashMap, and a stable
        // tool order keeps the request prefix byte-stable across processes.
        let mut servers: Vec<(&String, &ServerEntry)> = cfg.mcp_servers.iter().collect();
        servers.sort_by(|a, b| a.0.cmp(b.0));
        for (server_name, entry) in servers {
            let direct = entry.direct_tools.as_ref();
            let has_direct = match direct {
                Some(v) if v.is_boolean() => v.as_bool().unwrap_or(false),
                Some(v) if v.is_array() => true,
                None => global_direct_tools,
                Some(_) => false,
            };

            if !has_direct {
                continue;
            }

            // Collect tool names for this server.
            // When directTools is an array, use those names directly (no cache needed).
            // When directTools is true, fall back to cached metadata.
            let tool_names: Vec<String> = match direct {
                Some(v) if v.is_array() => v
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter_map(|s| s.as_str().map(String::from))
                    .collect(),
                _ => {
                    // Need cache to know tool names
                    let config_hash = config::compute_server_config_hash(entry);
                    if !has_valid_cache(server_name, config_hash) {
                        continue;
                    }
                    cache
                        .servers
                        .get(server_name)
                        .map(|s| &s.tools)
                        .into_iter()
                        .flatten()
                        .map(|ct| ct.name.clone())
                        .collect()
                }
            };

            if tool_names.is_empty() {
                continue;
            }

            // Look up cached metadata for descriptions/schemas if available
            let cached_tools: Vec<&CachedTool> = cache
                .servers
                .get(server_name)
                .map(|s| s.tools.iter().collect())
                .unwrap_or_default();
            for tool_name in &tool_names {
                let prefixed = format_tool_name(tool_name, server_name, prefix_mode);

                // Use cached metadata if available, otherwise provide defaults
                let (description, input_schema) = cached_tools
                    .iter()
                    .find(|ct| ct.name == *tool_name)
                    .map(|ct| {
                        let desc = ct
                            .description
                            .clone()
                            .unwrap_or_else(|| "MCP tool".to_string());
                        let schema = if ct.input_schema.is_null() {
                            serde_json::json!({"type": "object", "properties": {}})
                        } else {
                            ct.input_schema.clone()
                        };
                        (desc, schema)
                    })
                    .unwrap_or_else(|| {
                        (
                            format!("MCP tool: {} on {}", tool_name, server_name),
                            serde_json::json!({"type": "object", "properties": {}}),
                        )
                    });

                tools.push(ToolDefinition {
                    tool: Box::new(McpDirectTool {
                        server_name: server_name.clone(),
                        original_name: tool_name.clone(),
                        display_name: prefixed.clone(),
                        description,
                        input_schema,
                        manager: self.manager.clone(),
                    }),
                    snippet: "MCP 直连工具",
                    guidelines: &[],
                    prepare_arguments: None,
                    before_tool_call: None,
                    after_tool_call: None,
                    renderer: Some(std::sync::Arc::new(McpToolRenderer::new(&prefixed))),
                });
            }
        }

        tools
    }

    fn on_session_start(&self, reason: &str) {
        if reason != "reload" {
            return;
        }
        // Re-read MCP config from the project cwd (session-aware), not the
        // process cwd: cross-project `--session` and TUI session switches must
        // load the session project's `.rab/mcp.json`.
        let cwd = self.project_cwd();
        let new_config = load_mcp_config(&cwd);

        // Update the extension's config so subsequent tools() calls pick up the change.
        if let Ok(mut cfg) = self.config.lock() {
            *cfg = new_config.clone();
        }

        // Clear tool cache so it's lazily re-fetched on next access
        if let Ok(mut cache) = self.tool_cache.try_lock() {
            cache.clear();
        } else {
            eprintln!("MCP: tool_cache lock contended during reload, cache not cleared");
        }

        // Sync the server manager with the new config.
        if let Ok(mut manager) = self.manager.try_lock() {
            // 1. Remove servers that are no longer in the config.
            let current_names: Vec<String> = manager.server_names();
            for name in &current_names {
                if !new_config.mcp_servers.contains_key(name) {
                    manager.remove(name);
                }
            }

            // 2. Register / update servers from the new config.
            for (name, entry) in &new_config.mcp_servers {
                let config_hash = config::compute_server_config_hash(entry);
                manager.register(name, entry.clone(), config_hash);
            }
        } else {
            eprintln!("MCP: manager lock contended during reload, server list not synced");
        }
    }
}

// ═══════════════════════════════════════════════════════════════════
// Proxy `mcp` Tool
// ═══════════════════════════════════════════════════════════════════

/// The unified `mcp` proxy tool — a gateway to all MCP servers.
///
/// Supports operations:
/// - `{ }` — show status
/// - `{ server: "name" }` — list tools from server
/// - `{ tool: "name", args: '{"key": "val"}' }` — call a tool
/// - `{ connect: "server-name" }` — connect to a server
/// - `{ describe: "tool_name" }` — show tool details
/// - `{ search: "query" }` — search tools by name/description
/// - `{ action: "ui-messages" }` — retrieve UI session messages (stub)
/// - `{ action: "auth-start", server: "name" }` — start OAuth (stub)
/// - `{ action: "auth-complete", server: "name", args: '{"redirectUrl":"..."}' }` — complete OAuth (stub)
struct McpProxyTool {
    /// Shared config — updated on reload via the same Arc.
    config: Arc<std::sync::Mutex<McpConfig>>,
    manager: Arc<Mutex<ServerManager>>,
    tool_cache: Arc<Mutex<HashMap<String, Vec<McpToolInfo>>>>,
}

impl McpProxyTool {
    /// Ensure a server is connected (lazy connect).
    async fn ensure_connected(&self, name: &str) -> bool {
        let mut manager = self.manager.lock().await;
        manager.ensure_connected(name).await
    }

    /// Cache the tools for a server after successful connection.
    async fn cache_tools(&self, server_name: &str) {
        let manager = self.manager.lock().await;
        let client = manager.get_client(server_name);
        drop(manager);

        if let Some(client) = client {
            let client = client.lock().await;
            if let Ok(tools) = client.list_tools().await {
                let config_hash = self
                    .config
                    .lock()
                    .unwrap()
                    .mcp_servers
                    .get(server_name)
                    .map(config::compute_server_config_hash)
                    .unwrap_or(0);

                let mut tool_cache = self.tool_cache.lock().await;
                tool_cache.insert(server_name.to_string(), tools.clone());
                drop(tool_cache);

                update_cache_entry(server_name, config_hash, &tools);
            }
        }
    }

    /// Call a tool on a connected server.
    async fn call_tool(
        &self,
        server_name: &str,
        tool_name: &str,
        args: serde_json::Value,
    ) -> Result<(Vec<Content>, bool), String> {
        let manager = self.manager.lock().await;
        let client = manager.get_client(server_name);
        drop(manager);

        let client = match client {
            Some(c) => c,
            None => return Err(format!("Server '{}' is not connected", server_name)),
        };

        let client = client.lock().await;
        let result = client
            .call_tool(tool_name, args)
            .await
            .map_err(|e| format!("MCP 调用失败：{}", e))?;

        let is_error = result.is_error;
        let content: Vec<Content> = result
            .content
            .into_iter()
            .map(|c| match c {
                McpContent::Text { text } => Content::Text { text },
                McpContent::Image { data, mime_type } => Content::Image { data, mime_type },
            })
            .collect();

        Ok((content, is_error))
    }

    /// Format search results as a text response.
    fn format_search_results(query: &str, matches: &[(String, McpToolInfo)]) -> String {
        let mut text = format!(
            "Found {} tool{} matching \"{}\":\n\n",
            matches.len(),
            if matches.len() == 1 { "" } else { "s" },
            query
        );

        for (server_name, tool) in matches {
            text.push_str(&format!(
                "{} @ {}\n  {}\n",
                tool.name,
                server_name,
                tool.description.as_deref().unwrap_or("(no description)")
            ));

            let schema = &tool.input_schema;
            if !schema.is_null()
                && schema.is_object()
                && let Some(props) = schema.get("properties").and_then(|p| p.as_object())
                && !props.is_empty()
            {
                let required: std::collections::HashSet<&str> = schema
                    .get("required")
                    .and_then(|r| r.as_array())
                    .map(|arr| arr.iter().filter_map(|v| v.as_str()).collect())
                    .unwrap_or_default();

                text.push_str("    Parameters:\n");
                for (prop_name, prop_schema) in props {
                    let is_req = required.contains(prop_name.as_str());
                    let type_str = prop_schema
                        .get("type")
                        .and_then(|t| t.as_str())
                        .unwrap_or("any");
                    let desc = prop_schema
                        .get("description")
                        .and_then(|d| d.as_str())
                        .unwrap_or("");
                    text.push_str(&format!(
                        "    - {} ({}){} {}\n",
                        prop_name,
                        type_str,
                        if is_req { " *required*" } else { "" },
                        if desc.is_empty() {
                            String::new()
                        } else {
                            format!("- {}", desc)
                        }
                    ));
                }
            }
            text.push('\n');
        }

        text.trim().to_string()
    }

    /// Execute the status operation: list all configured servers and their status.
    async fn execute_status(&self) -> ToolResult {
        // Snapshot config values before async locks.
        let (server_count, server_names, has_servers) = {
            let config = self.config.lock().unwrap();
            (
                config.mcp_servers.len(),
                config.mcp_servers.keys().cloned().collect::<Vec<_>>(),
                !config.mcp_servers.is_empty(),
            )
        };

        let manager = self.manager.lock().await;
        let tool_cache = self.tool_cache.lock().await;

        let mut lines = vec![format!("MCP: {} servers configured", server_count)];
        lines.push(String::new());

        for name in &server_names {
            let status = manager.status(name);
            let tool_count = tool_cache.get(name).map(|v| v.len()).unwrap_or(0);
            let status_str = match status {
                Some(server::ConnectionStatus::Connected) => "✓ connected",
                Some(server::ConnectionStatus::Idle) => "○ idle",
                Some(server::ConnectionStatus::Failed) => "✗ failed",
                None => "○ not connected",
            };
            lines.push(format!("{} {} ({} tools)", status_str, name, tool_count));
        }

        if has_servers {
            lines.push(String::new());
            lines.push(
                "mcp({ server: \"name\" }) to list tools, mcp({ search: \"...\" }) to search"
                    .to_string(),
            );
        }

        ToolResult {
            content: vec![Content::Text {
                text: lines.join("\n"),
            }],
            details: serde_json::json!({"mode": "status"}),
        }
    }

    /// Execute the list operation: list tools for a specific server.
    async fn execute_list(&self, server_name: &str) -> ToolResult {
        // Ensure connected and cache tools
        if self.ensure_connected(server_name).await {
            self.cache_tools(server_name).await;
        }

        let tool_cache = self.tool_cache.lock().await;
        let tools = tool_cache.get(server_name);

        match tools {
            Some(tool_list) if !tool_list.is_empty() => {
                let mut lines = vec![format!("{} ({} tools):", server_name, tool_list.len())];
                lines.push(String::new());

                for tool in tool_list {
                    let desc = tool.description.as_deref().unwrap_or("");
                    let truncated = if desc.len() > 80 {
                        format!("{}...", &desc[..77])
                    } else {
                        desc.to_string()
                    };
                    lines.push(format!("- {}", tool.name));
                    if !truncated.is_empty() {
                        lines.push(format!("  {}", truncated));
                    }
                }

                ToolResult {
                    content: vec![Content::Text {
                        text: lines.join("\n"),
                    }],
                    details: serde_json::json!({"mode": "list", "server": server_name, "tools": tool_list.len()}),
                }
            }
            _ => {
                let server_exists = self
                    .manager
                    .lock()
                    .await
                    .server_names()
                    .contains(&server_name.to_string());
                if server_exists {
                    ToolResult {
                        content: vec![Content::Text {
                            text: format!(
                                "Server \"{}\" has no tools (or hasn't been connected yet). Use mcp({{ connect: \"{}\" }}) to connect.",
                                server_name, server_name
                            ),
                        }],
                        details: serde_json::json!({"mode": "list", "error": "no_tools", "server": server_name}),
                    }
                } else {
                    ToolResult {
                        content: vec![Content::Text {
                            text: format!(
                                "Server \"{}\" not found. Use mcp({{}}) to see available servers.",
                                server_name
                            ),
                        }],
                        details: serde_json::json!({"mode": "list", "error": "not_found"}),
                    }
                }
            }
        }
    }

    /// Execute the search operation.
    async fn execute_search(
        &self,
        query: &str,
        regex: bool,
        filter_server: Option<&str>,
    ) -> ToolResult {
        let tool_cache = self.tool_cache.lock().await;
        let query_lower = query.to_lowercase();

        let matches: Vec<(String, McpToolInfo)> = tool_cache
            .iter()
            .filter(|(server_name, _)| filter_server.is_none_or(|s| server_name.as_str() == s))
            .flat_map(|(server_name, tools)| {
                let ql = query_lower.clone();
                tools.iter().filter_map(move |tool| {
                    let name_match = if regex {
                        regex::Regex::new(query)
                            .ok()
                            .is_some_and(|re| re.is_match(&tool.name))
                    } else {
                        tool.name.to_lowercase().contains(&ql)
                    };

                    let desc_match = tool.description.as_ref().is_some_and(|desc| {
                        if regex {
                            regex::Regex::new(query)
                                .ok()
                                .is_some_and(|re| re.is_match(desc))
                        } else {
                            desc.to_lowercase().contains(&ql)
                        }
                    });

                    if name_match || desc_match {
                        Some((server_name.clone(), tool.clone()))
                    } else {
                        None
                    }
                })
            })
            .take(MAX_SEARCH_RESULTS)
            .collect();

        drop(tool_cache);

        if matches.is_empty() {
            return ToolResult {
                content: vec![Content::Text {
                    text: format!("No tools matching \"{}\"", query),
                }],
                details: serde_json::json!({"mode": "search", "matches": [], "query": query}),
            };
        }

        let text = McpProxyTool::format_search_results(query, &matches);
        let count = matches.len();
        ToolResult {
            content: vec![Content::Text { text }],
            details: serde_json::json!({
                "mode": "search",
                "matches": matches.iter().map(|(s, t)| serde_json::json!({"server": s, "tool": t.name})).collect::<Vec<_>>(),
                "count": count,
                "query": query,
            }),
        }
    }

    /// Execute the describe operation.
    async fn execute_describe(&self, tool_name: &str) -> ToolResult {
        let prefix_mode = self
            .config
            .lock()
            .unwrap()
            .settings
            .as_ref()
            .map(|s| s.tool_prefix.clone())
            .unwrap_or_else(|| "server".to_string());

        let tool_cache = self.tool_cache.lock().await;

        for (server_name, tools) in tool_cache.iter() {
            for tool in tools {
                if tool.name == tool_name {
                    let full_name = format_tool_name(&tool.name, server_name, &prefix_mode);

                    let mut lines = vec![
                        full_name,
                        format!("Server: {}", server_name),
                        String::new(),
                        tool.description
                            .clone()
                            .unwrap_or_else(|| "(no description)".to_string()),
                        String::new(),
                    ];

                    let schema = &tool.input_schema;
                    if !schema.is_null() && schema.is_object() {
                        if let Some(props) = schema.get("properties").and_then(|p| p.as_object()) {
                            if props.is_empty() {
                                lines.push("Parameters: (none)".to_string());
                            } else {
                                lines.push("Parameters:".to_string());
                                let required: std::collections::HashSet<&str> = schema
                                    .get("required")
                                    .and_then(|r| r.as_array())
                                    .map(|arr| arr.iter().filter_map(|v| v.as_str()).collect())
                                    .unwrap_or_default();

                                for (prop_name, prop_schema) in props {
                                    let type_str = prop_schema
                                        .get("type")
                                        .and_then(|t| t.as_str())
                                        .unwrap_or("any");
                                    let desc = prop_schema
                                        .get("description")
                                        .and_then(|d| d.as_str())
                                        .unwrap_or("");
                                    let req = if required.contains(prop_name.as_str()) {
                                        " *required*"
                                    } else {
                                        ""
                                    };
                                    lines.push(format!(
                                        "  - {} ({}){}{}",
                                        prop_name,
                                        type_str,
                                        req,
                                        if desc.is_empty() {
                                            String::new()
                                        } else {
                                            format!(" - {}", desc)
                                        }
                                    ));
                                }
                            }
                        } else {
                            lines.push("Parameters: (empty schema)".to_string());
                        }
                    } else {
                        lines.push("Parameters: (none)".to_string());
                    }

                    return ToolResult {
                        content: vec![Content::Text {
                            text: lines.join("\n"),
                        }],
                        details: serde_json::json!({
                            "mode": "describe",
                            "server": server_name,
                            "tool": tool_name,
                        }),
                    };
                }
            }
        }

        ToolResult {
            content: vec![Content::Text {
                text: format!(
                    "Tool \"{}\" not found. Use mcp({{ search: \"...\" }}) to find tools.",
                    tool_name
                ),
            }],
            details: serde_json::json!({"mode": "describe", "error": "not_found"}),
        }
    }

    /// Execute the connect operation.
    async fn execute_connect(&self, server_name: &str) -> ToolResult {
        // Check server existence via the manager (which is kept in sync with config).
        {
            let manager = self.manager.lock().await;
            if !manager.server_names().contains(&server_name.to_string()) {
                return ToolResult {
                    content: vec![Content::Text {
                        text: format!(
                            "Server \"{}\" not found. Use mcp({{}}) to see available servers.",
                            server_name
                        ),
                    }],
                    details: serde_json::json!({"mode": "connect", "error": "not_found"}),
                };
            }
        }

        let connected = self.ensure_connected(server_name).await;
        if connected {
            self.cache_tools(server_name).await;

            // Touch the server to mark it as recently used
            let mut manager = self.manager.lock().await;
            manager.touch(server_name);
            drop(manager);

            // List tools to show results
            self.execute_list(server_name).await
        } else {
            ToolResult {
                content: vec![Content::Text {
                    text: format!(
                        "Failed to connect to \"{}\". Check the server config.",
                        server_name
                    ),
                }],
                details: serde_json::json!({"mode": "connect", "error": "connect_failed", "server": server_name}),
            }
        }
    }

    /// Execute the tool call operation.
    async fn execute_call(
        &self,
        tool_name: &str,
        args_str: Option<&str>,
        server_override: Option<&str>,
    ) -> ToolResult {
        // Parse args JSON if provided。畸形 JSON 必须报错：静默当空参数会让服务端
        // 收到预期外的调用（例如按默认值删除）。
        let parsed_args: serde_json::Value = match args_str {
            Some(raw) => match serde_json::from_str(raw) {
                Ok(value) => value,
                Err(err) => {
                    return ToolResult {
                        content: vec![Content::Text {
                            text: format!("args 不是合法 JSON：{err}"),
                        }],
                        details: serde_json::json!({"mode": "call", "error": "invalid_args"}),
                    };
                }
            },
            None => serde_json::json!({}),
        };

        // Find the server and original tool name
        let prefix_mode = self
            .config
            .lock()
            .unwrap()
            .settings
            .as_ref()
            .map(|s| s.tool_prefix.clone())
            .unwrap_or_else(|| "server".to_string());

        let (server_name, original_name) = if let Some(srv) = server_override {
            // Server specified — lookup tool by original name
            (srv.to_string(), tool_name.to_string())
        } else {
            // No server — search all
            let tool_cache = self.tool_cache.lock().await;
            let mut found = None;
            for (srv, tools) in tool_cache.iter() {
                for tool in tools {
                    let prefixed = format_tool_name(&tool.name, srv, &prefix_mode);
                    if prefixed == tool_name || tool.name == tool_name {
                        found = Some((srv.clone(), tool.name.clone()));
                        break;
                    }
                }
                if found.is_some() {
                    break;
                }
            }
            match found {
                Some(f) => f,
                None => {
                    return ToolResult {
                        content: vec![Content::Text {
                            text: format!(
                                "Tool \"{}\" not found. Use mcp({{ search: \"...\" }}) to find tools.",
                                tool_name
                            ),
                        }],
                        details: serde_json::json!({"mode": "call", "error": "tool_not_found"}),
                    };
                }
            }
        };

        // Ensure connected
        if !self.ensure_connected(&server_name).await {
            return ToolResult {
                content: vec![Content::Text {
                    text: format!(
                        "Server \"{}\" is not available. Use mcp({{ connect: \"{}\" }}) to connect.",
                        server_name, server_name
                    ),
                }],
                details: serde_json::json!({"mode": "call", "error": "server_unavailable"}),
            };
        }

        // Touch the server
        {
            let mut manager = self.manager.lock().await;
            manager.touch(&server_name);
        }

        // Call the tool
        match self
            .call_tool(&server_name, &original_name, parsed_args)
            .await
        {
            Ok((content, is_error)) => {
                let text: String = content
                    .iter()
                    .filter_map(|c| {
                        if let Content::Text { text } = c {
                            Some(text.as_str())
                        } else {
                            None
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n");

                if is_error {
                    ToolResult {
                        content: vec![Content::Text {
                            text: format!("Error: {}", text),
                        }],
                        details: serde_json::json!({"mode": "call", "error": "tool_error", "server": server_name}),
                    }
                } else {
                    ToolResult {
                        content: vec![Content::Text { text }],
                        details: serde_json::json!({"mode": "call", "server": server_name, "tool": original_name}),
                    }
                }
            }
            Err(e) => ToolResult {
                content: vec![Content::Text {
                    text: format!("Failed to call tool: {}", e),
                }],
                details: serde_json::json!({"mode": "call", "error": "call_failed", "server": server_name}),
            },
        }
    }
}

#[async_trait::async_trait]
impl AgentTool for McpProxyTool {
    fn name(&self) -> &str {
        "mcp"
    }

    fn label(&self) -> &str {
        "mcp"
    }

    fn description(&self) -> &str {
        "MCP 网关：连接 MCP 服务器并调用其工具。非 MCP 工具请直接调用，不要经由 mcp。\n\n\
         可用的直连工具（按普通工具调用）：视配置而定\n\n\
         服务器：视配置而定\n\n\
         用法：\n\
           mcp({ })                              → 显示服务器状态\n\
           mcp({ server: \"name\" })               → 列出服务器的工具\n\
           mcp({ search: \"query\" })              → 按名称/描述搜索 MCP 工具\n\
           mcp({ describe: \"tool_name\" })        → 显示工具详情与参数\n\
           mcp({ connect: \"server-name\" })       → 连接服务器并刷新元数据\n\
           mcp({ tool: \"name\", args: '{\"key\": \"value\"}' })    → 调用工具（args 为 JSON 字符串）\n\
           mcp({ action: \"ui-messages\" })        → 取回已完成 UI 会话累积的消息\n\
           mcp({ action: \"auth-start\", server: \"name\" })      → 发起手动 OAuth 并获取浏览器 URL\n\
           mcp({ action: \"auth-complete\", server: \"name\", args: '{\"redirectUrl\":\"...\"}' }) → 完成 OAuth\n\n\
         优先级：action > tool（调用）> connect > describe > search > server（列表）> 空（状态）"
    }

    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "server": {
                    "type": "string",
                    "description": "要列出工具的服务器名称"
                },
                "tool": {
                    "type": "string",
                    "description": "要调用的工具名称"
                },
                "args": {
                    "type": "string",
                    "description": "工具调用参数的 JSON 字符串"
                },
                "connect": {
                    "type": "string",
                    "description": "要连接的服务器名称"
                },
                "describe": {
                    "type": "string",
                    "description": "要描述的工具名称"
                },
                "search": {
                    "type": "string",
                    "description": "查找工具的搜索词"
                },
                "regex": {
                    "type": "boolean",
                    "description": "将搜索词视为正则（默认 false）"
                },
                "includeSchemas": {
                    "type": "boolean",
                    "description": "在搜索结果中包含参数 schema（默认 true）"
                },
                "action": {
                    "type": "string",
                    "description": "动作：'ui-messages'、'auth-start' 或 'auth-complete'"
                }
            }
        })
    }

    async fn execute(
        &self,
        params: serde_json::Value,
        _ctx: ToolContext,
    ) -> Result<ToolResult, ToolError> {
        // Determine mode: action > tool (call) > connect > describe > search > server (list) > nothing (status)
        if let Some(action) = params.get("action").and_then(|v| v.as_str()) {
            match action {
                "ui-messages" => {
                    return Ok(ToolResult {
                        content: vec![Content::Text {
                            text: "No UI session messages available. (UI sessions not yet implemented in this version.)".to_string(),
                        }],
                        details: serde_json::json!({"mode": "ui-messages", "sessions": 0}),
                    });
                }
                "auth-start" => {
                    let server_name = params.get("server").and_then(|v| v.as_str()).unwrap_or("");
                    if server_name.is_empty() {
                        return Err(ToolError::InvalidArgs(
                            "auth-start 动作缺少 'server' 参数".into(),
                        ));
                    }
                    return Ok(ToolResult {
                        content: vec![Content::Text {
                            text: format!(
                                "此版本尚未实现针对 \"{}\" 的 OAuth 认证。 \
                                 请手动启动服务器并配置认证。",
                                server_name
                            ),
                        }],
                        details: serde_json::json!({"mode": "auth-start", "error": "not_implemented"}),
                    });
                }
                "auth-complete" => {
                    let server_name = params.get("server").and_then(|v| v.as_str()).unwrap_or("");
                    if server_name.is_empty() {
                        return Err(ToolError::InvalidArgs(
                            "auth-complete 动作缺少 'server' 参数".into(),
                        ));
                    }
                    return Ok(ToolResult {
                        content: vec![Content::Text {
                            text: format!(
                                "此版本尚未实现针对 \"{}\" 的 OAuth 完成流程。",
                                server_name
                            ),
                        }],
                        details: serde_json::json!({"mode": "auth-complete", "error": "not_implemented"}),
                    });
                }
                _ => {
                    return Err(ToolError::InvalidArgs(format!(
                        "未知动作 '{}'。支持：ui-messages、auth-start、auth-complete",
                        action
                    )));
                }
            }
        }

        if let Some(tool_name) = params.get("tool").and_then(|v| v.as_str()) {
            let args_str = params.get("args").and_then(|v| v.as_str());
            let server_override = params.get("server").and_then(|v| v.as_str());
            return Ok(self
                .execute_call(tool_name, args_str, server_override)
                .await);
        }

        if let Some(server_name) = params.get("connect").and_then(|v| v.as_str()) {
            return Ok(self.execute_connect(server_name).await);
        }

        if let Some(tool_name) = params.get("describe").and_then(|v| v.as_str()) {
            return Ok(self.execute_describe(tool_name).await);
        }

        if let Some(query) = params.get("search").and_then(|v| v.as_str()) {
            let regex = params
                .get("regex")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let server_filter = params.get("server").and_then(|v| v.as_str());
            return Ok(self.execute_search(query, regex, server_filter).await);
        }

        if let Some(server_name) = params.get("server").and_then(|v| v.as_str()) {
            return Ok(self.execute_list(server_name).await);
        }

        // Default: status
        Ok(self.execute_status().await)
    }
}

// ═══════════════════════════════════════════════════════════════════
// Direct Tool Adapter
// ═══════════════════════════════════════════════════════════════════

/// A direct MCP tool adapter that wraps a remote MCP server tool.
struct McpDirectTool {
    server_name: String,
    original_name: String,
    display_name: String,
    description: String,
    input_schema: serde_json::Value,
    manager: Arc<Mutex<ServerManager>>,
}

#[async_trait::async_trait]
impl AgentTool for McpDirectTool {
    fn name(&self) -> &str {
        &self.display_name
    }

    fn label(&self) -> &str {
        &self.display_name
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn parameters_schema(&self) -> serde_json::Value {
        self.input_schema.clone()
    }

    async fn execute(
        &self,
        params: serde_json::Value,
        _ctx: ToolContext,
    ) -> Result<ToolResult, ToolError> {
        let mut manager = self.manager.lock().await;

        // Ensure connected
        if !manager.ensure_connected(&self.server_name).await {
            return Err(ToolError::Failed(format!(
                "服务器 '{}' 不可用",
                self.server_name
            )));
        }

        manager.touch(&self.server_name);
        let client = manager.get_client(&self.server_name).ok_or_else(|| {
            ToolError::Failed(format!("服务器 '{}' 没有客户端", self.server_name))
        })?;

        drop(manager);

        let client = client.lock().await;
        let result = client
            .call_tool(&self.original_name, params)
            .await
            .map_err(|e| ToolError::Failed(format!("MCP 调用失败：{}", e)))?;

        if result.is_error {
            let error_text = result
                .content
                .iter()
                .filter_map(|c| match c {
                    McpContent::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n");
            return Err(ToolError::Failed(error_text));
        }

        let content: Vec<Content> = result
            .content
            .into_iter()
            .map(|c| match c {
                McpContent::Text { text } => Content::Text { text },
                McpContent::Image { data, mime_type } => Content::Image { data, mime_type },
            })
            .collect();

        Ok(ToolResult {
            content,
            details: serde_json::Value::Null,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::McpExtension;
    use crate::extension::Extension;

    /// P3-30：reload 必须读取 `set_cwd` 设置的项目目录，而不是进程 cwd。
    #[test]
    fn reload_uses_the_session_cwd() {
        let launch = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(project.path().join(".rab")).unwrap();
        std::fs::write(
            project.path().join(".rab").join("mcp.json"),
            r#"{"mcpServers":{"rab-test-session-srv":{"command":"echo"}}}"#,
        )
        .unwrap();

        let mut ext = McpExtension::from_cwd(launch.path());
        assert!(
            !ext.server_names()
                .iter()
                .any(|n| n == "rab-test-session-srv")
        );

        ext.set_cwd(project.path());
        ext.on_session_start("reload");

        assert!(
            ext.server_names()
                .iter()
                .any(|n| n == "rab-test-session-srv"),
            "reload 未读取会话项目目录的 mcp.json：{:?}",
            ext.server_names()
        );
    }
}
