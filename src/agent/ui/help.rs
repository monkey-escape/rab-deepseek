use std::cell::RefCell;
use std::rc::Rc;

use crate::agent::ui::app::OverlayResult;
use crate::agent::ui::theme::RabTheme;
use crate::tui::Component;

/// Help overlay showing available commands and keybindings.
pub struct HelpOverlay {
    theme: RabTheme,
    commands: Vec<(String, String)>,
    dismiss_signal: Rc<RefCell<Option<OverlayResult>>>,
}

impl HelpOverlay {
    pub fn new(theme: &RabTheme) -> Self {
        Self {
            theme: theme.clone(),
            commands: Vec::new(),
            dismiss_signal: Rc::new(RefCell::new(None)),
        }
    }

    pub fn set_commands(&mut self, commands: Vec<(String, String)>) {
        self.commands = commands;
    }

    pub fn set_dismiss_signal(&mut self, signal: Rc<RefCell<Option<OverlayResult>>>) {
        self.dismiss_signal = signal;
    }
}

impl Component for HelpOverlay {
    fn render(&mut self, width: usize) -> Vec<String> {
        let mut lines = Vec::new();

        // Reusable Text + Spacer for each section
        let push = |l: &mut Vec<String>, text: &str| {
            l.push(crate::tui::util::truncate_to_width(text, width, "", true));
        };

        push(&mut lines, &self.theme.bold(&self.theme.accent("  快捷键")));
        lines.push(String::new());

        let shortcuts = [
            ("Enter", "提交消息"),
            ("Shift+Enter", "换行（Ctrl+J 同）"),
            ("Ctrl+Enter", "排队到回合结束后发送（Alt+Enter 同）"),
            ("Alt+P", "恢复排队消息到编辑器"),
            ("Ctrl+C", "中断 / 清空编辑器"),
            ("Ctrl+D", "退出（空）/ 中断"),
            ("Escape", "清空编辑器"),
            ("Ctrl+L", "打开模型选择器"),
            ("!<command>", "内联运行 bash"),
            ("!!<command>", "运行 bash（不进入上下文）"),
            ("Ctrl+T", "切换思考显示"),
            ("Ctrl+O", "切换工具输出"),
            ("F1", "显示本帮助"),
            ("↑↓", "历史记录（编辑器为空）"),
            ("PgUp / PgDn", "滚动消息"),
        ];

        for (key, desc) in &shortcuts {
            let line = format!(
                "  {:20} {}",
                self.theme.bold(&self.theme.accent(key)),
                self.theme.dim(desc)
            );
            push(&mut lines, &line);
        }

        if !self.commands.is_empty() {
            lines.push(String::new());
            push(
                &mut lines,
                &self.theme.bold(&self.theme.accent("  斜杠命令")),
            );
            lines.push(String::new());
            for (name, desc) in &self.commands {
                let line = format!(
                    "  /{:<19} {}",
                    self.theme.bold(&self.theme.accent(name)),
                    self.theme.dim(desc)
                );
                push(&mut lines, &line);
            }
        }

        lines.push(String::new());
        push(&mut lines, &self.theme.dim("  按任意键关闭帮助。"));

        lines
    }

    fn handle_input(&mut self, _key: &crossterm::event::KeyEvent) -> bool {
        // Any key closes help
        *self.dismiss_signal.borrow_mut() = Some(OverlayResult::Dismiss);
        true
    }
}
