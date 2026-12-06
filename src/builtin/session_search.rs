//! `session_search` 工具：在本地会话记录中检索过去的讨论。

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use yoagent::types::{AgentTool, Content, ToolContext, ToolError, ToolResult};

use crate::agent::session_search::{SearchOutcome, SearchScope, search_sessions};
use crate::extension::ToolDefinition;

pub(crate) fn make_session_search_tool(project_dir: PathBuf) -> ToolDefinition {
    let all_root = all_sessions_root(&project_dir);
    ToolDefinition {
        tool: Box::new(SessionSearchTool {
            project_dir,
            all_root,
        }),
        snippet: "检索过去会话中的讨论、决定和命令",
        guidelines: &["用户提到“之前/上次/我们讨论过”时，用 session_search 查找历史会话"],
        prepare_arguments: None,
        before_tool_call: None,
        after_tool_call: None,
        renderer: None,
    }
}

/// 自定义 `--session-dir` 没有统一父目录时，all 范围就退化为当前目录。
fn all_sessions_root(project_dir: &Path) -> PathBuf {
    let standard =
        directories::BaseDirs::new().map(|dirs| dirs.home_dir().join(".rab").join("sessions"));
    match standard {
        Some(standard) if project_dir.starts_with(&standard) && project_dir != standard => standard,
        _ => project_dir.to_path_buf(),
    }
}

struct SessionSearchTool {
    project_dir: PathBuf,
    all_root: PathBuf,
}

#[async_trait]
impl AgentTool for SessionSearchTool {
    fn name(&self) -> &str {
        "session_search"
    }
    fn label(&self) -> &str {
        "session_search"
    }
    fn description(&self) -> &str {
        "在本地保存的历史会话中按关键词检索（默认当前项目，scope=all 可跨项目）。返回会话标题、时间、匹配片段与继续命令。"
    }
    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "required": ["query"],
            "properties": {
                "query": {
                    "type": "string",
                    "description": "要查找的关键词或短语"
                },
                "scope": {
                    "type": "string",
                    "enum": ["project", "all"],
                    "description": "检索范围：project（默认）或 all"
                },
                "limit": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 20,
                    "description": "最多返回的会话数，默认 5"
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
        let scope = match params.get("scope").and_then(|v| v.as_str()) {
            Some(value) => {
                SearchScope::parse(value).map_err(|e| ToolError::InvalidArgs(e.to_string()))?
            }
            None => SearchScope::Project,
        };
        let limit = params.get("limit").and_then(|v| v.as_u64()).unwrap_or(5) as usize;

        let project_dir = self.project_dir.clone();
        let all_root = self.all_root.clone();
        let query = query.to_string();
        let outcome = tokio::task::spawn_blocking(move || {
            search_sessions(&project_dir, &all_root, &query, scope, limit)
        })
        .await
        .map_err(|e| ToolError::Failed(format!("会话检索任务失败：{e}")))?;

        if ctx.cancel.is_cancelled() {
            return Err(ToolError::Cancelled);
        }

        Ok(ToolResult {
            content: vec![Content::Text {
                text: format_outcome(&outcome, scope, &self.project_dir),
            }],
            details: serde_json::json!({
                "scanned": outcome.scanned,
                "skipped": outcome.skipped,
                "truncated": outcome.truncated,
                "count": outcome.hits.len(),
            }),
        })
    }
}

/// `/history <query> [--all] [--limit N]` 本地命令。
pub(crate) struct HistoryCommand {
    project_dir: PathBuf,
}

impl HistoryCommand {
    pub(crate) fn new(project_dir: PathBuf) -> Self {
        Self { project_dir }
    }
}

impl crate::extension::CommandHandler for HistoryCommand {
    fn execute(&self, args: &str) -> anyhow::Result<crate::extension::CommandResult> {
        Ok(crate::extension::CommandResult::Info(history_command(
            &self.project_dir,
            args,
        )?))
    }
}

pub(crate) fn history_command(project_dir: &Path, args: &str) -> anyhow::Result<String> {
    let mut scope = SearchScope::Project;
    let mut limit = 5usize;
    let mut words = Vec::new();
    let mut parts = args.split_whitespace();
    while let Some(word) = parts.next() {
        match word {
            "--all" | "-a" => scope = SearchScope::All,
            "--limit" | "-n" => {
                if let Some(value) = parts.next() {
                    limit = value.parse().unwrap_or(5);
                }
            }
            other => words.push(other),
        }
    }
    let query = words.join(" ");
    if query.is_empty() {
        return Ok(
            "用法：/history <关键词> [--all] [--limit N]（检索本地会话记录，不调用模型）"
                .to_string(),
        );
    }
    let all_root = all_sessions_root(project_dir);
    let outcome = search_sessions(project_dir, &all_root, &query, scope, limit);
    Ok(format_outcome(&outcome, scope, project_dir))
}

