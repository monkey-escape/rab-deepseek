//! Keyboard input handling and event dispatch.
//!
//! Extracted from `mod.rs` to reduce file size.

use crate::tui::TUI;
use crate::tui::terminal::{ProcessTerminal, TerminalTrait};
use crossterm::event::KeyEvent;
use std::io::Write;

use super::App;
use super::agent::{handle_session_picker_input, submit_message};
use super::chat::{rebuild_chat_from_messages, show_status};
use super::overlays::{open_model_selector, show_help_overlay};
use crate::agent::ui::chat_editor::InputAction;
use crate::agent::ui::theme::color;
use crate::extension::CommandResult;
use crate::tui::Component;

/// Get the available thinking levels for the current model, filtered by
/// the model's `thinkingLevelMap`. Matches pi's `getSupportedThinkingLevels`.
/// Levels mapped to `null` are unsupported. "max" requires explicit presence
/// in the map (other levels are available unless nulled).
///
/// The cycle order and filter live in
/// [`crate::agent::types::supported_thinking_levels`] so CLI `--thinking`
/// validation stays in sync with the UI.
pub fn available_thinking_levels(app: &App) -> Vec<&'static str> {
    let thinking_map: Option<std::collections::HashMap<String, serde_json::Value>> = app
        .registry
        .resolve(&app.model, Some(&app.current_provider))
        .ok()
        .and_then(|r| r.thinking_map);
    crate::agent::types::supported_thinking_levels(thinking_map.as_ref())
}

/// Update UI section components from app state.
/// Each section is a child of TUI.root rendered in the correct order.
///
/// Layout (top to bottom):
///   header → chat_container (messages) → pending (queued steer/follow-up) → status → working → spacer → editor → footer
pub fn compose_ui(app: &mut App, width: usize) {
    // ── Session picker ──
    if let Some(ref picker) = app.session_picker {
        let (lines, _cursor_y) = picker.render(width, &app.theme as &dyn crate::tui::Theme);
        app.chat_container.borrow_mut().clear();
        let mut dl = crate::tui::components::DynamicLines::new();
        dl.set_lines(lines);
        app.chat_container.borrow_mut().add_child(Box::new(dl));
        app.pending_section.borrow_mut().set_lines(vec![]);
        app.status_section.borrow_mut().set_lines(vec![]);
        app.working_section.borrow_mut().set_lines(vec![]);
        return;
    }

    // ── Transient status text (pi-style) ──
    let mut status_lines = Vec::new();
    if let Some(ref status) = app.status_text {
        let prefixed = format!(" {}", status);
        let styled = app.theme.fg(color::Dim, &prefixed);
        for line in crate::tui::util::wrap_text_with_ansi(&styled, width) {
            status_lines.push(line);
        }
    }
    app.status_section.borrow_mut().set_lines(status_lines);

    // ── Pending messages section (pi-style pendingMessagesContainer) ──
    let mut pending_lines = Vec::new();
    let has_saved = !app.saved_queued_msgs.is_empty();
    let has_pending = if let Some(ref agent) = app.agent {
        agent.steering_queue_len() > 0
            || agent.follow_up_queue_len() > 0
            || app.pending_submit.is_some()
            || has_saved
    } else {
        app.pending_submit.is_some() || has_saved
    };
    if has_pending {
        pending_lines.push(String::new());

        for msg in &app.saved_queued_msgs {
            let text = crate::agent::types::message_text(msg);
            let preview =
                crate::tui::util::truncate_to_width(&text, width.saturating_sub(14), "…", false);
            if !preview.is_empty() {
                let line = app.theme.fg(color::Dim, &format!(" Saved: {}", preview));
                pending_lines.push(crate::agent::ui::render_utils::pad_to_width(&line, width));
            }
        }

        if let Some(ref msg) = app.pending_submit {
            let preview =
                crate::tui::util::truncate_to_width(msg, width.saturating_sub(12), "…", false);
            let line = app
                .theme
                .fg(color::Dim, &format!(" 📝 queued: {}", preview));
            pending_lines.push(crate::agent::ui::render_utils::pad_to_width(&line, width));
        }

        if let Some(ref agent) = app.agent {
            for msg in agent.steering_queue_snapshot() {
                let text = crate::agent::types::message_text(&msg);
                let preview = crate::tui::util::truncate_to_width(
                    &text,
                    width.saturating_sub(14),
                    "…",
                    false,
                );
                if !preview.is_empty() {
                    let line = app.theme.fg(color::Dim, &format!(" Steering: {}", preview));
                    pending_lines.push(crate::agent::ui::render_utils::pad_to_width(&line, width));
                }
            }
            for msg in agent.follow_up_queue_snapshot() {
                let text = crate::agent::types::message_text(&msg);
                let preview = crate::tui::util::truncate_to_width(
                    &text,
                    width.saturating_sub(14),
                    "…",
                    false,
                );
                if !preview.is_empty() {
                    let line = app
                        .theme
                        .fg(color::Dim, &format!(" Follow-up: {}", preview));
                    pending_lines.push(crate::agent::ui::render_utils::pad_to_width(&line, width));
                }
            }

            let dequeue_keys = crate::tui::keybindings::get_keybindings()
                .get_keys(crate::tui::keybindings::ACTION_APP_MESSAGE_DEQUEUE);
            if !dequeue_keys.is_empty() {
                let hint = app.theme.fg(
                    color::Dim,
                    &format!(" ↳ {} to edit all queued messages", dequeue_keys[0]),
                );
                pending_lines.push(crate::agent::ui::render_utils::pad_to_width(&hint, width));
            }
        }
    }
    app.pending_section.borrow_mut().set_lines(pending_lines);

    // ── Working indicator (pi-style) ──
    let mut working_lines = Vec::new();
    working_lines.extend(app.working.render(width));
    app.working_section.borrow_mut().set_lines(working_lines);
}

