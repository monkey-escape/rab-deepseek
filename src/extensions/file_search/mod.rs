//! 原生文件搜索扩展：grep / find / ls。
//!
//! 不依赖外部 rg/fd/grep 进程：遍历由 `ignore` 完成（遵守 .gitignore），
//! 内容匹配使用 `regex`，路径匹配使用 `globset`。默认启用。

mod native;

use crate::agent::ui::theme::color;
use crate::extension::{Extension, ToolDefinition, ToolRenderContext, ToolRenderer};
use crate::tui::Style;
use crate::tui::components::StyledSegment;
use crate::tui::{Component, Theme};
use async_trait::async_trait;
use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use yoagent::types::{AgentTool, Content, ToolContext, ToolError, ToolResult};

// ── GrepOperations（可替换：例如 SSH 远程） ──────────────────────

/// 一次 grep 请求（全部为自有数据，便于跨线程/远程使用）。
#[derive(Debug, Clone)]
pub struct GrepQuery {
    pub pattern: String,
    pub root: PathBuf,
    pub glob: Option<String>,
    pub ignore_case: bool,
    pub literal: bool,
    pub context: usize,
    pub limit: usize,
}

/// grep 输出的一行（匹配行或上下文行）。
#[derive(Debug, Clone)]
pub struct GrepLine {
    pub path: String,
    pub line_number: u64,
    pub text: String,
    pub is_match: bool,
}

#[derive(Debug, Default)]
pub struct GrepResult {
    pub lines: Vec<GrepLine>,
    pub limit_reached: bool,
}

#[async_trait]
pub trait GrepOperations: Send + Sync {
    async fn search(&self, query: GrepQuery) -> anyhow::Result<GrepResult>;
}

struct DefaultGrepOperations;

#[async_trait]
impl GrepOperations for DefaultGrepOperations {
    async fn search(&self, query: GrepQuery) -> anyhow::Result<GrepResult> {
        tokio::task::spawn_blocking(move || native::grep_search(&query))
            .await
            .map_err(|e| anyhow::anyhow!("搜索任务失败：{e}"))?
    }
}

// ── FindOperations（可替换） ────────────────────────────────────

#[derive(Debug, Clone)]
pub struct FindQuery {
    pub root: PathBuf,
    pub pattern: String,
    pub limit: usize,
}

#[derive(Debug, Default)]
pub struct FindResult {
    pub paths: Vec<String>,
    pub limit_reached: bool,
}

#[async_trait]
pub trait FindOperations: Send + Sync {
    async fn find(&self, query: FindQuery) -> anyhow::Result<FindResult>;
}

struct DefaultFindOperations;

#[async_trait]
impl FindOperations for DefaultFindOperations {
    async fn find(&self, query: FindQuery) -> anyhow::Result<FindResult> {
        tokio::task::spawn_blocking(move || native::find_files(&query))
            .await
            .map_err(|e| anyhow::anyhow!("查找任务失败：{e}"))?
    }
}

// ── LsOperations（可替换） ──────────────────────────────────────

pub struct DirEntry {
    pub name: String,
    pub is_dir: bool,
}

pub trait LsOperations: Send + Sync {
    fn read_dir(&self, path: &Path) -> anyhow::Result<Vec<DirEntry>>;
    fn is_dir(&self, path: &Path) -> anyhow::Result<bool>;
    fn path_exists(&self, path: &Path) -> anyhow::Result<bool>;
}

struct DefaultLsOperations;

impl LsOperations for DefaultLsOperations {
    fn read_dir(&self, path: &Path) -> anyhow::Result<Vec<DirEntry>> {
        let rd = std::fs::read_dir(path)?;
        let mut items: Vec<DirEntry> = rd
            .flatten()
            .map(|entry| DirEntry {
                name: entry.file_name().to_string_lossy().to_string(),
                is_dir: entry.file_type().map(|t| t.is_dir()).unwrap_or(false),
            })
            .collect();
        items.sort_by_key(|e| e.name.to_lowercase());
        Ok(items)
    }
    fn is_dir(&self, path: &Path) -> anyhow::Result<bool> {
        Ok(std::fs::metadata(path).map(|m| m.is_dir()).unwrap_or(false))
    }
    fn path_exists(&self, path: &Path) -> anyhow::Result<bool> {
        Ok(path.exists())
    }
}

