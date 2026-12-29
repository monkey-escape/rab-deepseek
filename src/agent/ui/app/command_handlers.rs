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
use super::chat::show_status;
use crate::tui::components::Text;
use crate::util::clipboard::copy_to_clipboard;

/// Maximum images queued for one message.
const MAX_PENDING_IMAGES: usize = crate::util::image::DEFAULT_MAX_IMAGES_PER_MESSAGE;

/// Built-in `/image` command: queue an attachment for the next submission.
fn handle_image_command(app: &mut App, args: &str) {
    let args = args.trim();

    if args.is_empty() {
        if app.pending_images.is_empty() {
            show_status(
                app,
                "用法：/image <path>、/image paste 或 /image clear".to_string(),
            );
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
        // 丢弃接收端；channel 中已到达的 TempImageFile 会在 drop 时清理。
        app.pending_image_paste = None;
        crate::util::clipboard_image::cleanup_temp_images(&app.pending_images);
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

    if args.eq_ignore_ascii_case("paste") {
        if app.pending_image_paste.is_some() {
            show_status(app, "正在读取剪贴板图片，请稍候…".to_string());
            return;
        }
        // 剪贴板工具可能卡住数秒；放到后台线程读取，主循环只轮询结果，
        // 避免阻塞渲染与键盘输入。
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let result = crate::util::clipboard_image::read_clipboard_image().and_then(|image| {
                crate::util::clipboard_image::write_temp_image(&image.bytes, image.mime)
                    .map(crate::util::clipboard_image::TempImageFile::new)
            });
            // 接收端已丢弃时，SendError 中的 TempImageFile 会在 drop 时清理。
            let _ = tx.send(result);
        });
        app.pending_image_paste = Some(rx);
        show_status(app, "正在读取剪贴板图片…".to_string());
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
/// `/undo [--dry-run] [--force]`：把上一回合 `write` / `edit` 改过的文件恢复原状。
///
/// 只动磁盘文件，不改会话历史（前缀缓存保持 append-only）。模型上下文里仍留着
/// 这些改动的记录，所以成功撤销后排入一条可见的用户消息，随下一回合发给模型。
fn handle_undo_command(app: &mut App, args: &str) {
    let mut force = false;
    let mut dry_run = false;
    for word in args.split_whitespace() {
        match word {
            "--force" | "-f" => force = true,
            "--dry-run" | "-n" => dry_run = true,
            _ => {
                show_status(app, "用法：/undo [--dry-run] [--force]".to_string());
                return;
            }
        }
    }
    if app.is_streaming {
        show_status(
            app,
            "回合进行中无法撤销；请等待结束或先用 /stop 停止。".to_string(),
        );
        return;
    }
    let Some(report) = crate::builtin::checkpoint::undo_last(force, dry_run) else {
        show_status(
            app,
            "没有可撤销的文件改动。只记录本次运行中 write/edit 工具的改动，bash 命令的改动不在其中。"
                .to_string(),
        );
        return;
    };
    let cwd = app.cwd.clone();
    if !dry_run {
        let done = report.done_paths();
        if !done.is_empty() {
            let list = done
                .iter()
                .map(|path| format!("- {}", display_path(path, &cwd)))
                .collect::<Vec<_>>()
                .join("\n");
            app.saved_queued_msgs
                .push(super::handlers::user_agent_message(&format!(
                    "[rab 提示，非用户直接输入] 用户执行了 /undo：以下文件已恢复到上一回合修改之前的内容，\
                     你此前对它们的修改已不存在。继续之前请以磁盘内容为准，需要时重新读取。\n{list}"
                )));
        }
    }
    show_status(app, format_undo_report(&report, &cwd, dry_run));
}

fn display_path(path: &std::path::Path, cwd: &std::path::Path) -> String {
    path.strip_prefix(cwd).unwrap_or(path).display().to_string()
}

fn format_undo_report(
    report: &crate::builtin::checkpoint::UndoReport,
    cwd: &std::path::Path,
    dry_run: bool,
) -> String {
    use crate::builtin::checkpoint::UndoOutcome;
    let mut lines = vec![if dry_run {
        format!("将撤销回合「{}」的文件改动（预览，未修改）：", report.label)
    } else {
        format!("已撤销回合「{}」的文件改动：", report.label)
    }];
    let mut conflicts = 0;
    for (path, outcome) in &report.files {
        let note = match outcome {
            UndoOutcome::Restored => "恢复原内容".to_string(),
            UndoOutcome::Removed => "删除（本回合新建）".to_string(),
            UndoOutcome::Conflict => {
                conflicts += 1;
                "跳过：工具写入后又被改动".to_string()
            }
            UndoOutcome::TooLarge(size) => {
                format!("跳过：原文件 {size} 字节，超过快照上限，未保存原内容")
            }
            UndoOutcome::Failed(err) => format!("失败：{err}"),
        };
        lines.push(format!("  {}：{note}", display_path(path, cwd)));
    }
    if conflicts > 0 {
        lines.push(format!(
            "{conflicts} 个文件在工具写入后又被改动，未覆盖；确认要丢弃这些改动时用 /undo --force。"
        ));
    }
    if !dry_run {
        if report.remaining_turns > 0 {
            lines.push(format!(
                "还可以继续 /undo {} 个回合。",
                report.remaining_turns
            ));
        }
        if !report.done_paths().is_empty() {
            lines.push(
                "bash 命令造成的改动不在撤销范围内；已排入一条提示，下一回合告知模型。".to_string(),
            );
        }
    }
    lines.join("\n")
}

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

    // Built-in file checkpoint command (not owned by an extension).
    if cmd_name == "undo" {
        handle_undo_command(app, args);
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
        "未知命令：/{}。可用命令：{}",
        cmd_name,
        available.join(", ")
    ));
}