/// Create an AgentMessage for a user text input (used for steer/follow_up).
pub fn user_agent_message(text: &str) -> yoagent::types::AgentMessage {
    yoagent::types::AgentMessage::Llm(yoagent::types::Message::User {
        content: vec![yoagent::types::Content::Text {
            text: text.to_string(),
        }],
        timestamp: yoagent::types::now_ms(),
    })
}

/// TUI 用户 steer 的投递账本。
///
/// `agent.steer()` 是 fire-and-forget：回合在 yoagent 取走队列前报错/取消时，
/// 消息不会产生 `MessageEnd`，也就不会持久化。账本按文本 FIFO 记录在途
/// steer，收到对应 user `MessageEnd` 后确认；回合结束时仍未确认的重新排入
/// 下一回合，避免静默丢失。
#[derive(Debug, Default)]
pub struct SteerLedger {
    pending: Vec<String>,
}

impl SteerLedger {
    pub fn queue(&mut self, text: String) {
        self.pending.push(text);
    }

    /// 确认最早的一条同文本 steer 已投递；返回是否命中。
    pub fn confirm(&mut self, text: &str) -> bool {
        if let Some(index) = self.pending.iter().position(|pending| pending == text) {
            self.pending.remove(index);
            true
        } else {
            false
        }
    }

    pub fn drain(&mut self) -> Vec<String> {
        std::mem::take(&mut self.pending)
    }

    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }
}

/// 回合结束时核对 steer 投递：把仍在 agent 队列或账本中的文本转成
/// `saved_queued_msgs`，下一回合作为 preloaded user 消息发送。
///
/// 未匹配账本的队列消息（例如扩展在回合开始注入的 steering）留在 agent
/// 队列中，不改变现有语义。
pub(super) fn reconcile_pending_steers(app: &mut App) -> usize {
    let queued = app
        .agent
        .as_ref()
        .map(|agent| agent.take_steering_queue())
        .unwrap_or_default();
    let mut keep = Vec::new();
    let mut undelivered = Vec::new();
    for message in queued {
        let text = crate::agent::types::message_text(&message);
        if app.pending_steers.confirm(&text) {
            undelivered.push(text);
        } else {
            keep.push(message);
        }
    }
    if let Some(agent) = app.agent.as_ref()
        && !keep.is_empty()
    {
        agent.steer_all(keep);
    }
    undelivered.extend(app.pending_steers.drain());
    let count = undelivered.len();
    if count > 0 {
        for text in undelivered {
            app.saved_queued_msgs.push(user_agent_message(&text));
        }
        show_status(app, format!("{count} 条引导消息未送达，已排入下一回合。"));
    }
    count
}

