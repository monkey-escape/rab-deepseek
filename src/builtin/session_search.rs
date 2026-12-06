//! `session_search` 工具：在本地会话记录中检索过去的讨论。

use std::path::PathBuf;

use async_trait::async_trait;
use yoagent::types::{AgentTool, Content, ToolContext, ToolError, ToolResult};

use crate::agent::session_search::{SearchOutcome, SearchScope, search_sessions};
use crate::extension::ToolDefinition;

pub(crate) fn make_session_search_tool(cwd: PathBuf) -> ToolDefinition {
    ToolDefinition {
        tool: Box::new(SessionSearchTool { cwd }),
        snippet: "检索过去会话中的讨论、决定和命令",
        guidelines: &["用户提到“之前/上次/我们讨论过”时，用 session_search 查找历史会话"],
        prepare_arguments: None,
        before_tool_call: None,
        after_tool_call: None,
        renderer: None,
    }
}

struct SessionSearchTool {
    cwd: PathBuf,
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

        let cwd = self.cwd.clone();
        let query = query.to_string();
        let outcome = tokio::task::spawn_blocking(move || {
            let Some(root) = sessions_root() else {
                return Err("无法确定 ~/.rab/sessions 目录".to_string());
            };
            Ok(search_sessions(&root, &cwd, &query, scope, limit))
        })
        .await
        .map_err(|e| ToolError::Failed(format!("会话检索任务失败：{e}")))?
        .map_err(ToolError::Failed)?;

        if ctx.cancel.is_cancelled() {
            return Err(ToolError::Cancelled);
        }

        Ok(ToolResult {
            content: vec![Content::Text {
                text: format_outcome(&outcome, scope),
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

fn sessions_root() -> Option<PathBuf> {
    directories::BaseDirs::new().map(|dirs| dirs.home_dir().join(".rab").join("sessions"))
}

fn format_outcome(outcome: &SearchOutcome, scope: SearchScope) -> String {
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
            "\n{}. {} · {}\n   项目：{}\n   会话：{}\n   继续：rab --session {}\n",
            index + 1,
            hit.created.format("%Y-%m-%d %H:%M"),
            title,
            hit.cwd,
            hit.session_id,
            hit.session_id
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
        let text = format_outcome(&SearchOutcome::default(), SearchScope::Project);
        assert!(text.contains("没有找到"));
    }
}
