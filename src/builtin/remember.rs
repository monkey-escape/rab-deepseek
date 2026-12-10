//! `remember` 工具：模型记录一条长期事实。
//!
//! 写入项目记忆（`.rab/memory/`）。默认（ask）只记录、不固定，因此不会改变
//! 系统提示；`memoryProactive = "auto"` 时直接固定（下次会话注入）。

use crate::extension::ToolDefinition;
use crate::memory::{MemoryCategory, MemoryScope, MemoryStore};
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
        snippet: "记录一条编码相关长期记忆（默认待用户固定）",
        guidelines: &[
            "当用户明确表达长期编码偏好、环境、流程、项目知识或工具链约定时，使用 remember 记录，并必须选择合法 category；不要记录可从代码或 git 推导出的事实。",
            "只接受编码、架构设计与技术思想相关事实；个人生活、健康、关系、财务、秘密或通用百科内容会被内容门禁拒绝。",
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
        "记录一条编码相关的长期记忆（编码偏好、环境、流程、项目知识或工具链）。必须提供合法 category；只接受编码、架构设计与技术思想相关事实，个人生活、健康、关系、财务、秘密或通用百科内容会被拒绝。默认只写入项目记忆，不注入提示词；用户可用 /memory pin 固定。不要记录可从代码推导的事实。"
    }

    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "required": ["description", "category"],
            "properties": {
                "description": {
                    "type": "string",
                    "description": "一句话描述要记住的编码相关事实"
                },
                "category": {
                    "type": "string",
                    "enum": MemoryCategory::ALL,
                    "description": "必填：编码记忆类别"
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
        let category = params["category"]
            .as_str()
            .and_then(MemoryCategory::parse)
            .ok_or_else(|| {
                ToolError::InvalidArgs(format!(
                    "缺少或非法的 'category' 参数；允许值：{}",
                    MemoryCategory::allowed_list()
                ))
            })?;
        crate::memory_gate::validate_memory_content_async(description)
            .await
            .map_err(ToolError::InvalidArgs)?;
        let key = params["subject_key"]
            .as_str()
            .map(str::trim)
            .filter(|k| !k.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| crate::memory::default_subject_key(description));
        crate::memory_gate::validate_secret_material(&key).map_err(ToolError::InvalidArgs)?;

        let store = MemoryStore::new(&self.cwd, &self.agent_dir);
        let entry = store
            .upsert_categorized(
                MemoryScope::Project,
                category,
                &key,
                description,
                self.auto_pin,
            )
            .map_err(|e| ToolError::Failed(format!("记录记忆失败：{e}")))?;

        let text = if self.auto_pin {
            format!(
                "已记录并固定：{}（{}，{}）",
                entry.description,
                entry.subject_key,
                category.as_str()
            )
        } else {
            format!(
                "已记录（未固定）：{}（{}，{}）。如需注入提示词，请用户执行 /memory pin {}",
                entry.description,
                entry.subject_key,
                category.as_str(),
                entry.subject_key
            )
        };
        Ok(ToolResult {
            content: vec![Content::Text { text }],
            details: serde_json::json!({
                "subjectKey": entry.subject_key,
                "category": category.as_str(),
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
            serde_json::json!({
                "description": "统一使用 pnpm",
                "category": "coding-preference",
                "subject_key": "pref.pkg"
            }),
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
            serde_json::json!({
                "description": "部署到 eu-central-1",
                "category": "coding-environment"
            }),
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

    #[test]
    fn missing_or_invalid_category_is_invalid_args() {
        let (_root, _agent, tool) = tool("ask");
        for params in [
            serde_json::json!({"description": "统一使用 pnpm"}),
            serde_json::json!({"description": "统一使用 pnpm", "category": "personal-life"}),
        ] {
            let err = futures::executor::block_on(tool.execute(params, test_context()));
            match err {
                Err(ToolError::InvalidArgs(message)) => {
                    assert!(message.contains("category"), "{message}");
                }
                other => panic!("expected InvalidArgs, got {other:?}"),
            }
        }
    }

    #[test]
    fn rejects_non_coding_content_without_writing() {
        let (root, agent, tool) = tool("ask");
        for (description, category) in [
            ("我的家人健康状况不太好", "project-knowledge"),
            ("我的密码是 hunter2", "tooling"),
        ] {
            let error = futures::executor::block_on(tool.execute(
                serde_json::json!({"description": description, "category": category}),
                test_context(),
            ))
            .unwrap_err();
            match error {
                ToolError::InvalidArgs(message) => {
                    assert!(message.contains("拒绝记录"), "{message}");
                }
                other => panic!("expected InvalidArgs, got {other:?}"),
            }
        }
        let store = MemoryStore::new(root.path(), agent.path());
        assert!(store.load_all().0.is_empty(), "拒绝后不应写入任何文件");
    }

    #[test]
    fn rejects_secret_subject_key_without_writing() {
        let (root, agent, tool) = tool("ask");
        let error = futures::executor::block_on(tool.execute(
            serde_json::json!({
                "description": "构建统一使用 pnpm",
                "category": "tooling",
                "subject_key": "我的密码是 hunter2"
            }),
            test_context(),
        ))
        .unwrap_err();
        match error {
            ToolError::InvalidArgs(message) => {
                assert!(message.contains("拒绝记录"), "{message}");
            }
            other => panic!("expected InvalidArgs, got {other:?}"),
        }
        let store = MemoryStore::new(root.path(), agent.path());
        assert!(store.load_all().0.is_empty(), "拒绝后不应写入任何文件");
    }

    #[test]
    fn schema_category_enum_covers_all_variants() {
        let (_root, _agent, tool) = tool("ask");
        let schema = tool.parameters_schema();
        let values = schema["properties"]["category"]["enum"]
            .as_array()
            .expect("enum array");
        assert_eq!(values.len(), MemoryCategory::ALL.len());
        for category in MemoryCategory::ALL {
            let value = serde_json::Value::String(category.as_str().to_string());
            assert!(values.contains(&value), "schema missing {value:?}");
        }
    }

    #[test]
    fn recorded_entry_has_the_selected_category() {
        let (root, agent, tool) = tool("ask");
        futures::executor::block_on(tool.execute(
            serde_json::json!({
                "description": "构建统一走 pnpm",
                "category": "tooling"
            }),
            test_context(),
        ))
        .unwrap();
        let store = MemoryStore::new(root.path(), agent.path());
        let entries = store.active();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].category, Some(MemoryCategory::Tooling));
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
