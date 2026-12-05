//! `remember` 工具：模型记录一条长期事实。
//!
//! 写入项目记忆（`.rab/memory/`）。默认（ask）只记录、不固定，因此不会改变
//! 系统提示；`memoryProactive = "auto"` 时直接固定（下次会话注入）。

use crate::extension::ToolDefinition;
use crate::memory::{MemoryScope, MemoryStore};
use std::path::PathBuf;
use yoagent::types::{AgentTool, Content, ToolContext, ToolError, ToolResult};

/// 按策略创建 remember 工具；`off` 时返回 None（不向模型提供）。
pub(crate) fn make_remember_tool(
    cwd: PathBuf,
    agent_dir: PathBuf,
    proactive: String,
) -> Option<ToolDefinition> {
    if proactive == "off" {
        return None;
    }
    let auto_pin = proactive == "auto";
    Some(ToolDefinition {
        tool: Box::new(RememberTool {
            cwd,
            agent_dir,
            auto_pin,
        }),
        snippet: "记录一条长期事实（默认待用户固定）",
        guidelines: &[
            "当用户明确表达长期偏好或项目约定时，使用 remember 记录；不要记录可从代码或 git 推导出的事实。",
        ],
        prepare_arguments: None,
        before_tool_call: None,
        after_tool_call: None,
        renderer: None,
    })
}

struct RememberTool {
    cwd: PathBuf,
    agent_dir: PathBuf,
    auto_pin: bool,
}

#[async_trait::async_trait]
impl AgentTool for RememberTool {
    fn name(&self) -> &str {
        "remember"
    }

    fn label(&self) -> &str {
        "记住"
    }

    fn description(&self) -> &str {
        "记录一条长期事实（项目约定、偏好、部署信息等）。默认只写入项目记忆，不注入提示词；用户可用 /memory pin 固定。不要记录可从代码推导的事实。"
    }

    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "required": ["description"],
            "properties": {
                "description": {
                    "type": "string",
                    "description": "一句话描述要记住的事实"
                },
                "subject_key": {
                    "type": "string",
                    "description": "可选：稳定键（同键记忆会按作用域/时间合并），留空自动生成"
                }
            }
        })
    }

    async fn execute(
        &self,
        params: serde_json::Value,
        _ctx: ToolContext,
    ) -> std::result::Result<ToolResult, ToolError> {
        let description = params["description"]
            .as_str()
            .map(str::trim)
            .filter(|d| !d.is_empty())
            .ok_or_else(|| ToolError::InvalidArgs("缺少 'description' 参数".into()))?;
        let key = params["subject_key"]
            .as_str()
            .map(str::trim)
            .filter(|k| !k.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| crate::memory::default_subject_key(description));

        let store = MemoryStore::new(&self.cwd, &self.agent_dir);
        let entry = store
            .upsert(MemoryScope::Project, &key, description, self.auto_pin)
            .map_err(|e| ToolError::Failed(format!("记录记忆失败：{e}")))?;

        let text = if self.auto_pin {
            format!(
                "已记录并固定：{}（{}）",
                entry.description, entry.subject_key
            )
        } else {
            format!(
                "已记录（未固定）：{}（{}）。如需注入提示词，请用户执行 /memory pin {}",
                entry.description, entry.subject_key, entry.subject_key
            )
        };
        Ok(ToolResult {
            content: vec![Content::Text { text }],
            details: serde_json::json!({
                "subjectKey": entry.subject_key,
                "pinned": entry.pinned,
                "path": entry.path.to_string_lossy(),
            }),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(proactive: &str) -> (tempfile::TempDir, tempfile::TempDir, RememberTool) {
        let root = tempfile::tempdir().unwrap();
        let agent = tempfile::tempdir().unwrap();
        let def = make_remember_tool(
            root.path().to_path_buf(),
            agent.path().to_path_buf(),
            proactive.to_string(),
        );
        assert!(def.is_some() || proactive == "off");
        let def = def.unwrap();
        // ToolDefinition 包装了内部工具，测试直接构造同配置实现。
        let _ = &def;
        let tool = RememberTool {
            cwd: root.path().to_path_buf(),
            agent_dir: agent.path().to_path_buf(),
            auto_pin: proactive == "auto",
        };
        (root, agent, tool)
    }

    #[test]
    fn off_registers_no_tool() {
        let def = make_remember_tool(
            std::env::temp_dir(),
            std::env::temp_dir(),
            "off".to_string(),
        );
        assert!(def.is_none());
    }

    #[test]
    fn ask_mode_records_without_pinning() {
        let (_root, _agent, tool) = tool("ask");
        let result = futures::executor::block_on(tool.execute(
            serde_json::json!({"description": "统一使用 pnpm", "subject_key": "pref.pkg"}),
            test_context(),
        ))
        .unwrap();
        let text = match &result.content[0] {
            Content::Text { text } => text.clone(),
            _ => String::new(),
        };
        assert!(text.contains("未固定"));
        assert_eq!(result.details["pinned"], false);
    }

    #[test]
    fn auto_mode_pins() {
        let (_root, _agent, tool) = tool("auto");
        let result = futures::executor::block_on(tool.execute(
            serde_json::json!({"description": "部署到 eu-central-1"}),
            test_context(),
        ))
        .unwrap();
        assert_eq!(result.details["pinned"], true);
    }

    #[test]
    fn missing_description_is_invalid_args() {
        let (_root, _agent, tool) = tool("ask");
        let err = futures::executor::block_on(tool.execute(serde_json::json!({}), test_context()));
        assert!(err.is_err());
    }

    fn test_context() -> ToolContext {
        ToolContext {
            tool_call_id: "test".into(),
            tool_name: "remember".into(),
            cancel: tokio_util::sync::CancellationToken::new(),
            on_update: None,
            on_progress: None,
        }
    }
}
