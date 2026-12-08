//! Print (non-interactive) mode for rab.
//!
//! Runs a single prompt and prints the response to stdout, with tool
//! execution progress reported on stderr.
//!
//! Matches pi's `packages/coding-agent/src/modes/print-mode.ts`.

use std::collections::HashMap;
use std::io::Write;
use std::time::Instant;

use crate::agent::goal::{GoalAction, GoalReport, GoalSpec, GoalSupervisor, TurnOutcome};
use crate::agent::goal_runner::run_verification;
use crate::provider::compat::RabOpenAiCompat;
use yoagent::types::{AgentMessage, AgentTool, Message, Usage};

/// Collected results for `--json` output.
///
/// Text streaming is suppressed on stdout in this mode so the single JSON
/// object stays parseable; thinking and tool progress still go to stderr.
#[derive(Default)]
struct JsonReport {
    text: String,
    thinking: String,
    tools: Vec<ToolRecord>,
    usage: Usage,
    model: String,
    provider: String,
    stop_reason: Option<serde_json::Value>,
    error: Option<String>,
    rejected: Vec<String>,
    goal: Option<GoalReport>,
}

/// 自动压缩收尾结果（仅用于决定 print 模式提示文案）。
enum AutoCompactOutcome {
    Done,
    Skipped,
    Failed(String),
}

/// 合并自动压缩结果：无论成功还是失败，都先把已落账的摘要 usage 并入
/// `--json`。分段摘要第二段失败时第一段已经计费，不能只留在会话记录里
/// （P3-42）。
fn apply_auto_compact_result(
    report: &mut JsonReport,
    outcome: Result<bool, String>,
    pending_summary_usage: Option<Usage>,
) -> AutoCompactOutcome {
    report.absorb_summary_usage(pending_summary_usage);
    match outcome {
        Ok(true) => AutoCompactOutcome::Done,
        Ok(false) => AutoCompactOutcome::Skipped,
        Err(error) => AutoCompactOutcome::Failed(error),
    }
}

/// One tool invocation, as reported in the JSON result.
struct ToolRecord {
    id: String,
    name: String,
    ok: Option<bool>,
    error: Option<String>,
    duration_ms: Option<u64>,
}

impl JsonReport {
    fn add_usage(&mut self, usage: &Usage) {
        self.usage.input += usage.input;
        self.usage.output += usage.output;
        self.usage.cache_read += usage.cache_read;
        self.usage.cache_write += usage.cache_write;
        self.usage.total_tokens += usage.total_tokens;
    }

    /// 摘要请求没有 assistant 消息，其 usage 由会话单独记账；无论压缩
    /// 成功还是失败，只要该段已向 provider 计费就必须并入 `--json`。
    fn absorb_summary_usage(&mut self, usage: Option<Usage>) {
        if let Some(usage) = usage {
            self.add_usage(&usage);
        }
    }

    fn to_json(&self, duration_ms: u64) -> serde_json::Value {
        let mut value = serde_json::json!({
            "ok": self.error.is_none(),
            "model": self.model,
            "provider": self.provider,
            "text": self.text,
            "thinking": self.thinking,
            "usage": {
                "input": self.usage.input,
                "output": self.usage.output,
                "cacheRead": self.usage.cache_read,
                "cacheWrite": self.usage.cache_write,
                "totalTokens": self.usage.total_tokens,
            },
            "tools": self
                .tools
                .iter()
                .map(|t| serde_json::json!({
                    "id": t.id,
                    "name": t.name,
                    "ok": t.ok,
                    "durationMs": t.duration_ms,
                    "error": t.error,
                }))
                .collect::<Vec<_>>(),
            "stopReason": self.stop_reason,
            "durationMs": duration_ms,
            "error": self.error,
            "rejected": self.rejected,
        });
        // 非 goal 模式的 JSON 形状保持不变；只有启用 goal 时才附加字段。
        if let Some(goal) = &self.goal {
            value["goal"] = serde_json::to_value(goal).unwrap_or(serde_json::Value::Null);
        }
        value
    }
}

/// Emit a minimal JSON result for local (non-LLM) print commands such as
/// `/cache-stats` and `/session`, preserving the `--json` stdout contract of
/// exactly one object in the standard shape.
pub fn emit_local_json_result(model: &str, provider: &str, text: &str) -> anyhow::Result<()> {
    let report = JsonReport {
        text: text.to_string(),
        model: model.to_string(),
        provider: provider.to_string(),
        ..JsonReport::default()
    };
    println!("{}", serde_json::to_string(&report.to_json(0))?);
    Ok(())
}