#[cfg(test)]
mod steer_ledger_tests {
    use super::SteerLedger;

    #[test]
    fn ledger_confirms_fifo_and_drains_remaining() {
        let mut ledger = SteerLedger::default();
        ledger.queue("same".to_string());
        ledger.queue("same".to_string());
        ledger.queue("other".to_string());
        assert!(ledger.confirm("same"));
        assert!(ledger.confirm("same"));
        assert!(!ledger.confirm("same"));
        assert!(!ledger.confirm("missing"));
        assert_eq!(ledger.drain(), vec!["other".to_string()]);
        assert!(ledger.is_empty());
    }
}

/// Handle keyboard input. Mirrors pi's InteractiveMode key dispatch.
pub fn handle_input(app: &mut App, tui: &mut TUI, term: &mut ProcessTerminal, key: &KeyEvent) {
    // ── Session picker input handling ──
    if app.session_picker.is_some() {
        handle_session_picker_input(app, key);
        return;
    }

    // ── Check if any TUI overlay is active ──
    if tui.has_overlays() && matches!(key.code, crossterm::event::KeyCode::Esc) {
        tui.pop_overlay();
        return;
    }
    if tui.has_overlays() {
        return;
    }

    // ── Route input to root container children ──
    if tui.handle_input(key) {
        return;
    }

    // ── Dispatch to ChatEditor ──
    let action = app.editor.borrow_mut().handle_input(key);
    match action {
        InputAction::Handled => {}
        InputAction::Escape => {
            if app.is_streaming {
                interrupt_streaming(app);
            } else {
                app.editor.borrow_mut().editor.set_text("");
            }
        }
        InputAction::Clear => {
            handle_clear(app);
        }
        InputAction::Exit => {
            app.should_quit = true;
        }
        InputAction::ThinkingCycle => {
            handle_thinking_cycle(app);
        }
        InputAction::ModelSelector => {
            open_model_selector(app, tui);
        }
        InputAction::ModelCycleForward => {
            handle_model_cycle(app, 1);
        }
        InputAction::ModelCycleBackward => {
            handle_model_cycle(app, -1);
        }
        InputAction::ToggleThinking => {
            app.hide_thinking = !app.hide_thinking;
            app.propagate_hide_thinking();
            app.settings.set_hide_thinking(Some(app.hide_thinking));
            if let Err(e) = app.settings.save() {
                app.status_text = Some(format!("保存思考可见性设置失败：{}", e));
            }
            show_status(
                app,
                if app.hide_thinking {
                    "思考内容：已隐藏"
                } else {
                    "思考内容：显示"
                },
            );
        }
        InputAction::ToolsExpand => {
            handle_tools_expand(app);
        }
        InputAction::EditorExternal => {
            handle_editor_external(app, tui, term);
        }
        InputAction::DraftStash => {
            handle_draft_stash(app);
        }
        InputAction::Help => {
            show_help_overlay(app, tui);
        }
        InputAction::Submit(text) => {
            submit_message(app, text);
        }
        InputAction::FollowUp(text) => {
            handle_follow_up(app, text);
        }
        InputAction::Dequeue => {
            if handle_dequeue(app) {
                // handled
            }
        }
        InputAction::CompactToggle => {
            handle_compact_toggle(app);
        }
        InputAction::SessionResume => {
            app.pending_command_result = Some(CommandResult::OpenSessionSelector);
        }
    }
}

/// Handle Ctrl+C: clear editor (double-press within 500ms = exit).
pub(crate) fn handle_clear(app: &mut App) {
    let now = std::time::Instant::now();
    let elapsed = now.duration_since(app.last_clear_time);
    app.last_clear_time = now;

    if app.is_streaming {
        interrupt_streaming(app);
    } else if elapsed.as_millis() < 500 {
        app.should_quit = true;
    } else {
        app.editor.borrow_mut().editor.set_text("");
        app.status_text = Some("已清空".into());
    }
}