/// 提供 grep、find、ls 的扩展（默认启用）。
pub struct FileSearchExtension {
    cwd: PathBuf,
    grep_operations: Arc<dyn GrepOperations>,
    find_operations: Arc<dyn FindOperations>,
    ls_operations: Arc<dyn LsOperations>,
}

impl FileSearchExtension {
    pub fn new(cwd: PathBuf) -> Self {
        Self {
            cwd,
            grep_operations: Arc::new(DefaultGrepOperations),
            find_operations: Arc::new(DefaultFindOperations),
            ls_operations: Arc::new(DefaultLsOperations),
        }
    }

    pub fn with_grep_operations(mut self, ops: Arc<dyn GrepOperations>) -> Self {
        self.grep_operations = ops;
        self
    }

    pub fn with_find_operations(mut self, ops: Arc<dyn FindOperations>) -> Self {
        self.find_operations = ops;
        self
    }

    pub fn with_ls_operations(mut self, ops: Arc<dyn LsOperations>) -> Self {
        self.ls_operations = ops;
        self
    }
}

impl Extension for FileSearchExtension {
    fn name(&self) -> Cow<'static, str> {
        "file_search".into()
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn default_state(&self) -> crate::extension::ExtensionDefault {
        crate::extension::ExtensionDefault::Enabled
    }

    fn tools(&self) -> Vec<ToolDefinition> {
        vec![
            ToolDefinition {
                tool: Box::new(GrepTool {
                    cwd: self.cwd.clone(),
                    operations: self.grep_operations.clone(),
                }),
                snippet: "按模式搜索文件内容（遵守 .gitignore）",
                guidelines: &["搜索文件内容时使用 grep"],
                prepare_arguments: None,
                before_tool_call: None,
                after_tool_call: None,
                renderer: Some(Arc::new(ListRenderer::grep())),
            },
            ToolDefinition {
                tool: Box::new(FindTool {
                    cwd: self.cwd.clone(),
                    operations: self.find_operations.clone(),
                }),
                snippet: "按 glob 模式查找文件（遵守 .gitignore）",
                guidelines: &["按模式定位文件时使用 find"],
                prepare_arguments: None,
                before_tool_call: None,
                after_tool_call: None,
                renderer: Some(Arc::new(ListRenderer::find())),
            },
            ToolDefinition {
                tool: Box::new(LsTool {
                    cwd: self.cwd.clone(),
                    operations: self.ls_operations.clone(),
                }),
                snippet: "列出目录内容",
                guidelines: &["浏览目录结构时使用 ls"],
                prepare_arguments: None,
                before_tool_call: None,
                after_tool_call: None,
                renderer: Some(Arc::new(ListRenderer::ls())),
            },
        ]
    }
}

// ── 常量 ────────────────────────────────────────────────────────

const GREP_DEFAULT_LIMIT: u64 = 100;
const GREP_MAX_LINE_LENGTH: usize = 500;
const FIND_DEFAULT_LIMIT: u64 = 1000;
const LS_DEFAULT_LIMIT: u64 = 500;
const DEFAULT_MAX_BYTES: usize = 50 * 1024;

// =====================================================================
// grep 工具
// =====================================================================

struct GrepTool {
    cwd: PathBuf,
    operations: Arc<dyn GrepOperations>,
}

