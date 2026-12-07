//! Overlay openers — model selector, settings, extensions, scoped models, etc.
//!
//! Extracted from `mod.rs` to reduce file size.

use super::App;
use super::types::OverlayResult;
use crate::agent::ui::theme;
use crate::extension::Extension;
use crate::tui::Component;
use crate::tui::TUI;
use yoagent::types::AgentTool;

/// 树摘要输入框的按键语义。
#[derive(Debug, PartialEq, Eq)]
enum SummaryPromptKey {
    Submit,
    NewLine,
    Ignore,
}

/// 与主输入框保持一致：无修饰 Enter / Ctrl+Enter 提交，Shift+Enter 与
/// Ctrl+J 换行；Alt+Enter 在该输入框没有动作。
fn classify_summary_prompt_key(key: &crossterm::event::KeyEvent) -> SummaryPromptKey {
    use crossterm::event::{KeyCode, KeyModifiers};
    if key.code == KeyCode::Enter {
        if key.modifiers.contains(KeyModifiers::SHIFT) {
            SummaryPromptKey::NewLine
        } else if key.modifiers.contains(KeyModifiers::ALT) {
            SummaryPromptKey::Ignore
        } else {
            SummaryPromptKey::Submit
        }
    } else if key.code == KeyCode::Char('j') && key.modifiers.contains(KeyModifiers::CONTROL) {
        SummaryPromptKey::NewLine
    } else {
        SummaryPromptKey::Ignore
    }
}

/// Open the model selector overlay.
pub fn open_model_selector(app: &mut App, tui: &mut TUI) {
    let current = app.model.clone();

    // Build (provider, model_id, name) tuples from authenticated providers only.
    // This matches pi's behavior of showing only models from configured providers.
    let all_tuples: Vec<(String, String, String)> = app.registry.list_model_provider_tuples();
    let all_models: Vec<(String, String, String)> = all_tuples
        .into_iter()
        .filter(|(provider, _, _)| app.registry.provider_has_auth(provider))
        .collect();

    let scoped_ids = app.scoped_model_ids.clone().unwrap_or_default();

    let signal = app.overlay_result_signal.clone();
    let current_provider = app
        .registry
        .provider_for_model(&current, Some(&app.current_provider))
        .unwrap_or_else(|| "unknown".to_string());
    let current_full_id = format!("{}/{}", current_provider, current);

    let callbacks = crate::agent::ui::model_selector::ModelSelectorCallbacks {
        on_select: Box::new({
            let signal = signal.clone();
            move |full_id: String| {
                *signal.borrow_mut() = Some(OverlayResult::ModelSelected(full_id));
            }
        }),
        on_cancel: Box::new(|| {}), // No-op: overlay is popped by handle_input returning false
    };

    let selector = crate::agent::ui::model_selector::ModelSelector::new(
        all_models,
        scoped_ids,
        current_full_id,
        callbacks,
    );
    tui.show_positioned_overlay(Box::new(selector), crate::tui::OverlayPosition::Bottom);
}

/// Open the thinking-depth selector (after a model switch).
///
/// Only meaningful when the model supports more than one level; callers
/// should check `available_thinking_levels` first.
pub fn open_thinking_selector(app: &mut App, tui: &mut TUI) {
    use crate::agent::ui::components::thinking_selector::{
        ThinkingSelector, ThinkingSelectorCallbacks,
    };

    let levels = super::handlers::available_thinking_levels(app);
    if levels.len() <= 1 {
        return;
    }

    let signal = app.overlay_result_signal.clone();
    let callbacks = ThinkingSelectorCallbacks {
        on_select: Box::new(move |level: String| {
            *signal.borrow_mut() = Some(OverlayResult::ThinkingLevelSelected(level));
        }),
        on_cancel: Box::new(|| {}),
    };
    let selector = ThinkingSelector::new(levels, app.thinking_level.clone(), callbacks);
    tui.show_positioned_overlay(Box::new(selector), crate::tui::OverlayPosition::Bottom);
}