/// Cycle thinking level through the levels available for the current model.
pub fn handle_thinking_cycle(app: &mut App) {
    if app.available_models.is_empty() && app.model.is_empty() {
        app.status_text = Some("未选择模型".into());
        return;
    }

    let levels = available_thinking_levels(app);
    if levels.is_empty() {
        return;
    }

    let current = app.thinking_level.as_deref().unwrap_or("off");
    let next = match levels.iter().position(|&l| l == current) {
        Some(pos) => levels[(pos + 1) % levels.len()],
        None => "off",
    };

    app.thinking_level = Some(next.to_string());
    app.editor
        .borrow_mut()
        .update_border_color(Some(next), &app.theme as &dyn crate::tui::Theme);
    app.settings
        .set_default_thinking_level(Some(next.to_string()));
    if let Err(e) = app.settings.save() {
        app.status_text = Some(format!("保存思考档位失败：{}", e));
    }
    if let Some(ref mut agent_session) = app.session {
        agent_session.on_thinking_level_change(next);
    }
    if let Some(ref s) = app.session {
        app.footer.borrow_mut().refresh_from_session(s.session());
    }
    show_status(app, format!("思考档位：{}", next));
}

/// Re-validate the thinking level for the current model after a model switch.
///
/// Keeps the level when the new model supports it; otherwise falls back to the
/// nearest supported neighbour and persists it. Returns the adjusted level
/// when a change happened, `None` when the level was already valid.
pub fn sanitize_thinking_level(app: &mut App) -> Option<String> {
    let levels = available_thinking_levels(app);
    let current = app.thinking_level.as_deref().unwrap_or("off");
    if levels.is_empty() || levels.contains(&current) {
        return None;
    }
    let next = crate::agent::types::nearest_supported_level(&levels, current)?;

    app.thinking_level = Some(next.to_string());
    app.editor
        .borrow_mut()
        .update_border_color(Some(next), &app.theme as &dyn crate::tui::Theme);
    app.footer
        .borrow_mut()
        .set_thinking_level(Some(next.to_string()));
    app.settings
        .set_default_thinking_level(Some(next.to_string()));
    if let Err(e) = app.settings.save() {
        app.status_text = Some(format!("保存思考档位失败：{}", e));
    }
    if let Some(ref mut agent_session) = app.session {
        agent_session.on_thinking_level_change(next);
    }
    Some(next.to_string())
}

/// 切换当前模型：同步 provider、设置、会话压缩配置、页脚与工具能力，
/// 并丢弃已构建的 Agent，确保下一轮用新模型重建 provider 与工具。
///
/// 返回思考档位被调整后的新值（未调整时为 `None`）。
pub fn switch_model(app: &mut App, provider: &str, model_id: &str) -> Option<String> {
    let model_id = model_id.trim();
    if model_id.is_empty() {
        return None;
    }
    let provider = if provider.trim().is_empty() {
        app.registry
            .provider_for_model(model_id, Some(&app.current_provider))
            .unwrap_or_default()
    } else {
        provider.trim().to_string()
    };

    let preferred = (!provider.is_empty()).then_some(provider.as_str());
    let resolved = app.registry.resolve(model_id, preferred).ok();
    let model_config = resolved
        .as_ref()
        .map(|r| r.model_config.clone())
        .unwrap_or_else(|| crate::agent::base_model_config(model_id));
    let context_window = model_config.context_window;
    let rab_compat = resolved.as_ref().map(|r| r.rab_compat.clone());
    let thinking_map = resolved.as_ref().and_then(|r| r.thinking_map.clone());
    let supports_images = resolved
        .as_ref()
        .map(|r| {
            r.input_modalities
                .iter()
                .any(|m| m.eq_ignore_ascii_case("image"))
        })
        .unwrap_or(true);
    let api_key = super::helpers::scoped_fallback_api_key(
        resolved.as_ref().map(|r| r.api_key.as_str()).unwrap_or(""),
        &model_config.provider,
        &app.api_key_provider,
        &app.api_key,
    );

    app.current_provider = provider.clone();
    app.model = model_id.to_string();

    if !provider.is_empty() {
        app.settings
            .set_default_model_and_provider(&provider, model_id);
    } else {
        app.settings.set_default_model(Some(model_id.to_string()));
    }
    if let Err(e) = app.settings.save() {
        app.status_text = Some(format!("保存默认模型失败：{}", e));
    }

    app.record_model_change(model_id);

    if let Some(ref mut session) = app.session {
        session.set_compaction_config(
            api_key,
            model_id,
            context_window as u64,
            Some(model_config),
            rab_compat,
            thinking_map,
        );
    }
    // 新模型的上下文窗口可能不同：召回开销上界随压缩阈值更新，
    // 但召回快照本身（条目/时间）保持冻结。
    app.refresh_recall_overhead();
    app.footer
        .borrow_mut()
        .set_context_window(context_window as u64);

    for ext in app.extensions.iter_mut() {
        ext.set_image_support(supports_images);
    }

    // 已构建的 Agent 持有旧 provider / model / tools，必须丢弃。
    app.agent = None;

    let adjusted = sanitize_thinking_level(app);
    app.status_text = Some(match adjusted {
        Some(ref level) if provider.is_empty() => {
            format!("模型：{}（思考档位调整为 {}）", model_id, level)
        }
        Some(ref level) => format!(
            "模型：{}/{}（思考档位调整为 {}）",
            provider, model_id, level
        ),
        None if provider.is_empty() => format!("模型：{}", model_id),
        None => format!("模型：{}/{}", provider, model_id),
    });
    adjusted
}