/// 本地命令失败时仍输出一个符合 `--json` 契约的对象（`error` 非空）。
pub fn emit_local_json_error(model: &str, provider: &str, error: &str) -> anyhow::Result<()> {
    let report = JsonReport {
        model: model.to_string(),
        provider: provider.to_string(),
        error: Some(error.to_string()),
        ..JsonReport::default()
    };
    println!("{}", serde_json::to_string(&report.to_json(0))?);
    Ok(())
}

/// 指令发给持有 Agent 的驱动器任务。
///
/// `ReplaceMessages` 用于溢出压缩后把会话里压缩过的上下文同步给正在运行的
/// Agent；只发 `Prompt` 会让 Agent 继续使用压缩前的内存历史而再次溢出。
enum DriverCommand {
    Prompt(Vec<AgentMessage>),
    ReplaceMessages(Vec<AgentMessage>),
}

/// Run a single-turn agent session in print mode.
///
/// Dispatches to the appropriate yoagent provider based on the model's
/// API protocol, streams text to stdout and thinking/progress to stderr.
/// With `json_output`, stdout instead carries one JSON result object at the
/// end (thinking/tool progress remain on stderr).
#[allow(clippy::too_many_arguments)]
pub async fn run_print_mode(
    message: String,
    api_key: String,
    mc: yoagent::provider::model::ModelConfig,
    rab_compat: RabOpenAiCompat,
    thinking_map: Option<std::collections::HashMap<String, serde_json::Value>>,
    system_prompt: String,
    agent_tools: Vec<Box<dyn AgentTool>>,
    messages: Vec<yoagent::types::AgentMessage>,
    agent_session: &mut crate::agent::AgentSession,
    thinking_level: Option<&str>,
    json_output: bool,
    memory_recall: Option<crate::provider::openai_compat::MemoryRecall>,
    images: Vec<crate::util::image::ImageAttachment>,
    goal: Option<GoalSpec>,
) -> anyhow::Result<()> {
    use yoagent::provider::model::ApiProtocol;

    let initial_message_count = messages.len();

    // Levels yoagent's enum cannot express (DeepSeek "max") travel as an
    // explicit effort override on the shared cell.
    let effort_override =
        crate::agent::types::effort_override_for(thinking_level, thinking_map.as_ref());

    let agent = match mc.api {
        ApiProtocol::OpenAiCompletions => yoagent::agent::Agent::from_provider(
            crate::provider::openai_compat::RabOpenAiCompatProvider::new(rab_compat)
                .with_thinking_map(thinking_map)
                .with_effort_override(std::sync::Arc::new(std::sync::Mutex::new(effort_override)))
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
    let stationarity = crate::agent::loop_policy::StationarityGuard::new();
    let stationarity_for_turn = stationarity.clone();
    let mut agent = agent
        .with_api_key(&api_key)
        .with_system_prompt(&system_prompt)
        .with_thinking(crate::agent::types::parse_thinking_level(thinking_level))
        .with_messages(messages)
        .with_tools(agent_tools)
        .with_context_config(yoagent::context::ContextConfig::from_context_window(
            mc.context_window,
        ))
        .with_execution_limits(agent_session.loop_limits().execution_limits())
        .with_tool_middleware(stationarity.clone())
        .on_before_turn(move |_, turn| {
            if turn == 0 {
                stationarity_for_turn.reset();
            }
            !stationarity_for_turn.should_stop()
        });

    let (yo_tx, mut yo_rx) = tokio::sync::mpsc::unbounded_channel();
    // 有界 goal：print 模式没有交互 checkpoint，强制连续执行到完成/刹车。
    let mut goal = goal.map(|mut spec| {
        spec.checkpoint_every = 0;
        GoalSupervisor::new(spec, agent_session.session().total_cost())
    });
    let message = match &goal {
        Some(supervisor) => supervisor.initial_prompt(),
        None => message,
    };
    // L-7：只在用户发起的首轮运行可见 steering；goal 轮次不注入，避免扩展
    // 消息干扰验证与续跑。消息随首轮 prompt 一起写入历史，并显式写 stderr
    // 让非 JSON 输出也能看到（TUI 则由 MessageStart 正常展示）。
    let steer_messages = if goal.is_none() {
        crate::extension::run_steer_hooks(&message, initial_message_count)
    } else {
        Vec::new()
    };
    for steer in &steer_messages {
        eprintln!("↪ 扩展引导：{}", steer.text);
    }
    // One user message carrying text and any attached images; the same message
    // is persisted so later turns and resumed sessions can see the images.
    let user_message = crate::agent::types::user_message_with_images(&message, &images);
    let mut initial_prompts = vec![AgentMessage::Llm(user_message.clone())];
    for steer in &steer_messages {
        let text = crate::extension::host_steer_text(&steer.text);
        initial_prompts.push(AgentMessage::Llm(
            crate::agent::types::user_message_with_images(&text, &[]),
        ));
    }
    // 本轮实际发送的完整 prompt 批次；溢出重试必须连同 steering 一起
    // 修剪/重发，否则尾部的 steer user 消息会被 prune 逐个删除，而主
    // user 消息被重发一次，造成会话里同一请求出现两份。
    let mut current_prompts = initial_prompts.clone();

    // 驱动器持有 Agent：每次从 req_rx 取一条命令执行，这样 stop 闸门可以在同一
    // 进程内继续对话；压缩后也能把新上下文替换进正在运行的 Agent（Agent 不可
    // Clone，不能按回合重建任务）。
    let (req_tx, mut req_rx) = tokio::sync::mpsc::unbounded_channel::<DriverCommand>();
    let agent_handle = tokio::spawn(async move {
        while let Some(cmd) = req_rx.recv().await {
            match cmd {
                DriverCommand::Prompt(msgs) => {
                    agent.prompt_messages_with_sender(msgs, yo_tx.clone()).await;
                }
                DriverCommand::ReplaceMessages(msgs) => agent.replace_messages(msgs),
            }
        }
    });
    let _ = req_tx.send(DriverCommand::Prompt(initial_prompts));

    // 用户消息由 `agent_session.on_agent_event` 在 `MessageEnd` 时持久化（与 TUI
    // 一致）。这里不能再 append 一次：Agent 会为每条 prompt 消息发出 MessageEnd，
    // 双写会让同一条提问在会话文件里出现两次。

    let mut thinking_prefix_printed = false;
    const PRINT_MODE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

    let started = Instant::now();
    let mut report = JsonReport {
        model: mc.id.clone(),
        provider: mc.provider.clone(),
        ..JsonReport::default()
    };
    let mut tool_starts: HashMap<String, Instant> = HashMap::new();
    let mut error_reported = false;
    // stop 闸门连续续跑次数（上限，防止死循环）。
    let mut gate_continuations: u32 = 0;
    // 空答复/长度截断恢复预算（每个 print 回合独立）。
    let mut recovery = crate::agent::recovery::RecoveryState::default();
    // 软编码状态：读/写文件与验证命令（L-1/L-2）。
    let mut coding_state = crate::agent::loop_policy::CodingTurnState::default();
    let coding_cwd = std::path::PathBuf::from(agent_session.session().cwd());

    // 溢出恢复的次数与开关来自 `compaction.overflowRecovery` /
    // `overflowRetryLimit`（TUI 共用同一配置）。
    let (overflow_recovery, overflow_retry_limit) = {
        let settings = agent_session.compaction_settings();
        (settings.overflow_recovery, settings.overflow_retry_limit)
    };
    let mut overflow_retries: u32 = 0;

    // Process events from yoagent with a timeout.
    'turns: loop {
        let mut overflow_detected = false;
        // 系统停止（执行预算/最大 token）是单轮状态，不能跨 goal 轮粘滞。
        let mut system_stop_detected = false;
        loop {
            let event = tokio::time::timeout(PRINT_MODE_TIMEOUT, yo_rx.recv()).await;

            let event = match event {
                Ok(Some(event)) => event,
                Ok(None) => break,
                Err(_) => {
                    agent_handle.abort();
                    let timeout_msg = "print 模式超时（120 秒）——供应商可能已无响应。";
                    eprintln!(
                        "{}{}",
                        colored::Colorize::red("✗ "),
                        colored::Colorize::red(timeout_msg)
                    );
                    report.error = Some(timeout_msg.to_string());
                    break;
                }
            };

            agent_session.on_agent_event(&event);

            match &event {
                yoagent::types::AgentEvent::TurnStart => {
                    crate::extension::run_turn_hooks(&crate::extension::TurnContext {
                        phase: "start".to_string(),
                        ..Default::default()
                    });
                }
                yoagent::types::AgentEvent::TurnEnd { message, .. } => {
                    let (last_text, stop_reason) = match message.as_llm() {
                        Some(yoagent::types::Message::Assistant { stop_reason, .. }) => (
                            crate::agent::types::message_text(message),
                            format!("{stop_reason:?}"),
                        ),
                        _ => (String::new(), String::new()),
                    };
                    crate::extension::run_turn_hooks(&crate::extension::TurnContext {
                        phase: "end".to_string(),
                        last_assistant_text: last_text,
                        stop_reason,
                    });
                }
                yoagent::types::AgentEvent::MessageUpdate { delta, .. } => {
                    use yoagent::types::StreamDelta;
                    match delta {
                        StreamDelta::Text { delta } => {
                            if json_output {
                                report.text.push_str(delta);
                            } else {
                                print!("{}", delta);
                                let _ = std::io::stdout().flush();
                            }
                        }
                        StreamDelta::Thinking { delta } => {
                            if !thinking_prefix_printed {
                                eprint!("{}", colored::Colorize::dimmed("… "));
                                thinking_prefix_printed = true;
                            }
                            eprint!("{}", colored::Colorize::dimmed(delta.as_str()));
                            let _ = std::io::stderr().flush();
                            if json_output {
                                report.thinking.push_str(delta);
                            }
                        }
                        _ => {}
                    }
                }
                yoagent::types::AgentEvent::ToolExecutionStart {
                    tool_call_id,
                    tool_name,
                    args,
                } => {
                    if let Some(warning) =
                        coding_state.observe_tool_start(&coding_cwd, tool_name, args, tool_call_id)
                    {
                        eprintln!(
                            "{} {}",
                            colored::Colorize::yellow("! "),
                            colored::Colorize::yellow(warning.as_str())
                        );
                    }
                    eprintln!(
                        "\n{} {} {}",
                        colored::Colorize::dimmed("⚙"),
                        colored::Colorize::bold(tool_name.as_str()),
                        colored::Colorize::dimmed(
                            serde_json::to_string(args).unwrap_or_default().as_str()
                        )
                    );
                    thinking_prefix_printed = false;
                    if json_output {
                        tool_starts.insert(tool_call_id.clone(), Instant::now());
                        report.tools.push(ToolRecord {
                            id: tool_call_id.clone(),
                            name: tool_name.clone(),
                            ok: None,
                            error: None,
                            duration_ms: None,
                        });
                    }
                }
                yoagent::types::AgentEvent::ToolExecutionEnd {
                    tool_call_id,
                    result,
                    is_error,
                    ..
                } => {
                    coding_state.observe_tool_end(tool_call_id, *is_error);
                    let content: String = result
                        .content
                        .iter()
                        .filter_map(|c| {
                            if let yoagent::types::Content::Text { text } = c {
                                Some(text.clone())
                            } else {
                                None
                            }
                        })
                        .collect::<Vec<_>>()
                        .join("");
                    if *is_error {
                        eprintln!(
                            "{} {}",
                            colored::Colorize::red("✗"),
                            colored::Colorize::red(content.as_str())
                        );
                    } else {
                        let truncated: String = content.chars().take(500).collect();
                        eprintln!(
                            "{} {}",
                            colored::Colorize::dimmed("✓"),
                            colored::Colorize::dimmed(truncated.as_str())
                        );
                        if content.chars().count() > 500 {
                            eprintln!("{}", colored::Colorize::dimmed("…（已截断）"));
                        }
                    }
                    if json_output
                        && let Some(start) = tool_starts.remove(tool_call_id)
                        && let Some(record) = report
                            .tools
                            .iter_mut()
                            .rev()
                            .find(|t| t.id == *tool_call_id)
                    {
                        record.ok = Some(!*is_error);
                        record.duration_ms = Some(start.elapsed().as_millis() as u64);
                        if *is_error {
                            record.error = Some(content.clone());
                        }
                    }
                }
                yoagent::types::AgentEvent::ProgressMessage {
                    text, tool_name, ..
                } => {
                    if tool_name.is_empty() {
                        eprint!("{}", text);
                        let _ = std::io::stderr().flush();
                    } else if json_output {
                        // Keep stdout clean for the JSON result object.
                        eprintln!("{}", text);
                    } else {
                        print!("{}", text);
                        let _ = std::io::stdout().flush();
                    }
                }
                yoagent::types::AgentEvent::AgentEnd { messages } => {
                    // Provider errors that exhaust retries may only surface on
                    // the final assistant message here (no MessageEnd error was
                    // printed): scan like the TUI does instead of swallowing it.
                    if !error_reported {
                        for msg in messages.iter().rev() {
                            if let Some(err) = crate::agent::types::message_error(msg) {
                                if crate::agent::AgentSession::is_context_overflow_error(msg) {
                                    overflow_detected = true;
                                    error_reported = true;
                                    break;
                                }
                                let text = crate::agent::types::humanize_provider_error(err);
                                eprintln!(
                                    "{}{}",
                                    colored::Colorize::red("✗ "),
                                    colored::Colorize::red(text.as_str())
                                );
                                report.error = Some(text);
                                error_reported = true;
                                break;
                            }
                        }
                    }
                    eprintln!();

                    let mut continuation_requested = false;
                    let mut recovery_requested = false;
                    let stationarity_stopped = stationarity.should_stop();
                    if stationarity_stopped && !error_reported {
                        let text = stationarity.stop_reason().unwrap_or_else(|| {
                            "检测到连续重复的工具调用，已停止本轮。".to_string()
                        });
                        eprintln!(
                            "{}{}",
                            colored::Colorize::red("✗ "),
                            colored::Colorize::red(text.as_str())
                        );
                        report.error = Some(text);
                        error_reported = true;
                    }

                    // 空答复/长度截断：先按预算续跑，再考虑 stop gate。
                    if !error_reported
                        && !overflow_detected
                        && !stationarity_stopped
                        && let Some(kind) = crate::agent::recovery::detect_final_issue(messages)
                    {
                        recovery_requested = true;
                        if recovery.can_retry(kind) {
                            recovery.record(kind);
                            eprintln!("{} {}", colored::Colorize::dimmed("↻"), kind.status());
                            let msg = crate::agent::recovery::recovery_message(kind);
                            // 合成恢复消息不入会话历史（on_agent_event 跳过
                            // is_recovery_message），不能记为可裁剪/重发的 prompt
                            // 批次；保留上一批已持久化的消息，溢出重试才能重发主请求。
                            let _ = req_tx.send(DriverCommand::Prompt(vec![msg]));
                            continuation_requested = true;
                        } else {
                            let text = kind.exhausted().to_string();
                            eprintln!(
                                "{}{}",
                                colored::Colorize::red("✗ "),
                                colored::Colorize::red(text.as_str())
                            );
                            report.error = Some(text);
                            error_reported = true;
                        }
                    }

                    if !error_reported
                        && !recovery_requested
                        && !stationarity_stopped
                        && let Some(notice) =
                            coding_state.end_notice(agent_session.loop_limits().verify_reminder)
                    {
                        eprintln!(
                            "{} {}",
                            colored::Colorize::yellow("! "),
                            colored::Colorize::yellow(notice.as_str())
                        );
                    }

                    // Stop 闸门：扩展要求继续时，把原因作为新用户消息再跑一回合。
                    // 供应商错误/空答复/截断恢复时不触发，避免在不可用答复上继续。
                    if crate::agent::recovery::stop_gate_allowed(
                        recovery_requested || stationarity_stopped,
                        false,
                        error_reported,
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
                            continuation_count: gate_continuations,
                        };
                        if let Some((hook, reason)) = crate::extension::run_stop_hooks(&ctx) {
                            const MAX_CONTINUATIONS: u32 = 8;
                            if gate_continuations < MAX_CONTINUATIONS {
                                gate_continuations += 1;
                                eprintln!(
                                    "{} 停止闸门「{}」未放行，继续…",
                                    colored::Colorize::dimmed("↻"),
                                    hook
                                );
                                let msg = AgentMessage::Llm(
                                    crate::agent::types::user_message_with_images(&reason, &[]),
                                );
                                current_prompts = vec![msg.clone()];
                                let _ = req_tx.send(DriverCommand::Prompt(vec![msg]));
                                continuation_requested = true;
                            } else {
                                eprintln!(
                                    "{} 停止闸门「{}」连续 {} 次未放行，允许本轮结束。",
                                    colored::Colorize::yellow("!"),
                                    hook,
                                    MAX_CONTINUATIONS
                                );
                            }
                        }
                    }

                    // 有界 goal：本轮没有 recovery/stop-gate/overflow 续跑时，运行验证并
                    // 决定下一轮。续跑提示是可见的 user 消息，append-only。
                    // 溢出恢复会重发本轮；此时不能先把 goal 判死，否则重试后
                    // 永远停在 Failed 且最终 ok:true（OCR PASS15 P1-31）。
                    let overflow_retry_pending = overflow_detected
                        && overflow_recovery
                        && overflow_retries < overflow_retry_limit;
                    if !continuation_requested
                        && !overflow_retry_pending
                        && let Some(ref mut supervisor) = goal
                    {
                        let edited_files = coding_state.edited_count();
                        let activity = coding_state.activity_count();
                        coding_state.reset();
                        let outcome = TurnOutcome {
                            provider_error: error_reported
                                && !overflow_detected
                                && !stationarity_stopped,
                            context_overflow: overflow_detected,
                            stationarity_stopped,
                            user_interrupted: false,
                            system_stopped: system_stop_detected,
                            edited_files,
                            activity,
                        };
                        let cost = agent_session.session().total_cost();
                        if let Some(action) = supervisor.on_turn_finished(outcome, cost) {
                            match action {
                                GoalAction::Verify => {
                                    let spec = supervisor.spec().clone();
                                    eprintln!(
                                        "{} [goal {}/{}] 验证：{}",
                                        colored::Colorize::dimmed("↻"),
                                        supervisor.iterations_done(),
                                        spec.max_iterations,
                                        spec.verify_command
                                    );
                                    let result = run_verification(
                                        &spec.verify_command,
                                        coding_cwd.as_path(),
                                        spec.verify_timeout(),
                                        spec.shell_path.as_deref(),
                                    )
                                    .await;
                                    match supervisor.on_verification(result, cost) {
                                        GoalAction::Continue { prompt } => {
                                            eprintln!(
                                                "{} [goal {}/{}] 验证未通过，继续…",
                                                colored::Colorize::dimmed("↻"),
                                                supervisor.iterations_done(),
                                                spec.max_iterations
                                            );
                                            // 下一轮是新的终点：只保留最终回合的文本，
                                            // usage/tools 继续累计。
                                            report.text.clear();
                                            report.thinking.clear();
                                            report.stop_reason = None;
                                            // goal 轮是新的用户回合：恢复/闸门/
                                            // 重复调用预算与编码状态都重新计。
                                            recovery =
                                                crate::agent::recovery::RecoveryState::default();
                                            gate_continuations = 0;
                                            stationarity.reset();
                                            let msg = AgentMessage::Llm(
                                                crate::agent::types::user_message_with_images(
                                                    &prompt,
                                                    &[],
                                                ),
                                            );
                                            current_prompts = vec![msg.clone()];
                                            let _ = req_tx.send(DriverCommand::Prompt(vec![msg]));
                                            continuation_requested = true;
                                        }
                                        GoalAction::Complete { notice } => {
                                            eprintln!(
                                                "{} {}",
                                                colored::Colorize::green("✓"),
                                                notice
                                            );
                                            report.goal = Some(supervisor.report());
                                        }
                                        GoalAction::Stop { reason } => {
                                            eprintln!("{}{}", colored::Colorize::red("✗ "), reason);
                                            report.error = Some(reason);
                                            report.goal = Some(supervisor.report());
                                        }
                                        GoalAction::Pause { notice } => {
                                            // print 模式强制 checkpoint_every=0；
                                            // 若仍出现暂停，按失败结束，避免无交互悬挂。
                                            report.error = Some(notice);
                                            report.goal = Some(supervisor.report());
                                        }
                                        GoalAction::Verify => {}
                                    }
                                }
                                GoalAction::Stop { reason } => {
                                    eprintln!("{}{}", colored::Colorize::red("✗ "), reason);
                                    report.error = Some(reason);
                                    report.goal = Some(supervisor.report());
                                }
                                GoalAction::Continue { .. }
                                | GoalAction::Pause { .. }
                                | GoalAction::Complete { .. } => {}
                            }
                        }
                    }

                    // Agent 每轮结束时只发一次 AgentEnd：除停止闸门要求续跑外，
                    // 本轮到此为止。继续等事件只会白等到空闲超时（默认 120 秒）。
                    if !continuation_requested {
                        break;
                    }
                }
                yoagent::types::AgentEvent::MessageEnd { message } => {
                    if let Some(err) = crate::agent::types::message_error(message) {
                        if crate::agent::AgentSession::is_context_overflow_error(message) {
                            overflow_detected = true;
                            error_reported = true;
                            eprintln!(
                                "{} 上下文溢出，准备压缩后重试…",
                                colored::Colorize::yellow("!")
                            );
                        } else {
                            let msg = if err.is_empty() {
                                "供应商错误：助手遇到问题并已停止。".to_string()
                            } else {
                                crate::agent::types::humanize_provider_error(err)
                            };
                            eprintln!(
                                "{}{}",
                                colored::Colorize::red("✗ "),
                                colored::Colorize::red(msg.as_str())
                            );
                            error_reported = true;
                            report.error = Some(msg);
                        }
                    } else if crate::agent::types::message_is_system_stop(message) {
                        system_stop_detected = true;
                        let text = crate::agent::types::message_text(message);
                        eprintln!(
                            "{}{}",
                            colored::Colorize::red("✗ "),
                            colored::Colorize::red(text.as_str())
                        );
                        report.error = Some(text);
                    } else if let Some(text) = crate::agent::types::message_extension_text(message)
                    {
                        eprintln!(
                            "{}{}",
                            colored::Colorize::dimmed("· "),
                            colored::Colorize::dimmed(text.as_str())
                        );
                    }
                    // Roll up usage and the final stop reason across turns.
                    if json_output
                        && let AgentMessage::Llm(Message::Assistant {
                            usage,
                            model,
                            provider,
                            stop_reason,
                            ..
                        }) = message
                    {
                        report.add_usage(usage);
                        report.model = model.clone();
                        report.provider = provider.clone();
                        report.stop_reason = serde_json::to_value(stop_reason).ok();
                    }
                }
                yoagent::types::AgentEvent::InputRejected { reason } => {
                    eprintln!(
                        "{}{}",
                        colored::Colorize::yellow("! "),
                        colored::Colorize::yellow(reason.as_str())
                    );
                    if json_output {
                        report.rejected.push(reason.clone());
                    }
                }
                _ => {}
            }
        }

        // 上下文溢出：压缩后重发本轮（次数受配置限制），避免直接把 413 抛给用户。
        if overflow_detected && overflow_recovery && overflow_retries < overflow_retry_limit {
            // 失败的本轮 user 消息已经写入会话（user + 错误 assistant + 成本元
            // 数据）。必须在压缩追加 head 之前移除，否则压缩后的上下文仍包含
            // 它，重发后会话/回放会出现两条相同请求。可见 steering 会让一个
            // 回合包含多条连续 user 消息，因此按本批次数量逐条裁剪；上限防止
            // 误删更早的失败轮。
            for _ in 0..current_prompts.len() {
                if !agent_session.session_mut().prune_orphan_user_message() {
                    break;
                }
                agent_session.ensure_flushed();
            }
            match agent_session.check_overflow_compact(true).await {
                Ok(true) => {
                    overflow_retries += 1;
                    error_reported = false;
                    report.error = None;
                    report.text.clear();
                    report.thinking.clear();
                    report.tools.clear();
                    report.rejected.clear();
                    report.stop_reason = None;
                    // 失败尝试的计时与用量不属于重试结果；用量本身已由
                    // agent_session 在 MessageEnd 时记入会话成本。
                    tool_starts.clear();
                    report.usage = Usage::default();
                    // 摘要请求没有 assistant 消息，单独并入 JSON usage。
                    report.absorb_summary_usage(agent_session.take_last_summary_usage());
                    eprintln!("{} 上下文已压缩，正在重试…", colored::Colorize::yellow("!"));
                    // 把压缩后的历史同步给运行中的 Agent，再重发完整 user 消息
                    //（含图片）。两条命令在同一通道内按序执行。
                    let context = agent_session.session().build_context().messages;
                    let _ = req_tx.send(DriverCommand::ReplaceMessages(context));
                    let _ = req_tx.send(DriverCommand::Prompt(current_prompts.clone()));
                    continue 'turns;
                }
                Ok(false) => {
                    // 没有可压缩的历史：恢复失败必须体现在退出码与 --json 的
                    // `error` 上，不能静默当作成功。
                    let msg = "上下文溢出，且没有可压缩的历史；请 /compact 或新开会话。";
                    eprintln!(
                        "{}{}",
                        colored::Colorize::red("✗ "),
                        colored::Colorize::red(msg)
                    );
                    report.error = Some(msg.to_string());
                }
                Err(e) => {
                    let msg = format!("溢出恢复失败：{e}");
                    eprintln!(
                        "{}{}",
                        colored::Colorize::red("✗ "),
                        colored::Colorize::red(msg.as_str())
                    );
                    report.error = Some(msg);
                    // 分段摘要可能已有一段落账；失败退出也应把已计费的
                    // usage 并入 JSON，而不是只留在会话记录里（P3-42）。
                    report.absorb_summary_usage(agent_session.take_last_summary_usage());
                }
            }
        } else if overflow_detected {
            // 自动恢复关闭或已达上限：明确告知用户，而不是只留一条“准备重试”。
            let msg = "上下文溢出：自动恢复已关闭或已达上限，请先 /compact 或新开会话。";
            eprintln!(
                "{}{}",
                colored::Colorize::red("✗ "),
                colored::Colorize::red(msg)
            );
            report.error = Some(msg.to_string());
        }
        break 'turns;
    }

    // 关闭驱动通道并等待 Agent 任务退出（超时分支已 abort，这里忽略错误）。
    drop(req_tx);
    let _ = agent_handle.await;

    // Run auto-compaction if needed
    let outcome = agent_session.check_auto_compact().await;
    match apply_auto_compact_result(
        &mut report,
        outcome,
        agent_session.take_last_summary_usage(),
    ) {
        AutoCompactOutcome::Done => {
            eprintln!("{}", colored::Colorize::dimmed("✓ 压缩已完成"));
        }
        AutoCompactOutcome::Skipped => {}
        AutoCompactOutcome::Failed(message) => {
            eprintln!(
                "{}",
                colored::Colorize::yellow(format!("自动压缩失败：{message}").as_str())
            );
        }
    }

    // print 模式结束时清理可能存在的后台任务。
    crate::builtin::tasks::kill_all();

    let duration_ms = started.elapsed().as_millis() as u64;
    finalize_report(report, json_output, duration_ms)
}

