//! Global extension hook registry.
//!
//! Extensions can register before/after hooks on any tool. Hooks are
//! collected at startup via [`register_tool_hooks`] and invoked by
//! [`run_before_hooks`] / [`run_after_hooks`] during tool execution.

use std::collections::HashMap;
use std::sync::RwLock;

use crate::extension::types::{
    AfterHook, AfterToolCallResult, BeforeHook, BeforeToolCallResult, HookRegistration,
    SessionEndContext, SessionEndHookRegistration, StopContext, StopHookRegistration,
    UserPromptContext, UserPromptHookRegistration,
};
use yoagent::types::ToolResult;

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
        if let Some(reason) = (reg.hook)(ctx) {
            return Some((reg.name.to_string(), reason));
        }
    }
    None
}

/// Clear all registered lifecycle hooks.
pub fn clear_lifecycle_hooks() {
    *USER_PROMPT_HOOKS.write().unwrap() = None;
    *SESSION_END_HOOKS.write().unwrap() = None;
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

/// Run `UserPromptSubmit` hooks. The first rejection wins.
pub fn run_user_prompt_hooks(prompt: &str) -> Option<(String, String)> {
    let hooks: Vec<UserPromptHookRegistration> = {
        let guard = USER_PROMPT_HOOKS.read().ok()?;
        guard.as_ref()?.clone()
    };
    let ctx = UserPromptContext {
        prompt: prompt.to_string(),
    };
    for reg in &hooks {
        if let Some(reason) = (reg.hook)(&ctx) {
            return Some((reg.name.to_string(), reason));
        }
    }
    None
}

/// Notify every `SessionEnd` hook. Script (Rhai) hook errors are isolated
/// per registration, but a panicking native hook is not caught and unwinds
/// (known gap, HANDOVER_REVIEW.md P3-41).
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
        (reg.hook)(ctx);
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
/// so the hook system is reentrant-safe.
pub fn run_before_hooks(tool_name: &str, args: &serde_json::Value) -> Option<BeforeToolCallResult> {
    let hooks: Vec<BeforeHook> = {
        let map = EXTENSION_HOOKS.read().ok()?;
        let map = map.as_ref()?;
        map.get(tool_name)
            .map(|set| set.before.clone())
            .unwrap_or_default()
    };
    for hook in &hooks {
        if let Some(result) = hook(args)
            && result.block
        {
            return Some(result);
        }
    }
    None
}

/// Run all registered after-hooks for a tool. Returns merged overrides.
///
/// Clones hook refs under the read lock and releases it before invocation,
/// so the hook system is reentrant-safe.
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
    for hook in &hooks {
        if let Some(override_result) = hook(result, is_error) {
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

    /// All hook tests run sequentially (not in parallel) because they share
    /// the global EXTENSION_HOOKS static. Rust runs tests across modules in
    /// parallel by default, so we keep all hook assertions in one test.
    #[test]
    fn hook_lifecycle() {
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

        // Clean up
        clear_tool_hooks();
    }

    #[test]
    fn stop_hook_lifecycle() {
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

        clear_stop_hooks();
        assert!(run_stop_hooks(&StopContext::default()).is_none());
    }

    #[test]
    fn lifecycle_hook_lifecycle() {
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

        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = seen.clone();
        register_session_end_hooks(&[SessionEndHookRegistration {
            name: std::borrow::Cow::Borrowed("session-end"),
            hook: Arc::new(move |ctx: &SessionEndContext| {
                sink.lock()
                    .unwrap()
                    .push((ctx.reason.clone(), ctx.session_id.clone()));
            }),
        }]);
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
    }
}