#[async_trait]
impl AgentTool for GrepTool {
    fn name(&self) -> &str {
        "grep"
    }
    fn label(&self) -> &str {
        "grep"
    }
    fn description(&self) -> &str {
        "按模式搜索文件内容，返回匹配行及文件路径与行号。遵守 .gitignore，包含隐藏文件；二进制文件自动跳过。输出截断至 100 条匹配或 50KB；支持上下文行。"
    }
    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "required": ["pattern"],
            "properties": {
                "pattern": {
                    "type": "string",
                    "description": "要搜索的正则表达式（literal=true 时按字面量匹配）"
                },
                "path": {
                    "type": "string",
                    "description": "要搜索的目录或文件（默认当前目录）"
                },
                "glob": {
                    "type": "string",
                    "description": "用 glob 模式过滤文件，如 '*.rs' 或 '**/*.spec.rs'"
                },
                "ignoreCase": {
                    "type": "boolean",
                    "description": "忽略大小写（默认 false）"
                },
                "literal": {
                    "type": "boolean",
                    "description": "按字面量匹配而非正则（默认 false）"
                },
                "context": {
                    "type": "number",
                    "description": "每条匹配前后附带的上下文行数（默认 0）"
                },
                "limit": {
                    "type": "number",
                    "description": "最多返回的匹配数（默认 100）"
                }
            }
        })
    }

    async fn execute(
        &self,
        params: serde_json::Value,
        ctx: ToolContext,
    ) -> Result<ToolResult, ToolError> {
        let pattern = params["pattern"]
            .as_str()
            .ok_or_else(|| ToolError::InvalidArgs("缺少 'pattern' 参数".into()))?;
        let search_path = params["path"].as_str().unwrap_or(".");
        let root = resolve_path(search_path, &self.cwd);
        let glob = params["glob"].as_str();
        let ignore_case = params["ignoreCase"].as_bool().unwrap_or(false);
        let literal = params["literal"].as_bool().unwrap_or(false);
        let context = params["context"].as_u64().unwrap_or(0) as usize;
        let limit = params["limit"].as_u64().unwrap_or(GREP_DEFAULT_LIMIT) as usize;

        if !root.exists() {
            return Err(ToolError::Failed(format!("路径不存在：{}", root.display())));
        }
        if ctx.cancel.is_cancelled() {
            return Err(ToolError::Cancelled);
        }

        // 提前校验，让模型拿到可操作的参数错误。
        if !literal {
            regex::RegexBuilder::new(pattern)
                .case_insensitive(ignore_case)
                .build()
                .map_err(|e| ToolError::InvalidArgs(format!("无效的正则表达式：{e}")))?;
        }
        if let Some(glob) = glob {
            globset::Glob::new(glob)
                .map_err(|e| ToolError::InvalidArgs(format!("无效的 glob 模式：{e}")))?;
        }

        let result = self
            .operations
            .search(GrepQuery {
                pattern: pattern.to_string(),
                root: root.clone(),
                glob: glob.map(str::to_string),
                ignore_case,
                literal,
                context,
                limit,
            })
            .await
            .map_err(|e| ToolError::Failed(format!("搜索失败：{e}")))?;

        if ctx.cancel.is_cancelled() {
            return Err(ToolError::Cancelled);
        }

        Ok(ToolResult {
            content: vec![Content::Text {
                text: format_grep_output(result, limit),
            }],
            details: serde_json::Value::Null,
        })
    }
}

/// 拼装 grep 输出：`path:line: text`（匹配）与 `path-line- text`（上下文）。
fn format_grep_output(result: GrepResult, limit: usize) -> String {
    if result.lines.is_empty() {
        return "没有匹配结果".to_string();
    }

    let mut lines_truncated = false;
    let mut rendered: Vec<String> = Vec::with_capacity(result.lines.len());
    for line in &result.lines {
        let text = truncate_line(&line.text, GREP_MAX_LINE_LENGTH, &mut lines_truncated);
        if line.is_match {
            rendered.push(format!("{}:{}: {}", line.path, line.line_number, text));
        } else {
            rendered.push(format!("{}-{}- {}", line.path, line.line_number, text));
        }
    }

    let (output_lines, bytes_truncated) = cap_bytes(rendered, DEFAULT_MAX_BYTES);
    let mut notices: Vec<String> = Vec::new();
    if result.limit_reached {
        notices.push(format!(
            "{limit} matches limit reached. Use limit={} for more, or refine pattern",
            limit * 2
        ));
    }
    if bytes_truncated {
        notices.push(format!("{} limit reached", format_size(DEFAULT_MAX_BYTES)));
    }
    if lines_truncated {
        notices.push(format!(
            "部分行截断到 {GREP_MAX_LINE_LENGTH} 字符，使用 read 查看完整内容"
        ));
    }

    let mut output = output_lines.join("\n");
    if !notices.is_empty() {
        output.push_str(&format!("\n\n[{}]", notices.join(". ")));
    }
    output
}

