//! Core types shared across the extension system.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use crate::extension::coerce::{coerce_with_json_schema, validate_tool_arguments};
use crate::extension::hooks::{run_after_hooks, run_before_hooks};
use crate::extension::traits::ToolRenderer;
use yoagent::types::{AgentTool, Content, Message, ToolContext, ToolError, ToolResult};

// ── Tool hook types ────────────────────────────────────────────

/// A before-tool-call hook: receives parsed/validated arguments, returns
/// optionally blocks execution. Matching pi's `beforeToolCall`.
pub type BeforeHook = Arc<dyn Fn(&serde_json::Value) -> Option<BeforeToolCallResult> + Send + Sync>;

/// An after-tool-call hook: receives the result and error flag, returns
/// optional overrides. Matching pi's `afterToolCall`.
pub type AfterHook = Arc<dyn Fn(&ToolResult, bool) -> Option<AfterToolCallResult> + Send + Sync>;

/// A tool hook registration: pairs a tool name with optional before/after hooks.
pub struct HookRegistration {
    pub tool_name: std::borrow::Cow<'static, str>,
    pub before: Option<BeforeHook>,
    pub after: Option<AfterHook>,
}

/// Result returned from `before_tool_call` (matching pi's `BeforeToolCallResult`).
pub struct BeforeToolCallResult {
    pub block: bool,
    pub reason: String,
}

/// Partial override returned from `after_tool_call` (matching pi's `AfterToolCallResult`).
pub struct AfterToolCallResult {
    pub content: Option<Vec<Content>>,
    pub details: Option<serde_json::Value>,
    pub is_error: Option<bool>,
}

// ── Stop gate ──────────────────────────────────────────────────

/// 回合结束时的上下文，供 stop 钩子判断「是否允许结束」。
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct StopContext {
    /// 最后一条助手消息的可见文本（可能为空）。
    pub last_assistant_text: String,
    /// 结束原因（EndTurn / MaxTurns / Error 等，字符串形式）。
    pub stop_reason: String,
    /// 本用户回合内已经被闸门续跑的次数（从 0 开始）。
    pub continuation_count: u32,
}

/// stop 钩子：返回 `Some(reason)` 表示阻止回合结束，并把 `reason`
/// 作为继续指令发回模型；返回 `None` 表示放行。
pub type StopHook = Arc<dyn Fn(&StopContext) -> Option<String> + Send + Sync>;

/// 一个 stop 钩子的注册项（名字仅用于诊断输出）。
#[derive(Clone)]
pub struct StopHookRegistration {
    pub name: std::borrow::Cow<'static, str>,
    pub hook: StopHook,
}

// ── Lifecycle hooks ────────────────────────────────────────────

/// `UserPromptSubmit` 上下文：模型回合开始前，扩展可以拒绝该提示词。
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct UserPromptContext {
    pub prompt: String,
}

/// `SessionEnd` 上下文：会话/进程结束时通知扩展（可在此启动外部进程）。
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct SessionEndContext {
    pub reason: String,
    pub session_id: String,
}

/// `UserPromptSubmit` 钩子：返回 `Some(reason)` 拒绝本次提示词。
pub type UserPromptHook = Arc<dyn Fn(&UserPromptContext) -> Option<String> + Send + Sync>;

/// `SessionEnd` 钩子：在会话结束时执行（返回值忽略）。
pub type SessionEndHook = Arc<dyn Fn(&SessionEndContext) + Send + Sync>;

#[derive(Clone)]
pub struct UserPromptHookRegistration {
    pub name: std::borrow::Cow<'static, str>,
    pub hook: UserPromptHook,
}

#[derive(Clone)]
pub struct SessionEndHookRegistration {
    pub name: std::borrow::Cow<'static, str>,
    pub hook: SessionEndHook,
}

/// 每个 LLM 请求前提供给扩展的只读上下文。
#[derive(Debug, Clone, Copy)]
pub struct LoopContext<'a> {
    pub messages: &'a [Message],
}

