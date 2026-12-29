//! Agent lifecycle — message submission, agent creation, compaction.
//!
//! Extracted from `mod.rs` to reduce file size.

use std::sync::atomic::Ordering;

use super::App;
use super::chat::handle_bang_command;
use super::chat::show_status;
use super::command_handlers::handle_slash_command;
use super::helpers::{expand_skill_command, parse_bang_command};

/// 溢出恢复时是否追加纯文本消息。
///
/// 仅当恢复消息确实在 `preloaded` 里时才跳过追加（避免重复发送）；
/// `preloaded` 被清空（如 Alt+P 收回队列）时必须回退到文本重发。
fn should_append_text_message(resend_complete_message: bool, had_preloaded: bool) -> bool {
    !(resend_complete_message && had_preloaded)
}

/// 运行 `UserPromptSubmit` 钩子；被拒绝时恢复编辑器内容并返回 true。
///
/// 脚本错误是 fail-open，但错误信息不能只靠 eprintln（raw-mode 重绘会覆盖）；
/// 这里把钩子告警队列一并通过状态栏持久呈现（P3-40）。
pub(super) fn reject_user_prompt(app: &mut App, prompt: &str, editor_text: &str) -> bool {
    let rejection = crate::extension::run_user_prompt_hooks(prompt);
    let rejected = rejection.is_some();
    let warnings = pending_hook_warnings();
    let mut status = Vec::new();
    if let Some((name, reason)) = rejection {
        let reason = reason.trim();
        let detail = if reason.is_empty() {
            "扩展未说明原因"
        } else {
            reason
        };
        status.push(format!("提示词被扩展「{name}」拒绝：{detail}"));
    }
    if let Some(warnings) = warnings {
        status.push(warnings);
    }
    if !status.is_empty() {
        show_status(app, status.join("；"));
    }
    if rejected {
        app.editor.borrow_mut().editor.set_text(editor_text);
    }
    rejected
}

/// 取走排队的钩子告警并拼成一条状态文本（P3-54）。
pub(super) fn pending_hook_warnings() -> Option<String> {
    let warnings = crate::extension::take_hook_warnings();
    (!warnings.is_empty()).then(|| warnings.join("；"))
}

/// 合并回合结束时的 provider 错误与钩子告警，避免后写的状态覆盖前者。
pub(super) fn combine_turn_status(
    provider_error: Option<String>,
    hook_warnings: Option<String>,
) -> Option<String> {
    match (provider_error, hook_warnings) {
        (Some(error), Some(warnings)) => Some(format!("{error}；{warnings}")),
        (error, warnings) => error.or(warnings),
    }
}

/// 回合来源分类。
///
/// 溢出重试只有在恢复消息仍留在 `preloaded` 里时才成立；用户用 Alt+P
/// 把消息收回编辑器后重新提交，`overflow_retry_submission` 可能残留，
/// 此时必须按普通回合处理并重置恢复计数。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TurnStartKind {
    StopGate,
    OverflowRetry,
    Goal,
    Fresh,
}

fn classify_turn_start(
    stop_gate_submission: bool,
    goal_submission: bool,
    overflow_retry_submission: bool,
    had_preloaded: bool,
) -> TurnStartKind {
    if stop_gate_submission {
        TurnStartKind::StopGate
    } else if goal_submission {
        TurnStartKind::Goal
    } else if overflow_retry_submission && had_preloaded {
        TurnStartKind::OverflowRetry
    } else {
        TurnStartKind::Fresh
    }
}

/// 可见 steering 只在用户发起的普通回合运行；宿主续跑（stop gate、goal、
/// 溢出重试、空答复恢复）不运行，避免扩展消息干扰自驱或恢复逻辑。
fn should_run_steer_hooks(turn_start: TurnStartKind, recovery_submission: bool) -> bool {
    turn_start == TurnStartKind::Fresh && !recovery_submission
}

