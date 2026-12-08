//! Agent event handler — processes yoagent `AgentEvent`s for UI updates and persistence.
//!
//! Extracted from `app.rs` to reduce file size. The single `handle_agent_event` function
//! is the primary dispatcher for all agent lifecycle events.

use std::cell::RefCell;
use std::rc::Rc;

use crate::tui::Component;
use crate::tui::components::Spacer;

use super::App;

/// Process a single agent event: persist to session and update the UI.
pub fn handle_agent_event(app: &mut App, event: yoagent::types::AgentEvent) {
    // ── Persistence: delegate to the shared handler (single source of truth) ──
    // Handle with &event before the display match consumes it.
    {
        let ev = &event;
        if let E::MessageEnd { message } = ev {
            let recovery = crate::agent::recovery::is_recovery_message(message);
            if crate::agent::types::message_is_user(message) && !recovery {
                // L-9：确认 TUI steer 已由 yoagent 消费并持久化。
                app.pending_steers
                    .confirm(&crate::agent::types::message_text(message));
            }
            if crate::agent::types::message_is_user(message)
                && !recovery
                && let Some(ref mut s) = app.session
            {
                s.reset_overflow_recovery();
            }
            if !recovery
                && crate::agent::types::message_error(message).is_none()
                && !crate::agent::types::message_is_system_stop(message)
                && let Some(ref mut s) = app.session
            {
                s.on_agent_event(ev);
            }
        }
        if let E::ToolExecutionEnd { tool_call_id, .. } = ev
            && tool_call_id != "__bang__"
            && let Some(ref mut s) = app.session
        {
            s.on_agent_event(ev);
        }
        if let E::AgentEnd { .. } = ev
            && let Some(ref mut s) = app.session
        {
            s.on_agent_event(ev);
        }
    }

    // ── Display logic (consumes owned event) ──
    use yoagent::types::AgentEvent as E;
    match event {
        E::AgentStart => {
            app.is_streaming = true;
            app.working.start();
            app.refresh_git_branch();
        }
        E::TurnStart => {
            crate::extension::run_turn_hooks(&crate::extension::TurnContext {
                phase: "start".to_string(),
                ..Default::default()
            });
        }
        E::MessageStart { message } => {
            // Add user messages to chat when the agent loop processes them.
            // Covers both the initial prompt (non-streaming) and
            // steered/follow-up messages queued during streaming.
            if crate::agent::types::message_is_user(&message)
                && !crate::agent::recovery::is_recovery_message(&message)
            {
                let text = crate::agent::types::message_text(&message);
                let images = crate::agent::types::message_image_count(&message);
                if !text.is_empty() || images > 0 {
                    let display = if images == 0 {
                        text
                    } else if text.is_empty() {
                        format!("[图片 x {images}]")
                    } else {
                        format!("{text}\n[图片 x {images}]")
                    };
                    // pi: add Spacer(1) before user messages when chat isn't empty
                    let mut chat = app.chat_container.borrow_mut();
                    if !chat.children().is_empty() {
                        chat.add_child(std::boxed::Box::new(Spacer::new(1)));
                    }
                    chat.add_child(std::boxed::Box::new(
                        crate::agent::ui::components::UserMessageComponent::new(&display),
                    ));
                }
            }
        }
        E::MessageUpdate { delta, .. } => {
            use yoagent::types::StreamDelta;
            match delta {
                StreamDelta::Text { delta } => {
                    app.footer.borrow_mut().note_generated(&delta);
                    if let Some(weak) = app.streaming_component.as_ref().and_then(|w| w.upgrade()) {
                        weak.borrow_mut().append_text(&delta);
                    } else {
                        use crate::tui::components::rc_ref_cell_component::RcRefCellComponent;
                        let comp = Rc::new(RefCell::new(
                            crate::agent::ui::components::AssistantMessageComponent::new(&delta),
                        ));
                        if app.hide_thinking {
                            comp.borrow_mut().set_hide_thinking(true);
                        }
                        app.streaming_component = Some(Rc::downgrade(&comp));
                        app.chat_container
                            .borrow_mut()
                            .add_child(std::boxed::Box::new(RcRefCellComponent(comp)));
                    }
                }
                StreamDelta::Thinking { delta } => {
                    app.footer.borrow_mut().note_generated(&delta);
                    if let Some(weak) = app.streaming_component.as_ref().and_then(|w| w.upgrade()) {
                        weak.borrow_mut()
                            .add_thinking(&delta, app.thinking_level.clone());
                    } else {
                        use crate::tui::components::rc_ref_cell_component::RcRefCellComponent;
                        let mut comp =
                            crate::agent::ui::components::AssistantMessageComponent::new("");
                        comp.add_thinking(&delta, app.thinking_level.clone());
                        if app.hide_thinking {
                            comp.set_hide_thinking(true);
                        }
                        let comp = Rc::new(RefCell::new(comp));
                        app.streaming_component = Some(Rc::downgrade(&comp));
                        app.chat_container
                            .borrow_mut()
                            .add_child(std::boxed::Box::new(RcRefCellComponent(comp)));
                    }
                }
                StreamDelta::ToolCallDelta { .. } => {}
            }
        }
        E::ToolExecutionStart {
            tool_call_id,
            tool_name,
            args,
        } => {
            app.pending_tool_executions += 1;
            app.streaming_component = None;
            let cwd = app.project_cwd();
            if let Some(warning) =
                app.coding_state
                    .observe_tool_start(&cwd, &tool_name, &args, &tool_call_id)
            {
                super::show_status(app, warning);
            }
            let name = tool_name;
            let renderer = super::find_tool_renderer(&app.extensions, &name);
            let started_at = std::time::Instant::now();
            let (invalidate_tx, invalidate_rx) =
                crate::agent::ui::components::ToolExecComponent::make_invalidation_channel();
            app.invalidate_rxs.push(invalidate_rx);
            let comp: Rc<RefCell<_>> = {
                let mut tool = crate::agent::ui::components::ToolExecComponent::new(
                    &name,
                    renderer,
                    args.clone(),
                    app.cwd.to_string_lossy().to_string(),
                    tool_call_id.clone(),
                );
                tool.set_started_at(std::time::Instant::now());
                tool.set_invalidate_tx(invalidate_tx);
                Rc::new(RefCell::new(tool))
            };
            comp.borrow_mut().set_expanded(app.tools_expanded);
            app.pending_tools
                .insert(tool_call_id.clone(), Rc::downgrade(&comp));
            app.tool_call_start_times
                .insert(tool_call_id.clone(), started_at);
            super::chat_add(
                app,
                std::boxed::Box::new(crate::agent::ui::components::RcToolExec(comp)),
            );
        }
        E::ToolExecutionUpdate {
            tool_call_id,
            partial_result,
            ..
        } => {
            // Forward partial results to the pending tool component (live streaming).
            let partial_text = super::extract_text_content(&partial_result.content);
            if !partial_text.is_empty()
                && let Some(weak) = app.pending_tools.get(&tool_call_id)
                && let Some(comp) = weak.upgrade()
            {
                comp.borrow_mut().append_output(&partial_text);
            }
        }
        E::ToolExecutionEnd {
            tool_call_id,
            tool_name: _,
            result,
            is_error,
        } => {
            app.pending_tool_executions = app.pending_tool_executions.saturating_sub(1);
            app.coding_state.observe_tool_end(&tool_call_id, is_error);
            let content = super::extract_text_content(&result.content);
            if let Some(weak) = app.pending_tools.get(&tool_call_id)
                && let Some(comp) = weak.upgrade()
            {
                comp.borrow_mut()
                    .set_result_with_details(&content, is_error, Some(result.details));
                app.tool_call_start_times.remove(&tool_call_id);
            }
        }
        E::ProgressMessage {
            text, tool_name, ..
        } => {
            // Bang (!) command progress feeds into pending_tools["__bang__"]
            if let Some(weak) = app.pending_tools.get("__bang__")
                && let Some(comp) = weak.upgrade()
            {
                comp.borrow_mut().append_output(&text);
            } else if tool_name.is_empty() {
                // General progress message (not tool-specific) — show as status
                app.status_text = Some(text.trim().to_string());
            }
        }
        E::TurnEnd { message, .. } => {
            let (last_text, stop_reason) = match message.as_llm() {
                Some(yoagent::types::Message::Assistant { stop_reason, .. }) => (
                    crate::agent::types::message_text(&message),
                    format!("{stop_reason:?}"),
                ),
                _ => (String::new(), String::new()),
            };
            crate::extension::run_turn_hooks(&crate::extension::TurnContext {
                phase: "end".to_string(),
                last_assistant_text: last_text,
                stop_reason,
            });
            // 兜底结算生成速度（正常路径在 MessageEnd 用真实 usage 结算）。
            app.footer.borrow_mut().finish_generation(None);
            app.streaming_component = None;
            // Refresh footer stats after each turn completes (sooner than
            // AgentEnd, but still bounded by turn frequency — not every frame).
            if let Some(ref s) = app.session {
                app.footer.borrow_mut().refresh_from_session(s.session());
            }
            // Surface provider errors carried by the turn's final message, together
            // with any hook warnings recorded during the turn (P3-54).
            let provider_error = crate::agent::types::message_error(&message).map(|err| {
                format!(
                    "供应商错误：{}",
                    crate::agent::types::humanize_provider_error(err)
                )
            });
            if let Some(status) = super::agent::combine_turn_status(
                provider_error,
                super::agent::pending_hook_warnings(),
            ) {
                super::show_status(app, status);
            }
            // Pi-compatible shouldStopAfterTurn: if stop was requested, save
            // the steer/follow-up queues so they're preserved for the next run
            // and the agent loop exits (queues are empty).
            if app
                .stop_requested
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                // 先把账本中未投递的 steer 转成下一回合预加载消息，
                // 再保存扩展/其它队列，避免重复。
                super::handlers::reconcile_pending_steers(app);
                if let Some(ref agent) = app.agent {
                    app.saved_queued_msgs
                        .append(&mut agent.take_steering_queue());
                    app.saved_queued_msgs
                        .append(&mut agent.take_follow_up_queue());
                }
                app.stop_requested
                    .store(false, std::sync::atomic::Ordering::Relaxed);
                // 用户主动停止的回合不应被 stop 闸门拉回去继续。
                app.suppress_stop_gate = true;
            }
        }
        E::AgentEnd { messages } => {
            app.streaming_component = None;
            app.is_streaming = false;
            app.working.stop();
            app.footer.borrow_mut().set_streaming(false);
            // Refresh footer cached stats from session at turn end (pull-based)
            if let Some(ref s) = app.session {
                app.footer.borrow_mut().refresh_from_session(s.session());
            }
            // Pi-compatible: schedule auto-compaction check after agent ends.
            app.pending_auto_compact = app.auto_compact;
            // L-9：回合真正结束时，仍未确认投递的 steer 排入下一回合。
            super::handlers::reconcile_pending_steers(app);
            let mut recovery_requested = false;
            let mut terminal_error = false;
            let mut overflow_detected = false;
            let stationarity_stopped = app.stationarity.should_stop();
            // Detect provider errors / context overflow before recovery; recovery
            // itself is classified from the last assistant message below.
            for msg in messages.iter().rev() {
                if let Some(yoagent::types::Message::Assistant {
                    stop_reason,
                    error_message,
                    ..
                }) = msg.as_llm()
                    && stop_reason != &yoagent::types::StopReason::ToolUse
                {
                    if crate::agent::AgentSession::is_context_overflow_error(msg) {
                        overflow_detected = true;
                        // 自动恢复受 `compaction.overflowRecovery` 与
                        // `compaction.overflowRetryLimit` 控制。
                        let (enabled, limit) = app
                            .session
                            .as_ref()
                            .map(|s| {
                                (
                                    s.compaction_settings().overflow_recovery,
                                    s.compaction_settings().overflow_retry_limit,
                                )
                            })
                            .unwrap_or((false, 0));
                        if !enabled || app.overflow_recoveries >= limit {
                            super::show_status(
                                app,
                                "上下文溢出：自动恢复已关闭或已达上限，请 /compact 或新开会话。"
                                    .to_string(),
                            );
                        } else {
                            app.overflow_recoveries += 1;
                            app.pending_overflow_compact = true;
                            super::show_status(app, "上下文溢出，正在压缩后重试…".to_string());
                        }
                        terminal_error = true;
                        break;
                    }
                    if let Some(err) = error_message {
                        super::show_status(
                            app,
                            format!(
                                "供应商错误：{}",
                                crate::agent::types::humanize_provider_error(err)
                            ),
                        );
                        terminal_error = true;
                        break;
                    }
                }
            }

            // 空答复/长度截断：先按预算追加合成恢复消息，再进入下一回合。
            // 恢复期间压制 stop gate，避免验证钩子把不可用答复当成“可继续”。
            if !terminal_error
                && let Some(kind) = crate::agent::recovery::detect_final_issue(&messages)
            {
                recovery_requested = true;
                if app.recovery.can_retry(kind) {
                    app.recovery.record(kind);
                    app.pending_submit = Some(kind.prompt().to_string());
                    app.recovery_submission = true;
                    super::show_status(app, kind.status().to_string());
                } else {
                    super::show_status(app, kind.exhausted().to_string());
                }
            }
            if stationarity_stopped {
                let reason = app
                    .stationarity
                    .stop_reason()
                    .unwrap_or_else(|| "检测到连续重复的工具调用，已停止本轮。".to_string());
                super::show_status(app, reason);
            }
            if !recovery_requested && !terminal_error && !stationarity_stopped {
                let verify_reminder =
                    crate::agent::loop_policy::LoopLimits::from_settings(&app.settings)
                        .verify_reminder;
                if let Some(notice) = app.coding_state.end_notice(verify_reminder) {
                    super::show_status(app, notice);
                }
            }

            // ── Stop 闸门 ──
            // 扩展可以在回合结束时要求继续（例如「先跑通测试」）。
            // 用户主动停止、供应商错误、空答复/截断/重复调用停止时不触发。
            let suppressed = std::mem::take(&mut app.suppress_stop_gate);
            let had_error = messages.iter().rev().any(|m| {
                m.as_llm().is_some_and(|llm| {
                    matches!(
                        llm,
                        yoagent::types::Message::Assistant {
                            error_message: Some(_),
                            ..
                        }
                    )
                })
            });
            if crate::agent::recovery::stop_gate_allowed(
                recovery_requested || stationarity_stopped,
                suppressed,
                had_error,
            ) {
                let mut last_text = String::new();
                let mut stop_reason = String::new();
                for msg in messages.iter().rev() {
                    if let Some(yoagent::types::Message::Assistant {
                        stop_reason: reason,
                        ..
                    }) = msg.as_llm()
                    {
                        last_text = crate::agent::types::message_text(msg);
                        stop_reason = format!("{reason:?}");
                        break;
                    }
                }
                let ctx = crate::extension::StopContext {
                    last_assistant_text: last_text,
                    stop_reason,
                    continuation_count: app.stop_gate_retries,
                };
                if let Some((hook, reason)) = crate::extension::run_stop_hooks(&ctx) {
                    const MAX_CONTINUATIONS: u32 = 8;
                    if app.stop_gate_retries < MAX_CONTINUATIONS {
                        app.stop_gate_retries += 1;
                        app.pending_stop_gate = Some(reason);
                        super::show_status(app, format!("停止闸门「{hook}」未放行，正在继续…"));
                    } else {
                        app.stop_gate_retries = 0;
                        super::show_status(
                            app,
                            format!(
                                "停止闸门「{hook}」连续 {MAX_CONTINUATIONS} 次未放行，允许本轮结束。"
                            ),
                        );
                    }
                }
            }

            // 记录本轮回合结果；主循环在确认没有 recovery/stop-gate/overflow
            // 续跑后交给 goal supervisor 决定验证或刹车。
            super::goal::record_turn_outcome(
                app,
                crate::agent::goal::TurnOutcome {
                    provider_error: terminal_error && !overflow_detected,
                    context_overflow: overflow_detected,
                    stationarity_stopped,
                    user_interrupted: app
                        .stop_requested
                        .load(std::sync::atomic::Ordering::Relaxed),
                    system_stopped: false,
                    edited_files: app.coding_state.edited_count(),
                    activity: app.coding_state.activity_count(),
                },
            );
        }
        E::MessageEnd { message } => {
            // 用真实 output token 结算本段生成速度（中断时由兜底估算）。
            if let Some(usage) = crate::agent::types::message_usage(&message) {
                app.footer
                    .borrow_mut()
                    .finish_generation(Some(usage.output));
            }
            // Special cases: persist as extension (excluded from LLM context).
            // Normal persistence handled by if-let above before the display match.
            if let Some(err) = crate::agent::types::message_error(&message) {
                super::show_status(app, err.to_string());
                let ext = crate::agent::types::extension_message("error", err, true);
                if let Some(ref mut s) = app.session {
                    s.persist_extension_message(&ext);
                }
            } else if crate::agent::types::message_is_system_stop(&message) {
                let text = crate::agent::types::message_text(&message);
                super::show_status(app, text.clone());
                if let Some(ref mut s) = app.session {
                    let ext = crate::agent::types::extension_message("system_stop", text, true);
                    s.persist_extension_message(&ext);
                }
            } else if crate::agent::types::message_is_extension(&message) {
                // Extension messages: display in chat (persisted by on_agent_event).
                if let Some(text) = crate::agent::types::message_extension_text(&message) {
                    super::show_status(app, text);
                }
            }
        }
        E::InputRejected { reason } => {
            let msg = format!("输入被拒绝：{}", reason);
            super::show_status(app, msg);
        }
    }
}