/// Cycle model forward (dir=1) or backward (dir=-1).
pub fn handle_model_cycle(app: &mut App, dir: isize) {
    let authenticated_models = app.registry.list_authenticated_model_ids();
    let model_pool: Vec<String> = if let Some(ref scoped) = app.scoped_model_ids
        && !scoped.is_empty()
    {
        scoped
            .iter()
            .filter_map(|full_id| {
                let (_provider, model_id) = full_id.split_once('/')?;
                if authenticated_models.iter().any(|m| m == model_id) {
                    Some(model_id.to_string())
                } else {
                    None
                }
            })
            .collect()
    } else {
        authenticated_models
    };

    let n = model_pool.len();
    if n == 0 {
        app.status_text = Some("没有可用模型".into());
        return;
    }

    let current_idx = model_pool.iter().position(|m| m == &app.model);
    let next_idx = match current_idx {
        Some(idx) => (idx as isize + dir).rem_euclid(n as isize) as usize,
        None => 0,
    };

    let model = model_pool[next_idx].clone();
    let provider = app
        .registry
        .provider_for_model(&model, Some(&app.current_provider))
        .unwrap_or_default();
    switch_model(app, &provider, &model);
}

/// Toggle all tool output expansion (Ctrl+O).
pub fn handle_tools_expand(app: &mut App) {
    app.tools_expanded = !app.tools_expanded;
    app.collapse_tool_output = !app.tools_expanded;

    app.header.borrow_mut().set_expanded(app.tools_expanded);

    let mut chat = app.chat_container.borrow_mut();
    for child in chat.children_mut().iter_mut() {
        child.set_expanded(app.tools_expanded);
    }
    drop(chat);

    app.settings
        .set_collapse_tool_output(Some(app.collapse_tool_output));
    if let Err(e) = app.settings.save() {
        app.status_text = Some(format!("保存工具输出设置失败：{}", e));
    }
    show_status(
        app,
        if app.tools_expanded {
            "工具输出：已展开"
        } else {
            "工具输出：已折叠"
        },
    );
}

/// Open external editor ($VISUAL / $EDITOR) for current editor content.
/// Ctrl+S：编辑区有内容则暂存并清空；编辑区为空则恢复最近一次暂存。
fn handle_draft_stash(app: &mut App) {
    let text = app.editor.borrow().editor.get_text();
    if !text.trim().is_empty() {
        app.draft_stash = Some(text);
        app.editor.borrow_mut().editor.set_text("");
        app.status_text = Some("草稿已暂存（Ctrl+S 恢复）".into());
    } else if let Some(stash) = app.draft_stash.take() {
        app.editor.borrow_mut().editor.set_text(&stash);
        app.status_text = Some("已恢复暂存的草稿".into());
    } else {
        app.status_text = Some("没有暂存的草稿".into());
    }
}