/// Submit or queue a user message.
/// When streaming, sets pending_submit which is deferred until the current
/// turn finishes (the main loop skips start_agent_loop while is_streaming).
/// When idle, starts a new agent loop immediately.
pub fn submit_message(app: &mut App, message: String) {
    let trimmed = message.trim().to_string();

    // Don't submit empty messages (pi-style), unless images are attached:
    // an image-only turn is valid.
    if trimmed.is_empty() && app.pending_images.is_empty() {
        return;
    }

    // Step 1: Expand /skill:name [args] (pi-style: skill before template)
    let after_skill = if trimmed.starts_with("/skill:") {
        expand_skill_command(&trimmed, &app.skills)
    } else {
        trimmed.clone()
    };

    // Step 2: Expand prompt templates (/name) on the result (pi-compatible order)
    let expanded =
        crate::agent::prompt_templates::expand_prompt_template(&after_skill, &app.prompt_templates);

    // If anything expanded (skill or template), submit the expanded content
    if expanded != after_skill || after_skill != trimmed {
        if reject_user_prompt(app, &expanded, &message) {
            return;
        }
        // 技能/模板展开同样属于用户输入；必须暂停目标，否则该回合会被
        // supervisor 当成 goal 轮次自动验证并续跑（OCR PASS15 P2-48）。
        if app.goal.as_ref().is_some_and(|goal| goal.is_active()) {
            super::goal::pause_goal(app, "检测到用户输入");
        }
        // Handle streaming for expanded content (same logic as below)
        if app.is_streaming {
            // Attachments cannot ride a steer message; defer the whole turn.
            if !app.pending_images.is_empty() {
                app.pending_submit = Some(expanded);
                app.status_text = Some("图片将在当前轮结束后随消息发送".into());
                return;
            }
            let steer_msg = super::user_agent_message(&expanded);
            if let Some(ref agent) = app.agent {
                agent.steer(steer_msg);
                app.pending_steers.queue(expanded.clone());
                app.status_text = Some("技能/模板引导消息已发送".into());
            }
            return;
        }
        app.pending_submit = Some(expanded);
        return;
    }

    // Handle /commands (need TUI from app for overlays)
    if trimmed.starts_with('/') {
        handle_slash_command(app, &trimmed);
        return;
    }

    // Handle ! and !! bang commands
    if let Some((cmd, _exclude)) = parse_bang_command(&trimmed) {
        handle_bang_command(app, cmd);
        return;
    }

    if reject_user_prompt(app, &trimmed, &message) {
        return;
    }

    // 任何普通用户输入都会暂停活跃目标，避免目标在用户介入后继续自动续跑。
    if app.goal.as_ref().is_some_and(|goal| goal.is_active()) {
        super::goal::pause_goal(app, "检测到用户输入");
    }

    if app.is_streaming {
        // Attachments cannot ride a steer message; defer the whole turn.
        if !app.pending_images.is_empty() {
            app.pending_submit = Some(trimmed);
            app.status_text = Some("图片将在当前轮结束后随消息发送".into());
            return;
        }
        let steer_msg = super::user_agent_message(&trimmed);
        if let Some(ref agent) = app.agent {
            agent.steer(steer_msg);
            app.pending_steers.queue(trimmed.clone());
            app.status_text = Some("引导消息已发送——将在下一步处理".into());
        }
        // Reset overflow recovery for the steer'd message
        if let Some(ref mut s) = app.session {
            s.reset_overflow_recovery();
        }
        return; // Don't set pending_submit — agent loop handles this
    }

    // Pi-compatible: reset overflow recovery state at the start of each turn
    if let Some(ref mut s) = app.session {
        s.reset_overflow_recovery();
    }

    // Queue for async start in the main loop
    app.pending_submit = Some(trimmed);
}