/// 生成可用的继续命令：
/// - 命中当前项目目录：`--session <id>`（自定义目录再补 `--session-dir`）；
/// - 命中其它项目：用会话文件绝对路径，避免 `--session <id>` 找不到。
fn resume_command(hit: &crate::agent::session_search::SessionHit, project_dir: &Path) -> String {
    if hit.path.parent() == Some(project_dir) {
        format!(
            "rab --session {}{}",
            hit.session_id,
            resume_suffix(project_dir)
        )
    } else {
        format!("rab --session {}", hit.path.display())
    }
}

/// 自定义 `--session-dir` 不在默认目录下时，继续命令需要带上目录。
fn resume_suffix(project_dir: &Path) -> String {
    let standard =
        directories::BaseDirs::new().map(|dirs| dirs.home_dir().join(".rab").join("sessions"));
    match standard {
        Some(standard) if project_dir.starts_with(&standard) => String::new(),
        _ => format!(" --session-dir {}", project_dir.display()),
    }
}

pub(crate) fn format_outcome(
    outcome: &SearchOutcome,
    scope: SearchScope,
    project_dir: &Path,
) -> String {
    let scope_label = match scope {
        SearchScope::Project => "当前项目",
        SearchScope::All => "全部项目",
    };

    if outcome.hits.is_empty() {
        let mut text = format!("没有找到匹配的会话（范围：{scope_label}）。");
        if outcome.scanned > 0 {
            text.push_str(&format!("已检查 {} 个会话文件。", outcome.scanned));
        }
        if outcome.truncated {
            text.push_str("候选文件较多，仅检索了最近的部分。");
        }
        return text;
    }

    let mut text = format!(
        "在 {scope_label}中找到 {} 个匹配会话（检查 {} 个文件）：\n",
        outcome.hits.len(),
        outcome.scanned
    );
    for (index, hit) in outcome.hits.iter().enumerate() {
        let title = if hit.title.is_empty() {
            "(无标题)"
        } else {
            &hit.title
        };
        text.push_str(&format!(
            "\n{}. {} · {}\n   项目：{}\n   会话：{}\n   继续：{}\n",
            index + 1,
            hit.created.format("%Y-%m-%d %H:%M"),
            title,
            hit.cwd,
            hit.session_id,
            resume_command(hit, project_dir)
        ));
        if !hit.snippet.is_empty() {
            text.push_str(&format!("   片段：{}\n", hit.snippet));
        }
    }
    if outcome.skipped > 0 {
        text.push_str(&format!(
            "\n（{} 个会话文件因过大或无法解析被跳过）",
            outcome.skipped
        ));
    }
    if outcome.truncated {
        text.push_str("\n（候选文件超过上限，仅检索了最近的部分）");
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_empty_outcome() {
        let text = format_outcome(
            &SearchOutcome::default(),
            SearchScope::Project,
            Path::new("/tmp"),
        );
        assert!(text.contains("没有找到"));
    }

    #[test]
    fn custom_session_dir_is_included_in_resume_hint() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let meta = serde_json::json!({
            "id": "s1",
            "cwd": "/x",
            "createdAt": "2026-12-01T00:00:00Z",
        });
        let entry = serde_json::json!({
            "id": "e1",
            "parent_id": null,
            "message": {
                "role": "user",
                "content": [{"type": "text", "text": "部署区域 eu-central-1"}],
                "timestamp": 1
            },
            "timestamp": 1
        });
        std::fs::write(dir.join("s1.jsonl"), format!("{meta}\n{entry}\n")).unwrap();

        let text = history_command(dir, "eu-central-1").unwrap();
        assert!(text.contains("rab --session s1 --session-dir"));
    }

    /// 跨项目命中必须给出可用的绝对路径，而不是裸 session id。
    #[test]
    fn cross_project_hits_use_absolute_path() {
        let hit = crate::agent::session_search::SessionHit {
            session_id: "b1".to_string(),
            path: Path::new("/tmp/other-proj/b1.jsonl").to_path_buf(),
            cwd: "/tmp/other-proj".to_string(),
            title: "部署".to_string(),
            created: chrono::Utc::now(),
            modified: chrono::Utc::now(),
            snippet: "eu-central-1".to_string(),
            score: 1,
        };
        let outcome = SearchOutcome {
            hits: vec![hit],
            scanned: 1,
            skipped: 0,
            truncated: false,
        };
        let text = format_outcome(&outcome, SearchScope::All, Path::new("/tmp/current-proj"));
        assert!(
            text.contains("rab --session /tmp/other-proj/b1.jsonl"),
            "text: {text}"
        );
        assert!(!text.contains("rab --session b1 "), "text: {text}");
    }
}