/// 结束 print 模式：按需输出 JSON，并始终以终态错误决定退出码。
///
/// 普通（非 `--json`）模式也必须返回 `Err`，否则脚本/CI 无法通过退出码
/// 识别 401、网络错误或超时。
fn finalize_report(report: JsonReport, json_output: bool, duration_ms: u64) -> anyhow::Result<()> {
    if json_output {
        let value = report.to_json(duration_ms);
        println!("{}", serde_json::to_string(&value)?);
    }
    if let Some(err) = report.error {
        return Err(anyhow::anyhow!(err));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finalize_report_fails_on_error_without_json_output() {
        let report = JsonReport {
            error: Some("超时".into()),
            ..JsonReport::default()
        };
        assert!(finalize_report(report, false, 0).is_err());
    }

    #[test]
    fn finalize_report_fails_on_error_with_json_output() {
        let report = JsonReport {
            error: Some("网络错误".into()),
            ..JsonReport::default()
        };
        assert!(finalize_report(report, true, 0).is_err());
    }

    #[test]
    fn finalize_report_succeeds_without_error() {
        assert!(finalize_report(JsonReport::default(), false, 0).is_ok());
        assert!(finalize_report(JsonReport::default(), true, 0).is_ok());
    }

    #[test]
    fn json_report_marks_error_as_not_ok() {
        let report = JsonReport {
            model: "deepseek-flash".into(),
            provider: "deepseek".into(),
            error: Some("网络错误".into()),
            ..JsonReport::default()
        };
        let value = report.to_json(0);
        assert_eq!(value["ok"], false);
        assert_eq!(value["error"], "网络错误");
    }

    /// P3-42：主流程后自动压缩失败时，第一段已计费的摘要 usage 仍要进入 JSON。
    #[test]
    fn failed_auto_compaction_still_reports_pending_summary_usage() {
        let mut report = JsonReport::default();
        let usage = Usage {
            input: 10,
            output: 5,
            total_tokens: 15,
            ..Usage::default()
        };
        let outcome =
            apply_auto_compact_result(&mut report, Err("第二段摘要失败".to_string()), Some(usage));
        assert!(matches!(outcome, AutoCompactOutcome::Failed(_)));
        assert_eq!(report.usage.input, 10);
        assert_eq!(report.usage.output, 5);
        assert_eq!(report.usage.total_tokens, 15);

        // 没有待合并 usage 时保持原值。
        let mut report = JsonReport::default();
        let outcome = apply_auto_compact_result(&mut report, Ok(false), None);
        assert!(matches!(outcome, AutoCompactOutcome::Skipped));
        assert_eq!(report.usage.total_tokens, 0);
    }

    #[test]
    fn local_json_helpers_keep_the_contract() {
        emit_local_json_result("deepseek-flash", "deepseek", "正文").unwrap();
        emit_local_json_error("deepseek-flash", "deepseek", "失败").unwrap();
    }
}