/// Open the settings overlay.
pub fn open_settings(app: &mut App, tui: &mut TUI) {
    use crate::agent::ui::components::settings_selector::{SettingsCallbacks, SettingsSelector};

    let available_themes = theme::get_available_themes();
    let thinking_levels = super::handlers::available_thinking_levels(app);

    let items = SettingsSelector::build_items(
        app.auto_compact,
        app.hide_thinking,
        app.collapse_tool_output,
        &app.thinking_level,
        &thinking_levels,
        &app.theme.name,
        &available_themes,
        &app.settings.default_provider,
        &app.model,
        &app.settings.transport,
        &app.settings.steering_mode,
        &app.settings.follow_up_mode,
        &app.settings.quiet_startup,
        &app.settings.collapse_changelog,
        &app.settings.enable_skill_commands,
        &app.settings.enable_install_telemetry,
        &app.settings.double_escape_action,
        &app.settings.tree_filter_mode,
        &app.settings.show_hardware_cursor,
        &app.settings.editor_padding_x,
        &app.settings.output_pad,
        &app.settings.autocomplete_max_visible,
        app.settings.verbose,
        &app.settings.default_project_trust,
        &app.settings.http_idle_timeout_ms,
        &app.settings
            .terminal
            .as_ref()
            .and_then(|t| t.clear_on_shrink),
        &app.settings
            .terminal
            .as_ref()
            .and_then(|t| t.show_terminal_progress),
    );

    let change_signal = app.pending_settings_change.clone();
    let close_signal = app.overlay_result_signal.clone();

    let callbacks = SettingsCallbacks {
        on_change: Box::new({
            let cs = change_signal.clone();
            move |id: String, new_value: String| {
                *cs.borrow_mut() = Some((id, new_value));
            }
        }),
        on_cancel: Box::new({
            let signal = close_signal.clone();
            move || {
                *signal.borrow_mut() = Some(OverlayResult::Dismiss);
            }
        }),
    };

    let selector = SettingsSelector::new(items, callbacks);
    tui.show_positioned_overlay(Box::new(selector), crate::tui::OverlayPosition::Bottom);
}

/// Open the extension configuration overlay.
pub fn open_extensions_selector(app: &mut App, tui: &mut TUI) {
    use crate::agent::ui::components::extensions_selector::{
        ExtensionInfo, ExtensionsCallbacks, ExtensionsSelector,
    };

    // Build ExtensionInfo for each loaded extension
    let extensions: Vec<ExtensionInfo> = app
        .extensions
        .iter()
        .map(|ext| {
            let tools = ext.tools();
            let tool_names: Vec<String> = tools.iter().map(|t| t.name().to_string()).collect();
            let commands = ext.commands();
            let command_names: Vec<String> = commands.iter().map(|c| c.name.clone()).collect();
            let skills = ext.skills();
            let skill_names: Vec<String> = skills.skills().iter().map(|s| s.name.clone()).collect();

            let name = ext.name().to_string();
            let default_state = ext.default_state();

            // Determine current enabled state
            let enabled = crate::extension::is_extension_enabled(ext.as_ref(), &app.settings);

            ExtensionInfo {
                name,
                default_state,
                enabled,
                tool_names,
                command_names,
                skill_names,
            }
        })
        .collect();
    let close_signal = app.overlay_result_signal.clone();

    let callbacks = ExtensionsCallbacks {
        on_toggle: Box::new({
            let app_ptr: *mut App = app as *mut App;
            move |name: String, enabled: bool| {
                let app = unsafe { &mut *app_ptr };
                // Update in-memory settings
                app.settings.set_extension_enabled(&name, enabled);

                // Rebuild system prompt, commands, and skills from current extensions
                refresh_agent_config(app);
            }
        }),
        on_save_global: Box::new({
            let app_ptr: *mut App = app as *mut App;
            move || {
                let app = unsafe { &mut *app_ptr };
                if let Err(e) = app.settings.save() {
                    app.status_text = Some(format!("保存扩展（全局）失败：{}", e));
                } else {
                    app.status_text = Some("扩展已保存（全局）".into());
                }
            }
        }),
        on_save_project: Box::new({
            let app_ptr: *mut App = app as *mut App;
            move || {
                let app = unsafe { &mut *app_ptr };
                if let Err(e) = app.settings.save_to_project(&app.cwd) {
                    app.status_text = Some(format!("保存扩展（项目）失败：{}", e));
                } else {
                    app.status_text = Some("扩展已保存（项目）".into());
                }
            }
        }),
        on_cancel: Box::new({
            let signal = close_signal.clone();
            move || {
                *signal.borrow_mut() = Some(OverlayResult::Dismiss);
            }
        }),
    };

    let selector = ExtensionsSelector::new(extensions, callbacks);
    use crate::tui::overlay::{OverlayAnchor, OverlayOptions, SizeValue};
    tui.show_overlay(
        Box::new(selector),
        OverlayOptions {
            width: Some(SizeValue::Percent(100.0)),
            anchor: Some(OverlayAnchor::BottomLeft),
            offset_y: Some(-5),
            ..Default::default()
        },
    );
}