// =====================================================================
// find 工具
// =====================================================================

struct FindTool {
    cwd: PathBuf,
    operations: Arc<dyn FindOperations>,
}

#[async_trait]
impl AgentTool for FindTool {
    fn name(&self) -> &str {
        "find"
    }
    fn label(&self) -> &str {
        "find"
    }
    fn description(&self) -> &str {
        "按 glob 模式查找文件，返回相对于搜索目录的文件路径。遵守 .gitignore，包含隐藏文件，忽略 node_modules 与 .git。输出截断至 1000 条或 50KB。"
    }
    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "required": ["pattern"],
            "properties": {
                "pattern": {
                    "type": "string",
                    "description": "要匹配文件的 glob 模式，如 '*.rs'、'**/*.json' 或 'src/**/*.spec.rs'"
                },
                "path": {
                    "type": "string",
                    "description": "要搜索的目录（默认当前目录）"
                },
                "limit": {
                    "type": "number",
                    "description": "最多返回的结果数（默认 1000）"
                }
            }
        })
    }

    async fn execute(
        &self,
        params: serde_json::Value,
        ctx: ToolContext,
    ) -> Result<ToolResult, ToolError> {
        let pattern = params["pattern"]
            .as_str()
            .ok_or_else(|| ToolError::InvalidArgs("缺少 'pattern' 参数".into()))?;
        let search_path = params["path"].as_str().unwrap_or(".");
        let root = resolve_path(search_path, &self.cwd);
        let limit = params["limit"].as_u64().unwrap_or(FIND_DEFAULT_LIMIT) as usize;

        if !root.exists() {
            return Err(ToolError::Failed(format!("路径不存在：{}", root.display())));
        }
        if ctx.cancel.is_cancelled() {
            return Err(ToolError::Cancelled);
        }
        globset::Glob::new(pattern)
            .map_err(|e| ToolError::InvalidArgs(format!("无效的 glob 模式：{e}")))?;

        let result = self
            .operations
            .find(FindQuery {
                root,
                pattern: pattern.to_string(),
                limit,
            })
            .await
            .map_err(|e| ToolError::Failed(format!("查找失败：{e}")))?;

        if ctx.cancel.is_cancelled() {
            return Err(ToolError::Cancelled);
        }

        let mut text = if result.paths.is_empty() {
            "没有符合条件的文件".to_string()
        } else {
            let (lines, bytes_truncated) = cap_bytes(result.paths, DEFAULT_MAX_BYTES);
            let mut notices: Vec<String> = Vec::new();
            if result.limit_reached {
                notices.push(format!(
                    "{limit} results limit reached. Use limit={} for more, or refine pattern",
                    limit * 2
                ));
            }
            if bytes_truncated {
                notices.push(format!("{} limit reached", format_size(DEFAULT_MAX_BYTES)));
            }
            let mut output = lines.join("\n");
            if !notices.is_empty() {
                output.push_str(&format!("\n\n[{}]", notices.join(". ")));
            }
            output
        };
        // 避免尾随换行差异
        text = text.trim_end().to_string();

        Ok(ToolResult {
            content: vec![Content::Text { text }],
            details: serde_json::Value::Null,
        })
    }
}

// =====================================================================
// ls 工具
// =====================================================================

