//! SettingsSelector — the main settings menu overlay.
//!
//! Lists all configurable settings and wires changes to App state and persistence.

use crate::agent::ui::components::settings_list::{SettingItem, SettingsList};
use crate::agent::ui::theme::current_theme;
use crate::tui::Component;
use crate::tui::util::truncate_to_width;
use crossterm::event::KeyEvent;

/// Callbacks for settings changes.
pub struct SettingsCallbacks {
    pub on_change: Box<dyn FnMut(String, String)>,
    pub on_cancel: Box<dyn FnMut()>,
}

/// The settings selector component — wraps a SettingsList with all rab settings.
pub struct SettingsSelector {
    settings_list: SettingsList,
}

impl SettingsSelector {
    /// Build the settings list items from current app state.
    #[allow(clippy::too_many_arguments)]
    pub fn build_items(
        auto_compact: bool,
        hide_thinking: bool,
        collapse_tool_output: bool,
        thinking_level: &Option<String>,
        thinking_levels: &[&str],
        theme_name: &str,
        available_themes: &[String],
        default_provider: &Option<String>,
        default_model: &str,
        transport: &Option<String>,
        steering_mode: &Option<String>,
        follow_up_mode: &Option<String>,
        quiet_startup: &Option<bool>,
        collapse_changelog: &Option<bool>,
        enable_skill_commands: &Option<bool>,
        enable_install_telemetry: &Option<bool>,
        double_escape_action: &Option<String>,
        tree_filter_mode: &Option<String>,
        show_hardware_cursor: &Option<bool>,
        editor_padding_x: &Option<i32>,
        output_pad: &Option<i32>,
        autocomplete_max_visible: &Option<i32>,
        verbose: bool,
        default_project_trust: &Option<String>,
        // New parameters for missing settings
        http_idle_timeout_ms: &Option<u64>,
        clear_on_shrink: &Option<bool>,
        show_terminal_progress: &Option<bool>,
    ) -> Vec<SettingItem> {
        let mut items: Vec<SettingItem> = Vec::new();

        // ── General ───────────────────────────────────────────────
        items.push(SettingItem {
            id: "autocompact".into(),
            label: "自动压缩".into(),
            description: Some("上下文过大时自动压缩".into()),
            current_value: if auto_compact { "true" } else { "false" }.into(),
            values: Some(vec!["true".into(), "false".into()]),
        });

        items.push(SettingItem {
            id: "hide-thinking".into(),
            label: "隐藏思考".into(),
            description: Some("在助手回复中隐藏思考块".into()),
            current_value: bool_str(hide_thinking),
            values: Some(vec!["true".into(), "false".into()]),
        });

        items.push(SettingItem {
            id: "collapse-tool-output".into(),
            label: "折叠工具输出".into(),
            description: Some("默认折叠工具输出".into()),
            current_value: bool_str(collapse_tool_output),
            values: Some(vec!["true".into(), "false".into()]),
        });

        // ── Model / Provider ──────────────────────────────────────
        let provider_display = default_provider
            .as_deref()
            .unwrap_or("（未设置）")
            .to_string();
        items.push(SettingItem {
            id: "default-provider".into(),
            label: "默认供应商".into(),
            description: Some("默认 LLM 供应商".into()),
            current_value: provider_display,
            values: None,
        });

        items.push(SettingItem {
            id: "default-model".into(),
            label: "默认模型".into(),
            description: Some("默认 LLM 模型".into()),
            current_value: default_model.to_string(),
            values: None,
        });

        // ── Thinking ──────────────────────────────────────────────
        // Only offer levels the current model supports; keep the saved
        // value visible even if it is stale so the UI never lies.
        let current_thinking = thinking_level.as_deref().unwrap_or("off").to_string();
        let thinking_values = thinking_level_values(&current_thinking, thinking_levels);
        items.push(SettingItem {
            id: "thinking-level".into(),
            label: "思考档位".into(),
            description: Some("支持思考的模型的推理深度".into()),
            current_value: current_thinking,
            values: Some(thinking_values),
        });

        // ── Theme ─────────────────────────────────────────────────
        items.push(SettingItem {
            id: "theme".into(),
            label: "主题".into(),
            description: Some("界面配色主题".into()),
            current_value: theme_name.to_string(),
            values: if available_themes.is_empty() {
                Some(vec!["dark".into(), "light".into()])
            } else {
                Some(available_themes.to_vec())
            },
        });

        // ── Transport ─────────────────────────────────────────────
        let current_transport = transport.as_deref().unwrap_or("auto").to_string();
        items.push(SettingItem {
            id: "transport".into(),
            label: "传输方式".into(),
            description: Some("支持多种传输的供应商所使用的首选传输方式".into()),
            current_value: current_transport,
            values: Some(vec![
                "sse".into(),
                "websocket".into(),
                "websocket-cached".into(),
                "auto".into(),
            ]),
        });

        // ── Steering / Follow-up ──────────────────────────────────
        let current_steer = steering_mode.as_deref().unwrap_or("all").to_string();
        items.push(SettingItem {
            id: "steering-mode".into(),
            label: "引导消息模式".into(),
            description: Some("流式响应期间引导消息的投递方式".into()),
            current_value: current_steer,
            values: Some(vec!["all".into(), "one-at-a-time".into()]),
        });

        let current_follow = follow_up_mode.as_deref().unwrap_or("all").to_string();
        items.push(SettingItem {
            id: "follow-up-mode".into(),
            label: "追问消息模式".into(),
            description: Some("流式响应期间追问消息的投递方式".into()),
            current_value: current_follow,
            values: Some(vec!["all".into(), "one-at-a-time".into()]),
        });

        // ── UI / Display ──────────────────────────────────────────
        items.push(SettingItem {
            id: "quiet-startup".into(),
            label: "安静启动".into(),
            description: Some("启动时禁用详细输出".into()),
            current_value: opt_bool_str(quiet_startup),
            values: Some(vec!["true".into(), "false".into()]),
        });

        items.push(SettingItem {
            id: "collapse-changelog".into(),
            label: "折叠更新日志".into(),
            description: Some("更新后显示精简更新日志".into()),
            current_value: opt_bool_str(collapse_changelog),
            values: Some(vec!["true".into(), "false".into()]),
        });

        items.push(SettingItem {
            id: "verbose".into(),
            label: "详细日志".into(),
            description: Some("启用详细日志输出".into()),
            current_value: bool_str(verbose),
            values: Some(vec!["true".into(), "false".into()]),
        });

        // ── Input / Editor ────────────────────────────────────────
        let current_dea = double_escape_action
            .as_deref()
            .unwrap_or("tree")
            .to_string();
        items.push(SettingItem {
            id: "double-escape-action".into(),
            label: "双击 Esc 行为".into(),
            description: Some("编辑器为空时连续按两次 Esc 的动作".into()),
            current_value: current_dea,
            values: Some(vec!["tree".into(), "fork".into(), "none".into()]),
        });

        let current_tfm = tree_filter_mode.as_deref().unwrap_or("default").to_string();
        items.push(SettingItem {
            id: "tree-filter-mode".into(),
            label: "会话树过滤模式".into(),
            description: Some("打开 /tree 时的默认过滤".into()),
            current_value: current_tfm,
            values: Some(vec![
                "default".into(),
                "no-tools".into(),
                "user-only".into(),
                "labeled-only".into(),
                "all".into(),
            ]),
        });

        let current_hc = opt_bool_str(show_hardware_cursor);
        items.push(SettingItem {
            id: "show-hardware-cursor".into(),
            label: "显示硬件光标".into(),
            description: Some("显示终端光标以支持输入法".into()),
            current_value: current_hc,
            values: Some(vec!["true".into(), "false".into()]),
        });

        let current_ep = editor_padding_x
            .map(|v| v.to_string())
            .unwrap_or_else(|| "1".into());
        items.push(SettingItem {
            id: "editor-padding".into(),
            label: "编辑器内边距".into(),
            description: Some("输入编辑器的水平内边距（0-3）".into()),
            current_value: current_ep,
            values: Some(vec!["0".into(), "1".into(), "2".into(), "3".into()]),
        });

        let current_op = output_pad
            .map(|v| v.to_string())
            .unwrap_or_else(|| "0".into());
        items.push(SettingItem {
            id: "output-padding".into(),
            label: "消息内边距".into(),
            description: Some("消息的水平内边距".into()),
            current_value: current_op,
            values: Some(vec!["0".into(), "1".into()]),
        });

        let current_amv = autocomplete_max_visible
            .map(|v| v.to_string())
            .unwrap_or_else(|| "7".into());
        items.push(SettingItem {
            id: "autocomplete-max-visible".into(),
            label: "自动补全最大条目数".into(),
            description: Some("自动补全下拉框最大可见条目（3-20）".into()),
            current_value: current_amv,
            values: Some(vec![
                "3".into(),
                "5".into(),
                "7".into(),
                "10".into(),
                "15".into(),
                "20".into(),
            ]),
        });

        // ── Features ──────────────────────────────────────────────
        let current_sk = opt_bool_str(enable_skill_commands);
        items.push(SettingItem {
            id: "skill-commands".into(),
            label: "技能命令".into(),
            description: Some("将技能注册为 /skill:name 命令".into()),
            current_value: current_sk,
            values: Some(vec!["true".into(), "false".into()]),
        });

        let current_tele = opt_bool_str(enable_install_telemetry);
        items.push(SettingItem {
            id: "install-telemetry".into(),
            label: "安装遥测".into(),
            description: Some("更新后发送匿名版本/更新 ping".into()),
            current_value: current_tele,
            values: Some(vec!["true".into(), "false".into()]),
        });

        // ── Project trust ─────────────────────────────────────────
        let current_dpt = default_project_trust
            .as_deref()
            .unwrap_or("ask")
            .to_string();
        items.push(SettingItem {
            id: "default-project-trust".into(),
            label: "默认项目信任".into(),
            description: Some("项目信任决策的兜底行为".into()),
            current_value: current_dpt,
            values: Some(vec!["ask".into(), "always".into(), "never".into()]),
        });

        // ── Network ───────────────────────────────────────────────
        let http_timeout = http_idle_timeout_ms.map_or_else(
            || "（无）".to_string(),
            |ms| match ms {
                0 => "disabled".into(),
                30_000 => "30 sec".into(),
                60_000 => "1 min".into(),
                120_000 => "2 min".into(),
                300_000 => "5 min".into(),
                _ => format!("{}ms", ms),
            },
        );
        items.push(SettingItem {
            id: "http-idle-timeout".into(),
            label: "HTTP 空闲超时".into(),
            description: Some("等待 HTTP 头或响应体分块时的最大空闲间隔".into()),
            current_value: http_timeout,
            values: Some(vec![
                "30 sec".into(),
                "1 min".into(),
                "2 min".into(),
                "5 min".into(),
                "disabled".into(),
            ]),
        });

        // ── Terminal ──────────────────────────────────────────────
        items.push(SettingItem {
            id: "clear-on-shrink".into(),
            label: "缩小内容时清除空行".into(),
            description: Some("内容缩小时清除空行（可能闪烁）".into()),
            current_value: opt_bool_str(clear_on_shrink),
            values: Some(vec!["true".into(), "false".into()]),
        });

        items.push(SettingItem {
            id: "terminal-progress".into(),
            label: "终端进度".into(),
            description: Some("在终端标签栏显示 OSC 9;4 进度".into()),
            current_value: opt_bool_str(show_terminal_progress),
            values: Some(vec!["true".into(), "false".into()]),
        });

        items
    }

