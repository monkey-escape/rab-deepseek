//! Global extension hook registry.
//!
//! Extensions can register before/after hooks on any tool. Hooks are
//! collected at startup via [`register_tool_hooks`] and invoked by
//! [`run_before_hooks`] / [`run_after_hooks`] during tool execution.

use std::collections::HashMap;
use std::sync::{Mutex, RwLock};

use crate::extension::types::{
    AfterHook, AfterToolCallResult, BeforeHook, BeforeToolCallResult, HookRegistration,
    LoopContext, LoopContextHookRegistration, SessionEndContext, SessionEndHookRegistration,
    SteerContext, SteerHookRegistration, SteerMessage, StopContext, StopHookRegistration,
    TurnContext, TurnHookRegistration, UserPromptContext, UserPromptHookRegistration,
};
use yoagent::types::{Message, ToolResult};

struct ToolHookSet {
    before: Vec<BeforeHook>,
    after: Vec<AfterHook>,
}

/// Global registry mapping tool names → extension hooks.
static EXTENSION_HOOKS: RwLock<Option<HashMap<String, ToolHookSet>>> = RwLock::new(None);

/// Global stop-gate hooks, run when an agent turn is about to end.
static STOP_HOOKS: RwLock<Option<Vec<StopHookRegistration>>> = RwLock::new(None);

/// `UserPromptSubmit` hooks: may reject a user prompt before a turn starts.
static USER_PROMPT_HOOKS: RwLock<Option<Vec<UserPromptHookRegistration>>> = RwLock::new(None);

/// `SessionEnd` hooks: notified when a session/process ends.
static SESSION_END_HOOKS: RwLock<Option<Vec<SessionEndHookRegistration>>> = RwLock::new(None);

/// Per-request loop context hooks: append hidden text to the request tail.
static LOOP_CONTEXT_HOOKS: RwLock<Option<Vec<LoopContextHookRegistration>>> = RwLock::new(None);

/// Turn-level observation hooks (start/end).
static TURN_HOOKS: RwLock<Option<Vec<TurnHookRegistration>>> = RwLock::new(None);

/// Visible steering hooks: run once at the start of a user-originated turn.
static STEER_HOOKS: RwLock<Option<Vec<SteerHookRegistration>>> = RwLock::new(None);

/// 钩子执行失败的进程内告警队列：Rhai 脚本错误只写 stderr 时，TUI 的
/// 重绘会把整行覆盖掉；TUI 在运行 user-prompt 钩子后取走并显示到状态栏（P3-40）。
static HOOK_WARNINGS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// 把告警压成单行并去掉控制字符，避免用户文件/外部响应中的 ESC/OSC
/// 序列污染 TUI 状态栏。
pub fn sanitize_hook_warning(message: &str) -> String {
    sanitize_single_line(message, 500)
}

fn sanitize_single_line(message: &str, max_chars: usize) -> String {
    let mut out = String::with_capacity(
        message
            .len()
            .min(max_chars.saturating_mul(4).saturating_add(4)),
    );
    let mut chars = message.chars();
    for ch in chars.by_ref().take(max_chars) {
        out.push(if ch.is_control() { ' ' } else { ch });
    }
    if chars.next().is_some() {
        out.push('…');
    }
    out
}

/// 记录一条钩子告警；队列有上限，print 模式不消费时也不会无限增长。
pub fn record_hook_warning(message: String) {
    let message = sanitize_hook_warning(&message);
    if let Ok(mut warnings) = HOOK_WARNINGS.lock() {
        const MAX_PENDING: usize = 32;
        if warnings.len() < MAX_PENDING {
            warnings.push(message);
        }
    }
}

/// 取走当前排队的钩子告警（TUI 用于写入状态栏）。
pub fn take_hook_warnings() -> Vec<String> {
    HOOK_WARNINGS
        .lock()
        .map(|mut warnings| std::mem::take(&mut *warnings))
        .unwrap_or_default()
}

/// 隔离一次原生钩子调用：panic 只跳过该钩子并记录告警/日志。
///
/// TUI 占用终端时临时抑制全局 panic hook：否则 hook 会执行
/// `restore_terminal_best_effort()` 关闭 raw mode，而主循环继续运行却
/// 无法正常输入（HANDOVER P2-38）。
pub(crate) fn catch_hook_panic<T>(label: &str, f: impl FnOnce() -> T) -> Result<T, ()> {
    let _guard = crate::tui::terminal::suppress_panic_hook_if_terminal_active();
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(value) => Ok(value),
        Err(payload) => {
            let detail = panic_payload_text(payload.as_ref());
            tracing::warn!(hook = label, "hook panicked; skipped");
            record_hook_warning(format!("扩展钩子「{label}」panic，已跳过：{detail}"));
            Err(())
        }
    }
}

/// 把 panic payload 转成单行短文本，避免污染状态栏。
fn panic_payload_text(payload: &(dyn std::any::Any + Send)) -> String {
    let text = payload
        .downcast_ref::<&str>()
        .map(|text| (*text).to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "非字符串 panic".to_string());
    // panic payload 可包含任意字符串；控制字符（含 ESC/OSC）若原样进入
    // 状态栏会破坏 TUI 显示，统一替换为空格。
    sanitize_single_line(&text, 200)
}