/// Build a `yoagent::RetryConfig` from rab's user-facing settings.
fn retry_config_from_settings(settings: &crate::settings::Settings) -> yoagent::RetryConfig {
    let Some(r) = &settings.retry else {
        return yoagent::RetryConfig::default();
    };

    if r.enabled == Some(false) {
        return yoagent::RetryConfig::none();
    }

    let max_retries = r.max_retries.map(|v| v as usize).unwrap_or(3);
    let initial_delay_ms = r.base_delay_ms.unwrap_or(1000);
    let max_delay_ms = r
        .provider
        .as_ref()
        .and_then(|p| p.max_retry_delay_ms)
        .unwrap_or(30_000);

    yoagent::RetryConfig {
        max_retries,
        initial_delay_ms,
        max_delay_ms,
        ..yoagent::RetryConfig::default()
    }
}

/// Build a fresh Agent from the App's current configuration.
pub fn build_fresh_agent(
    app: &App,
    api_key: &str,
    messages: Vec<yoagent::types::AgentMessage>,
) -> yoagent::agent::Agent {
    use yoagent::provider::model::ApiProtocol;

    let preferred = if !app.current_provider.is_empty() {
        Some(app.current_provider.as_str())
    } else {
        Some(app.settings.provider())
    };

    let resolved = app.registry.resolve(&app.model, preferred).ok();
    let mc = resolved
        .as_ref()
        .map(|r| r.model_config.clone())
        .unwrap_or_else(|| crate::agent::base_model_config(&app.model));
    // 回退 key 必须按实际接收请求的 provider 判断；解析失败时上面的
    // base_model_config 固定是默认端点，跨 provider 回退也可能改变 mc。
    let api_key = super::helpers::scoped_fallback_api_key(
        resolved.as_ref().map(|r| r.api_key.as_str()).unwrap_or(""),
        &mc.provider,
        &app.api_key_provider,
        api_key,
    );

    let rab_compat = resolved
        .as_ref()
        .map(|r| r.rab_compat.clone())
        .unwrap_or_default();
    let thinking_map = resolved.as_ref().and_then(|r| r.thinking_map.clone());
    // 复用会话级快照：agent 重建不刷新记忆/时间，历史召回保持逐字节稳定。
    let memory_recall = app.memory_recall.clone();

    let tools: Vec<Box<dyn yoagent::types::AgentTool>> = app
        .extensions
        .iter()
        .filter(|ext| crate::extension::is_extension_enabled(ext.as_ref(), &app.settings))
        .flat_map(|ext| ext.tools())
        .map(|twm| Box::new(twm) as Box<dyn yoagent::types::AgentTool>)
        .collect();

    let agent = match mc.api {
        ApiProtocol::OpenAiCompletions => yoagent::agent::Agent::from_provider(
            crate::provider::openai_compat::RabOpenAiCompatProvider::new(rab_compat)
                .with_thinking_map(thinking_map)
                .with_effort_override(app.thinking_effort.clone())
                .with_memory_recall(memory_recall)
                .with_loop_context(Some(std::sync::Arc::new(
                    crate::extension::run_loop_context_hooks,
                ))),
            mc.clone(),
        ),
        ApiProtocol::OpenAiResponses => yoagent::agent::Agent::from_config(mc.clone()),
        ApiProtocol::GoogleGenerativeAi => yoagent::agent::Agent::from_config(mc.clone()),
        _ => yoagent::agent::Agent::from_config(mc.clone()),
    };

    let retry_config = retry_config_from_settings(&app.settings);
    let thinking_level = crate::agent::types::parse_thinking_level(app.thinking_level.as_deref());

    let context_window = mc.context_window;
    let execution_limits =
        crate::agent::loop_policy::LoopLimits::from_settings(&app.settings).execution_limits();
    let context_config = yoagent::context::ContextConfig::from_context_window(context_window);

    agent
        .with_api_key(&api_key)
        .with_system_prompt(&app.system_prompt)
        .with_thinking(thinking_level)
        .with_retry_config(retry_config)
        .with_messages(messages)
        .with_tools(tools)
        .with_context_config(context_config)
        .with_execution_limits(execution_limits)
        .with_tool_middleware(app.stationarity.clone())
        .on_before_turn({
            let stop_flag = app.stop_requested.clone();
            let stationarity = app.stationarity.clone();
            move |_, turn| {
                // 每个新用户回合（yoagent 的 turn_number 从 0 重新计数）重置守卫。
                if turn == 0 {
                    stationarity.reset();
                }
                !stationarity.should_stop() && !stop_flag.load(Ordering::Relaxed)
            }
        })
}