/// 循环上下文钩子：返回要追加到本轮请求尾部的隐藏上下文片段。
///
/// 片段只在当前请求生效，不写入会话历史；rab 会加 `[loop-context]` 标记
/// 并在前缀缓存诊断中忽略它。
pub type LoopContextHook = Arc<dyn for<'a> Fn(&LoopContext<'a>) -> Vec<String> + Send + Sync>;

#[derive(Clone)]
pub struct LoopContextHookRegistration {
    pub name: std::borrow::Cow<'static, str>,
    pub hook: LoopContextHook,
}

/// 只读的 turn 级生命周期事件（观察用途，不能注入）。
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct TurnContext {
    /// "start" 或 "end"。
    pub phase: String,
    /// 最后一条 assistant 的可见文本（start 时为空）。
    pub last_assistant_text: String,
    /// 结束原因（end 时；start 时为空）。
    pub stop_reason: String,
}

/// Turn 级观察钩子；返回值忽略。
pub type TurnHook = Arc<dyn Fn(&TurnContext) + Send + Sync>;

#[derive(Clone)]
pub struct TurnHookRegistration {
    pub name: std::borrow::Cow<'static, str>,
    pub hook: TurnHook,
}

// ── Visible steering ───────────────────────────────────────────

/// 一条由扩展提出的可见 steering 消息。
///
/// 宿主会把它作为普通 user 消息注入并持久化；`dedupe_key` 只在同一
/// `(source, dedupe_key)` 内去重，空串时以文本本身作为键。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SteerMessage {
    #[serde(default)]
    pub dedupe_key: String,
    pub text: String,
}

/// 用户回合开始时的只读上下文。
#[derive(Debug, Clone, Copy)]
pub struct SteerContext<'a> {
    /// 本轮用户提示词（技能/模板已展开）。
    pub prompt: &'a str,
    /// 注入前的上下文消息数。
    pub message_count: usize,
}

/// 可见 steering 钩子：只在用户发起的回合开始时运行，返回要展示并
/// 持久化的消息。预算、去重与单回合上限由 native 层统一执行。
pub type SteerHook = Arc<dyn for<'a> Fn(&SteerContext<'a>) -> Vec<SteerMessage> + Send + Sync>;

#[derive(Clone)]
pub struct SteerHookRegistration {
    /// 去重 source 与诊断标签；必须在同一扩展内保持稳定。
    pub name: std::borrow::Cow<'static, str>,
    pub hook: SteerHook,
}

// ── Tool definition ─────────────────────────────────────────────

/// A tool bundled with its prompt metadata.
///
/// Mirrors pi's `ToolDefinition` which carries `promptSnippet`,
/// `promptGuidelines` and `prepareArguments` directly on the tool definition.
pub struct ToolDefinition {
    pub tool: Box<dyn AgentTool>,
    /// One-line snippet for the "Available tools" section of the system prompt.
    pub snippet: &'static str,
    /// Guideline bullets for the "Guidelines" section of the system prompt.
    pub guidelines: &'static [&'static str],
    /// Optional pre-processing of raw LLM arguments before execute().
    pub prepare_arguments: Option<fn(serde_json::Value) -> Result<serde_json::Value, String>>,
    /// Called before tool execution, after argument validation.
    pub before_tool_call: Option<fn(&serde_json::Value) -> Option<BeforeToolCallResult>>,
    /// Called after tool execution, before the result is returned.
    pub after_tool_call: Option<fn(&ToolResult, bool) -> Option<AfterToolCallResult>>,
    /// Tool-specific renderer for the TUI.
    pub renderer: Option<Arc<dyn ToolRenderer>>,
}

#[async_trait::async_trait]
impl AgentTool for ToolDefinition {
    fn name(&self) -> &str {
        self.tool.name()
    }

    fn label(&self) -> &str {
        self.tool.label()
    }

    fn description(&self) -> &str {
        self.tool.description()
    }

    fn parameters_schema(&self) -> serde_json::Value {
        self.tool.parameters_schema()
    }