struct LsTool {
    cwd: PathBuf,
    operations: Arc<dyn LsOperations>,
}

#[async_trait]
impl AgentTool for LsTool {
    fn name(&self) -> &str {
        "ls"
    }
    fn label(&self) -> &str {
        "ls"
    }
    fn description(&self) -> &str {
        "列出目录内容，条目按字母排序，目录带 '/' 后缀。包含点文件。输出截断至 500 条或 50KB。"
    }
    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "要列出的目录（默认当前目录）"
                },
                "limit": {
                    "type": "number",
                    "description": "最多返回的条目数（默认 500）"
                }
            }
        })
    }

    async fn execute(
        &self,
        params: serde_json::Value,
        ctx: ToolContext,
    ) -> Result<ToolResult, ToolError> {
        let search_path = params["path"].as_str().unwrap_or(".");
        let limit = params["limit"].as_u64().unwrap_or(LS_DEFAULT_LIMIT) as usize;

        let abs_path = resolve_path(search_path, &self.cwd);

        if !self.operations.path_exists(&abs_path).unwrap_or(false) {
            return Err(ToolError::Failed(format!(
                "路径不存在：{}",
                abs_path.display()
            )));
        }
        if !self.operations.is_dir(&abs_path).unwrap_or(false) {
            return Err(ToolError::Failed(format!(
                "不是目录：{}",
                abs_path.display()
            )));
        }
        if ctx.cancel.is_cancelled() {
            return Err(ToolError::Cancelled);
        }

        let mut items = match self.operations.read_dir(&abs_path) {
            Ok(items) => items,
            Err(e) => return Err(ToolError::Failed(format!("无法读取目录：{e}"))),
        };
        items.sort_by_key(|entry| entry.name.to_lowercase());
        let limit_reached = items.len() > limit;

        let entries: Vec<String> = items
            .into_iter()
            .take(limit)
            .map(|entry| {
                if entry.is_dir {
                    format!("{}/", entry.name)
                } else {
                    entry.name
                }
            })
            .collect();

        if entries.is_empty() {
            return Ok(ToolResult {
                content: vec![Content::Text {
                    text: "(empty directory)".to_string(),
                }],
                details: serde_json::Value::Null,
            });
        }

        let (lines, bytes_truncated) = cap_bytes(entries, DEFAULT_MAX_BYTES);
        let mut notices: Vec<String> = Vec::new();
        if limit_reached {
            notices.push(format!(
                "{limit} entries limit reached. Use limit={} for more",
                limit * 2
            ));
        }
        if bytes_truncated {
            notices.push(format!("{} limit reached", format_size(DEFAULT_MAX_BYTES)));
        }
        let mut output = lines.join("\n");
        if !notices.is_empty() {
            output.push_str(&format!("\n\n[{}]", notices.join(". ")));
        }

        Ok(ToolResult {
            content: vec![Content::Text {
                text: output.trim_end().to_string(),
            }],
            details: serde_json::Value::Null,
        })
    }
}

// =====================================================================
// 辅助函数
// =====================================================================

fn resolve_path(path: &str, cwd: &Path) -> PathBuf {
    crate::util::paths::resolve_path(path, cwd)
}

fn format_size(bytes: usize) -> String {
    crate::builtin::format_size(bytes)
}

/// 截断单行到指定字符数（按字符而非字节，避免多字节边界 panic）。
fn truncate_line(line: &str, max_chars: usize, truncated: &mut bool) -> String {
    let mut out = String::with_capacity(line.len().min(max_chars));
    for (index, ch) in line.chars().enumerate() {
        if index == max_chars {
            *truncated = true;
            out.push_str("...[已截断]");
            break;
        }
        out.push(ch);
    }
    out
}

/// 应用总字节预算；返回保留的行与是否发生截断。
fn cap_bytes(lines: Vec<String>, max_bytes: usize) -> (Vec<String>, bool) {
    let mut kept = Vec::with_capacity(lines.len());
    let mut used = 0usize;
    for line in lines {
        let cost = line.len() + 1;
        if used + cost > max_bytes {
            return (kept, true);
        }
        used += cost;
        kept.push(line);
    }
    (kept, false)
}