/// Start an agent turn asynchronously. Called from the main loop only when
/// the agent is idle (the main loop guards with `!app.is_streaming`).
/// Reuses the existing agent across turns (single-agent model) so that
/// steer/follow-up queues and in-flight tool state survive across turns.
/// If no agent exists yet (first turn), creates a fresh one.
/// `/undo` 报告里用来指认回合的短标签：用户消息的首行，截到 40 个字符。
fn turn_label(message: &str) -> String {
    let first_line = message.lines().next().unwrap_or("").trim();
    let mut label: String = first_line.chars().take(40).collect();
    if first_line.chars().count() > 40 {
        label.push('…');
    }
    if label.is_empty() {
        label.push_str("（无文本）");
    }
    label
}

/// Messages are always synced from the session (error-filtered source) at
/// the start of each turn to avoid leaking transient provider errors.
pub async fn start_agent_loop(
    app: &mut App,
    message: String,
    preloaded: Option<Vec<yoagent::types::AgentMessage>>,
) {
    if app.session.is_none() {
        return;
    }

    // 真实用户回合重置闸门与溢出恢复计数；闸门/溢出重试的续跑不重置
    // （否则会无限循环）。
    // 只有恢复消息确实在 preloaded 里时才能跳过追加文本；否则（例如用户在恢复前
    // Alt+P 把队列收回编辑器）必须回退到文本重发，避免丢消息。
    // 用非空判断而不是 is_some：`Some(vec![])` 同样没有可发送的内容。
    let had_preloaded = preloaded.as_ref().is_some_and(|msgs| !msgs.is_empty());
    let recovery_submission = app.recovery_submission;
    app.recovery_submission = false;
    let goal_submission = std::mem::take(&mut app.goal_submission);
    let turn_start = classify_turn_start(
        app.stop_gate_submission,
        goal_submission,
        app.overflow_retry_submission,
        had_preloaded,
    );
    let resend_complete_message = turn_start == TurnStartKind::OverflowRetry;
    match turn_start {
        TurnStartKind::StopGate => {
            app.stop_gate_submission = false;
            app.overflow_retry_submission = false;
        }
        TurnStartKind::Goal => {
            // goal 续跑是一轮新的用户回合：重置回合级恢复/重复调用/编码状态，
            // 但保留 goal 计数与预算。
            app.stop_gate_submission = false;
            app.overflow_retry_submission = false;
            app.stop_gate_retries = 0;
            app.overflow_recoveries = 0;
            app.recovery = crate::agent::recovery::RecoveryState::default();
            app.coding_state.reset();
            // goal 的每一轮都是独立的回滚点。
            crate::builtin::checkpoint::begin_turn(turn_label(&message));
        }
        TurnStartKind::OverflowRetry => {
            app.overflow_retry_submission = false;
        }
        TurnStartKind::Fresh => {
            // 新用户回合（包括收回后重提）：清掉可能残留的溢出标志并重置计数。
            app.overflow_retry_submission = false;
            app.stop_gate_retries = 0;
            app.overflow_recoveries = 0;
            // 合成恢复回合不是新的用户回合，不能清掉恢复预算。
            if !recovery_submission {
                app.recovery = crate::agent::recovery::RecoveryState::default();
                app.coding_state.reset();
                crate::builtin::checkpoint::begin_turn(turn_label(&message));
            }
        }
    }

    // 图片附件随本轮发送：先加载并校验能力，失败时不启动本轮。
    let images = if app.pending_images.is_empty() {
        Vec::new()
    } else {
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
        match app
            .pending_images
            .iter()
            .map(|path| crate::util::image::load_image_attachment(path))
            .collect::<anyhow::Result<Vec<_>>>()
        {
            Ok(loaded) => {
                let existing = app
                    .session
                    .as_ref()
                    .map(|s| s.context_image_count())
                    .unwrap_or(0);
                if let Err(msg) = crate::util::image::check_image_budget(existing, loaded.len()) {
                    show_status(app, msg);
                    return;
                }
                // 已加载进内存；剪贴板临时文件可以删除了。
                crate::util::clipboard_image::cleanup_temp_images(&app.pending_images);
                app.pending_images.clear();
                for image in &loaded {
                    for hint in &image.hints {
                        show_status(app, format!("{}：{}", image.path.display(), hint));
                    }
                }
                loaded
            }
            Err(err) => {
                show_status(app, format!("图片加载失败：{err}"));
                return;
            }
        }
    };

    // Reset stop flag — new turn starting
    app.stop_requested.store(false, Ordering::Relaxed);

    // Compose preloaded messages from all sources
    let mut all_preloaded: Vec<yoagent::types::AgentMessage> = Vec::new();
    // Saved queued messages from a previous stop-requested
    all_preloaded.append(&mut app.saved_queued_msgs);
    // Explicit preloaded (from steer/follow-up drain at idle)
    if let Some(msgs) = preloaded {
        all_preloaded.extend(msgs);
    }

    app.is_streaming = true;
    app.working.start();
    app.footer.borrow_mut().set_streaming(true);

    // Prune any orphaned user message that may remain from a cancelled turn.
    // This prevents sending consecutive user messages on strict providers.
    if let Some(ref mut s) = app.session {
        let session = s.session_mut();
        if session.prune_orphan_user_message() {
            s.ensure_flushed();
        }
    }

    // Build or reuse agent. On the first turn the session has no messages;
    // on subsequent turns the reused agent already has messages restored
    // by agent.finish() — no need to sync from session here.
    let msgs = app
        .session
        .as_ref()
        .map(|s| s.session().build_context().messages)
        .unwrap_or_default();
    let steer_message_count = msgs.len();

    // Record model/thinking changes in the session before borrowing agent
    let model = app.model.clone();
    app.record_model_change(&model);
    if let Some(ref mut session) = app.session {
        session.on_thinking_level_change(app.thinking_level.as_deref().unwrap_or("off"));
    }

    // Keep the provider's explicit effort in sync with the current thinking
    // level: levels like DeepSeek "max" are not expressible as a yoagent
    // ThinkingLevel, so the reused provider must read the fresh value.
    let current_thinking_map = app
        .registry
        .resolve(&app.model, Some(&app.current_provider))
        .ok()
        .and_then(|r| r.thinking_map);
    if let Ok(mut slot) = app.thinking_effort.lock() {
        *slot = crate::agent::types::effort_override_for(
            app.thinking_level.as_deref(),
            current_thinking_map.as_ref(),
        );
    }

    let agent: &mut yoagent::agent::Agent = match &mut app.agent {
        Some(existing) => {
            // Reuse existing agent — messages are already correct from
            // agent.finish(). Compaction sync is handled separately by
            // handle_auto_compact / handle_compact_command.
            // Thinking level may have changed (cycle/settings) since this
            // agent was built; the wire level comes from the agent, not app.
            existing.thinking_level =
                crate::agent::types::parse_thinking_level(app.thinking_level.as_deref());
            existing
        }
        None => {
            app.agent = Some(build_fresh_agent(app, &app.api_key, msgs));
            // SAFETY: we just set app.agent to Some(...)
            app.agent.as_mut().unwrap()
        }
    };

    // Apply steering/follow-up queue modes from settings (pi-compatible)
    if let Some(ref mode_str) = app.settings.steering_mode {
        let mode = match mode_str.as_str() {
            "all" => yoagent::agent::QueueMode::All,
            _ => yoagent::agent::QueueMode::OneAtATime,
        };
        agent.set_steering_mode(mode);
    }
    if let Some(ref mode_str) = app.settings.follow_up_mode {
        let mode = match mode_str.as_str() {
            "all" => yoagent::agent::QueueMode::All,
            _ => yoagent::agent::QueueMode::OneAtATime,
        };
        agent.set_follow_up_mode(mode);
    }

    // 可见 steering：用户回合开始的安全点运行扩展钩子，消息走普通 steer
    // 队列，因此会像用户输入一样展示并持久化；宿主续跑不运行。
    if should_run_steer_hooks(turn_start, recovery_submission) {
        for steer in crate::extension::run_steer_hooks(&message, steer_message_count) {
            agent.steer(super::user_agent_message(
                &crate::extension::host_steer_text(&steer.text),
            ));
        }
    }

    // Start the turn.
    // Always go through prompt_messages so text + image attachments ride the
    // same user message; the main message is appended to any preloaded ones.
    // 溢出恢复时 preloaded 已是完整消息（含图片），不再追加纯文本副本；
    // preloaded 缺失时仍追加，保证消息不丢。
    let user_msg = yoagent::types::AgentMessage::Llm(
        crate::agent::types::user_message_with_images(&message, &images),
    );
    if should_append_text_message(resend_complete_message, had_preloaded) {
        all_preloaded.push(user_msg);
    }
    let mut rx = agent.prompt_messages(all_preloaded).await;

    // Forward events from the agent's receiver to the UI channel.
    // This runs concurrently while the agent loop processes the turn.
    let tx = app.event_tx.clone();
    let handle = tokio::spawn(async move {
        while let Some(event) = rx.recv().await {
            if tx.send(event).is_err() {
                break;
            }
        }
    });
    app.forward_handle = Some(handle);
}