    async fn execute(
        &self,
        params: serde_json::Value,
        ctx: ToolContext,
    ) -> std::result::Result<ToolResult, ToolError> {
        let mut params = match self.prepare_arguments {
            Some(prepare) => prepare(params).map_err(ToolError::InvalidArgs)?,
            None => params,
        };
        // Step 1: type coercion
        let schema = self.tool.parameters_schema();
        coerce_with_json_schema(&schema, &mut params);

        // Step 2: validate against schema
        let tool_name = self.tool.name();
        validate_tool_arguments(tool_name, &schema, &params).map_err(ToolError::InvalidArgs)?;

        // Step 3: before_tool_call hook
        // 工具自带的 before 钩子是 `fn` 指针，同样逐注册项隔离 panic，
        // 避免单个工具的钩子 panic 中断整个工具执行链（P3-41）。
        if let Some(hook) = self.before_tool_call {
            let label = format!("{tool_name}.before_tool_call");
            match crate::extension::hooks::catch_hook_panic(&label, || hook(&params)) {
                Ok(Some(result)) if result.block => {
                    let reason = if result.reason.is_empty() {
                        format!("Tool {} execution blocked", tool_name)
                    } else {
                        result.reason
                    };
                    return Err(ToolError::Failed(reason));
                }
                Ok(_) | Err(()) => {}
            }
        }

        // Step 3b: extension before-execution hooks
        if let Some(result) = run_before_hooks(tool_name, &params)
            && result.block
        {
            let reason = if result.reason.is_empty() {
                format!("Tool {} execution blocked", tool_name)
            } else {
                result.reason
            };
            return Err(ToolError::Failed(reason));
        }

        // Step 4: execute the inner tool
        let (mut tool_result, mut is_error) = match self.tool.execute(params, ctx).await {
            Ok(r) => (r, false),
            Err(e) => {
                let err_text = e.to_string();
                (
                    ToolResult {
                        content: vec![Content::Text { text: err_text }],
                        details: serde_json::Value::Null,
                    },
                    true,
                )
            }
        };

        // Step 5: after_tool_call hook
        if let Some(hook) = self.after_tool_call {
            let label = format!("{tool_name}.after_tool_call");
            if let Ok(Some(override_result)) =
                crate::extension::hooks::catch_hook_panic(&label, || hook(&tool_result, is_error))
            {
                if let Some(content) = override_result.content {
                    tool_result.content = content;
                }
                if let Some(details) = override_result.details {
                    tool_result.details = details;
                }
                if let Some(err) = override_result.is_error {
                    is_error = err;
                }
            }
        }

        // Step 5b: extension after-execution hooks
        if let Some(override_result) = run_after_hooks(tool_name, &tool_result, is_error) {
            if let Some(content) = override_result.content {
                tool_result.content = content;
            }
            if let Some(details) = override_result.details {
                tool_result.details = details;
            }
            if let Some(err) = override_result.is_error {
                is_error = err;
            }
        }

        if is_error {
            let error_text: String = tool_result
                .content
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
            Err(ToolError::Failed(error_text))
        } else {
            Ok(tool_result)
        }
    }
}

// ── Slash commands ─────────────────────────────────────────────

/// An autocomplete item for slash command arguments.
#[derive(Debug, Clone)]
pub struct AutocompleteItem {
    pub value: String,
    pub label: String,
    pub description: Option<String>,
}

/// A slash command handler (built-in or extension-provided).
pub trait CommandHandler: Send + Sync {
    fn execute(&self, args: &str) -> anyhow::Result<CommandResult>;

    fn argument_completions(&self, _prefix: &str) -> Vec<AutocompleteItem> {
        vec![]
    }
}

