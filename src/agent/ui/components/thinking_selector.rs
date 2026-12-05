//! Thinking-level selector overlay.
//!
//! Opened after a model switch when the new model supports more than one
//! reasoning depth. Simple list: Up/Down to move, Enter to confirm, Esc to
//! keep the current level.

use crate::agent::ui::theme::current_theme;
use crate::tui::Component;
use crate::tui::keybindings::{
    ACTION_SELECT_CANCEL, ACTION_SELECT_CONFIRM, ACTION_SELECT_DOWN, ACTION_SELECT_UP,
    get_keybindings,
};
use crossterm::event::KeyEvent;

pub struct ThinkingSelectorCallbacks {
    /// Called with the chosen level name (e.g. "high", "max").
    pub on_select: Box<dyn Fn(String)>,
    /// Called when the user cancels (keeps the current level).
    pub on_cancel: Box<dyn Fn()>,
}

pub struct ThinkingSelector {
    levels: Vec<&'static str>,
    selected_index: usize,
    current: Option<String>,
    callbacks: ThinkingSelectorCallbacks,
}

impl ThinkingSelector {
    pub fn new(
        levels: Vec<&'static str>,
        current: Option<String>,
        callbacks: ThinkingSelectorCallbacks,
    ) -> Self {
        let selected_index = current
            .as_deref()
            .and_then(|c| levels.iter().position(|level| *level == c))
            .unwrap_or(0);
        Self {
            levels,
            selected_index,
            current,
            callbacks,
        }
    }

    fn description(level: &str) -> &'static str {
        match level {
            "max" => "最强推理，成本最高",
            "high" => "默认",
            "medium" => "中等",
            "low" => "快速、省钱",
            "minimal" => "最省",
            "off" => "关闭思考",
            _ => "",
        }
    }
}

impl Component for ThinkingSelector {
    fn render(&mut self, _width: usize) -> Vec<String> {
        let theme = current_theme();
        let mut lines = vec![
            String::new(),
            theme.bold(&theme.accent("  思考深度")),
            theme.dim("  上下选择，回车确认，Esc 取消"),
            String::new(),
        ];

        for (i, level) in self.levels.iter().enumerate() {
            let is_selected = i == self.selected_index;
            let prefix = if is_selected {
                theme.accent("  › ")
            } else {
                "    ".to_string()
            };
            let text = if is_selected {
                theme.accent(level)
            } else {
                (*level).to_string()
            };
            let current_mark = if self.current.as_deref() == Some(*level) {
                theme.dim("  (当前)")
            } else {
                String::new()
            };
            lines.push(format!(
                "{}{}{}  {}",
                prefix,
                text,
                current_mark,
                theme.dim(Self::description(level))
            ));
        }

        lines.push(String::new());
        lines
    }

    fn handle_input(&mut self, key: &KeyEvent) -> bool {
        let kb = get_keybindings();

        if kb.matches(key, ACTION_SELECT_UP) {
            if self.levels.is_empty() {
                return true;
            }
            self.selected_index = if self.selected_index == 0 {
                self.levels.len() - 1
            } else {
                self.selected_index - 1
            };
            return true;
        }

        if kb.matches(key, ACTION_SELECT_DOWN) {
            if self.levels.is_empty() {
                return true;
            }
            self.selected_index = if self.selected_index >= self.levels.len() - 1 {
                0
            } else {
                self.selected_index + 1
            };
            return true;
        }

        if kb.matches(key, ACTION_SELECT_CONFIRM) {
            if let Some(level) = self.levels.get(self.selected_index) {
                (self.callbacks.on_select)((*level).to_string());
            }
            return true;
        }

        if kb.matches(key, ACTION_SELECT_CANCEL) {
            (self.callbacks.on_cancel)();
            return false; // Let App's fallback pop the overlay
        }

        false
    }
}