/// Rebuild every hook registry from the currently enabled extensions.
///
/// 工具 before/after、stop gate 与生命周期钩子必须在同一入口重建：启动、
/// `/reload`、`/new`、会话切换和 `/extensions` 开关都调用这里，避免某个路径
/// 只更新一部分注册表而让旧钩子继续生效（HANDOVER_REVIEW P2-33）。
pub fn install_extension_hooks<'a>(
    extensions: impl IntoIterator<Item = &'a dyn crate::extension::Extension>,
) {
    let extensions: Vec<&dyn crate::extension::Extension> = extensions.into_iter().collect();

    let tool_hooks: Vec<HookRegistration> =
        extensions.iter().flat_map(|ext| ext.tool_hooks()).collect();
    clear_tool_hooks();
    register_tool_hooks(&tool_hooks);

    let stop_hooks: Vec<StopHookRegistration> =
        extensions.iter().flat_map(|ext| ext.stop_hooks()).collect();
    clear_stop_hooks();
    register_stop_hooks(&stop_hooks);

    clear_lifecycle_hooks();
    let prompt_hooks: Vec<UserPromptHookRegistration> = extensions
        .iter()
        .flat_map(|ext| ext.user_prompt_hooks())
        .collect();
    register_user_prompt_hooks(&prompt_hooks);
    let session_end_hooks: Vec<SessionEndHookRegistration> = extensions
        .iter()
        .flat_map(|ext| ext.session_end_hooks())
        .collect();
    register_session_end_hooks(&session_end_hooks);
    let loop_context_hooks: Vec<LoopContextHookRegistration> = extensions
        .iter()
        .flat_map(|ext| ext.loop_context_hooks())
        .collect();
    register_loop_context_hooks(&loop_context_hooks);
    let turn_hooks: Vec<TurnHookRegistration> =
        extensions.iter().flat_map(|ext| ext.turn_hooks()).collect();
    register_turn_hooks(&turn_hooks);
    let steer_hooks: Vec<SteerHookRegistration> = extensions
        .iter()
        .flat_map(|ext| ext.steer_hooks())
        .collect();
    register_steer_hooks(&steer_hooks);
}

/// Clear all registered extension hooks.
pub fn clear_tool_hooks() {
    let mut map = EXTENSION_HOOKS.write().unwrap();
    *map = None;
}

/// Clear all registered stop-gate hooks.
pub fn clear_stop_hooks() {
    let mut hooks = STOP_HOOKS.write().unwrap();
    *hooks = None;
}

/// Register stop-gate hooks (called during startup / reload).
pub fn register_stop_hooks(registrations: &[StopHookRegistration]) {
    let mut hooks = STOP_HOOKS.write().unwrap();
    let list = hooks.get_or_insert_with(Vec::new);
    list.extend(registrations.iter().map(|r| StopHookRegistration {
        name: r.name.clone(),
        hook: r.hook.clone(),
    }));
}

/// Run every stop hook in registration order.
///
/// The first hook that returns a reason blocks the stop and wins; the
/// returned name identifies it for diagnostics.
pub fn run_stop_hooks(ctx: &StopContext) -> Option<(String, String)> {
    let hooks: Vec<StopHookRegistration> = {
        let guard = STOP_HOOKS.read().ok()?;
        guard.as_ref()?.clone()
    };
    for reg in &hooks {
        if let Ok(Some(reason)) = catch_hook_panic(reg.name.as_ref(), || (reg.hook)(ctx)) {
            return Some((reg.name.to_string(), reason));
        }
    }
    None
}

/// Clear all registered lifecycle hooks.
pub fn clear_lifecycle_hooks() {
    *USER_PROMPT_HOOKS.write().unwrap() = None;
    *SESSION_END_HOOKS.write().unwrap() = None;
    *LOOP_CONTEXT_HOOKS.write().unwrap() = None;
    *TURN_HOOKS.write().unwrap() = None;
    *STEER_HOOKS.write().unwrap() = None;
}

pub fn register_user_prompt_hooks(registrations: &[UserPromptHookRegistration]) {
    let mut hooks = USER_PROMPT_HOOKS.write().unwrap();
    let list = hooks.get_or_insert_with(Vec::new);
    list.extend(registrations.iter().cloned());
}

pub fn register_session_end_hooks(registrations: &[SessionEndHookRegistration]) {
    let mut hooks = SESSION_END_HOOKS.write().unwrap();
    let list = hooks.get_or_insert_with(Vec::new);
    list.extend(registrations.iter().cloned());
}

pub fn clear_loop_context_hooks() {
    *LOOP_CONTEXT_HOOKS.write().unwrap() = None;
}

pub fn register_loop_context_hooks(registrations: &[LoopContextHookRegistration]) {
    let mut hooks = LOOP_CONTEXT_HOOKS.write().unwrap();
    let list = hooks.get_or_insert_with(Vec::new);
    list.extend(registrations.iter().cloned());
}

/// Per-request loop-context caps shared by the native registry and the
/// compaction budget.
pub const MAX_LOOP_CONTEXT_FRAGMENTS: usize = 8;
pub const MAX_LOOP_CONTEXT_CHARS: usize = 4000;