fn shorten_path_str(path: &str) -> String {
    crate::util::paths::shorten_path(path)
}

// =====================================================================
// 共享列表渲染器（grep / find / ls）
// =====================================================================

struct ListRenderer {
    tool_name: &'static str,
    /// 格式："{pattern}"、"/{pattern}/" 或空（不显示 pattern）。
    pattern_format: &'static str,
    no_results_text: &'static str,
    collapsed_lines: usize,
    show_glob: bool,
}

impl ListRenderer {
    fn grep() -> Self {
        Self {
            tool_name: "grep",
            pattern_format: "/{}/ ",
            no_results_text: "没有匹配结果",
            collapsed_lines: 15,
            show_glob: true,
        }
    }

    fn find() -> Self {
        Self {
            tool_name: "find",
            pattern_format: "{} in ",
            no_results_text: "没有符合条件的文件",
            collapsed_lines: 20,
            show_glob: false,
        }
    }

    fn ls() -> Self {
        Self {
            tool_name: "ls",
            pattern_format: "",
            no_results_text: "(empty directory)",
            collapsed_lines: 20,
            show_glob: false,
        }
    }
}

impl ToolRenderer for ListRenderer {
    fn render_call(
        &self,
        args: &serde_json::Value,
        theme: &dyn Theme,
        _ctx: &ToolRenderContext,
    ) -> Box<dyn Component> {
        let search_path = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
        let limit = args.get("limit").and_then(|v| v.as_u64());
        let path_display = shorten_path_str(search_path);

        let mut segments = Vec::new();
        segments.push(StyledSegment {
            text: self.tool_name.to_string(),
            style: Some(
                Style::new()
                    .fg(theme.fg_ansi(color::ToolTitle).to_string())
                    .bold(),
            ),
        });

        if !self.pattern_format.is_empty() {
            let p = args.get("pattern").and_then(|v| v.as_str()).unwrap_or("");
            let pattern_text = format!(" {}", self.pattern_format.replace("{}", p));
            segments.push(StyledSegment {
                text: pattern_text,
                style: Some(Style::new().fg(theme.fg_ansi(color::Accent).to_string())),
            });
        }

        let output_style = Style::new().fg(theme.fg_ansi(color::ToolOutput).to_string());
        segments.push(StyledSegment {
            text: format!(" {}", path_display),
            style: Some(output_style.clone()),
        });

        if self.show_glob
            && let Some(g) = args.get("glob").and_then(|v| v.as_str())
        {
            segments.push(StyledSegment {
                text: format!(" ({})", g),
                style: Some(output_style.clone()),
            });
        }

        if let Some(l) = limit {
            segments.push(StyledSegment {
                text: format!(" limit {}", l),
                style: Some(output_style.clone()),
            });
        }

        std::boxed::Box::new(crate::tui::components::Text::from_segments(
            segments, 0, 0, None,
        ))
    }