pub fn handle_editor_external(app: &mut App, tui: &mut TUI, term: &mut ProcessTerminal) {
    let editor_cmd = std::env::var("VISUAL")
        .or_else(|_| std::env::var("EDITOR"))
        .unwrap_or_default();

    if editor_cmd.is_empty() {
        app.status_text = Some("未配置编辑器，请设置 $VISUAL 或 $EDITOR。".into());
        return;
    }

    let tmp_dir = std::env::temp_dir();
    let tmp_file = tmp_dir.join(format!(
        "rab-editor-{}.md",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));

    let current_text = app.editor.borrow().editor.get_text();
    if let Err(e) = std::fs::write(&tmp_file, &current_text) {
        app.status_text = Some(format!("写入临时文件失败：{}", e));
        return;
    }

    let parts: Vec<&str> = editor_cmd.split(' ').collect();
    let (editor, args) = parts.split_first().unwrap_or((&"", &[]));

    // ── Suspend TUI ──
    app.status_text = Some(format!("正在打开 {} ...", editor_cmd));
    let mut suspend_buf = Vec::new();
    let _ = term.stop(&mut suspend_buf);
    let _ = term.show_cursor(&mut suspend_buf);
    if !suspend_buf.is_empty() {
        let stdout = std::io::stdout();
        let mut handle = stdout.lock();
        let _ = handle.write_all(&suspend_buf);
        let _ = handle.flush();
    }

    crate::tui::terminal::stop_stdin_reader();
    crate::tui::terminal::join_stdin_reader();

    // ── Run editor ──
    let status = std::process::Command::new(editor)
        .args(args)
        .arg(&tmp_file)
        .status();

    // ── Resume TUI ──
    let mut resume_buf = Vec::new();
    let _ = term.start(&mut resume_buf);
    let _ = term.hide_cursor(&mut resume_buf);
    if !resume_buf.is_empty() {
        let stdout = std::io::stdout();
        let mut handle = stdout.lock();
        let _ = handle.write_all(&resume_buf);
        let _ = handle.flush();
    }
    crate::tui::terminal::start_stdin_reader();
    tui.request_render();

    match status {
        Ok(status) if status.success() => {
            if let Ok(new_content) = std::fs::read_to_string(&tmp_file) {
                let trimmed = new_content.trim_end_matches('\n').to_string();
                app.editor.borrow_mut().editor.set_text(&trimmed);
                app.editor.borrow_mut().check_autocomplete();
            }
            let _ = std::fs::remove_file(&tmp_file);
            app.status_text = Some("编辑器已关闭".into());
        }
        Ok(_) => {
            let _ = std::fs::remove_file(&tmp_file);
            app.status_text = Some("编辑器以非零状态退出".into());
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp_file);
            app.status_text = Some(format!("启动编辑器失败：{}", e));
        }
    }
}

/// Toggle auto-compact indicator (Ctrl+Shift+C).
pub fn handle_compact_toggle(app: &mut App) {
    app.auto_compact = !app.auto_compact;
    app.footer.borrow_mut().set_auto_compact(app.auto_compact);

    if let Some(ref mut s) = app.session {
        s.set_auto_compact(app.auto_compact);
    }

    app.settings.set_auto_compact(Some(app.auto_compact));
    if let Err(e) = app.settings.save() {
        eprintln!("Warning: failed to save auto_compact setting: {}", e);
    }

    app.status_text = Some(
        if app.auto_compact {
            "自动压缩：开启"
        } else {
            "自动压缩：关闭"
        }
        .into(),
    );
}

/// Queue a follow-up message (Ctrl+Enter / Alt+Enter) during streaming.
pub fn handle_follow_up(app: &mut App, text: String) {
    let trimmed = text.trim().to_string();
    if trimmed.is_empty() {
        return;
    }

    if app.is_streaming {
        if super::agent::reject_user_prompt(app, &trimmed, &text) {
            return;
        }
        super::goal::pause_goal(app, "检测到用户输入");
        let follow_msg = user_agent_message(&trimmed);
        if let Some(ref agent) = app.agent {
            agent.follow_up(follow_msg);
            app.status_text = Some("跟进消息已入队——将在回合结束后发送".into());
        }
        return;
    }

    let has_queued = app
        .agent
        .as_ref()
        .is_some_and(|agent| agent.steering_queue_len() > 0 || agent.follow_up_queue_len() > 0);
    if has_queued {
        if super::agent::reject_user_prompt(app, &trimmed, &text) {
            return;
        }
        super::goal::pause_goal(app, "检测到用户输入");
        if let Some(ref agent) = app.agent {
            let mut msgs = agent.take_steering_queue();
            msgs.extend(agent.take_follow_up_queue());
            msgs.push(user_agent_message(&trimmed));
            app.pending_preloaded_msgs = Some(msgs);
            app.pending_submit = Some(trimmed);
            app.status_text = Some("已入队消息与跟进消息将在下一步发送".into());
        }
        return;
    }

    submit_message(app, trimmed);
}

