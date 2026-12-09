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
        steering_mode: &Option<String>,
        follow_up_mode: &Option<String>,
        tree_filter_mode: &Option<String>,
        editor_padding_x: &Option<i32>,
        autocomplete_max_visible: &Option<i32>,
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

        // ── Input / Editor ────────────────────────────────────────
        let current_tfm = tree_filter_mode.as_deref().unwrap_or("default").to_string();
        items.push(SettingItem {
            id: "tree-filter-mode".into(),
            label: "会话树过滤模式".into(),
            description: Some("打开 /tree 时的默认过滤".into()),
            current_value: current_tfm,
            values: Some(vec![
                "default".into(),
                "user-only".into(),
                "labeled-only".into(),
                "all".into(),
            ]),
        });

        let current_ep = editor_padding_x
            .map(|v| v.to_string())
            .unwrap_or_else(|| "0".into());
        items.push(SettingItem {
            id: "editor-padding".into(),
            label: "编辑器内边距".into(),
            description: Some("输入编辑器的水平内边距（0-3）".into()),
            current_value: current_ep,
            values: Some(vec!["0".into(), "1".into(), "2".into(), "3".into()]),
        });

        let current_amv = autocomplete_max_visible
            .map(|v| v.to_string())
            .unwrap_or_else(|| "5".into());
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
    fn settings_menu_only_lists_wired_options() {
        let themes: Vec<String> = Vec::new();
        let items = SettingsSelector::build_items(
            true,
            true,
            true,
            &None,
            &["off"],
            "dark",
            &themes,
            &None,
            &None,
            &None,
            &None,
            &None,
        );
        let ids: Vec<&str> = items.iter().map(|item| item.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "autocompact",
                "hide-thinking",
                "collapse-tool-output",
                "thinking-level",
                "theme",
                "steering-mode",
                "follow-up-mode",
                "tree-filter-mode",
                "editor-padding",
                "autocomplete-max-visible",
            ]
        );
    }

    #[test]
    fn thinking_values_fall_back_to_off() {
        let values = thinking_level_values("off", &[]);
        assert_eq!(values, vec!["off"]);
    }
}
