use crossterm::event::KeyEvent;

use crate::agent::ui::theme::color;
use crate::agent::ui::theme::current_theme;
use crate::tui::Component;
use crate::tui::keybindings;
use crate::tui::keybindings::get_keybindings;
const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Helper: get the display key text for an action (matches pi's keyText).
fn key_text(action_id: &str) -> String {
    let keys = keybindings::get_keybindings().get_keys(action_id);
    if keys.is_empty() {
        String::new()
    } else {
        keys[0].clone()
    }
}

/// Format a key hint line: `<dim>key</dim><muted> description</muted>` (matches pi's keyHint).
fn key_hint(action_id: &str, description: &str) -> String {
    let kt = key_text(action_id);
    if kt.is_empty() {
        return String::new();
    }
    let theme = current_theme();
    let key_part = theme.fg(color::Dim, &kt);
    let desc_part = theme.fg(color::Muted, &format!(" {}", description));
    format!("{}{}", key_part, desc_part)
}

/// Format a raw key hint: `<dim>raw_key</dim><muted> description</muted>` (matches pi's rawKeyHint).
fn raw_key_hint(key: &str, description: &str) -> String {
    let theme = current_theme();
    let key_part = theme.fg(color::Dim, key);
    let desc_part = theme.fg(color::Muted, &format!(" {}", description));
    format!("{}{}", key_part, desc_part)
}

/// Format a resource section header like `[Context]` (matches pi's sectionHeader).
fn section_header(name: &str) -> String {
    let theme = current_theme();
    theme.fg(color::MdHeading, &format!("[{}]", name))
}

/// Header component matching pi's ExpandableText startup header.
/// Shows logo, keybinding hints in compact/expanded modes, loaded resources,
/// and onboarding text.
pub struct HeaderComponent {
    expanded: bool,
    cached_lines: Option<Vec<String>>,
    /// Context file paths (AGENTS.md / CLAUDE.md) loaded for the session.
    context_files: Vec<String>,
    /// Skill names loaded for the session.
    skills: Vec<String>,
    /// Prompt template command names (e.g. "/explain", "/review").
    prompt_templates: Vec<String>,
    /// Extension names loaded for the session (name, enabled).
    extensions: Vec<(String, bool)>,
    /// Custom theme names loaded for the session.
    themes: Vec<String>,
}

impl HeaderComponent {
    pub fn new() -> Self {
        Self {
            expanded: false,
            cached_lines: None,
            context_files: Vec::new(),
            skills: Vec::new(),
            prompt_templates: Vec::new(),
            extensions: Vec::new(),
            themes: Vec::new(),
        }
    }

    /// Create with initial expansion state (matching pi's getStartupExpansionState).
    pub fn new_with_expanded(expanded: bool) -> Self {
        Self {
            expanded,
            cached_lines: None,
            context_files: Vec::new(),
            skills: Vec::new(),
            prompt_templates: Vec::new(),
            extensions: Vec::new(),
            themes: Vec::new(),
        }
    }

    /// Set resource data for display in the header (pi-style loaded resources).
    pub fn set_resource_data(
        &mut self,
        context_files: Vec<String>,
        skills: Vec<String>,
        prompt_templates: Vec<String>,
        extensions: Vec<(String, bool)>,
        themes: Vec<String>,
    ) {
        self.context_files = context_files;
        self.skills = skills;
        self.prompt_templates = prompt_templates;
        self.extensions = extensions;
        self.themes = themes;
        self.cached_lines = None;
    }

    /// Build collapsed resource sections (compact mode): "[Section]\n  item1, item2"
    fn collapsed_resource_sections(&self) -> Vec<String> {
        let mut lines = Vec::new();

        if !self.context_files.is_empty() {
            lines.push(String::new());
            lines.push(section_header("上下文"));
            lines.push(format!("  {}", self.context_files.join(", ")));
        }

        if !self.skills.is_empty() {
            lines.push(String::new());
            lines.push(section_header("技能"));
            lines.push(format!("  {}", self.skills.join(", ")));
        }

        if !self.prompt_templates.is_empty() {
            lines.push(String::new());
            lines.push(section_header("提示词"));
            lines.push(format!("  /{}", self.prompt_templates.join(", /")));
        }

        if !self.extensions.is_empty() {
            lines.push(String::new());
            lines.push(section_header("扩展"));
            let theme = current_theme();
            let parts: Vec<String> = self
                .extensions
                .iter()
                .map(|(name, enabled)| {
                    if *enabled {
                        name.clone()
                    } else {
                        theme.strikethrough(&theme.fg(color::Dim, name))
                    }
                })
                .collect();
            lines.push(format!("  {}", parts.join(", ")));
        }

        if !self.themes.is_empty() {
            lines.push(String::new());
            lines.push(section_header("主题"));
            lines.push(format!("  {}", self.themes.join(", ")));
        }

        lines
    }

    /// Build expanded resource sections: "[Section]\n  item1\n  item2"
    fn expanded_resource_sections(&self) -> Vec<String> {
        let mut lines = Vec::new();

        if !self.context_files.is_empty() {
            lines.push(String::new());
            lines.push(section_header("上下文"));
            for cf in &self.context_files {
                lines.push(format!("  {}", cf));
            }
        }

        if !self.skills.is_empty() {
            lines.push(String::new());
            lines.push(section_header("技能"));
            for skill in &self.skills {
                lines.push(format!("  {}", skill));
            }
        }

        if !self.prompt_templates.is_empty() {
            lines.push(String::new());
            lines.push(section_header("提示词"));
            for tmpl in &self.prompt_templates {
                lines.push(format!("  /{}", tmpl));
            }
        }

        if !self.extensions.is_empty() {
            lines.push(String::new());
            lines.push(section_header("扩展"));
            let theme = current_theme();
            for (name, enabled) in &self.extensions {
                let line = if *enabled {
                    format!("  {}", name)
                } else {
                    theme.strikethrough(&theme.fg(color::Dim, &format!("  {}", name)))
                };
                lines.push(line);
            }
        }

        if !self.themes.is_empty() {
            lines.push(String::new());
            lines.push(section_header("主题"));
            for t in &self.themes {
                lines.push(format!("  {}", t));
            }
        }

        lines
    }

    fn build_lines(&self, _width: usize) -> Vec<String> {
        // Pi-style: leading space before logo (matching " pi v0.80.3")
        let logo = {
            let theme = current_theme();
            format!(
                " {}{}",
                theme.bold(&theme.fg(color::Accent, "rab")),
                theme.fg(color::Dim, &format!(" v{}", VERSION)),
            )
        };

        // Main onboarding text (matches pi)
        let onboarding = {
            let theme = current_theme();
            theme.fg(
                "dim",
                "rab 可以介绍自身功能并查阅文档。可以问它如何使用或扩展 rab。",
            )
        };

        let mut lines: Vec<String> = Vec::new();
        lines.push(logo);

        if self.expanded {
            // ── Expanded: each hint on its own line ──
            lines.push(key_hint("app.interrupt", "中断"));
            lines.push(key_hint("app.clear", "清空"));
            lines.push(raw_key_hint(
                &format!("{} 两次", key_text("app.clear")),
                "退出",
            ));
            lines.push(key_hint("app.exit", "退出（编辑器为空）"));
            lines.push(key_hint("app.suspend", "挂起"));
            lines.push(key_hint("tui.editor.deleteToLineEnd", "删除到行尾"));
            lines.push(key_hint("app.thinking.cycle", "切换思考档位"));
            lines.push(raw_key_hint(
                &format!(
                    "{}/{}",
                    key_text("app.model.cycleForward"),
                    key_text("app.model.cycleBackward")
                ),
                "切换模型",
            ));
            lines.push(key_hint("app.model.select", "选择模型"));
            lines.push(key_hint("app.tools.expand", "展开工具输出"));
            lines.push(key_hint("app.thinking.toggle", "展开思考"));
            lines.push(key_hint("app.editor.external", "使用外部编辑器"));
            lines.push(raw_key_hint("/", "执行命令"));
            lines.push(raw_key_hint("!", "运行 bash"));
            lines.push(raw_key_hint("!!", "运行 bash（不进入上下文）"));
            lines.push(key_hint("app.message.followUp", "排队追问"));
            lines.push(key_hint("app.message.dequeue", "编辑全部排队消息"));
            lines.push(raw_key_hint("拖入文件", "附加文件"));
        } else {
            // ── Compact: hints joined by " · " ──
            let parts = [
                key_hint("app.interrupt", "中断"),
                raw_key_hint(
                    &format!("{}/{}", key_text("app.clear"), key_text("app.exit")),
                    "清空/退出",
                ),
                raw_key_hint("/", "命令"),
                raw_key_hint("!", "bash"),
                key_hint("app.tools.expand", "更多"),
            ];
            let separator = {
                let theme = current_theme();
                theme.fg(color::Muted, " · ")
            };
            lines.push(parts.join(&separator));

            // Compact onboarding
            lines.push({
                let theme = current_theme();
                theme.fg(
                    "dim",
                    &format!(
                        "按 {} 查看完整启动帮助与已加载资源。",
                        key_text("app.tools.expand"),
                    ),
                )
            });
        }

        // Pi ordering: onboarding BEFORE resources (with blank line after)
        lines.push(String::new());
        lines.push(onboarding);
        lines.push(String::new()); // extra blank to match pi's spacing before resource sections

        // Resource sections (pi-style: shown in both modes)
        if self.expanded {
            lines.extend(self.expanded_resource_sections());
        } else {
            lines.extend(self.collapsed_resource_sections());
        }

        lines
    }
}

impl Default for HeaderComponent {
    fn default() -> Self {
        Self::new()
    }
}

impl Component for HeaderComponent {
    fn handle_input(&mut self, key: &KeyEvent) -> bool {
        let kb = get_keybindings();
        if kb.matches(key, keybindings::ACTION_APP_TOOLS_EXPAND) {
            self.expanded = !self.expanded;
            self.cached_lines = None;
            // Don't consume - let the app-level handler also process Ctrl+O
            // so tool messages and global state (tools_expanded) stay in sync.
            return false;
        }
        // Escape collapses expanded header
        if self.expanded && kb.matches(key, keybindings::ACTION_APP_ESCAPE) {
            self.expanded = false;
            self.cached_lines = None;
            return true;
        }
        false
    }

    fn set_expanded(&mut self, expanded: bool) {
        self.expanded = expanded;
        self.cached_lines = None;
    }

    fn render(&mut self, width: usize) -> Vec<String> {
        if let Some(ref cached) = self.cached_lines {
            return cached.clone();
        }
        let lines = self.build_lines(width);
        self.cached_lines = Some(lines.clone());
        lines
    }

    fn invalidate(&mut self) {
        self.cached_lines = None;
    }
}