/// Upper bound of hidden loop-context tokens added to one request.
///
/// `message_tokens` is `bytes / 4 + 4`; a UTF-8 char is at most 4 bytes, so
/// 4000 chars plus the marker and newlines cannot exceed ~4026 tokens.
/// Rounded up to keep the compaction estimate a strict upper bound.
pub const LOOP_CONTEXT_MAX_TOKENS: u64 = 4100;

/// Reserve the loop-context bound only when at least one hook is installed.
///
/// The hidden tail is per-request and non-reclaimable, so compaction must
/// count it like the recall block; without registered hooks it costs nothing.
pub fn loop_context_overhead_tokens() -> u64 {
    let registered = LOOP_CONTEXT_HOOKS
        .read()
        .map(|guard| guard.as_ref().is_some_and(|hooks| !hooks.is_empty()))
        .unwrap_or(false);
    if registered {
        LOOP_CONTEXT_MAX_TOKENS
    } else {
        0
    }
}

/// Run loop context hooks in registration order.
///
/// The result is bounded (8 fragments / 4000 chars per request), deduplicated,
/// and panic-isolated per registration. The caller appends it to the request
/// tail only; it is never written to session history.
pub fn run_loop_context_hooks(messages: &[Message]) -> Vec<String> {
    let hooks: Vec<LoopContextHookRegistration> = {
        let Ok(guard) = LOOP_CONTEXT_HOOKS.read() else {
            return Vec::new();
        };
        let Some(hooks) = guard.as_ref() else {
            return Vec::new();
        };
        hooks.clone()
    };
    let ctx = LoopContext { messages };
    let mut out: Vec<String> = Vec::new();
    let mut chars = 0usize;
    for reg in &hooks {
        let Ok(fragments) = catch_hook_panic(reg.name.as_ref(), || (reg.hook)(&ctx)) else {
            continue;
        };
        for fragment in fragments {
            let fragment = fragment.trim();
            if fragment.is_empty() || out.iter().any(|existing| existing.as_str() == fragment) {
                continue;
            }
            if out.len() >= MAX_LOOP_CONTEXT_FRAGMENTS || chars >= MAX_LOOP_CONTEXT_CHARS {
                break;
            }
            let (mut text, truncated) =
                crate::util::truncate::truncate_chars(fragment, MAX_LOOP_CONTEXT_CHARS - chars);
            if text.trim().is_empty() {
                break;
            }
            if truncated {
                text.pop();
                text.push('…');
            }
            chars += text.chars().count();
            out.push(text);
        }
        if out.len() >= MAX_LOOP_CONTEXT_FRAGMENTS || chars >= MAX_LOOP_CONTEXT_CHARS {
            break;
        }
    }
    out
}

pub fn clear_turn_hooks() {
    *TURN_HOOKS.write().unwrap() = None;
}

pub fn register_turn_hooks(registrations: &[TurnHookRegistration]) {
    let mut hooks = TURN_HOOKS.write().unwrap();
    let list = hooks.get_or_insert_with(Vec::new);
    list.extend(registrations.iter().cloned());
}

/// Run read-only turn observation hooks; panics skip only that registration.
pub fn run_turn_hooks(ctx: &TurnContext) {
    let hooks: Vec<TurnHookRegistration> = {
        let Ok(guard) = TURN_HOOKS.read() else {
            return;
        };
        let Some(hooks) = guard.as_ref() else {
            return;
        };
        hooks.clone()
    };
    for reg in &hooks {
        let _ = catch_hook_panic(reg.name.as_ref(), || (reg.hook)(ctx));
    }
}

pub fn clear_steer_hooks() {
    *STEER_HOOKS.write().unwrap() = None;
}

pub fn register_steer_hooks(registrations: &[SteerHookRegistration]) {
    let mut hooks = STEER_HOOKS.write().unwrap();
    let list = hooks.get_or_insert_with(Vec::new);
    list.extend(registrations.iter().cloned());
}

/// 可见 steering 的单回合预算：最多 2 条、每条 1000 字符。
pub const MAX_STEER_MESSAGES_PER_TURN: usize = 2;
pub const MAX_STEER_MESSAGE_CHARS: usize = 1000;
/// 去重键上限；防止扩展用超长文本/键撑大单回合内存。
const MAX_STEER_DEDUPE_KEY_CHARS: usize = 200;