/// Open the scoped-models selector overlay.
pub fn open_scoped_models_selector(app: &mut App, tui: &mut TUI) {
    use crate::agent::ui::components::scoped_models_selector::{
        ModelsCallbacks, ModelsConfig, ScopedModelsSelector,
    };

    // Build (provider, model_id, name) tuples from authenticated providers only.
    let all_tuples: Vec<(String, String, String)> = app.registry.list_model_provider_tuples();
    let all_models: Vec<(String, String, String)> = all_tuples
        .into_iter()
        .filter(|(provider, _, _)| app.registry.provider_has_auth(provider))
        .collect();

    let current_enabled = app.scoped_model_ids.clone();
    let change_signal = app.pending_scoped_ids.clone();
    let close_signal = app.overlay_result_signal.clone();

    let callbacks = ModelsCallbacks {
        on_change: Box::new(move |enabled_ids: Option<Vec<String>>| {
            // Session-only update — does NOT close the overlay.
            *change_signal.borrow_mut() = Some(enabled_ids.unwrap_or_default());
        }),
        on_persist: Box::new({
            let cs = close_signal.clone();
            move |enabled_ids: Option<Vec<String>>| {
                *cs.borrow_mut() = Some(OverlayResult::ScopedModelsAccepted(enabled_ids));
            }
        }),
        on_cancel: Box::new(move || {
            *close_signal.borrow_mut() = Some(OverlayResult::ScopedModelsCancelled);
        }),
    };

    let config = ModelsConfig {
        all_models,
        enabled_model_ids: current_enabled,
    };

    let selector = ScopedModelsSelector::new(config, callbacks);
    tui.show_positioned_overlay(Box::new(selector), crate::tui::OverlayPosition::Bottom);
}

pub fn show_help_overlay(app: &mut App, tui: &mut TUI) {
    let mut overlay = crate::agent::ui::help::HelpOverlay::new(&app.theme);
    overlay.set_commands(app.commands.clone());
    overlay.set_dismiss_signal(app.overlay_result_signal.clone());
    tui.show_overlay(Box::new(overlay), Default::default());
}

/// 按会话快照时间加载并渲染 pinned 记忆与紧凑索引。
///
/// 时间由调用方传入而不是读取墙钟：召回关闭（`memoryRecallLimit = 0`）时
/// 仍必须复用会话快照，否则扩展开关/`/reload` 重渲系统提示会移动前缀（P3-38）。
fn render_memory_blocks(
    project_cwd: &std::path::Path,
    agent_dir: &std::path::Path,
    snapshot_at: chrono::DateTime<chrono::Local>,
    pinned_budget: usize,
    index_budget: usize,
) -> (Option<String>, Option<String>) {
    let store = crate::memory::MemoryStore::new(project_cwd, agent_dir);
    let (entries, warnings) = store.load_all();
    for warning in &warnings {
        // TUI 占用终端时 stderr 会被下一次重绘覆盖；改走告警队列，
        // 由回合结束/退出时显示（OCR review）。
        let message = format!("记忆加载警告：{warning}");
        tracing::warn!("{message}");
        crate::extension::record_hook_warning(message);
    }
    let active = crate::memory::active_entries_at(&entries, snapshot_at);
    (
        crate::memory::render_pinned_at(&active, pinned_budget, snapshot_at),
        crate::memory::render_index_at(&active, index_budget, snapshot_at),
    )
}

