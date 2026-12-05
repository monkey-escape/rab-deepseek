//! Slash command dispatch and result handling.
//!
//! Extracted from `mod.rs` to reduce file size.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::builtin::export;
use crate::extension::{CommandResult, Extension, ToolRenderer};
use yoagent::types::AgentMessage;
use yoagent::types::AgentTool;

use super::App;
use super::chat::chat_add;
use super::chat::copy_to_clipboard;
use super::chat::show_status;
use crate::tui::components::Text;

/// Maximum images queued for one message.
const MAX_PENDING_IMAGES: usize = 8;

/// Built-in `/image` command: queue an attachment for the next submission.
fn handle_image_command(app: &mut App, args: &str) {
    let args = args.trim();

    if args.is_empty() {
        if app.pending_images.is_empty() {
            show_status(app, "用法：/image <path> 或 /image clear".to_string());
        } else {
            let list = app
                .pending_images
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join("、");
            show_status(
                app,
                format!(
                    "待发送图片（{}）：{}。使用 /image clear 清空。",
                    app.pending_images.len(),
                    list
                ),
            );
        }
        return;
    }

    if args.eq_ignore_ascii_case("clear") {
        app.pending_images.clear();
        show_status(app, "已清空待发送图片。".to_string());
        return;
    }

    if app.pending_images.len() >= MAX_PENDING_IMAGES {
        show_status(
            app,
            format!("单条消息最多附加 {MAX_PENDING_IMAGES} 张图片。"),
        );
        return;
    }

    if !app.model_supports_images() {
        show_status(
            app,
            format!(
                "当前模型 {} 不支持图片输入，请先切换到支持图片的模型（如 deepseek-flash）。",
                app.model
            ),
        );
        return;
    }

    let raw = args.trim_matches(|c| c == '"' || c == '\'');
    let path = if Path::new(raw).is_absolute() {
        PathBuf::from(raw)
    } else {
        app.cwd.join(raw)
    };

    if !path.is_file() {
        show_status(app, format!("图片不存在：{}", path.display()));
        return;
    }
    if crate::util::image::infer_mime_type(&path).is_none() {
        show_status(
            app,
            format!(
                "不支持的图片格式：{}（仅支持 PNG/JPEG/GIF/WebP）",
                path.display()
            ),
        );
        return;
    }

    app.pending_images.push(path.clone());
    show_status(
        app,
        format!(
            "已附加图片（{}）：{}",
            app.pending_images.len(),
            path.display()
        ),
    );
}

/// Handle slash commands by dispatching through extension command handlers.
/// For commands that need TUI access (overlays), the result is stored in
/// `pending_command_result` and consumed in the main loop where TUI is available.
/// Simple results (Info, Quit, etc.) are handled immediately.
pub fn handle_slash_command(app: &mut App, input: &str) {
    let (cmd_name, args) = match input.split_once(' ') {
        Some((cmd, rest)) => (cmd.trim_start_matches('/'), rest),
        None => (input.trim_start_matches('/'), ""),
    };

    // Built-in attachment command (not owned by an extension).
    if cmd_name == "image" {
        handle_image_command(app, args);
        return;
    }

    // Helper: is the extension that owns this command enabled?
    fn is_ext_enabled(ext: &dyn Extension, settings: &crate::settings::Settings) -> bool {
        crate::extension::is_extension_enabled(ext, settings)
    }

    // Find the command handler first (before mutable borrow on app)
    for ext in app.extensions.iter() {
        if !is_ext_enabled(ext.as_ref(), &app.settings) {
            continue;
        }
        for cmd in ext.commands() {
            if cmd.name == cmd_name {
                // Execute the handler here while we have immutably borrowed app,
                // then use the result after dropping the borrow.
                let result = cmd.handler.execute(args);
                match result {
                    Ok(result) => {
                        // Drop the iterator borrow before mutating app
                        drop((ext, cmd));
                        handle_command_result(app, result);
                        return;
                    }
                    Err(e) => {
                        drop((ext, cmd));
                        show_status(app, format!("执行 /{} 失败：{}", cmd_name, e));
                        return;
                    }
                }
            }
        }
    }

    // Unknown command
    let available: Vec<&str> = app.commands.iter().map(|(n, _)| n.as_str()).collect();
    app.status_text = Some(format!(
        "Unknown command: /{}. Available: {}",
        cmd_name,
        available.join(", ")
    ));
}

