//! `memory` 工具：按名称或 subject_key 读取一条长期记忆的完整内容。

use std::path::PathBuf;

use async_trait::async_trait;
use yoagent::types::{AgentTool, Content, ToolContext, ToolError, ToolResult};

use crate::extension::ToolDefinition;
use crate::memory::MemoryStore;

const MAX_BODY_CHARS: usize = 16_000;

pub(crate) fn make_memory_tool(cwd: PathBuf, agent_dir: PathBuf) -> ToolDefinition {
    ToolDefinition {
        tool: Box::new(MemoryTool { cwd, agent_dir }),
        snippet: "读取一条长期记忆的完整内容（名称或 subject_key）",
        guidelines: &["需要记忆详情时使用 memory；修改记忆使用 /memory 命令"],
        prepare_arguments: None,
        before_tool_call: None,
        after_tool_call: None,
        renderer: None,
    }
}

struct MemoryTool {
    cwd: PathBuf,
    agent_dir: PathBuf,
}

#[async_trait]
impl AgentTool for MemoryTool {
    fn name(&self) -> &str {
        "memory"
    }
    fn label(&self) -> &str {
        "memory"
    }
    fn description(&self) -> &str {
        "按名称或 subject_key 读取一条长期记忆的完整内容（可带 global:/project: 前缀）。索引里只显示摘要，详情用本工具读取。"
    }
    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "required": ["target"],
            "properties": {
                "target": {
                    "type": "string",
                    "description": "记忆名称或 subject_key，可带 global:/project: 前缀"
                }
            }
        })
    }

    async fn execute(
        &self,
        params: serde_json::Value,
        ctx: ToolContext,
    ) -> Result<ToolResult, ToolError> {
        let target = params["target"]
            .as_str()
            .ok_or_else(|| ToolError::InvalidArgs("缺少 'target' 参数".into()))?;
        let store = MemoryStore::new(&self.cwd, &self.agent_dir);
        let entry = store
            .find(target)
            .map_err(|err| ToolError::Failed(err.to_string()))?;

        if ctx.cancel.is_cancelled() {
            return Err(ToolError::Cancelled);
        }

        let (body, body_truncated) =
            crate::util::truncate::truncate_chars(&entry.body, MAX_BODY_CHARS);
        let mut text = format!(
            "名称：{}\n作用域：{}\n键：{}\n已固定：{}\n新鲜度：{}\n更新时间：{}\n最后确认：{}\n过期时间：{}\n稳定性：{}\n说明：{}",
            entry.name,
            entry.scope.label(),
            entry.subject_key,
            if entry.pinned { "是" } else { "否" },
            entry.freshness().label(),
            if entry.updated_at.is_empty() {
                "-"
            } else {
                &entry.updated_at
            },
            entry.last_verified_at.as_deref().unwrap_or("-"),
            entry
                .expires_at
                .as_deref()
                .map(|value| {
                    if entry.is_expired() {
                        format!("{value}（已过期）")
                    } else {
                        value.to_string()
                    }
                })
                .unwrap_or_else(|| "-".to_string()),
            entry.volatility.as_deref().unwrap_or("stable"),
            entry.description
        );
        if !body.trim().is_empty() {
            text.push_str("\n\n正文：\n");
            text.push_str(body.trim());
            if body_truncated {
                text.push_str("\n\n[正文已截断]");
            }
        }

        Ok(ToolResult {
            content: vec![Content::Text { text }],
            details: serde_json::json!({
                "name": entry.name,
                "subjectKey": entry.subject_key,
                "scope": entry.scope.label(),
                "pinned": entry.pinned,
                "expired": entry.is_expired(),
                "bodyTruncated": body_truncated,
            }),
        })
    }
}