/// Refresh all agent-facing configuration (system prompt, tools, commands,
/// skills, autocomplete) from the current extension enablement state.
///
/// This is the single method for rebuilding everything that depends on which
/// extensions are enabled. Called by:
/// - `/extensions` toggle (extension enablement changed)
/// - `/reload` handler (files on disk may have changed)
/// - `/new` (fresh session)
/// - `switch_to_session` (session switch / import / fork / clone)
pub fn refresh_agent_config(app: &mut App) {
    fn is_enabled(ext: &dyn Extension, settings: &crate::settings::Settings) -> bool {
        crate::extension::is_extension_enabled(ext, settings)
    }

    // ── Collect tools from enabled extensions ────────────────────
    let enabled_exts: Vec<&dyn Extension> = app
        .extensions
        .iter()
        .filter(|ext| is_enabled(ext.as_ref(), &app.settings))
        .map(|b| b.as_ref())
        .collect();

    let all_tools: Vec<crate::extension::ToolDefinition> =
        enabled_exts.iter().flat_map(|ext| ext.tools()).collect();
    let tool_snippets: Vec<crate::agent::ToolSnippet> = all_tools
        .iter()
        .map(|twm| crate::agent::ToolSnippet {
            name: twm.name().to_string(),
            description: twm.snippet.to_string(),
        })
        .collect();

    let tool_guidelines: Vec<String> = all_tools
        .iter()
        .flat_map(|twm| twm.guidelines.iter().copied())
        .map(|s| s.to_string())
        .collect();

    // Consume the same tool definitions into runnable agent tools so the
    // live agent's wire tool list matches the rebuilt prompt snippets.
    let agent_tools: Vec<Box<dyn yoagent::types::AgentTool>> = all_tools
        .into_iter()
        .map(|twm| Box::new(twm) as Box<dyn yoagent::types::AgentTool>)
        .collect();

    let has_read_tool = tool_snippets.iter().any(|t| t.name == "read");

    // ── Re-register hooks from enabled extensions ────────────────
    // 与启动路径共用同一入口：`/extensions` 开关后 stop 与生命周期钩子
    // 也会立即按启用状态重建（HANDOVER_REVIEW P2-33）。
    crate::extension::install_extension_hooks(enabled_exts.iter().copied());
    // 扩展开关会改变 loop context 钩子集合，同步压缩预算的固定开销。
    if let Some(ref mut session) = app.session {
        session.set_loop_context_overhead_tokens(crate::extension::loop_context_overhead_tokens());
    }

    // ── Collect skills: disk-loaded + enabled extensions ─────────
    let mut all_skills = yoagent::skills::SkillSet::load(&app.skill_dirs).unwrap_or_default();
    for ext in &enabled_exts {
        all_skills.merge(ext.skills());
    }
    app.skills = all_skills.skills().to_vec();

    // ── Rebuild commands list and editor autocomplete ────────────
    app.commands = enabled_exts
        .iter()
        .flat_map(|e| e.commands())
        .map(|c| (c.name, c.description))
        .collect();
    for skill in &app.skills {
        app.commands
            .push((format!("skill:{}", skill.name), skill.description.clone()));
    }
    for template in &app.prompt_templates {
        app.commands
            .push((template.name.clone(), template.description.clone()));
    }

    // Rebuild editor autocomplete
    {
        use crate::tui::autocomplete::AutocompleteItem as AutoAutocompleteItem;
        use crate::tui::autocomplete::SlashCommand as AutoSlashCommand;

        let mut auto_commands: Vec<AutoSlashCommand> = enabled_exts
            .iter()
            .flat_map(|e| e.commands())
            .map(|cmd| {
                let handler = cmd.handler;
                AutoSlashCommand {
                    name: cmd.name,
                    description: Some(cmd.description),
                    argument_hint: None,
                    argument_completions: None,
                    get_argument_completions: Some(std::sync::Arc::new(
                        move |prefix: &str| -> Vec<AutoAutocompleteItem> {
                            handler
                                .argument_completions(prefix)
                                .into_iter()
                                .map(|item| AutoAutocompleteItem {
                                    value: item.value,
                                    label: item.label,
                                    description: item.description,
                                })
                                .collect()
                        },
                    )),
                }
            })
            .collect();

        // Re-register /skill:name commands
        for skill in &app.skills {
            let cmd_name = format!("skill:{}", skill.name);
            auto_commands.push(AutoSlashCommand {
                name: cmd_name,
                description: Some(skill.description.clone()),
                argument_hint: None,
                argument_completions: None,
                get_argument_completions: None,
            });
        }

        // Re-register prompt template commands
        for template in &app.prompt_templates {
            auto_commands.push(AutoSlashCommand {
                name: template.name.clone(),
                description: Some(template.description.clone()),
                argument_hint: template.argument_hint.clone(),
                argument_completions: None,
                get_argument_completions: None,
            });
        }

        app.editor.borrow_mut().set_slash_commands(auto_commands);
    }

    // ── Reload context files and system prompts from disk ────────
    let context_files = crate::agent::context_files::load_context_files(&app.cwd, &app.agent_dir);

    let custom_system_md = {
        let project_path = app.cwd.join(".rab").join("SYSTEM.md");
        if project_path.exists() {
            std::fs::read_to_string(&project_path).ok()
        } else {
            let global_path = app.agent_dir.join("SYSTEM.md");
            if global_path.exists() {
                std::fs::read_to_string(&global_path).ok()
            } else {
                None
            }
        }
    };
    let append_system_md = {
        let project_path = app.cwd.join(".rab").join("APPEND_SYSTEM.md");
        if project_path.exists() {
            std::fs::read_to_string(&project_path).ok()
        } else {
            let global_path = app.agent_dir.join("APPEND_SYSTEM.md");
            if global_path.exists() {
                std::fs::read_to_string(&global_path).ok()
            } else {
                None
            }
        }
    };

    // Update header context file display names (same format as startup)
    let context_file_list: Vec<String> = context_files
        .iter()
        .map(|cf| crate::cli::args::format_context_path(&cf.path, &app.cwd))
        .collect();
    app.context_files = context_file_list;

    // ── Pinned memory (must match the startup prompt) ────────────
    // 启动路径（main.rs）把 pinned 记忆放在时间戳之前的稳定前缀；
    // /new、/reload、切扩展与会话切换重建提示时必须保持一致。
    // 始终使用会话级快照时间：召回关闭（limit=0）时也不能回退墙钟，
    // 否则扩展开关重渲 pinned/索引会移动缓存前缀（P3-38）。
    let (memory_block, memory_index) = render_memory_blocks(
        &app.project_cwd(),
        &app.agent_dir,
        app.memory_snapshot_at,
        app.settings.memory_pinned_budget(),
        app.settings.memory_index_budget(),
    );

    // ── Build system prompt ──────────────────────────────────────
    let new_system_prompt = crate::agent::SystemPromptBuilder::new()
        .started_at(Some(app.prompt_started_at.clone()))
        .tool_snippets(tool_snippets)
        .guidelines(tool_guidelines)
        .context_files(context_files)
        .custom_prompt(custom_system_md)
        .append_prompt(append_system_md)
        .skills(all_skills)
        .has_read_tool(has_read_tool)
        .memory(memory_block)
        .memory_index(memory_index)
        .cwd(&app.cwd)
        .build();
    // Push to running agent so the next turn uses them
    if let Some(ref mut agent) = app.agent {
        agent.system_prompt = new_system_prompt.clone();
        agent.set_tools(agent_tools);
    }
    app.system_prompt = new_system_prompt;
}