/// Handle keyboard input for the session picker.
pub fn handle_session_picker_input(app: &mut App, key: &crossterm::event::KeyEvent) {
    use crossterm::event::KeyCode;

    let Some(ref mut picker) = app.session_picker else {
        return;
    };

    // Handle rename mode input first
    if picker.is_rename_mode() {
        match key.code {
            KeyCode::Esc => {
                picker.cancel_rename();
            }
            KeyCode::Enter => {
                picker.handle_rename_char('\n');
                // Process pending rename — open the target session, write name, drop
                if let Some((path, name)) = picker.take_pending_rename() {
                    let mut session = crate::agent::session::Session::open(&path, Some(&app.cwd));
                    session.append_session_info(&name);
                    // `flush(None)` 写回打开时的文件路径；不 flush 的话这个临时
                    // Session 实例随作用域销毁，重命名永远不落盘。
                    match session.flush(None) {
                        Ok(()) => {
                            app.status_text = Some(format!("会话已重命名为：{name}"));
                        }
                        Err(err) => {
                            app.status_text = Some(format!("重命名写入失败：{err}"));
                        }
                    }
                }
            }
            KeyCode::Char(c) => {
                picker.handle_rename_char(c);
            }
            KeyCode::Backspace => {
                picker.handle_rename_char('\x7f');
            }
            _ => {}
        }
        return;
    }

    match key.code {
        KeyCode::Esc => {
            app.session_picker = None;
            app.status_text = None;
        }
        KeyCode::Enter => {
            if let Some(path) = picker.selected_path() {
                let path = path.clone();
                app.session_picker = None;
                app.status_text = None;
                // Delegate to the shared SessionSwitched handler
                app.pending_command_result =
                    Some(crate::extension::CommandResult::SessionSwitched { path });
            }
        }
        KeyCode::Up => {
            picker.select_prev();
        }
        KeyCode::Down => {
            picker.select_next();
        }
        KeyCode::Char('/') => {
            picker.set_filter("");
        }
        KeyCode::Char(c) if c == 'r' || c == 'R' => {
            // Start rename mode for selected session
            picker.start_rename();
        }
        KeyCode::Char(c) => {
            let mut filter = picker.filter().to_string();
            filter.push(c);
            picker.set_filter(&filter);
        }
        KeyCode::Backspace => {
            let mut filter = picker.filter().to_string();
            filter.pop();
            picker.set_filter(&filter);
        }
        _ => {}
    }
}