    fn render_result(
        &self,
        content: &str,
        theme: &dyn Theme,
        ctx: &ToolRenderContext,
    ) -> Option<Box<dyn Component>> {
        if content.is_empty() {
            return None;
        }
        if !ctx.expanded && !ctx.is_error {
            return None;
        }

        let output = content.trim();
        let output_style = Style::new().fg(theme.fg_ansi(color::ToolOutput).to_string());
        let muted_style = Style::new().fg(theme.fg_ansi(color::Muted).to_string());

        if output.is_empty() || output == self.no_results_text {
            return Some(std::boxed::Box::new(crate::tui::components::Text::new(
                output.to_string(),
                0,
                0,
                Some(output_style),
            )));
        }

        let lines: Vec<&str> = output.lines().collect();
        let max_lines = if ctx.expanded {
            usize::MAX
        } else {
            self.collapsed_lines
        };
        let display: Vec<&str> = lines.iter().copied().take(max_lines).collect();
        let remaining = lines.len().saturating_sub(display.len());

        let mut segments = vec![StyledSegment {
            text: "\n".to_string(),
            style: None,
        }];
        for line in &display {
            segments.push(StyledSegment {
                text: line.to_string(),
                style: Some(output_style.clone()),
            });
            segments.push(StyledSegment {
                text: "\n".to_string(),
                style: None,
            });
        }
        if remaining > 0 {
            let hint = if !ctx.expand_key.is_empty() {
                format!(
                    "... ({} more lines, {} to expand)",
                    remaining, ctx.expand_key
                )
            } else {
                format!("... ({} more lines)", remaining)
            };
            segments.push(StyledSegment {
                text: hint,
                style: Some(muted_style.clone()),
            });
        }

        Some(std::boxed::Box::new(
            crate::tui::components::Text::from_segments(segments, 0, 0, None),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.rs"), "alpha\nbeta\ngamma\n").unwrap();
        std::fs::write(dir.path().join("b.md"), "alpha md\n").unwrap();
        std::fs::create_dir_all(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("sub/c.rs"), "alpha sub\n").unwrap();
        std::fs::write(dir.path().join(".gitignore"), "b.md\n").unwrap();
        dir
    }

    fn tool_context() -> ToolContext {
        ToolContext {
            tool_call_id: "test".into(),
            tool_name: "test".into(),
            cancel: tokio_util::sync::CancellationToken::new(),
            on_update: None,
            on_progress: None,
        }
    }

    #[tokio::test]
    async fn grep_formats_matches_context_and_respects_gitignore() {
        let dir = repo();
        let tool = GrepTool {
            cwd: dir.path().to_path_buf(),
            operations: Arc::new(DefaultGrepOperations),
        };
        let result = tool
            .execute(
                serde_json::json!({"pattern": "beta", "context": 1, "limit": 10}),
                tool_context(),
            )
            .await
            .unwrap();
        let text = match &result.content[0] {
            Content::Text { text } => text.clone(),
            _ => panic!("expected text"),
        };
        assert!(text.contains("a.rs:2: beta"), "匹配行格式: {text}");
        assert!(text.contains("a.rs-1- alpha"), "上下文行格式: {text}");
        assert!(text.contains("a.rs-3- gamma"));
        assert!(!text.contains("b.md"), "应遵守 .gitignore");
    }

    #[tokio::test]
    async fn grep_invalid_regex_is_invalid_args() {
        let dir = repo();
        let tool = GrepTool {
            cwd: dir.path().to_path_buf(),
            operations: Arc::new(DefaultGrepOperations),
        };
        let err = tool
            .execute(serde_json::json!({"pattern": "("}), tool_context())
            .await;
        assert!(err.is_err());
    }

    #[tokio::test]
    async fn find_returns_sorted_paths_and_skips_ignored() {
        let dir = repo();
        let tool = FindTool {
            cwd: dir.path().to_path_buf(),
            operations: Arc::new(DefaultFindOperations),
        };
        let result = tool
            .execute(serde_json::json!({"pattern": "*.rs"}), tool_context())
            .await
            .unwrap();
        let text = match &result.content[0] {
            Content::Text { text } => text.clone(),
            _ => panic!("expected text"),
        };
        assert_eq!(text, "a.rs\nsub/c.rs");
    }

    #[tokio::test]
    async fn ls_lists_sorted_with_dir_suffix() {
        let dir = repo();
        let tool = LsTool {
            cwd: dir.path().to_path_buf(),
            operations: Arc::new(DefaultLsOperations),
        };
        let result = tool
            .execute(serde_json::json!({}), tool_context())
            .await
            .unwrap();
        let text = match &result.content[0] {
            Content::Text { text } => text.clone(),
            _ => panic!("expected text"),
        };
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines, vec![".gitignore", "a.rs", "b.md", "sub/"]);
    }
}