/// Show a summarization choice prompt after tree entry selection (matching pi's showExtensionSelector).
/// Shows "不总结", "总结", and "使用自定义提示词总结" options.
pub fn show_summarization_prompt(app: &mut App, tui: &mut TUI, _entry_id: &str) {
    use crate::tui::keybindings::{
        ACTION_EDITOR_DELETE_CHAR_BACKWARD, ACTION_SELECT_CANCEL, ACTION_SELECT_CONFIRM,
        ACTION_SELECT_DOWN, ACTION_SELECT_UP, get_keybindings,
    };
    use crossterm::event::KeyEvent;
    use std::cell::RefCell;
    use std::rc::Rc;

    struct SummarizationPrompt {
        selected_index: usize,
        items: [&'static str; 3],
        signal: Rc<RefCell<Option<OverlayResult>>>,
        entry_id: String,
        edit_mode: bool,
        edit_text: String,
    }

    impl Component for SummarizationPrompt {
        fn render(&mut self, width: usize) -> Vec<String> {
            let theme = crate::agent::ui::theme::current_theme();
            let mut lines = Vec::new();

            lines.push(theme.fg("muted", &"─".repeat(width.saturating_sub(2))));
            lines.push(String::new());
            lines.push(format!("  {}", theme.bold("要总结当前分支吗？")));
            lines.push(String::new());

            if self.edit_mode {
                // Show editor for custom summarization instructions
                lines.push(format!(
                    "  {}",
                    theme.fg(
                        "muted",
                        "自定义总结要求（Enter/Ctrl+Enter 提交，Shift+Enter/Ctrl+J 换行）："
                    )
                ));
                lines.push(String::new());
                // Render multi-line text content
                if self.edit_text.is_empty() {
                    lines.push(format!(
                        "  {}",
                        theme.fg("muted", "<在此输入，Shift+Enter 换行>")
                    ));
                } else {
                    for line in self.edit_text.lines() {
                        lines.push(format!("  {}", line));
                    }
                }
                lines.push(String::new());
                lines.push(format!(
                    "  {}",
                    theme.fg(
                        "muted",
                        "Enter/Ctrl+Enter：提交 \u{00b7} Shift+Enter/Ctrl+J：换行 \u{00b7} Esc：返回"
                    )
                ));
            } else {
                for (i, item) in self.items.iter().enumerate() {
                    let prefix = if i == self.selected_index {
                        theme.fg("accent", "\u{203a} ")
                    } else {
                        "  ".to_string()
                    };
                    let text = if i == self.selected_index {
                        theme.fg("accent", item)
                    } else {
                        theme.text_color(item)
                    };
                    lines.push(format!("{}{}", prefix, text));
                }
                lines.push(String::new());
                lines.push(theme.fg(
                    "muted",
                    "  \u{2191}/\u{2193} 选择 \u{00b7} Enter 确认 \u{00b7} Esc 返回会话树",
                ));
            }

            lines
        }

        fn handle_input(&mut self, key: &KeyEvent) -> bool {
            let kb = get_keybindings();

            if self.edit_mode {
                if key.code == crossterm::event::KeyCode::Esc {
                    self.edit_mode = false;
                    return true;
                }
                match classify_summary_prompt_key(key) {
                    SummaryPromptKey::Submit => {
                        let instructions = self.edit_text.trim().to_string();
                        let ci = if instructions.is_empty() {
                            None
                        } else {
                            Some(instructions)
                        };
                        *self.signal.borrow_mut() = Some(OverlayResult::TreeSummarizeChoice {
                            entry_id: self.entry_id.clone(),
                            summarize: true,
                            custom_instructions: ci,
                        });
                        return true;
                    }
                    SummaryPromptKey::NewLine => {
                        self.edit_text.push('\n');
                        return true;
                    }
                    SummaryPromptKey::Ignore => {}
                }
                if kb.matches(key, ACTION_EDITOR_DELETE_CHAR_BACKWARD) {
                    self.edit_text.pop();
                    return true;
                }
                if let crossterm::event::KeyCode::Char(c) = key.code
                    && !c.is_control()
                {
                    self.edit_text.push(c);
                    return true;
                }
                return true;
            }

            if kb.matches(key, ACTION_SELECT_UP) {
                self.selected_index = if self.selected_index == 0 {
                    self.items.len() - 1
                } else {
                    self.selected_index - 1
                };
                return true;
            }

            if kb.matches(key, ACTION_SELECT_DOWN) {
                self.selected_index = if self.selected_index >= self.items.len() - 1 {
                    0
                } else {
                    self.selected_index + 1
                };
                return true;
            }

            if kb.matches(key, ACTION_SELECT_CONFIRM) {
                match self.selected_index {
                    0 => {
                        *self.signal.borrow_mut() = Some(OverlayResult::TreeSummarizeChoice {
                            entry_id: self.entry_id.clone(),
                            summarize: false,
                            custom_instructions: None,
                        });
                    }
                    1 => {
                        *self.signal.borrow_mut() = Some(OverlayResult::TreeSummarizeChoice {
                            entry_id: self.entry_id.clone(),
                            summarize: true,
                            custom_instructions: None,
                        });
                    }
                    2 => {
                        self.edit_mode = true;
                        self.edit_text.clear();
                        return true;
                    }
                    _ => {}
                }
                return true;
            }

            if kb.matches(key, ACTION_SELECT_CANCEL) {
                *self.signal.borrow_mut() = Some(OverlayResult::TreeReopen(self.entry_id.clone()));
                return true;
            }

            false
        }

        fn invalidate(&mut self) {}
    }

    let entry_id = _entry_id.to_string();
    let prompt = SummarizationPrompt {
        selected_index: 0,
        items: ["不总结", "总结", "使用自定义提示词总结"],
        signal: app.overlay_result_signal.clone(),
        entry_id,
        edit_mode: false,
        edit_text: String::new(),
    };

    tui.show_positioned_overlay(Box::new(prompt), crate::tui::OverlayPosition::Bottom);
}

/// Apply a setting change from the settings menu.
/// Updates app state and persists to settings.
pub fn apply_settings_change(app: &mut App, id: &str, new_value: &str) {
    match id {
        "autocompact" => {
            app.auto_compact = new_value == "true";
            app.footer.borrow_mut().set_auto_compact(app.auto_compact);
            if let Some(ref mut s) = app.session {
                s.set_auto_compact(app.auto_compact);
            }
            app.settings.set_auto_compact(Some(app.auto_compact));
            if let Err(e) = app.settings.save() {
                app.status_text = Some(format!("保存自动压缩设置失败：{}", e));
            }
        }
        "hide-thinking" => {
            app.hide_thinking = new_value == "true";
            app.propagate_hide_thinking();
            app.settings.set_hide_thinking(Some(app.hide_thinking));
            if let Err(e) = app.settings.save() {
                app.status_text = Some(format!("保存隐藏思考内容设置失败：{}", e));
            }
        }
        "collapse-tool-output" => {
            app.collapse_tool_output = new_value == "true";
            app.tools_expanded = !app.collapse_tool_output;
            app.header.borrow_mut().set_expanded(app.tools_expanded);
            {
                let mut chat = app.chat_container.borrow_mut();
                for child in chat.children_mut().iter_mut() {
                    child.set_expanded(app.tools_expanded);
                }
            }
            app.settings
                .set_collapse_tool_output(Some(app.collapse_tool_output));
            if let Err(e) = app.settings.save() {
                app.status_text = Some(format!("保存工具输出设置失败：{}", e));
            }
        }
        "thinking-level" => {
            let level = if new_value == "off" {
                None
            } else {
                Some(new_value.to_string())
            };
            app.thinking_level = level.clone();
            app.footer.borrow_mut().set_thinking_level(level.clone());
            app.settings.set_default_thinking_level(level);
            if let Err(e) = app.settings.save() {
                app.status_text = Some(format!("保存思考档位失败：{}", e));
            }
        }
        "theme" => {
            if theme::set_theme(new_value).is_ok() {
                app.theme = theme::current_theme().clone();
                // Persist to settings + save
                app.settings.theme = Some(new_value.to_string());
                app.settings.mark_modified("theme");
                if let Err(e) = app.settings.save() {
                    app.status_text = Some(format!("保存主题失败：{}", e));
                }
                app.status_text = Some(format!("主题：{}", new_value));
            }
        }
        "transport" => {
            app.settings.transport = Some(new_value.to_string());
            app.settings.mark_modified("transport");
            if let Err(e) = app.settings.save() {
                app.status_text = Some(format!("保存传输方式失败：{}", e));
            }
        }
        "steering-mode" => {
            app.settings.steering_mode = Some(new_value.to_string());
            app.settings.mark_modified("steeringMode");
            if let Err(e) = app.settings.save() {
                app.status_text = Some(format!("保存引导模式失败：{}", e));
            }
        }
        "follow-up-mode" => {
            app.settings.follow_up_mode = Some(new_value.to_string());
            app.settings.mark_modified("followUpMode");
            if let Err(e) = app.settings.save() {
                app.status_text = Some(format!("保存跟进模式失败：{}", e));
            }
        }
        "quiet-startup" => {
            app.settings.quiet_startup = Some(new_value == "true");
            app.settings.mark_modified("quietStartup");
            if let Err(e) = app.settings.save() {
                app.status_text = Some(format!("保存静默启动设置失败：{}", e));
            }
        }
        "collapse-changelog" => {
            app.settings.collapse_changelog = Some(new_value == "true");
            app.settings.mark_modified("collapseChangelog");
            if let Err(e) = app.settings.save() {
                app.status_text = Some(format!("保存折叠更新日志设置失败：{}", e));
            }
        }
        "verbose" => {
            app.settings.verbose = new_value == "true";
            app.settings.mark_modified("verbose");
            if let Err(e) = app.settings.save() {
                app.status_text = Some(format!("保存详细输出设置失败：{}", e));
            }
        }
        "double-escape-action" => {
            app.settings.double_escape_action = Some(new_value.to_string());
            app.settings.mark_modified("doubleEscapeAction");
            if let Err(e) = app.settings.save() {
                app.status_text = Some(format!("保存双击 Esc 动作失败：{}", e));
            }
        }
        "tree-filter-mode" => {
            app.settings.tree_filter_mode = Some(new_value.to_string());
            app.settings.mark_modified("treeFilterMode");
            if let Err(e) = app.settings.save() {
                app.status_text = Some(format!("保存树过滤模式失败：{}", e));
            }
        }
        "show-hardware-cursor" => {
            app.settings.show_hardware_cursor = Some(new_value == "true");
            app.settings.mark_modified("showHardwareCursor");
            if let Err(e) = app.settings.save() {
                app.status_text = Some(format!("保存硬件光标设置失败：{}", e));
            }
        }
        "editor-padding" => {
            if let Ok(v) = new_value.parse::<i32>() {
                app.settings.editor_padding_x = Some(v);
                app.settings.mark_modified("editorPaddingX");
                if let Err(e) = app.settings.save() {
                    app.status_text = Some(format!("保存编辑器内边距失败：{}", e));
                }
            }
        }
        "output-padding" => {
            if let Ok(v) = new_value.parse::<i32>() {
                app.settings.output_pad = Some(v);
                app.settings.mark_modified("outputPad");
                if let Err(e) = app.settings.save() {
                    app.status_text = Some(format!("保存输出内边距失败：{}", e));
                }
            }
        }
        "autocomplete-max-visible" => {
            if let Ok(v) = new_value.parse::<i32>() {
                app.settings.autocomplete_max_visible = Some(v);
                app.settings.mark_modified("autocompleteMaxVisible");
                if let Err(e) = app.settings.save() {
                    app.status_text = Some(format!("保存自动补全上限失败：{}", e));
                }
            }
        }
        "skill-commands" => {
            app.settings.enable_skill_commands = Some(new_value == "true");
            app.settings.mark_modified("enableSkillCommands");
            if let Err(e) = app.settings.save() {
                app.status_text = Some(format!("保存技能命令设置失败：{}", e));
            }
        }
        "install-telemetry" => {
            app.settings.enable_install_telemetry = Some(new_value == "true");
            app.settings.mark_modified("enableInstallTelemetry");
            if let Err(e) = app.settings.save() {
                app.status_text = Some(format!("保存安装遥测设置失败：{}", e));
            }
        }
        "default-project-trust" => {
            app.settings.default_project_trust = Some(new_value.to_string());
            app.settings.mark_modified("defaultProjectTrust");
            if let Err(e) = app.settings.save() {
                app.status_text = Some(format!("保存项目信任设置失败：{}", e));
            }
        }
        "http-idle-timeout" => {
            let ms = match new_value {
                "30 sec" => 30_000u64,
                "1 min" => 60_000,
                "2 min" => 120_000,
                "5 min" => 300_000,
                "disabled" => 0,
                _ => 30_000,
            };
            app.settings.http_idle_timeout_ms = Some(ms);
            app.settings.mark_modified("httpIdleTimeoutMs");
            if let Err(e) = app.settings.save() {
                app.status_text = Some(format!("保存 HTTP 空闲超时失败：{}", e));
            }
        }
        "clear-on-shrink" => {
            let val = new_value == "true";
            let terminal = app.settings.terminal.get_or_insert_with(Default::default);
            terminal.clear_on_shrink = Some(val);
            app.settings
                .mark_nested_modified("terminal", "clearOnShrink");
            if let Err(e) = app.settings.save() {
                app.status_text = Some(format!("保存缩小清除设置失败：{}", e));
            }
        }
        "terminal-progress" => {
            let val = new_value == "true";
            let terminal = app.settings.terminal.get_or_insert_with(Default::default);
            terminal.show_terminal_progress = Some(val);
            app.settings
                .mark_nested_modified("terminal", "showTerminalProgress");
            if let Err(e) = app.settings.save() {
                app.status_text = Some(format!("保存终端进度设置失败：{}", e));
            }
        }
        _ => {}
    }
}

/// Open the session tree selector overlay.
pub fn open_tree_selector(app: &mut App, tui: &mut TUI) {
    use crate::agent::ui::components::tree_selector::TreeSelector;

    app.status_text = Some("正在构建会话树...".into());

    let Some(ref session) = app.session else {
        app.status_text = Some("暂无会话".into());
        return;
    };
    let entries = session.session().get_entries().to_vec();
    let current_leaf = session.session().get_leaf_id();
    let term_height = tui.get_dimensions().1;
    let max_visible = (term_height / 2).clamp(10, 30);

    let signal_select = app.overlay_result_signal.clone();
    let signal_cancel = app.overlay_result_signal.clone();

    let mut selector = TreeSelector::new(&entries, current_leaf, max_visible);
    selector.on_select = Some(Box::new(move |entry_id| {
        *signal_select.borrow_mut() = Some(OverlayResult::TreeNavigateTo(entry_id));
    }));
    selector.on_cancel = Some(Box::new(move || {
        *signal_cancel.borrow_mut() = Some(OverlayResult::TreeCancelled);
    }));

    tui.show_positioned_overlay(Box::new(selector), crate::tui::OverlayPosition::Bottom);
}

#[cfg(test)]
mod summary_prompt_key_tests {
    use super::{SummaryPromptKey, classify_summary_prompt_key};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    /// P3-32：Ctrl+Enter 与主输入框一致（动作而非换行），换行只保留
    /// Shift+Enter / Ctrl+J。
    #[test]
    fn summary_prompt_matches_main_input_keys() {
        assert_eq!(
            classify_summary_prompt_key(&key(KeyCode::Enter, KeyModifiers::NONE)),
            SummaryPromptKey::Submit
        );
        assert_eq!(
            classify_summary_prompt_key(&key(KeyCode::Enter, KeyModifiers::CONTROL)),
            SummaryPromptKey::Submit
        );
        assert_eq!(
            classify_summary_prompt_key(&key(KeyCode::Enter, KeyModifiers::SHIFT)),
            SummaryPromptKey::NewLine
        );
        assert_eq!(
            classify_summary_prompt_key(&key(KeyCode::Char('j'), KeyModifiers::CONTROL)),
            SummaryPromptKey::NewLine
        );
        assert_eq!(
            classify_summary_prompt_key(&key(KeyCode::Enter, KeyModifiers::ALT)),
            SummaryPromptKey::Ignore
        );
    }
}

#[cfg(test)]
mod memory_snapshot_tests {
    use super::render_memory_blocks;
    use crate::memory::{MemoryMeta, MemoryScope, MemoryStore};

    /// P3-38：pinned/索引必须按会话快照时间渲染；即使墙钟已过过期点，
    /// 快照在过期点之前时仍应可见。
    #[test]
    fn memory_blocks_use_the_session_snapshot_time() {
        let project = tempfile::TempDir::new().unwrap();
        let agent = tempfile::TempDir::new().unwrap();
        let store = MemoryStore::new(project.path(), agent.path());
        let now = chrono::Local::now();
        let expires = (now - chrono::Duration::minutes(1)).to_rfc3339();
        store
            .upsert_with_meta(
                MemoryScope::Project,
                "pin.fact",
                "部署到 eu-central-1",
                true,
                MemoryMeta {
                    expires_at: Some(expires),
                    volatility: None,
                },
            )
            .unwrap();
        // 索引只列非 pinned 条目，另加一条同时过期的普通记忆。
        store
            .upsert_with_meta(
                MemoryScope::Project,
                "recall.fact",
                "使用 eu-central-1 区域",
                false,
                MemoryMeta {
                    expires_at: Some((now - chrono::Duration::minutes(1)).to_rfc3339()),
                    volatility: None,
                },
            )
            .unwrap();

        // 会话快照早于过期点：按快照仍可见（若回退墙钟则会消失）。
        let earlier = now - chrono::Duration::hours(1);
        let (pinned, index) = render_memory_blocks(project.path(), agent.path(), earlier, 0, 2000);
        assert!(pinned.is_some(), "快照早于过期点时 pinned 必须可见");
        assert!(index.is_some(), "快照早于过期点时索引必须可见");

        // 快照晚于过期点：过滤。
        let (pinned, index) = render_memory_blocks(project.path(), agent.path(), now, 0, 2000);
        assert!(pinned.is_none());
        assert!(index.is_none());
    }
}