/// Handle a CommandResult from a slash command.
/// Simple results are applied immediately; overlay-requiring ones
/// are stored in `pending_command_result` for the main loop.
pub fn handle_command_result(app: &mut App, result: CommandResult) {
    match result {
        CommandResult::Info(msg) => {
            show_status(app, msg.clone());
        }
        CommandResult::Quit => {
            app.should_quit = true;
        }
        CommandResult::ModelChanged(model) => {
            // Handle "provider/model" format (e.g., "deepseek/deepseek-flash")
            if let Some((provider, model_id)) = model.split_once('/') {
                let provider = provider.trim();
                let model_id = model_id.trim();
                app.current_provider = provider.to_string();
                app.model = model_id.to_string();
            } else {
                app.model = model.clone();
                app.current_provider = app
                    .registry
                    .provider_for_model(&model, Some(&app.current_provider))
                    .unwrap_or_default();
            }
            let model_ref = app.model.clone();
            app.record_model_change(&model_ref);
            app.status_text = Some(format!("模型：{}/{}", app.current_provider, app.model));
        }
        CommandResult::ShowHelp => {
            // Needs TUI overlay - defer
            app.pending_command_result = Some(result);
        }
        CommandResult::OpenSessionSelector => {
            // Needs TUI overlay - defer
            app.pending_command_result = Some(result);
        }
        CommandResult::Reloaded => {
            app.refresh_registry();

            // Refresh cached model list from the updated registry.
            {
                let models = app.registry.list_models();
                let provider_models: Vec<(String, String)> = app
                    .registry
                    .list_model_provider_tuples()
                    .into_iter()
                    .map(|(p, m, _)| (p, m))
                    .collect();
                app.available_models = models.clone();
                for ext in app.extensions.iter() {
                    if let Some(cmd) = ext
                        .as_any()
                        .downcast_ref::<crate::builtin::extension::BuiltinExtension>()
                    {
                        cmd.set_available_models(models.clone());
                        cmd.set_provider_models(provider_models.clone());
                        break;
                    }
                }
            }

            // 0. Notify extensions of imminent shutdown (pi-compatible: session_shutdown)
            for ext in app.extensions.iter() {
                ext.on_session_shutdown("reload");
            }

            // 1. Reload settings from disk (pi-compatible)
            let mut reload_parts: Vec<&str> = Vec::new();
            match app.settings.reload(&app.cwd) {
                Err(e) => {
                    app.status_text = Some(format!("重新加载设置失败：{}", e));
                }
                Ok(()) => {
                    reload_parts.push("设置");
                    // Apply reloaded settings to runtime state
                    if let Some(level) = app.settings.default_thinking_level.clone() {
                        app.thinking_level = Some(level.clone());
                        if let Some(ref mut s) = app.session {
                            s.on_thinking_level_change(&level);
                        }
                        if let Some(ref s) = app.session {
                            app.footer.borrow_mut().refresh_from_session(s.session());
                        }
                    }
                    app.hide_thinking = app.settings.hide_thinking.unwrap_or(true);
                    app.propagate_hide_thinking();
                    app.editor.borrow_mut().update_border_color(
                        app.thinking_level.as_deref(),
                        &app.theme as &dyn crate::tui::Theme,
                    );

                    // Apply reloaded auto_compact setting
                    app.auto_compact = app.settings.get_auto_compact();
                    if let Some(ref mut s) = app.session {
                        s.set_auto_compact(app.auto_compact);
                    }
                    app.footer.borrow_mut().set_auto_compact(app.auto_compact);

                    // Apply reloaded collapse_tool_output setting
                    app.collapse_tool_output = app.settings.collapse_tool_output.unwrap_or(false);
                    app.tools_expanded = !app.collapse_tool_output;

                    // 2. Re-apply theme from reloaded settings (pi-compatible)
                    if let Some(ref theme_name) = app.settings.theme
                        && crate::agent::ui::theme::set_theme(theme_name).is_ok()
                    {
                        app.theme = crate::agent::ui::theme::current_theme().clone();
                        reload_parts.push("主题");
                    }
                }
            }

            // 3. Reload keybindings from disk (pi-compatible)
            let mut kb = crate::tui::keybindings::Keybindings::with_defaults();
            if let Some(home) = directories::BaseDirs::new()
                .map(|d| d.home_dir().join(".rab").join("keybindings.json"))
                && home.exists()
            {
                match crate::tui::keybindings::Keybindings::load(&home) {
                    Ok(custom) => kb.merge(custom),
                    Err(e) => {
                        app.status_text = Some(format!("加载快捷键失败：{}", e));
                    }
                }
            }
            crate::tui::keybindings::init_keybindings(kb);
            reload_parts.push("快捷键");

            // 3.5 Reload all extensions from disk
            {
                let models = app.available_models.clone();
                let provider_models: Vec<(String, String)> = app
                    .registry
                    .list_model_provider_tuples()
                    .into_iter()
                    .map(|(p, m, _)| (p, m))
                    .collect();
                let supports_images = app
                    .registry
                    .resolve(&app.model, Some(&app.current_provider))
                    .ok()
                    .map(|r| {
                        r.input_modalities
                            .iter()
                            .any(|m| m.eq_ignore_ascii_case("image"))
                    })
                    .unwrap_or(true);
                app.extensions = crate::cli::run::rebuild_extensions(
                    &app.cwd,
                    &app.agent_dir,
                    &app.settings,
                    &models,
                    &provider_models,
                    supports_images,
                );
                reload_parts.push("扩展");
            }

            // 4. Skills are reloaded inside rebuild_ext_state below
            // 5. Reload prompt templates from disk (pi-compatible)
            app.prompt_templates =
                crate::agent::prompt_templates::load_prompt_templates(&app.prompt_template_dirs);
            // Only report if there are any template dirs configured
            if !app.prompt_template_dirs.is_empty() {
                reload_parts.push("提示模板");
            }

            // 5. Reload context files and rebuild system prompt
            super::overlays::refresh_agent_config(app);
            reload_parts.push("技能");
            {
                let skill_names: Vec<String> = app.skills.iter().map(|s| s.name.clone()).collect();
                let template_names: Vec<String> = app
                    .prompt_templates
                    .iter()
                    .map(|t| t.name.clone())
                    .collect();
                let extension_names: Vec<(String, bool)> = app
                    .extensions
                    .iter()
                    .map(|e| {
                        let enabled =
                            crate::extension::is_extension_enabled(e.as_ref(), &app.settings);
                        (e.name().to_string(), enabled)
                    })
                    .collect();
                let theme_names: Vec<String> = crate::agent::ui::theme::get_available_themes()
                    .into_iter()
                    .filter(|n| n != "dark" && n != "light")
                    .collect();
                app.header.borrow_mut().set_resource_data(
                    app.context_files.clone(),
                    skill_names,
                    template_names,
                    extension_names,
                    theme_names,
                );
            }
            reload_parts.push("系统提示词");
            reload_parts.push("上下文文件");

            // 7. Notify extensions that reload is complete (pi-compatible: session_start)
            for ext in app.extensions.iter() {
                ext.on_session_start("reload");
            }

            show_status(app, format!("{} 已重新加载。", reload_parts.join(", ")));
        }
        CommandResult::NewSession => {
            // Matching pi's handleClearCommand:
            //   1. Stop loading animation
            //   2. Clear status container
            //   3. runtimeHost.newSession() -> session.new_session()
            //   4. renderCurrentSessionState() -> clear everything
            //   5. Add "✓ New session started" with accent color + spacer

            // Stop working indicator (matching pi's loadingAnimation.stop())
            app.working.stop();

            // Clear status section (matching pi's statusContainer.clear())
            app.status_text = None;

            // Create a new session via AgentSession (new ID, new file, resets tracked state)
            if let Some(ref mut agent_session) = app.session {
                agent_session.new_session();

                // Re-record current model/provider and thinking level in the fresh session
                // so the footer can pick them up via refresh_from_session.
                agent_session.on_model_change(&app.current_provider, &app.model);
                if let Some(ref level) = app.thinking_level {
                    agent_session.on_thinking_level_change(level);
                }
            }

            // Refresh the frozen prompt timestamp for the fresh session.
            if let Some(ref sess) = app.session {
                app.prompt_started_at = sess.session().created_at().to_string();
            }
            super::overlays::refresh_agent_config(app);

            // Clear everything (matching pi's renderCurrentSessionState)
            app.agent = None;
            app.clear_session_state();

            // Refresh footer cached stats from the now-empty session
            if let Some(ref s) = app.session {
                app.footer.borrow_mut().refresh_from_session(s.session());
            }

            // Add "✓ New session started" with accent color, matching pi's
            // `new Text(theme.fg("accent", "✓ New session started"), 1, 1)`
            let styled = app.theme.fg("accent", "✓ New session started");
            chat_add(app, std::boxed::Box::new(Text::new(styled, 1, 1, None)));
        }
        CommandResult::SessionSwitched { path } => {
            let new_session = crate::agent::AgentSession::open(&path, None, Some(&app.cwd));
            app.switch_to_session(new_session);
            app.status_text = Some(format!("已切换到会话：{}", path.display()));
        }
        CommandResult::SessionInfo { .. } => {
            // Compute from the live session on demand.
            let info = app
                .session
                .as_ref()
                .map(|s| crate::agent::session::format_session_info(s.session()))
                .unwrap_or_else(|| "No active session".to_string());
            show_status(app, info);
        }
        CommandResult::CacheStats => {
            let info = app
                .session
                .as_ref()
                .map(|s| {
                    crate::agent::session::format_cache_stats(
                        s.session(),
                        Some(app.registry.as_ref()),
                    )
                })
                .unwrap_or_else(|| "No active session".to_string());
            show_status(app, info);
        }
        CommandResult::SessionNamed { name } => {
            // Persist name in session
            if let Some(ref mut s) = app.session {
                s.session_mut().append_session_info(&name);
            }

            // Check if name was normalized (pi-compatible normalization warning)
            let stored_name = app
                .session
                .as_ref()
                .and_then(|s| s.session().session_name().map(|n| n.to_string()));
            if let Some(ref stored) = stored_name
                && stored != &name
            {
                show_status(
                    app,
                    format!("Session name normalized from {:?} to {:?}", name, stored),
                );
            }

            show_status(
                app,
                format!(
                    "Session name set: {}",
                    stored_name.as_deref().unwrap_or(&name)
                ),
            );

            // Refresh footer (refresh_from_session picks up the new name)
            if let Some(ref s) = app.session {
                app.footer.borrow_mut().refresh_from_session(s.session());
            }
        }
        CommandResult::OpenModelSelector => {
            // Needs TUI overlay - defer
            app.pending_command_result = Some(result);
        }
        CommandResult::OpenSettings => {
            // Needs TUI overlay - defer
            app.pending_command_result = Some(result);
        }
        CommandResult::OpenExtensions => {
            // Needs TUI overlay - defer
            app.pending_command_result = Some(result);
        }
        CommandResult::ScopedModels => {
            // Needs TUI overlay - defer
            app.pending_command_result = Some(result);
        }
        CommandResult::ExportSession { path } => {
            // Get session reference
            let result = (|| -> Result<PathBuf, String> {
                let agent_session = app.session.as_ref().ok_or("No active session")?;
                let session = agent_session.session();
                let system_prompt = Some(app.system_prompt.as_str());
                let theme = crate::agent::ui::theme::current_theme();
                let theme_name = Some(theme.name.as_str());

                let output_path = if path.as_ref().is_some_and(|p| p.ends_with(".jsonl")) {
                    export::export_to_jsonl(session, &app.cwd, path.as_deref())
                        .map_err(|e| format!("Export failed: {}", e))?
                } else {
                    export::export_to_html(
                        session,
                        system_prompt,
                        &app.cwd,
                        path.as_deref(),
                        theme_name,
                    )
                    .map_err(|e| format!("Export failed: {}", e))?
                };

                Ok(output_path)
            })();

            match result {
                Ok(path) => {
                    let display = crate::builtin::shorten_path(path.to_string_lossy().as_ref());
                    show_status(app, format!("✓ 会话已导出到：{}", display));
                }
                Err(msg) => {
                    show_status(app, format!("✗ {}", msg));
                }
            }
        }
        result @ CommandResult::ImportSession { .. } => {
            // Needs TUI overlay (confirmation) - defer
            app.pending_command_result = Some(result);
        }
        CommandResult::ShareSession => {
            let msg = "Share session - not yet implemented.".to_string();
            show_status(app, msg.clone());
        }
        CommandResult::CopyLastMessage => {
            // Get last assistant message text (pi-compatible)
            let text = app.session.as_ref().and_then(|s| {
                let entries = s.session().get_entries();
                entries.iter().rev().find_map(|entry| {
                    #[allow(clippy::collapsible_if)]
                    if let Some(yoagent::types::Message::Assistant { stop_reason, .. }) =
                        entry.message.as_llm()
                    {
                        if *stop_reason != yoagent::types::StopReason::Aborted
                            || !crate::agent::types::message_text(&AgentMessage::Llm(
                                entry.message.as_llm().unwrap().clone(),
                            ))
                            .trim()
                            .is_empty()
                        {
                            let text = crate::agent::types::message_text(&AgentMessage::Llm(
                                entry.message.as_llm().unwrap().clone(),
                            ));
                            let trimmed = text.trim();
                            if !trimmed.is_empty() {
                                return Some(trimmed.to_string());
                            }
                        }
                    }
                    None
                })
            });

            let text = match text {
                Some(t) => t,
                None => {
                    show_status(app, "还没有可复制的助手消息。");
                    return;
                }
            };

            // Pi-compatible clipboard copy (includes OSC 52 fallback)
            copy_to_clipboard(&text);
            show_status(app, "已复制最后一条助手消息到剪贴板");
        }
        CommandResult::ShowChangelog => {
            let msg = "Changelog - not yet implemented.".to_string();
            show_status(app, msg.clone());
        }
        CommandResult::ForkSession { ref message_id } => {
            if message_id.is_none() {
                // No message ID provided — defer to show message selector overlay
                app.pending_command_result = Some(result);
            } else {
                // Clone the session info before modifying app.session
                let source_path = app
                    .session
                    .as_ref()
                    .and_then(|s| s.session().session_file());
                let session_dir = app.session.as_ref().map(|s| s.session_dir().to_path_buf());
                let cwd = app.cwd.clone();

                match (source_path, session_dir) {
                    (Some(source), Some(ref target_dir)) => {
                        match crate::agent::session::fork_session(
                            source,
                            target_dir,
                            message_id.as_deref(),
                            None,
                        ) {
                            Ok(new_id) => {
                                let dir_entries = std::fs::read_dir(target_dir).ok();
                                let new_path = dir_entries.and_then(|entries| {
                                    entries
                                        .flatten()
                                        .find(|e| {
                                            let filename = e.file_name();
                                            filename.to_string_lossy().contains(&new_id)
                                        })
                                        .map(|e| e.path())
                                });

                                match new_path {
                                    Some(ref path) => {
                                        let new_session = crate::agent::AgentSession::open(
                                            path,
                                            None,
                                            Some(&cwd),
                                        );
                                        app.switch_to_session(new_session);

                                        let styled = app.theme.fg(
                                            "accent",
                                            &format!("✓ Forked session: {}", path.display()),
                                        );
                                        chat_add(
                                            app,
                                            std::boxed::Box::new(Text::new(styled, 1, 1, None)),
                                        );
                                    }
                                    None => {
                                        let msg = format!(
                                            "Fork created but new file not found: {}",
                                            new_id
                                        );
                                        show_status(app, msg);
                                    }
                                }
                            }
                            Err(e) => {
                                let msg = format!("Fork failed: {}", e);
                                show_status(app, msg.clone());
                            }
                        }
                    }
                    _ => {
                        let msg = "No active session to fork".to_string();
                        show_status(app, msg.clone());
                    }
                }
            }
        }
        CommandResult::CloneSession => {
            // Clone the session at the current position (like fork with position "at").
            let source_path = app
                .session
                .as_ref()
                .and_then(|s| s.session().session_file());
            let session_dir = app.session.as_ref().map(|s| s.session_dir().to_path_buf());
            let leaf_id = app.session.as_ref().and_then(|s| s.session().get_leaf_id());
            let cwd = app.cwd.clone();

            let leaf_id = match leaf_id {
                Some(id) if !id.is_empty() => id,
                _ => {
                    let msg = "Nothing to clone yet".to_string();
                    show_status(app, msg);
                    return;
                }
            };

            match (source_path, session_dir) {
                (Some(source), Some(ref target_dir)) => {
                    match crate::agent::session::fork_session(
                        source,
                        target_dir,
                        Some(&leaf_id),
                        Some("at"),
                    ) {
                        Ok(new_id) => {
                            let dir_entries = std::fs::read_dir(target_dir).ok();
                            let new_path = dir_entries.and_then(|entries| {
                                entries
                                    .flatten()
                                    .find(|e| {
                                        let filename = e.file_name();
                                        filename.to_string_lossy().contains(&new_id)
                                    })
                                    .map(|e| e.path())
                            });

                            match new_path {
                                Some(ref path) => {
                                    let new_session =
                                        crate::agent::AgentSession::open(path, None, Some(&cwd));
                                    app.switch_to_session(new_session);

                                    let styled = app.theme.fg(
                                        "accent",
                                        &format!("✓ Cloned session: {}", path.display()),
                                    );
                                    chat_add(
                                        app,
                                        std::boxed::Box::new(Text::new(styled, 1, 1, None)),
                                    );
                                }
                                None => {
                                    let msg =
                                        format!("Clone created but new file not found: {}", new_id);
                                    show_status(app, msg);
                                }
                            }
                        }
                        Err(e) => {
                            let msg = format!("Clone failed: {}", e);
                            show_status(app, msg.clone());
                        }
                    }
                }
                _ => {
                    let msg = "No active session to clone".to_string();
                    show_status(app, msg.clone());
                }
            }
        }
        CommandResult::SessionTree => {
            // Needs TUI overlay — defer
            app.pending_command_result = Some(result);
        }
        CommandResult::TrustDecision { decision } => {
            let msg = format!("Trust decision '{}' saved.", decision);
            show_status(app, msg.clone());
        }
        CommandResult::Login {
            ref provider,
            ref api_key,
        } => {
            if let (Some(provider), Some(key)) = (provider, api_key) {
                super::auth::handle_login(app, provider, Some(key));
            } else {
                // Needs prompt — defer
                app.pending_command_result = Some(result);
            }
        }
        CommandResult::Logout { ref provider } => {
            if let Some(p) = provider {
                super::auth::handle_logout(app, Some(p));
            } else {
                // Needs provider selector — defer
                app.pending_command_result = Some(result);
            }
        }
        CommandResult::CompactSession(custom_instructions) => {
            app.pending_compact = Some(custom_instructions);
        }
        CommandResult::Stop => {
            app.stop_requested
                .store(true, std::sync::atomic::Ordering::Relaxed);
            app.status_text = Some("已请求停止——正在完成当前回合…".into());
        }
        CommandResult::FollowUp { text } => {
            if text.is_empty() {
                app.status_text = Some("用法：/follow-up <消息>".into());
                return;
            }

            if app.is_streaming {
                if let Some(ref agent) = app.agent {
                    agent.follow_up(super::user_agent_message(&text));
                }
                app.status_text = Some("消息已入队——将在助手回复后再发送".into());
                return;
            }

            app.pending_submit = Some(text);
        }
    }
}

/// Look up a tool renderer by name from extensions (bundled in ToolDefinition.renderer).
pub fn find_tool_renderer(
    extensions: &[Box<dyn crate::extension::Extension>],
    name: &str,
) -> Option<Arc<dyn ToolRenderer>> {
    for ext in extensions {
        for tool in ext.tools() {
            if tool.name() == name {
                return tool.renderer;
            }
        }
    }
    None
}
