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
        snippet: "读取一条编码类别长期记忆的完整内容（名称或 subject_key）",
        guidelines: &[
            "需要记忆详情时使用 memory；修改记忆使用 /memory 命令。只允许读取编码类别记忆，未分类或类别非法的条目会被拒绝。",
        ],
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
        "按名称或 subject_key 读取一条编码类别长期记忆的完整内容（可带 global:/project: 前缀）。索引里只显示摘要，详情用本工具读取；未分类或类别非法的旧条目会被拒绝，需用户用 /memory reclassify 迁移或 /memory rm 删除。"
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
        let Some(category) = entry.category else {
            return Err(ToolError::Failed(format!(
                "记忆“{}”缺少或使用非法 category，已被编码记忆门禁拒绝；请用户用 /memory legacy 查看，并用 /memory reclassify 迁移或 /memory rm 删除。",
                entry.name
            )));
        };

        let (body, body_truncated) =
            crate::util::truncate::truncate_chars(&entry.body, MAX_BODY_CHARS);
        let mut text = format!(
            "名称：{}\n作用域：{}\n键：{}\n类别：{}\n已固定：{}\n新鲜度：{}\n更新时间：{}\n最后确认：{}\n过期时间：{}\n稳定性：{}\n说明：{}",
            entry.name,
            entry.scope.label(),
            entry.subject_key,
            category.as_str(),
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
                "category": category.as_str(),
                "pinned": entry.pinned,
                "expired": entry.is_expired(),
                "bodyTruncated": body_truncated,
            }),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::{MemoryCategory, MemoryScope};

    fn tool() -> (tempfile::TempDir, tempfile::TempDir, MemoryTool) {
        let root = tempfile::tempdir().unwrap();
        let agent = tempfile::tempdir().unwrap();
        let tool = MemoryTool {
            cwd: root.path().to_path_buf(),
            agent_dir: agent.path().to_path_buf(),
        };
        (root, agent, tool)
    }

    fn context() -> ToolContext {
        ToolContext {
            tool_call_id: "test".into(),
            tool_name: "memory".into(),
            cancel: tokio_util::sync::CancellationToken::new(),
            on_update: None,
            on_progress: None,
        }
    }

    #[test]
    fn refuses_legacy_entries() {
        let (root, agent, tool) = tool();
        let store = MemoryStore::new(root.path(), agent.path());
        std::fs::create_dir_all(store.project_dir()).unwrap();
        std::fs::write(
            store.project_dir().join("legacy.md"),
            "---\nname: legacy\ndescription: 旧条目\nsubject_key: legacy.one\npinned: false\nupdated_at: 2026-01-01T00:00:00+00:00\n---\n",
        )
        .unwrap();

        let error = futures::executor::block_on(
            tool.execute(serde_json::json!({"target": "legacy.one"}), context()),
        )
        .unwrap_err();
        match error {
            ToolError::Failed(message) => {
                assert!(message.contains("门禁"), "{message}");
                assert!(message.contains("/memory reclassify"), "{message}");
            }
            other => panic!("expected Failed, got {other:?}"),
        }
    }

    #[test]
    fn reads_allowed_categorized_entries() {
        let (root, agent, tool) = tool();
        let store = MemoryStore::new(root.path(), agent.path());
        store
            .upsert_categorized(
                MemoryScope::Project,
                MemoryCategory::Tooling,
                "build.tool",
                "构建统一使用 pnpm",
                false,
            )
            .unwrap();

        let result = futures::executor::block_on(
            tool.execute(serde_json::json!({"target": "build.tool"}), context()),
        )
        .unwrap();
        let text = match &result.content[0] {
            Content::Text { text } => text,
            _ => panic!("expected text"),
        };
        assert!(text.contains("类别：tooling"), "{text}");
        assert_eq!(result.details["category"], "tooling");
    }
}