/// Handle Alt+P: restore queued messages back to editor.
/// Checks pending_submit first, then falls back to agent steering/follow-up queues
/// and saved_queued_msgs.
pub fn handle_dequeue(app: &mut App) -> bool {
    // 1. Try pending_submit (regular queued message)
    if let Some(msg) = app.pending_submit.take() {
        app.pending_preloaded_msgs.take(); // discard preloaded queue, user wants to edit
        // 收回溢出重试消息后，用户会编辑并重新提交；这不是溢出重试回合，
        // 必须清除标志，让 start_agent_loop 重置恢复计数。
        app.overflow_retry_submission = false;
        app.recovery_submission = false;
        app.editor.borrow_mut().editor.set_text(&msg);
        app.status_text = Some("已入队消息已恢复到编辑器".into());
        return true;
    }

    // 2. Collect from agent queues and saved_queued_msgs
    let mut parts: Vec<String> = Vec::new();

    if let Some(ref agent) = app.agent {
        for msg in agent.take_steering_queue() {
            let text = crate::agent::types::message_text(&msg);
            if !text.is_empty() {
                parts.push(text);
            }
        }
        for msg in agent.take_follow_up_queue() {
            let text = crate::agent::types::message_text(&msg);
            if !text.is_empty() {
                parts.push(text);
            }
        }
    }

    for msg in app.saved_queued_msgs.drain(..) {
        let text = crate::agent::types::message_text(&msg);
        if !text.is_empty() {
            parts.push(text);
        }
    }

    if !parts.is_empty() {
        let combined = parts.join("\n");
        app.editor.borrow_mut().editor.set_text(&combined);
        app.status_text = Some("已入队消息已恢复到编辑器".into());
        return true;
    }

    app.status_text = Some("没有已入队的消息".into());
    false
}

/// Interrupt streaming agent and restore queued messages to editor.
pub fn interrupt_streaming(app: &mut App) {
    // 用户中断必须暂停目标，绝不让 supervisor 在后台自动续跑。
    super::goal::pause_goal(app, "用户中断");
    if let Some(ref agent) = app.agent {
        agent.abort();
    }
    if let Some(handle) = app.forward_handle.take() {
        handle.abort();
    }
    if let Some(handle) = app.bash_abort_handle.take() {
        handle.abort();
    }
    app.agent = None;
    app.is_streaming = false;
    app.working.stop();
    app.footer.borrow_mut().set_streaming(false);

    // Drain stale events from the agent channel — these were buffered
    // before the forwarding task was aborted. Processing them after
    // the chat has been rebuilt below would add orphaned components
    // (ToolExecutionStart, MessageUpdate) to the freshly rebuilt chat,
    // corrupting its state.
    while app.event_rx.try_recv().is_ok() {}

    // If the session ended with an orphaned user message (no assistant
    // response), prune it to avoid sending consecutive user messages
    // to the LLM on the next turn (causes HTTP 400 on strict providers).
    if let Some(ref mut s) = app.session {
        let session = s.session_mut();
        let pruned = session.prune_orphan_user_message();
        if pruned {
            s.ensure_flushed();
        }
    }

    if let Some(ref s) = app.session {
        let ctx = s.session().build_context();
        let mut chat = app.chat_container.borrow_mut();
        rebuild_chat_from_messages(
            &mut chat,
            &ctx.messages,
            &app.cwd.to_string_lossy(),
            app.hide_thinking,
            app.collapse_tool_output,
            &app.extensions,
        );
    }

    app.status_text = Some("已中断".into());
}