/// Handle manual compaction asynchronously.
/// Called from the main loop when pending_compact is set.
pub async fn handle_compact_command(app: &mut App, custom_instructions: Option<String>) {
    if app.session.is_none() {
        show_status(app, "当前没有可压缩的活动会话".to_string());
        return;
    }

    // Pi-compatible: disconnect from agent and abort streaming before compact.
    // This ensures compact runs in a consistent state (pi's compact() calls
    // _disconnectFromAgent() + abort() as its first internal steps).
    if app.is_streaming {
        super::handlers::interrupt_streaming(app);
    }

    let agent_session = app.session.as_mut().unwrap();

    app.working.start();

    match agent_session
        .run_manual_compact(custom_instructions.as_deref())
        .await
    {
        Ok(summary) => {
            app.working.stop();
            app.status_text = None;
            if summary.is_empty() {
                // Nothing was compacted — check why (matching pi)
                let reason = "没有可压缩的内容（会话太小）";
                show_status(app, reason.to_string());
            } else {
                app.rebuild_from_session_context();
                show_status(app, "压缩已完成".to_string());
            }
        }
        Err(e) => {
            app.working.stop();
            app.status_text = None;
            show_status(app, format!("压缩失败：{}", e));
        }
    }
}

/// 上下文溢出恢复：LLM 压缩后重发本轮的用戶输入。
///
/// 只在 `check_overflow_compact` 成功且能定位到本轮 user 消息时重发；
/// `compaction.overflowRecovery` / `overflowRetryLimit` 决定是否自动恢复以及次数。
pub async fn handle_overflow_recovery(app: &mut App) {
    if app.session.is_none() {
        return;
    }

    // 压缩会重写历史，先把本轮用户消息（含图片）取出来。
    let last_user = app.session.as_ref().and_then(|s| {
        s.session()
            .build_context()
            .messages
            .iter()
            .rev()
            .find(|msg| {
                matches!(
                    msg,
                    yoagent::types::AgentMessage::Llm(yoagent::types::Message::User { .. })
                )
            })
            .cloned()
    });

    // 溢出恢复会重写历史，随后的阈值压缩没有必要再跑一次。
    app.pending_auto_compact = false;

    let agent_session = app.session.as_mut().unwrap();

    // 失败的本轮 user 已写入会话（user + 错误 assistant + 成本元数据）。
    // 必须在压缩追加 head 之前移除，否则压缩后的上下文仍包含它，重发后
    // 会话与聊天区会出现两条相同请求。
    if agent_session.session_mut().prune_orphan_user_message() {
        agent_session.ensure_flushed();
    }

    match agent_session.check_overflow_compact(true).await {
        Ok(true) => {
            app.rebuild_from_session_context();
            if let Some(user_msg) = last_user {
                show_status(app, "上下文已压缩，正在重试…".to_string());
                // `pending_submit` 只用于触发下一回合；实际发送的是携带图片的
                // 完整消息（start_agent_loop 会根据 overflow_retry_submission
                // 跳过追加纯文本消息）。
                app.pending_submit = Some(crate::agent::types::message_text(&user_msg));
                app.pending_preloaded_msgs = Some(vec![user_msg]);
                app.overflow_retry_submission = true;
            } else {
                show_status(app, "上下文已压缩，请重新发送上一条消息。".to_string());
            }
        }
        Ok(false) => show_status(
            app,
            "上下文溢出，且没有可压缩的历史；请 /compact 或新开会话。".to_string(),
        ),
        Err(e) => show_status(app, format!("溢出恢复失败：{e}")),
    }
}