    /// Create a new SettingsSelector with the given items and callbacks.
    pub fn new(items: Vec<SettingItem>, callbacks: SettingsCallbacks) -> Self {
        let count = items.len();
        let settings_list = SettingsList::new(
            items,
            count.min(12),
            callbacks.on_change,
            callbacks.on_cancel,
            true,
        );

        Self { settings_list }
    }
}

impl Component for SettingsSelector {
    fn render(&mut self, width: usize) -> Vec<String> {
        let mut lines: Vec<String> = Vec::new();
        {
            let theme = current_theme();
            let title = theme.bold_accent("  设置");
            lines.push(truncate_to_width(&title, width, "", true));
            lines.push(theme.dim(&"─".repeat(width.saturating_sub(2))));
        }
        lines.push(String::new());

        // Settings list
        lines.extend(self.settings_list.render(width));

        lines
    }

    fn handle_input(&mut self, key: &KeyEvent) -> bool {
        self.settings_list.handle_input(key)
    }

    fn invalidate(&mut self) {
        self.settings_list.invalidate();
    }
}

// ── Helpers ─────────────────────────────────────────────────────

fn bool_str(v: bool) -> String {
    if v { "true" } else { "false" }.into()
}

fn opt_bool_str(v: &Option<bool>) -> String {
    match v {
        Some(true) => "true".into(),
        Some(false) => "false".into(),
        None => "（无）".into(),
    }
}

/// Values offered for the "思考档位" setting: the current model's
/// supported levels. A stale saved value (from another model) is kept at
/// the front so the displayed value is always truthful.
fn thinking_level_values(current: &str, levels: &[&str]) -> Vec<String> {
    let mut values: Vec<String> = levels.iter().map(|level| level.to_string()).collect();
    if values.is_empty() {
        values.push("off".into());
    }
    if !values.iter().any(|v| v == current) {
        values.insert(0, current.to_string());
    }
    values
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thinking_values_use_model_levels() {
        // DeepSeek: max/high/low/off supported, minimal/medium hidden.
        let values = thinking_level_values("high", &["max", "high", "low", "off"]);
        assert_eq!(values, vec!["max", "high", "low", "off"]);
    }

    #[test]
    fn thinking_values_keep_stale_saved_value() {
        // A level saved for another model stays visible at the front.
        let values = thinking_level_values("minimal", &["max", "high", "off"]);
        assert_eq!(values[0], "minimal");
        assert!(values.contains(&"high".to_string()));
    }

    #[test]
    fn thinking_values_fall_back_to_off() {
        let values = thinking_level_values("off", &[]);
        assert_eq!(values, vec!["off"]);
    }
}