/// Run visible steering hooks once at the start of a user-originated turn.
///
/// Messages are deduplicated by `(source, dedupe_key)` within this call and
/// bounded to 2 messages of at most 1000 chars each. Panics skip only that
/// registration. The caller injects the result through the normal steering
/// queue, so messages are displayed and persisted as ordinary user messages.
pub fn run_steer_hooks(prompt: &str, message_count: usize) -> Vec<SteerMessage> {
    let hooks: Vec<SteerHookRegistration> = {
        let Ok(guard) = STEER_HOOKS.read() else {
            return Vec::new();
        };
        let Some(hooks) = guard.as_ref() else {
            return Vec::new();
        };
        hooks.clone()
    };
    let ctx = SteerContext {
        prompt,
        message_count,
    };
    let mut out: Vec<SteerMessage> = Vec::new();
    let mut seen: Vec<(String, String)> = Vec::new();
    for reg in &hooks {
        let Ok(messages) = catch_hook_panic(reg.name.as_ref(), || (reg.hook)(&ctx)) else {
            continue;
        };
        for message in messages {
            let trimmed = message.text.trim();
            if trimmed.is_empty() {
                continue;
            }
            let (mut text, truncated) =
                crate::util::truncate::truncate_chars(trimmed, MAX_STEER_MESSAGE_CHARS);
            if text.trim().is_empty() {
                continue;
            }
            if truncated {
                text.pop();
                text.push('…');
            }
            // 空键回退到截断后的文本；显式键也有上限，避免超长字符串进入
            // 去重表和返回值（文本本身已受 1000 字符约束）。
            let key = {
                let key = message.dedupe_key.trim();
                if key.is_empty() {
                    text.clone()
                } else {
                    crate::util::truncate::truncate_chars(key, MAX_STEER_DEDUPE_KEY_CHARS).0
                }
            };
            if seen
                .iter()
                .any(|(source, existing)| source.as_str() == reg.name.as_ref() && existing == &key)
            {
                continue;
            }
            seen.push((reg.name.to_string(), key.clone()));
            out.push(SteerMessage {
                dedupe_key: key,
                text,
            });
            if out.len() >= MAX_STEER_MESSAGES_PER_TURN {
                return out;
            }
        }
    }
    out
}

/// Run `UserPromptSubmit` hooks. The first rejection wins.
///
/// 每个钩子用 `catch_unwind` 隔离：原生钩子 panic 时记录警告并跳过该钩子，
/// 不影响后续钩子，也不把 panic 展开到 TUI/print 主流程。
pub fn run_user_prompt_hooks(prompt: &str) -> Option<(String, String)> {
    let hooks: Vec<UserPromptHookRegistration> = {
        let guard = USER_PROMPT_HOOKS.read().ok()?;
        guard.as_ref()?.clone()
    };
    let ctx = UserPromptContext {
        prompt: prompt.to_string(),
    };
    for reg in &hooks {
        if let Ok(Some(reason)) = catch_hook_panic(reg.name.as_ref(), || (reg.hook)(&ctx)) {
            return Some((reg.name.to_string(), reason));
        }
    }
    None
}

/// Notify every `SessionEnd` hook.
///
/// 每个钩子用 `catch_unwind` 隔离：脚本错误在 Rhai 侧已转成警告，原生钩子
/// panic 也只跳过该钩子并记录警告，避免在退出路径上跳过终端清理或把已成功的
/// print 结果变成 101 退出。
pub fn run_session_end_hooks(ctx: &SessionEndContext) {
    let hooks: Vec<SessionEndHookRegistration> = {
        let Ok(guard) = SESSION_END_HOOKS.read() else {
            return;
        };
        let Some(hooks) = guard.as_ref() else {
            return;
        };
        hooks.clone()
    };
    for reg in &hooks {
        let _ = catch_hook_panic(reg.name.as_ref(), || (reg.hook)(ctx));
    }
}

/// Register extension hooks for a tool name (called during startup).
pub fn register_tool_hooks(registrations: &[HookRegistration]) {
    let mut map = EXTENSION_HOOKS.write().unwrap();
    let map = map.get_or_insert_with(HashMap::new);
    for reg in registrations {
        let name: &str = reg.tool_name.as_ref();
        let entry = map.entry(name.to_string()).or_insert_with(|| ToolHookSet {
            before: vec![],
            after: vec![],
        });
        if let Some(ref before) = reg.before {
            entry.before.push(before.clone());
        }
        if let Some(ref after) = reg.after {
            entry.after.push(after.clone());
        }
    }
}

/// Run all registered before-hooks for a tool. Returns the first blocking result.
///
/// Clones hook refs under the read lock and releases it before invocation,
/// so the hook system is reentrant-safe. 每个钩子单独 `catch_unwind`：原生钩子
/// panic 只跳过该钩子，后续钩子与工具执行不受影响（P3-41）。
pub fn run_before_hooks(tool_name: &str, args: &serde_json::Value) -> Option<BeforeToolCallResult> {
    let hooks: Vec<BeforeHook> = {
        let map = EXTENSION_HOOKS.read().ok()?;
        let map = map.as_ref()?;
        map.get(tool_name)
            .map(|set| set.before.clone())
            .unwrap_or_default()
    };
    for (index, hook) in hooks.iter().enumerate() {
        let label = format!("{tool_name}.before[{index}]");
        match catch_hook_panic(&label, || hook(args)) {
            Ok(Some(result)) if result.block => return Some(result),
            Ok(_) | Err(()) => {}
        }
    }
    None
}