/// Pi-compatible: auto-compaction check after agent ends.
/// Calls `check_auto_compact()` on the session. If compaction was performed,
/// rebuilds the chat from the updated session context and updates agent state.
pub async fn handle_auto_compact(app: &mut App) {
    if app.session.is_none() {
        return;
    }

    let agent_session = app.session.as_mut().unwrap();

    match agent_session.check_auto_compact().await {
        Ok(true) => {
            app.rebuild_from_session_context();
            // Refresh footer stats (token counts may have changed)
            if let Some(ref s) = app.session {
                app.footer.borrow_mut().refresh_from_session(s.session());
            }
            app.status_text = Some("自动压缩已完成".to_string());
        }
        Ok(false) => {
            // No compaction needed — nothing to do
        }
        Err(e) => {
            eprintln!("Warning: Auto-compaction failed: {}", e);
            app.status_text = Some(format!("自动压缩已跳过：{}", e));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        TurnStartKind, classify_turn_start, combine_turn_status, should_append_text_message,
        should_run_steer_hooks,
    };

    /// L-7：可见 steering 只跟用户回合走，不进入宿主续跑。
    #[test]
    fn steer_hooks_run_only_for_user_originated_turns() {
        assert!(should_run_steer_hooks(TurnStartKind::Fresh, false));
        assert!(!should_run_steer_hooks(TurnStartKind::Fresh, true));
        assert!(!should_run_steer_hooks(TurnStartKind::Goal, false));
        assert!(!should_run_steer_hooks(TurnStartKind::StopGate, false));
        assert!(!should_run_steer_hooks(TurnStartKind::OverflowRetry, false));
    }

    /// P3-33：Alt+P 收回溢出重试消息后重新提交，必须按普通回合处理，
    /// 从而重置 `overflow_recoveries`，而不是继续消耗恢复额度。
    #[test]
    fn dequeued_overflow_retry_becomes_a_fresh_turn() {
        assert_eq!(
            classify_turn_start(false, false, true, false),
            TurnStartKind::Fresh
        );
        assert_eq!(
            classify_turn_start(false, false, true, true),
            TurnStartKind::OverflowRetry
        );
        // stop 闸门优先，且不受 preloaded 影响。
        assert_eq!(
            classify_turn_start(true, false, true, false),
            TurnStartKind::StopGate
        );
        // goal 续跑优先于残留的溢出重试标志，并重置回合级状态。
        assert_eq!(
            classify_turn_start(false, true, true, true),
            TurnStartKind::Goal
        );
    }

    /// P3-54：回合结束状态合并 provider 错误与钩子告警，后写者不覆盖前者。
    #[test]
    fn turn_status_merges_provider_error_and_hook_warnings() {
        assert_eq!(
            combine_turn_status(Some("供应商错误：boom".to_string()), None).as_deref(),
            Some("供应商错误：boom")
        );
        assert_eq!(
            combine_turn_status(None, Some("扩展钩子 panic".to_string())).as_deref(),
            Some("扩展钩子 panic")
        );
        assert_eq!(
            combine_turn_status(
                Some("供应商错误：boom".to_string()),
                Some("扩展钩子 panic".to_string())
            )
            .as_deref(),
            Some("供应商错误：boom；扩展钩子 panic")
        );
        assert_eq!(combine_turn_status(None, None), None);
    }

    #[test]
    fn overflow_retry_skips_text_only_when_preloaded_exists() {
        // 恢复消息在 preloaded 里：不再追加纯文本副本。
        assert!(!should_append_text_message(true, true));
        // preloaded 被清空（如 Alt+P）：必须回退到文本重发，不能丢消息。
        assert!(should_append_text_message(true, false));
        // 普通回合：始终追加。
        assert!(should_append_text_message(false, true));
        assert!(should_append_text_message(false, false));
    }
}