/// 处理后台剪贴板读取结果；模型/数量在读取期间可能已变化，需重新校验。
pub(super) fn finish_clipboard_paste(
    app: &mut App,
    result: Result<crate::util::clipboard_image::TempImageFile, String>,
) {
    match result {
        Ok(file) => {
            let path = file.into_path();
            if !app.model_supports_images() {
                crate::util::clipboard_image::cleanup_temp_images(std::slice::from_ref(&path));
                show_status(
                    app,
                    format!(
                        "当前模型 {} 不支持图片输入，请先切换到支持图片的模型（如 deepseek-flash）。",
                        app.model
                    ),
                );
                return;
            }
            if app.pending_images.len() >= MAX_PENDING_IMAGES {
                crate::util::clipboard_image::cleanup_temp_images(std::slice::from_ref(&path));
                show_status(
                    app,
                    format!("单条消息最多附加 {MAX_PENDING_IMAGES} 张图片。"),
                );
                return;
            }
            app.pending_images.push(path.clone());
            show_status(
                app,
                format!(
                    "已从剪贴板附加图片（{}）：{}",
                    app.pending_images.len(),
                    path.display()
                ),
            );
        }
        Err(message) => show_status(app, message),
    }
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
            let (provider, model_id) = match model.split_once('/') {
                Some((provider, model_id)) => {
                    (provider.trim().to_string(), model_id.trim().to_string())
                }
                None => (
                    app.registry
                        .provider_for_model(&model, Some(&app.current_provider))
                        .unwrap_or_default(),
                    model.clone(),
                ),
            };
            super::handlers::switch_model(app, &provider, &model_id);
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
                let session_dir = app.session.as_ref().map(|s| s.session_dir().to_path_buf());
                app.extensions = crate::cli::run::rebuild_extensions(
                    &app.cwd,
                    &app.agent_dir,
                    &app.settings,
                    &models,
                    &provider_models,
                    supports_images,
                    session_dir.as_deref(),
                );
                // 重建后的扩展默认使用启动工作区；把项目作用域（记忆、MCP
                // 配置）重新指向会话 cwd，随后的 on_session_start("reload")
                // 会从该目录读取配置。
                let project_cwd = app.project_cwd();
                for ext in &mut app.extensions {
                    ext.set_cwd(&project_cwd);
                }
                // 工具钩子与 stop 闸门都挂在全局注册表上，重建扩展后必须重新注册。
                crate::cli::run::register_hooks(&app.extensions, &app.settings);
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

            // `/reload` 是显式的前缀重建点：按新设置重建召回快照、预算与术语块。
            app.refresh_session_prefix();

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
            // 系统提示、工具集与召回快照都已变化；现有 Agent 仍持有旧副本，
            // 下一回合重建（流式进行中则等它结束）。
            app.pending_agent_rebuild = true;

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
            app.notify_session_end("new");
            if let Some(ref mut agent_session) = app.session {
                agent_session.new_session();

                // Re-record current model/provider and thinking level in the fresh session
                // so the footer can pick them up via refresh_from_session.
                agent_session.on_model_change(&app.current_provider, &app.model);
                if let Some(ref level) = app.thinking_level {
                    agent_session.on_thinking_level_change(level);
                }
            }
            // 新会话使用新的记忆召回快照与术语块（旧快照不跨会话复用）。
            app.refresh_session_prefix();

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
            // 会话文件所在目录即其 session_dir，否则归档压缩会静默退化。
            let session_dir = path.parent();
            let new_session = crate::agent::AgentSession::open(&path, session_dir, Some(&app.cwd));
            app.switch_to_session(new_session);
            app.status_text = Some(format!("已切换到会话：{}", path.display()));
        }
        CommandResult::SessionInfo { .. } => {
            // Compute from the live session on demand.
            let info = app
                .session
                .as_ref()
                .map(|s| crate::agent::session::format_session_info(s.session()))
                .unwrap_or_else(|| "当前没有活动会话".to_string());
            show_status(app, info);
        }
        CommandResult::SessionPruneImages { keep, dry_run } => {
            // slash 命令在流式判断之前分发，这里必须自己拒绝：
            // 清理会重置上下文，与正在运行的 agent 事件流冲突。
            if app.is_streaming {
                show_status(
                    app,
                    "当前回合仍在运行；请先停止（Esc 或 /stop）再清理图片。".to_string(),
                );
            } else {
                let result = match app.session.as_mut() {
                    None => Err(anyhow::anyhow!("当前没有活动会话")),
                    Some(session) => crate::builtin::session_cmd::prune(session, keep, dry_run),
                };
                match result {
                    Ok(report) => {
                        // 清理后当前 agent 与聊天区仍持有旧图片，必须重建。
                        if !dry_run && report.removed > 0 {
                            app.agent = None;
                            app.rebuild_from_session_context();
                        }
                        show_status(
                            app,
                            crate::builtin::session_cmd::format_prune_report(&report),
                        );
                    }
                    Err(e) => show_status(app, format!("清理失败：{e}")),
                }
            }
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
                .unwrap_or_else(|| "当前没有活动会话".to_string());
            show_status(app, info);
        }
        CommandResult::SessionNamed { name } => {
            // Persist name in session
            if let Some(ref mut s) = app.session {
                s.session_mut().append_session_info(&name);
                // 名称写在 meta 行：不立即落盘的话，用户改名后直接退出会丢失。
                s.ensure_flushed();
            }

            // Check if name was normalized (pi-compatible normalization warning)
            let stored_name = app
                .session
                .as_ref()
                .and_then(|s| s.session().session_name().map(|n| n.to_string()));
            if let Some(ref stored) = stored_name
                && stored != &name
            {
                show_status(app, format!("会话名已从 {:?} 规范化为 {:?}", name, stored));
            }

            show_status(
                app,
                format!("会话名已设置：{}", stored_name.as_deref().unwrap_or(&name)),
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
                let agent_session = app.session.as_ref().ok_or("当前没有活动会话")?;
                let session = agent_session.session();
                let system_prompt = Some(app.system_prompt.as_str());
                let theme = crate::agent::ui::theme::current_theme();
                let theme_name = Some(theme.name.as_str());

                let output_path = if path.as_ref().is_some_and(|p| p.ends_with(".jsonl")) {
                    export::export_to_jsonl(session, &app.cwd, path.as_deref())
                        .map_err(|e| format!("导出失败：{}", e))?
                } else {
                    export::export_to_html(
                        session,
                        system_prompt,
                        &app.cwd,
                        path.as_deref(),
                        theme_name,
                    )
                    .map_err(|e| format!("导出失败：{}", e))?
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
            let msg = "分享会话功能尚未实现。".to_string();
            show_status(app, msg.clone());
        }
        CommandResult::CopyLastMessage => {
            // Get last assistant message text from the current branch (pi-compatible)
            let text = app.session.as_ref().and_then(|s| {
                let entries = s.session().get_branch(None);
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
            let msg = "更新日志功能尚未实现。".to_string();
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
                            &cwd,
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
                                            Some(target_dir.as_path()),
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
                                        let msg =
                                            format!("已创建分支，但找不到新会话文件：{}", new_id);
                                        show_status(app, msg);
                                    }
                                }
                            }
                            Err(e) => {
                                let msg = format!("创建分支失败：{}", e);
                                show_status(app, msg.clone());
                            }
                        }
                    }
                    _ => {
                        let msg = "当前没有可创建分支的会话".to_string();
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
                    let msg = "还没有可克隆的内容".to_string();
                    show_status(app, msg);
                    return;
                }
            };

            match (source_path, session_dir) {
                (Some(source), Some(ref target_dir)) => {
                    match crate::agent::session::fork_session(
                        source,
                        target_dir,
                        &cwd,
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
                                    let new_session = crate::agent::AgentSession::open(
                                        path,
                                        Some(target_dir.as_path()),
                                        Some(&cwd),
                                    );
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
                                    let msg = format!("已创建克隆，但找不到新会话文件：{}", new_id);
                                    show_status(app, msg);
                                }
                            }
                        }
                        Err(e) => {
                            let msg = format!("克隆失败：{}", e);
                            show_status(app, msg.clone());
                        }
                    }
                }
                _ => {
                    let msg = "当前没有可克隆的会话".to_string();
                    show_status(app, msg.clone());
                }
            }
        }
        CommandResult::SessionTree => {
            // Needs TUI overlay — defer
            app.pending_command_result = Some(result);
        }
        CommandResult::TrustDecision { decision } => {
            let msg = format!("已保存信任决策：{}", decision);
            show_status(app, msg.clone());
        }
        CommandResult::CompactSession(custom_instructions) => {
            app.pending_compact = Some(custom_instructions);
        }
        CommandResult::Stop => {
            super::goal::pause_goal(app, "用户请求停止");
            app.stop_requested
                .store(true, std::sync::atomic::Ordering::Relaxed);
            app.status_text = Some("已请求停止——正在完成当前回合…".into());
        }
        CommandResult::FollowUp { text } => {
            if text.is_empty() {
                app.status_text = Some("用法：/follow-up <消息>".into());
                return;
            }
            if super::agent::reject_user_prompt(app, &text, &follow_up_editor_text(&text)) {
                return;
            }
            super::goal::pause_goal(app, "检测到用户输入");

            if app.is_streaming {
                if let Some(ref agent) = app.agent {
                    agent.follow_up(super::user_agent_message(&text));
                }
                app.status_text = Some("消息已入队——将在助手回复后再发送".into());
                return;
            }

            app.pending_submit = Some(text);
        }
        goal_result @ (CommandResult::GoalStart { .. }
        | CommandResult::GoalStatus
        | CommandResult::GoalContinue
        | CommandResult::GoalStop) => {
            super::goal::handle_goal_command(app, goal_result);
        }
    }
}

/// `/follow-up` 被扩展拒绝时恢复到编辑器的完整命令行，保留原命令语义。
fn follow_up_editor_text(text: &str) -> String {
    format!("/follow-up {text}")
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

#[cfg(test)]
mod tests {
    use super::*;

    /// P3-39：拒绝 `/follow-up` 后编辑器恢复完整命令行，而不是裸消息。
    #[test]
    fn follow_up_rejection_restores_full_command() {
        assert_eq!(follow_up_editor_text("继续修复"), "/follow-up 继续修复");
    }
}