/// Run all registered after-hooks for a tool. Returns merged overrides.
///
/// Clones hook refs under the read lock and releases it before invocation,
/// so the hook system is reentrant-safe. panic 的钩子只跳过自身，其余覆盖仍生效
/// （P3-41）。
pub fn run_after_hooks(
    tool_name: &str,
    result: &ToolResult,
    is_error: bool,
) -> Option<AfterToolCallResult> {
    let hooks: Vec<AfterHook> = {
        let map = EXTENSION_HOOKS.read().ok()?;
        let map = map.as_ref()?;
        map.get(tool_name)
            .map(|set| set.after.clone())
            .unwrap_or_default()
    };
    let mut merged: Option<AfterToolCallResult> = None;
    for (index, hook) in hooks.iter().enumerate() {
        let label = format!("{tool_name}.after[{index}]");
        if let Ok(Some(override_result)) = catch_hook_panic(&label, || hook(result, is_error)) {
            let m = merged.get_or_insert(AfterToolCallResult {
                content: None,
                details: None,
                is_error: None,
            });
            if let Some(content) = override_result.content {
                m.content = Some(content);
            }
            if let Some(details) = override_result.details {
                m.details = Some(details);
            }
            if let Some(err) = override_result.is_error {
                m.is_error = Some(err);
            }
        }
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use yoagent::types::Content;

    fn blocking_before() -> BeforeHook {
        Arc::new(|_: &serde_json::Value| {
            Some(BeforeToolCallResult {
                block: true,
                reason: "blocked by test".to_string(),
            })
        })
    }

    fn nonblocking_before() -> BeforeHook {
        Arc::new(|_: &serde_json::Value| None)
    }

    /// panic 文本进入状态栏前必须去掉换行/制表/ESC 等控制字符。
    #[test]
    fn panic_payload_text_strips_control_chars() {
        let payload: &(dyn std::any::Any + Send) = &"line\nwith\tcontrols\x1b[2J";
        let text = panic_payload_text(payload);
        assert!(!text.chars().any(char::is_control), "{text:?}");
        assert!(text.contains("line with controls"), "{text:?}");
    }

    #[test]
    fn panic_payload_text_truncates_after_sanitizing() {
        let payload: &(dyn std::any::Any + Send) = &"a".repeat(300);
        let text = panic_payload_text(payload);
        assert_eq!(text.chars().count(), 201);
        assert!(text.ends_with('…'));
    }

    fn content_after() -> AfterHook {
        Arc::new(|_: &ToolResult, _: bool| {
            Some(AfterToolCallResult {
                content: Some(vec![Content::Text {
                    text: "overridden".to_string(),
                }]),
                details: None,
                is_error: None,
            })
        })
    }

    fn err_flag_after() -> AfterHook {
        Arc::new(|_: &ToolResult, is_error: bool| {
            Some(AfterToolCallResult {
                content: None,
                details: None,
                is_error: Some(!is_error),
            })
        })
    }

    fn make_result() -> ToolResult {
        ToolResult {
            content: vec![Content::Text {
                text: "original".to_string(),
            }],
            details: serde_json::Value::Null,
        }
    }

    /// Hook 测试共享进程级注册表；Rust 默认并行执行测试，必须用同一把锁
    /// 串行化，否则一个测试的 `clear`/`install_extension_hooks(empty)` 会清掉
    /// 另一个测试刚注册的钩子（P2-37）。
    static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn test_lock() -> std::sync::MutexGuard<'static, ()> {
        TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    #[test]
    fn hook_warning_sanitizes_control_characters() {
        let sanitized = sanitize_hook_warning("a\x1b[31m\nb");
        assert!(!sanitized.chars().any(char::is_control), "{sanitized:?}");
        assert!(sanitized.starts_with("a ["), "{sanitized:?}");
    }

    #[test]
    fn hook_lifecycle() {
        let _guard = test_lock();
        // Start clean
        clear_tool_hooks();

        // No hooks returns None
        let args = serde_json::json!({"key": "value"});
        assert!(run_before_hooks("any-tool", &args).is_none());
        assert!(run_after_hooks("any-tool", &make_result(), false).is_none());

        // Register a blocking before-hook
        clear_tool_hooks();
        register_tool_hooks(&[HookRegistration {
            tool_name: std::borrow::Cow::Borrowed("test-tool"),
            before: Some(blocking_before()),
            after: None,
        }]);
        let result = run_before_hooks("test-tool", &serde_json::json!({}));
        assert!(result.is_some());
        assert!(result.unwrap().block);

        // Non-blocking before-hook passes through
        clear_tool_hooks();
        register_tool_hooks(&[HookRegistration {
            tool_name: std::borrow::Cow::Borrowed("test-tool"),
            before: Some(nonblocking_before()),
            after: None,
        }]);
        assert!(run_before_hooks("test-tool", &serde_json::json!({})).is_none());

        // After-hook overrides content
        clear_tool_hooks();
        register_tool_hooks(&[HookRegistration {
            tool_name: std::borrow::Cow::Borrowed("test-tool"),
            before: None,
            after: Some(content_after()),
        }]);
        let overridden = run_after_hooks("test-tool", &make_result(), false);
        assert!(overridden.is_some());
        let o = overridden.unwrap();
        assert!(o.content.is_some());
        let content = o.content.unwrap();
        match &content[0] {
            Content::Text { text } => {
                assert_eq!(text, "overridden");
            }
            _ => panic!("Expected Text content"),
        }

        // Hooks are isolated by tool name
        clear_tool_hooks();
        register_tool_hooks(&[HookRegistration {
            tool_name: std::borrow::Cow::Borrowed("tool-a"),
            before: Some(blocking_before()),
            after: None,
        }]);
        assert!(run_before_hooks("tool-b", &serde_json::json!({})).is_none());
        assert!(run_before_hooks("tool-a", &serde_json::json!({})).is_some());

        // Clear removes all hooks
        clear_tool_hooks();
        register_tool_hooks(&[HookRegistration {
            tool_name: std::borrow::Cow::Borrowed("test-tool"),
            before: Some(blocking_before()),
            after: None,
        }]);
        assert!(run_before_hooks("test-tool", &serde_json::json!({})).is_some());
        clear_tool_hooks();
        assert!(run_before_hooks("test-tool", &serde_json::json!({})).is_none());

        // Multiple before-hooks: first blocker wins
        clear_tool_hooks();
        register_tool_hooks(&[
            HookRegistration {
                tool_name: std::borrow::Cow::Borrowed("test-tool"),
                before: Some(nonblocking_before()),
                after: None,
            },
            HookRegistration {
                tool_name: std::borrow::Cow::Borrowed("test-tool"),
                before: Some(blocking_before()),
                after: None,
            },
        ]);
        let result = run_before_hooks("test-tool", &serde_json::json!({}));
        assert!(result.is_some());
        assert!(result.unwrap().block);

        // After-hook on error flag
        clear_tool_hooks();
        register_tool_hooks(&[HookRegistration {
            tool_name: std::borrow::Cow::Borrowed("test-tool"),
            before: None,
            after: Some(err_flag_after()),
        }]);
        let overridden = run_after_hooks("test-tool", &make_result(), false);
        assert!(overridden.is_some());
        assert_eq!(overridden.unwrap().is_error, Some(true));

        // P3-41：panic 的 before/after 钩子被隔离，后续注册仍生效。
        clear_tool_hooks();
        let panicking_before: BeforeHook = Arc::new(|_: &serde_json::Value| panic!("boom"));
        register_tool_hooks(&[
            HookRegistration {
                tool_name: std::borrow::Cow::Borrowed("test-tool"),
                before: Some(panicking_before),
                after: None,
            },
            HookRegistration {
                tool_name: std::borrow::Cow::Borrowed("test-tool"),
                before: Some(blocking_before()),
                after: None,
            },
        ]);
        let result = run_before_hooks("test-tool", &serde_json::json!({}))
            .expect("panic 后的 before 钩子仍应阻止执行");
        assert!(result.block);

        clear_tool_hooks();
        let panicking_after: AfterHook = Arc::new(|_: &ToolResult, _: bool| panic!("after boom"));
        register_tool_hooks(&[
            HookRegistration {
                tool_name: std::borrow::Cow::Borrowed("test-tool"),
                before: None,
                after: Some(panicking_after),
            },
            HookRegistration {
                tool_name: std::borrow::Cow::Borrowed("test-tool"),
                before: None,
                after: Some(content_after()),
            },
        ]);
        let merged = run_after_hooks("test-tool", &make_result(), false)
            .expect("panic 后的 after 钩子仍应合并覆盖");
        assert!(merged.content.is_some());

        // Clean up
        clear_tool_hooks();
    }

    #[test]
    fn stop_hook_lifecycle() {
        let _guard = test_lock();
        clear_stop_hooks();

        // No hooks: allow the stop.
        assert!(run_stop_hooks(&StopContext::default()).is_none());

        // A hook that blocks only on the first continuation.
        register_stop_hooks(&[StopHookRegistration {
            name: std::borrow::Cow::Borrowed("test-gate"),
            hook: Arc::new(|ctx: &StopContext| {
                (ctx.continuation_count == 0).then(|| "run the tests".to_string())
            }),
        }]);
        let ctx = StopContext::default();
        let blocked = run_stop_hooks(&ctx).expect("first stop should be blocked");
        assert_eq!(blocked.0, "test-gate");
        assert_eq!(blocked.1, "run the tests");

        // After one continuation the hook lets the turn end.
        let ctx = StopContext {
            continuation_count: 1,
            ..StopContext::default()
        };
        assert!(run_stop_hooks(&ctx).is_none());

        // P3-41：panic 的 stop 钩子被隔离，后续钩子仍能阻止回合结束。
        clear_stop_hooks();
        register_stop_hooks(&[
            StopHookRegistration {
                name: std::borrow::Cow::Borrowed("panicking"),
                hook: Arc::new(|_: &StopContext| panic!("stop boom")),
            },
            StopHookRegistration {
                name: std::borrow::Cow::Borrowed("after-panic"),
                hook: Arc::new(|_: &StopContext| Some("still blocked".to_string())),
            },
        ]);
        let blocked =
            run_stop_hooks(&StopContext::default()).expect("panic 后的 stop 钩子仍应生效");
        assert_eq!(blocked.0, "after-panic");
        assert_eq!(blocked.1, "still blocked");

        clear_stop_hooks();
        assert!(run_stop_hooks(&StopContext::default()).is_none());
    }

    #[test]
    fn lifecycle_hook_lifecycle() {
        let _guard = test_lock();
        clear_lifecycle_hooks();
        assert!(run_user_prompt_hooks("hello").is_none());

        register_user_prompt_hooks(&[UserPromptHookRegistration {
            name: std::borrow::Cow::Borrowed("prompt-gate"),
            hook: Arc::new(|ctx: &UserPromptContext| {
                (ctx.prompt == "blocked").then(|| "not allowed".to_string())
            }),
        }]);
        assert!(run_user_prompt_hooks("hello").is_none());
        let (name, reason) = run_user_prompt_hooks("blocked").expect("prompt rejected");
        assert_eq!(name, "prompt-gate");
        assert_eq!(reason, "not allowed");

        // P3-41：panic 的钩子被隔离，后续钩子仍会执行。
        clear_lifecycle_hooks();
        register_user_prompt_hooks(&[
            UserPromptHookRegistration {
                name: std::borrow::Cow::Borrowed("panicking"),
                hook: Arc::new(|_: &UserPromptContext| panic!("boom")),
            },
            UserPromptHookRegistration {
                name: std::borrow::Cow::Borrowed("after-panic"),
                hook: Arc::new(|_: &UserPromptContext| Some("still checked".to_string())),
            },
        ]);
        let (name, reason) =
            run_user_prompt_hooks("blocked").expect("panic must not skip later hooks");
        assert_eq!(name, "after-panic");
        assert_eq!(reason, "still checked");
        clear_lifecycle_hooks();

        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = seen.clone();
        register_session_end_hooks(&[
            SessionEndHookRegistration {
                name: std::borrow::Cow::Borrowed("panicking-end"),
                hook: Arc::new(|_: &SessionEndContext| panic!("bye")),
            },
            SessionEndHookRegistration {
                name: std::borrow::Cow::Borrowed("session-end"),
                hook: Arc::new(move |ctx: &SessionEndContext| {
                    sink.lock()
                        .unwrap()
                        .push((ctx.reason.clone(), ctx.session_id.clone()));
                }),
            },
        ]);
        run_session_end_hooks(&SessionEndContext {
            reason: "quit".to_string(),
            session_id: "s1".to_string(),
        });
        assert_eq!(
            *seen.lock().unwrap(),
            vec![("quit".to_string(), "s1".to_string())]
        );

        clear_lifecycle_hooks();
        assert!(run_user_prompt_hooks("blocked").is_none());
        run_session_end_hooks(&SessionEndContext::default());
        assert_eq!(seen.lock().unwrap().len(), 1);

        // P2-33：启用列表为空时，统一入口必须清空全部钩子注册表
        // （`/extensions` 关闭扩展后的行为）。
        register_tool_hooks(&[HookRegistration {
            tool_name: std::borrow::Cow::Borrowed("test-tool"),
            before: Some(Arc::new(|_: &serde_json::Value| {
                Some(BeforeToolCallResult {
                    block: true,
                    reason: "blocked".to_string(),
                })
            })),
            after: None,
        }]);
        register_stop_hooks(&[StopHookRegistration {
            name: std::borrow::Cow::Borrowed("stop"),
            hook: Arc::new(|_: &StopContext| Some("stop".to_string())),
        }]);
        register_user_prompt_hooks(&[UserPromptHookRegistration {
            name: std::borrow::Cow::Borrowed("prompt"),
            hook: Arc::new(|_: &UserPromptContext| Some("reject".to_string())),
        }]);
        let end_sink = seen.clone();
        register_session_end_hooks(&[SessionEndHookRegistration {
            name: std::borrow::Cow::Borrowed("end"),
            hook: Arc::new(move |_: &SessionEndContext| {
                end_sink
                    .lock()
                    .unwrap()
                    .push(("end".to_string(), String::new()));
            }),
        }]);

        install_extension_hooks(std::iter::empty());
        assert!(
            run_before_hooks("test-tool", &serde_json::json!({})).is_none(),
            "工具钩子应被清空"
        );
        assert!(
            run_stop_hooks(&StopContext::default()).is_none(),
            "stop 钩子应被清空"
        );
        assert!(
            run_user_prompt_hooks("blocked").is_none(),
            "user-prompt 钩子应被清空"
        );
        run_session_end_hooks(&SessionEndContext::default());
        assert_eq!(seen.lock().unwrap().len(), 1, "session-end 钩子应被清空");
    }

    #[test]
    fn loop_context_hooks_are_bounded_deduplicated_and_panic_isolated() {
        let _guard = test_lock();
        clear_lifecycle_hooks();
        let calls = Arc::new(Mutex::new(0usize));
        let first_calls = calls.clone();
        register_loop_context_hooks(&[
            LoopContextHookRegistration {
                name: std::borrow::Cow::Borrowed("panic"),
                hook: Arc::new(|_: &LoopContext<'_>| -> Vec<String> {
                    panic!("boom");
                }),
            },
            LoopContextHookRegistration {
                name: std::borrow::Cow::Borrowed("facts"),
                hook: Arc::new(move |_: &LoopContext<'_>| {
                    *first_calls.lock().unwrap() += 1;
                    let mut facts = vec!["same".to_string(), "  ".to_string()];
                    facts.push("same".to_string());
                    for index in 0..20 {
                        facts.push(format!("fact-{index}:{}", "x".repeat(600)));
                    }
                    facts
                }),
            },
        ]);

        let out = run_loop_context_hooks(&[]);
        assert_eq!(*calls.lock().unwrap(), 1);
        assert!(out.len() <= 8, "fragment budget: {}", out.len());
        assert_eq!(out[0], "same");
        assert!(!out.iter().any(|fragment| fragment.trim().is_empty()));
        assert!(out.iter().map(|f| f.chars().count()).sum::<usize>() <= 4000);
        assert!(out.iter().any(|fragment| fragment.ends_with('…')));

        clear_lifecycle_hooks();
        assert!(run_loop_context_hooks(&[]).is_empty());
    }

    #[test]
    fn turn_hooks_observe_start_and_end() {
        let _guard = test_lock();
        clear_lifecycle_hooks();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = seen.clone();
        register_turn_hooks(&[TurnHookRegistration {
            name: std::borrow::Cow::Borrowed("observe"),
            hook: Arc::new(move |ctx: &TurnContext| {
                sink.lock().unwrap().push((
                    ctx.phase.clone(),
                    ctx.last_assistant_text.clone(),
                    ctx.stop_reason.clone(),
                ));
            }),
        }]);

        run_turn_hooks(&TurnContext {
            phase: "start".to_string(),
            ..Default::default()
        });
        run_turn_hooks(&TurnContext {
            phase: "end".to_string(),
            last_assistant_text: "done".to_string(),
            stop_reason: "Stop".to_string(),
        });
        assert_eq!(
            *seen.lock().unwrap(),
            vec![
                ("start".to_string(), String::new(), String::new()),
                ("end".to_string(), "done".to_string(), "Stop".to_string())
            ]
        );

        clear_lifecycle_hooks();
        run_turn_hooks(&TurnContext::default());
        assert_eq!(seen.lock().unwrap().len(), 2);
    }

    #[test]
    fn steer_hooks_are_bounded_deduplicated_and_panic_isolated() {
        let _guard = test_lock();
        clear_lifecycle_hooks();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let first_seen = seen.clone();
        let second_seen = Arc::new(Mutex::new(0usize));
        let second_counter = second_seen.clone();
        register_steer_hooks(&[
            SteerHookRegistration {
                name: std::borrow::Cow::Borrowed("panic"),
                hook: Arc::new(|_: &SteerContext<'_>| -> Vec<SteerMessage> {
                    panic!("steer boom");
                }),
            },
            SteerHookRegistration {
                name: std::borrow::Cow::Borrowed("first"),
                hook: Arc::new(move |ctx: &SteerContext<'_>| {
                    first_seen
                        .lock()
                        .unwrap()
                        .push((ctx.prompt.to_string(), ctx.message_count));
                    vec![
                        SteerMessage {
                            dedupe_key: "state".to_string(),
                            text: "alpha".to_string(),
                        },
                        SteerMessage {
                            dedupe_key: "state".to_string(),
                            text: "duplicate".to_string(),
                        },
                        SteerMessage {
                            dedupe_key: String::new(),
                            text: "   ".to_string(),
                        },
                    ]
                }),
            },
            SteerHookRegistration {
                name: std::borrow::Cow::Borrowed("second"),
                hook: Arc::new(move |_: &SteerContext<'_>| {
                    *second_counter.lock().unwrap() += 1;
                    vec![
                        // 同一 key 但不同 source，应保留。
                        SteerMessage {
                            dedupe_key: "state".to_string(),
                            text: "beta".to_string(),
                        },
                        SteerMessage {
                            dedupe_key: "third".to_string(),
                            text: "gamma".to_string(),
                        },
                    ]
                }),
            },
        ]);

        let out = run_steer_hooks("fix it", 7);
        assert_eq!(*seen.lock().unwrap(), vec![("fix it".to_string(), 7)]);
        assert_eq!(*second_seen.lock().unwrap(), 1);
        assert_eq!(
            out.iter().map(|m| m.text.as_str()).collect::<Vec<_>>(),
            vec!["alpha", "beta"],
            "同 source 去重、跨 source 保留、上限 2 条"
        );

        clear_lifecycle_hooks();
        assert!(run_steer_hooks("fix it", 7).is_empty());
    }

    #[test]
    fn steer_hook_truncates_long_text() {
        let _guard = test_lock();
        clear_lifecycle_hooks();
        register_steer_hooks(&[SteerHookRegistration {
            name: std::borrow::Cow::Borrowed("long"),
            hook: Arc::new(|_: &SteerContext<'_>| {
                vec![
                    SteerMessage {
                        dedupe_key: String::new(),
                        text: "x".repeat(2000),
                    },
                    SteerMessage {
                        dedupe_key: "k".repeat(2000),
                        text: "second".to_string(),
                    },
                ]
            }),
        }]);

        let out = run_steer_hooks("p", 0);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].text.chars().count(), MAX_STEER_MESSAGE_CHARS);
        assert!(out[0].text.ends_with('…'));
        assert_eq!(out[0].dedupe_key.chars().count(), MAX_STEER_MESSAGE_CHARS);
        assert_eq!(
            out[1].dedupe_key.chars().count(),
            MAX_STEER_DEDUPE_KEY_CHARS
        );
        assert_eq!(out[1].text, "second");

        clear_lifecycle_hooks();
    }

    #[test]
    fn loop_context_overhead_is_reserved_only_when_registered() {
        let _guard = test_lock();
        clear_lifecycle_hooks();
        assert_eq!(loop_context_overhead_tokens(), 0);

        register_loop_context_hooks(&[LoopContextHookRegistration {
            name: std::borrow::Cow::Borrowed("budget"),
            hook: Arc::new(|_: &LoopContext<'_>| Vec::new()),
        }]);
        assert_eq!(loop_context_overhead_tokens(), LOOP_CONTEXT_MAX_TOKENS);

        clear_lifecycle_hooks();
        assert_eq!(loop_context_overhead_tokens(), 0);
    }
}
