//! Core traits: [`Extension`], [`ToolRenderer`], and helpers.

use crate::tui::{Component, Theme};
use std::borrow::Cow;

use crate::extension::types::{
    HookRegistration, LoopContextHookRegistration, SessionEndHookRegistration, SlashCommand,
    SteerHookRegistration, StopHookRegistration, ToolDefinition, ToolRenderContext,
    TurnHookRegistration, UserPromptHookRegistration,
};

// ── Extension default state ────────────────────────────────────

/// Default state of an extension for the /extensions UI.
/// Controls whether the extension can be toggled and its default enabled state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtensionDefault {
    /// Always loaded, cannot be toggled via /extensions (builtin).
    Builtin,
    /// Enabled by default, user can toggle via /extensions.
    Enabled,
    /// Disabled by default, user can toggle via /extensions.
    Disabled,
}

// ── Extension trait ────────────────────────────────────────────

pub trait Extension: Send + Sync + std::any::Any {
    fn name(&self) -> Cow<'static, str>;

    /// Downcast to `&dyn Any` for downcasting to concrete types.
    fn as_any(&self) -> &dyn std::any::Any;

    /// How this extension behaves in the /extensions UI.
    fn default_state(&self) -> ExtensionDefault {
        ExtensionDefault::Enabled
    }

    /// Tools this extension provides (LLM-callable), each with its own prompt metadata.
    fn tools(&self) -> Vec<ToolDefinition> {
        vec![]
    }

    /// Slash commands this extension provides (e.g. `/quit`, `/model`).
    fn commands(&self) -> Vec<SlashCommand> {
        vec![]
    }

    /// Skills this extension provides (AgentSkills-compatible).
    fn skills(&self) -> yoagent::skills::SkillSet {
        yoagent::skills::SkillSet::empty()
    }

    /// Called when `/reload` is triggered.
    fn on_reload(&self) {}

    /// Register hooks into a specific tool (including tools owned by other extensions).
    fn tool_hooks(&self) -> Vec<HookRegistration> {
        vec![]
    }

    /// 回合结束闸门：返回 Some(reason) 的扩展会阻止本次结束，并把
    /// reason 作为继续指令交回模型（例如「先跑通测试再结束」）。
    fn stop_hooks(&self) -> Vec<StopHookRegistration> {
        vec![]
    }

    /// `UserPromptSubmit` 钩子：模型回合开始前运行，返回 `Some(reason)` 拒绝。
    fn user_prompt_hooks(&self) -> Vec<UserPromptHookRegistration> {
        vec![]
    }

    /// `SessionEnd` 钩子：会话/进程结束时运行（可用于启动外部进程等收尾）。
    fn session_end_hooks(&self) -> Vec<SessionEndHookRegistration> {
        vec![]
    }

    /// 每个 LLM 请求前运行的循环上下文钩子。返回的片段追加到本轮请求尾部，
    /// 不写入会话历史、不显示在 TUI；适合注入工作区状态或临时提示词。
    fn loop_context_hooks(&self) -> Vec<LoopContextHookRegistration> {
        vec![]
    }

    /// 每个 LLM turn 开始/结束时运行的只读观察钩子。
    fn turn_hooks(&self) -> Vec<TurnHookRegistration> {
        vec![]
    }

    /// 用户发起的回合开始时运行的可见 steering 钩子。返回的消息会作为
    /// 普通 user 消息展示并持久化；同一回合最多 2 条、每条 1000 字符，
    /// 按 `(source, dedupe_key)` 去重。goal/stop-gate/overflow/recovery
    /// 等宿主续跑不运行这些钩子。
    fn steer_hooks(&self) -> Vec<SteerHookRegistration> {
        vec![]
    }

    /// Called before the session is shut down or reloaded.
    fn on_session_shutdown(&self, _reason: &str) {}

    /// Called after the session starts or reloads.
    fn on_session_start(&self, _reason: &str) {}

    /// 更新当前模型是否支持图片输入（模型切换时由 UI 调用）。
    fn set_image_support(&mut self, _supports_images: bool) {}

    /// 更新当前会话目录（切换/导入会话后由 UI 调用）。
    fn set_session_dir(&mut self, _session_dir: &std::path::Path) {}

    /// 更新项目作用域 cwd（记忆、MCP 配置等以会话 cwd 为准）。
    /// 文件工具仍使用启动工作区，不受此方法影响。
    fn set_cwd(&mut self, _cwd: &std::path::Path) {}
}

// ── ToolRenderer trait ─────────────────────────────────────────

/// Tool-specific rendering interface (matching pi's renderCall/renderResult pattern).
pub trait ToolRenderer: Send + Sync {
    /// Render the tool call portion as a Component.
    fn render_call(
        &self,
        args: &serde_json::Value,
        theme: &dyn Theme,
        ctx: &ToolRenderContext,
    ) -> Box<dyn Component>;

    /// Render the tool result body as a Component.
    fn render_result(
        &self,
        content: &str,
        theme: &dyn Theme,
        ctx: &ToolRenderContext,
    ) -> Option<Box<dyn Component>>;

    /// Whether this tool uses `renderShell: "self"` (controls its own framing).
    fn render_self(&self) -> bool {
        false
    }
}