/// Result of executing a slash command.
#[derive(Debug, Clone)]
pub enum CommandResult {
    Info(String),
    Quit,
    ModelChanged(String),
    ShowHelp,
    Reloaded,
    NewSession,
    SessionSwitched {
        path: std::path::PathBuf,
    },
    SessionInfo {
        session_id: String,
        file_path: Option<std::path::PathBuf>,
        name: Option<String>,
        message_count: usize,
        user_messages: usize,
        assistant_messages: usize,
        tool_calls: usize,
        tool_results: usize,
        total_tokens: u64,
        input_tokens: u64,
        output_tokens: u64,
        cache_read_tokens: u64,
        cache_write_tokens: u64,
        cost: f64,
    },
    /// `/session prune-images`：清理旧图片，由持有会话文件的调用方执行。
    SessionPruneImages {
        keep: usize,
        dry_run: bool,
    },
    CacheStats,
    OpenSessionSelector,
    SessionNamed {
        name: String,
    },
    OpenSettings,
    OpenExtensions,
    OpenModelSelector,
    ScopedModels,
    ExportSession {
        path: Option<String>,
    },
    ImportSession {
        path: String,
    },
    ShareSession,
    CopyLastMessage,
    ShowChangelog,
    ForkSession {
        message_id: Option<String>,
    },
    CloneSession,
    SessionTree,
    TrustDecision {
        decision: String,
    },
    CompactSession(Option<String>),
    Stop,
    FollowUp {
        text: String,
    },
    /// `/goal start`：解析后的目标与预算覆盖项（默认值由 settings 补齐）。
    GoalStart {
        objective: String,
        verify_command: String,
        max_iterations: Option<u32>,
        checkpoint_every: Option<u32>,
        max_cost_usd: Option<f64>,
        max_duration_seconds: Option<u64>,
        verify_timeout_seconds: Option<u64>,
    },
    GoalStatus,
    GoalContinue,
    GoalStop,
}

/// A registered slash command.
pub struct SlashCommand {
    pub name: String,
    pub description: String,
    pub handler: Box<dyn CommandHandler>,
}

// ── Cancellation token ─────────────────────────────────────────

/// Simple cancellation token for tool execution.
#[derive(Debug, Clone)]
pub struct Cancel {
    flag: Arc<AtomicBool>,
}

impl Cancel {
    pub fn new() -> Self {
        Self {
            flag: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::Relaxed)
    }

    pub fn cancel(&self) {
        self.flag.store(true, Ordering::Relaxed);
    }

    pub fn check(&self) -> anyhow::Result<()> {
        if self.is_cancelled() {
            Err(anyhow::anyhow!("Operation cancelled"))
        } else {
            Ok(())
        }
    }
}

impl Default for Cancel {
    fn default() -> Self {
        Self::new()
    }
}

// ── Tool render context ────────────────────────────────────────

/// Context passed to ToolRenderer methods (matching pi's ToolRenderContext).
#[derive(Debug, Clone)]
pub struct ToolRenderContext {
    pub expanded: bool,
    pub args_complete: bool,
    pub is_partial: bool,
    pub is_error: bool,
    pub tool_call_id: String,
    pub execution_started: bool,
    pub cwd: String,
    pub duration_secs: Option<f64>,
    pub exit_code: Option<i32>,
    pub cancelled: bool,
    pub was_truncated: bool,
    pub full_output_path: Option<String>,
    pub file_path: Option<String>,
    pub expand_key: String,
    pub details: Option<serde_json::Value>,
    pub state: std::rc::Rc<std::cell::RefCell<serde_json::Value>>,
    pub invalidate: Option<tokio::sync::mpsc::UnboundedSender<()>>,
}

// ── Tests ──────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_cancel_new_not_cancelled() {
        let cancel = Cancel::new();
        assert!(!cancel.is_cancelled());
        cancel.check().unwrap();
    }

    #[test]
    fn test_cancel_after_cancel() {
        let cancel = Cancel::new();
        cancel.cancel();
        assert!(cancel.is_cancelled());
        assert!(cancel.check().is_err());
    }

    #[test]
    fn test_cancel_default_not_cancelled() {
        let cancel = Cancel::default();
        assert!(!cancel.is_cancelled());
    }

    #[test]
    fn test_cancel_is_send_sync() {
        fn assert_send<T: Send>() {}
        fn assert_sync<T: Sync>() {}
        assert_send::<Cancel>();
        assert_sync::<Cancel>();
    }
}

// ── Tests for ToolDefinition AgentTool impl ────────────────────

#[cfg(test)]
mod tool_impl_tests {
    use crate::extension::coerce::coerce_primitive_by_type;

    #[test]
    fn test_tool_definition_coerce_delegation() {
        let mut v = serde_json::json!(42);
        coerce_primitive_by_type("string", &mut v);
        assert_eq!(v, serde_json::json!("42"));
    }
}
