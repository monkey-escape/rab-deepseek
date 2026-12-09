pub mod coerce;
pub mod hooks;
pub mod traits;
pub mod types;

pub use coerce::{
    ValidationError, coerce_primitive_by_type, coerce_with_json_schema, validate_tool_arguments,
};
pub use hooks::{
    clear_lifecycle_hooks, clear_loop_context_hooks, clear_steer_hooks, clear_stop_hooks,
    clear_tool_hooks, clear_turn_hooks, install_extension_hooks, loop_context_overhead_tokens,
    record_hook_warning, register_loop_context_hooks, register_session_end_hooks,
    register_steer_hooks, register_stop_hooks, register_tool_hooks, register_turn_hooks,
    register_user_prompt_hooks, run_after_hooks, run_before_hooks, run_loop_context_hooks,
    run_session_end_hooks, run_steer_hooks, run_stop_hooks, run_turn_hooks, run_user_prompt_hooks,
    sanitize_hook_warning, take_hook_warnings,
};
pub use traits::{Extension, ExtensionDefault, ToolRenderer};
pub use types::{
    AfterHook, AfterToolCallResult, AutocompleteItem, BeforeHook, BeforeToolCallResult, Cancel,
    CommandHandler, CommandResult, HookRegistration, LoopContext, LoopContextHook,
    LoopContextHookRegistration, SessionEndContext, SessionEndHook, SessionEndHookRegistration,
    SlashCommand, SteerContext, SteerHook, SteerHookRegistration, SteerMessage, StopContext,
    StopHook, StopHookRegistration, ToolDefinition, ToolRenderContext, TurnContext, TurnHook,
    TurnHookRegistration, UserPromptContext, UserPromptHook, UserPromptHookRegistration,
};

use crate::settings::Settings;

/// L-7 可见 steering 的 host 归属前缀：模型能区分扩展/宿主引导与用户原话。
pub const HOST_STEER_PREFIX: &str = "[扩展引导，非用户直接输入]";

/// 给 L-7 steering 文本加 host 归属前缀；仍作为普通 user 消息持久化。
pub fn host_steer_text(text: &str) -> String {
    format!("{HOST_STEER_PREFIX} {text}")
}

/// Check whether an extension is currently enabled.
/// Builtin extensions are always enabled. Otherwise, check the settings overrides,
/// falling back to the extension's `default_state()`.
pub fn is_extension_enabled(ext: &dyn Extension, settings: &Settings) -> bool {
    match ext.default_state() {
        ExtensionDefault::Builtin => true,
        _ => {
            if let Some(&enabled) = settings.extensions_config.states.get(ext.name().as_ref()) {
                enabled
            } else {
                ext.default_state() == ExtensionDefault::Enabled
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::borrow::Cow;

    struct MockExt {
        name: &'static str,
        state: ExtensionDefault,
    }

    impl Extension for MockExt {
        fn name(&self) -> Cow<'static, str> {
            Cow::Borrowed(self.name)
        }

        fn as_any(&self) -> &dyn std::any::Any {
            self
        }

        fn default_state(&self) -> ExtensionDefault {
            self.state
        }
    }

    fn settings_with_ext(name: &str, enabled: bool) -> Settings {
        let mut s = Settings::default();
        s.extensions_config.states.insert(name.to_string(), enabled);
        s
    }

    #[test]
    fn builtin_always_enabled() {
        let ext = MockExt {
            name: "builtin",
            state: ExtensionDefault::Builtin,
        };
        let s = Settings::default();
        assert!(is_extension_enabled(&ext, &s));
    }

    #[test]
    fn enabled_by_default_when_not_in_settings() {
        let ext = MockExt {
            name: "my-ext",
            state: ExtensionDefault::Enabled,
        };
        let s = Settings::default();
        assert!(is_extension_enabled(&ext, &s));
    }

    #[test]
    fn disabled_by_default_when_not_in_settings() {
        let ext = MockExt {
            name: "my-ext",
            state: ExtensionDefault::Disabled,
        };
        let s = Settings::default();
        assert!(!is_extension_enabled(&ext, &s));
    }

    #[test]
    fn settings_overrides_enabled() {
        let ext = MockExt {
            name: "my-ext",
            state: ExtensionDefault::Disabled,
        };
        let s = settings_with_ext("my-ext", true);
        assert!(is_extension_enabled(&ext, &s));
    }

    #[test]
    fn settings_overrides_disabled() {
        let ext = MockExt {
            name: "my-ext",
            state: ExtensionDefault::Enabled,
        };
        let s = settings_with_ext("my-ext", false);
        assert!(!is_extension_enabled(&ext, &s));
    }

    #[test]
    fn settings_for_different_ext_does_not_affect() {
        let ext = MockExt {
            name: "my-ext",
            state: ExtensionDefault::Enabled,
        };
        let s = settings_with_ext("other-ext", false);
        assert!(is_extension_enabled(&ext, &s));
    }
}
