//! 回归测试：print 模式的上下文溢出恢复。
//!
//! 覆盖三件事：
//! - `P1-24`：压缩后的上下文必须同步给运行中的 Agent，重发的请求里不能再带
//!   压缩前的历史；
//! - `P2-29`：失败的本轮 user 在压缩前被裁掉，会话回放里只有一份该请求；
//! - 重试使用完整的 user 消息（含附件路径已在 TUI 覆盖，这里验证文本）。

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rab::agent::AgentSession;
use rab::agent::goal::GoalSpec;
use rab::provider::compat::RabOpenAiCompat;
use yoagent::provider::model::{ApiProtocol, ModelConfig};
use yoagent::types::{AgentMessage, Message};

enum Reply {
    HttpError(u16, &'static str),
    Sse(&'static str),
    /// 只有 reasoning_content、没有可见 content 的 SSE 响应。
    SseReasoning(&'static str),
    /// 有可见 content，但 finish_reason=length 的 SSE 响应。
    SseLength(&'static str),
    /// SSE 响应，并在独立的 usage chunk 中报告 token 用量。
    SseUsage(&'static str, u64, u64),
}

struct MockServer {
    port: u16,
    requests: Arc<Mutex<Vec<String>>>,
    handle: std::thread::JoinHandle<()>,
}

impl MockServer {
    fn join(self) -> Vec<String> {
        let _ = self.handle.join();
        self.requests.lock().unwrap().clone()
    }
}

fn read_request(stream: &mut std::net::TcpStream) -> String {
    let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
    let mut content_length = 0usize;
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        if line == "\r\n" || line == "\n" {
            break;
        }
        if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            content_length = value.trim().parse().unwrap_or(0);
        }
    }
    let mut body = vec![0u8; content_length];
    let _ = reader.read_exact(&mut body);
    String::from_utf8_lossy(&body).into_owned()
}

fn spawn_scripted_server(replies: Vec<Reply>) -> MockServer {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock listener");
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let recorded = requests.clone();

    let handle = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut served = 0usize;
        while served < replies.len() && Instant::now() < deadline {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let body = read_request(&mut stream);
                    recorded.lock().unwrap().push(body);
                    let response = match replies[served] {
                        Reply::HttpError(status, body) => format!(
                            "HTTP/1.1 {status} Mock Error\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                            body.len()
                        ),
                        Reply::Sse(text) => {
                            let payload = format!(
                                "data: {{\"choices\":[{{\"delta\":{{\"content\":{text:?}}}}}]}}\n\n\
                                 data: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"stop\"}}]}}\n\n\
                                 data: [DONE]\n\n"
                            );
                            format!(
                                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{payload}",
                                payload.len()
                            )
                        }
                        Reply::SseReasoning(text) => {
                            let payload = format!(
                                "data: {{\"choices\":[{{\"delta\":{{\"reasoning_content\":{text:?}}}}}]}}\n\n\
                                 data: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"stop\"}}]}}\n\n\
                                 data: [DONE]\n\n"
                            );
                            format!(
                                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{payload}",
                                payload.len()
                            )
                        }
                        Reply::SseLength(text) => {
                            let payload = format!(
                                "data: {{\"choices\":[{{\"delta\":{{\"content\":{text:?}}}}}]}}\n\n\
                                 data: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"length\"}}]}}\n\n\
                                 data: [DONE]\n\n"
                            );
                            format!(
                                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{payload}",
                                payload.len()
                            )
                        }
                        Reply::SseUsage(text, input, output) => {
                            let payload = format!(
                                "data: {{\"choices\":[{{\"delta\":{{\"content\":{text:?}}}}}]}}\n\n\
                                 data: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"stop\"}}]}}\n\n\
                                 data: {{\"choices\":[],\"usage\":{{\"prompt_tokens\":{input},\"completion_tokens\":{output},\"total_tokens\":{}}}}}\n\n\
                                 data: [DONE]\n\n",
                                input + output
                            );
                            format!(
                                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{payload}",
                                payload.len()
                            )
                        }
                    };
                    let _ = stream.write_all(response.as_bytes());
                    let _ = stream.flush();
                    served += 1;
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => return,
            }
        }
    });

    MockServer {
        port,
        requests,
        handle,
    }
}

fn mock_model_config(port: u16) -> ModelConfig {
    ModelConfig::custom(
        ApiProtocol::OpenAiCompletions,
        "mock",
        format!("http://127.0.0.1:{port}"),
        "mock-model",
        "mock-model",
    )
}

fn user_msg(text: &str) -> AgentMessage {
    AgentMessage::Llm(Message::User {
        content: vec![yoagent::types::Content::Text {
            text: text.to_string(),
        }],
        timestamp: yoagent::types::now_ms(),
    })
}

fn assistant_msg(text: &str) -> AgentMessage {
    AgentMessage::Llm(
        Message::assistant(
            vec![yoagent::types::Content::Text {
                text: text.to_string(),
            }],
            yoagent::types::StopReason::Stop,
            "mock-model",
            "mock",
            yoagent::types::Usage::default(),
        )
        .with_timestamp(yoagent::types::now_ms()),
    )
}

fn count_occurrences(haystack: &str, needle: &str) -> usize {
    haystack.matches(needle).count()
}

/// P1-24 / P2-29：溢出后压缩、重建 Agent 上下文并只重发一次。
#[tokio::test]
async fn overflow_recovery_rebuilds_agent_and_keeps_one_user_copy() {
    let server = spawn_scripted_server(vec![
        // 首次请求：上下文溢出。
        Reply::HttpError(413, r#"{"error":{"message":"context_length_exceeded"}}"#),
        // 拆分轮次时压缩会分别请求历史摘要与轮次前缀摘要。
        Reply::SseUsage("SUMMARY-TEXT", 10, 5),
        Reply::SseUsage("SUMMARY-TEXT", 10, 5),
        // 压缩后重发：成功。
        Reply::Sse("ok"),
    ]);

    let dir = tempfile::tempdir().unwrap();
    let mut session = AgentSession::in_memory(dir.path());
    let mut mc = mock_model_config(server.port);
    // 非零定价，才能验证摘要请求的成本入账。
    mc.cost = yoagent::provider::model::CostConfig {
        input_per_million: 1.0,
        output_per_million: 2.0,
        cache_read_per_million: 0.0,
        cache_write_per_million: 0.0,
    };
    session.set_compaction_config(
        "test-key".to_string(),
        "mock-model",
        128_000,
        Some(mc.clone()),
        Some(RabOpenAiCompat::default()),
        None,
    );
    // 让压缩确实产生“被摘要的历史”。
    session.apply_compaction_config(&rab::settings::CompactionConfig {
        keep_recent_tokens: Some(1),
        ..Default::default()
    });

    // 压缩前的历史：老请求会被摘要，老回复会保留。
    session.session_mut().append_message(user_msg("old-marker"));
    session
        .session_mut()
        .append_message(assistant_msg("old answer"));
    let messages = session.session().build_context().messages;

    rab::cli::print_mode::run_print_mode(
        "hello".to_string(),
        "test-key".to_string(),
        mc,
        RabOpenAiCompat::default(),
        None,
        "system".to_string(),
        Vec::new(),
        messages,
        &mut session,
        None,
        true,
        None,
        Vec::new(),
        None,
    )
    .await
    .expect("压缩后重试应成功");

    let requests = server.join();
    assert_eq!(requests.len(), 4, "应有首次请求、两条摘要请求、重发请求");
    let retried = &requests[3];
    assert!(
        retried.contains("SUMMARY-TEXT"),
        "重发请求必须使用压缩后的摘要上下文"
    );
    assert!(
        retried.contains("old answer"),
        "压缩保留的最近消息应继续存在"
    );
    assert!(
        !retried.contains("old-marker"),
        "被摘要掉的历史不应重新出现在重发请求中"
    );
    assert_eq!(
        count_occurrences(retried, "hello"),
        1,
        "重发请求里本轮 user 只能出现一次"
    );

    // 会话回放：本轮请求只有一份，且没有残留的错误 assistant。
    let context = session.session().build_context().messages;
    let hello_count = context
        .iter()
        .filter(|m| {
            matches!(m, AgentMessage::Llm(Message::User { .. }))
                && rab::agent::types::message_text(m) == "hello"
        })
        .count();
    assert_eq!(hello_count, 1, "会话上下文里本轮请求只能有一份");
    assert!(
        context
            .iter()
            .any(|m| rab::agent::types::message_text(m) == "ok"),
        "重试的助手回复应写入会话"
    );
    assert!(
        !session.session().get_entries().iter().any(|entry| matches!(
            entry.message.as_llm(),
            Some(Message::Assistant {
                error_message: Some(_),
                ..
            })
        )),
        "失败的错误 assistant 应在重试前被裁剪"
    );

    // P3-31：两次摘要请求的 usage/cost 必须记入会话，而不是被丢弃。
    let summary_usage = session.session().summary_usage();
    assert_eq!(summary_usage.input, 20);
    assert_eq!(summary_usage.output, 10);
    assert_eq!(summary_usage.total_tokens, 30);
    assert!(
        session.session().total_cost() > 0.0,
        "摘要请求成本应计入 total_cost"
    );
    let info = rab::agent::session::format_session_info(session.session());
    assert!(info.contains("Cost"), "info={info}");
    assert!(info.contains("Input: 20"), "info={info}");
    assert!(info.contains("Output: 10"), "info={info}");
}

/// P1-31（OCR PASS15）：goal 回合遇到溢出时不能先把 supervisor 判死，
/// 否则压缩重试后永远停在 Failed，最终还会以 ok:true 退出。
#[tokio::test]
async fn goal_survives_overflow_recovery_and_then_verifies() {
    let server = spawn_scripted_server(vec![
        Reply::HttpError(413, r#"{"error":{"message":"context_length_exceeded"}}"#),
        Reply::SseUsage("SUMMARY-TEXT", 10, 5),
        Reply::SseUsage("SUMMARY-TEXT", 10, 5),
        Reply::Sse("ok"),
    ]);

    let dir = tempfile::tempdir().unwrap();
    let mut session = AgentSession::in_memory(dir.path());
    let mc = mock_model_config(server.port);
    session.set_compaction_config(
        "test-key".to_string(),
        "mock-model",
        128_000,
        Some(mc.clone()),
        Some(RabOpenAiCompat::default()),
        None,
    );
    session.apply_compaction_config(&rab::settings::CompactionConfig {
        keep_recent_tokens: Some(1),
        ..Default::default()
    });
    session.session_mut().append_message(user_msg("old-marker"));
    session
        .session_mut()
        .append_message(assistant_msg("old answer"));
    let messages = session.session().build_context().messages;

    let goal = GoalSpec {
        objective: "修复测试".to_string(),
        verify_command: "true".to_string(),
        max_iterations: 1,
        checkpoint_every: 0,
        max_cost_usd: None,
        max_duration_seconds: 0,
        verify_timeout_seconds: 5,
        shell_path: None,
    }
    .normalized();

    rab::cli::print_mode::run_print_mode(
        "修复测试".to_string(),
        "test-key".to_string(),
        mc,
        RabOpenAiCompat::default(),
        None,
        "system".to_string(),
        Vec::new(),
        messages,
        &mut session,
        None,
        false,
        None,
        Vec::new(),
        Some(goal),
    )
    .await
    .expect("溢出重试后 goal 应继续并完成");

    let requests = server.join();
    assert_eq!(requests.len(), 4, "应有 413、两条摘要、重试请求");
    assert!(
        requests[3].contains("[goal 1/1]"),
        "重试请求应继续使用 goal prompt"
    );
    let context = session.session().build_context().messages;
    let goal_prompt_count = context
        .iter()
        .filter(|m| {
            matches!(m, AgentMessage::Llm(Message::User { .. }))
                && rab::agent::types::message_text(m).contains("[goal 1/1]")
        })
        .count();
    assert_eq!(goal_prompt_count, 1, "失败回合的 goal prompt 应被裁剪");
}

/// P3-42：分段摘要第二段失败时，第一段已计费的 usage/cost 仍要入账。
#[tokio::test]
async fn partial_summary_cost_survives_second_segment_failure() {
    let server = spawn_scripted_server(vec![
        // 首次请求：上下文溢出。
        Reply::HttpError(413, r#"{"error":{"message":"context_length_exceeded"}}"#),
        // 第一段（history）成功并报告 usage。
        Reply::SseUsage("HISTORY-SUMMARY", 10, 5),
        // 第二段（turn prefix）失败。
        Reply::HttpError(500, r#"{"error":{"message":"mock prefix failure"}}"#),
    ]);

    let dir = tempfile::tempdir().unwrap();
    let mut session = AgentSession::in_memory(dir.path());
    let mut mc = mock_model_config(server.port);
    mc.cost = yoagent::provider::model::CostConfig {
        input_per_million: 1.0,
        output_per_million: 2.0,
        cache_read_per_million: 0.0,
        cache_write_per_million: 0.0,
    };
    session.set_compaction_config(
        "test-key".to_string(),
        "mock-model",
        128_000,
        Some(mc.clone()),
        Some(RabOpenAiCompat::default()),
        None,
    );
    session.apply_compaction_config(&rab::settings::CompactionConfig {
        keep_recent_tokens: Some(1),
        ..Default::default()
    });

    session.session_mut().append_message(user_msg("old-marker"));
    session
        .session_mut()
        .append_message(assistant_msg("old answer"));
    let messages = session.session().build_context().messages;

    let result = rab::cli::print_mode::run_print_mode(
        "hello".to_string(),
        "test-key".to_string(),
        mc,
        RabOpenAiCompat::default(),
        None,
        "system".to_string(),
        Vec::new(),
        messages,
        &mut session,
        None,
        true,
        None,
        Vec::new(),
        None,
    )
    .await;
    assert!(result.is_err(), "第二段摘要失败应向上返回错误");

    let requests = server.join();
    assert_eq!(requests.len(), 3, "首次请求 + 两段摘要请求");
    let usage = session.session().summary_usage();
    assert_eq!(usage.input, 10, "第一段已计费的输入 token 不能丢");
    assert_eq!(usage.output, 5, "第一段已计费的输出 token 不能丢");
    assert_eq!(usage.total_tokens, 15);
    assert!(
        session.session().total_cost() > 0.0,
        "第一段成本必须写入会话"
    );
}

/// P2-44：reasoning-only 的空答复会追加合成恢复消息，并只把最终可见答复写入会话。
#[tokio::test]
async fn empty_final_recovers_with_visible_answer() {
    let server = spawn_scripted_server(vec![
        Reply::SseReasoning("I should answer."),
        Reply::Sse("visible reply"),
    ]);

    let dir = tempfile::tempdir().unwrap();
    let mut session = AgentSession::in_memory(dir.path());
    let mc = mock_model_config(server.port);
    let messages = session.session().build_context().messages;

    rab::cli::print_mode::run_print_mode(
        "hello".to_string(),
        "test-key".to_string(),
        mc,
        RabOpenAiCompat::default(),
        None,
        "system".to_string(),
        Vec::new(),
        messages,
        &mut session,
        None,
        true,
        None,
        Vec::new(),
        None,
    )
    .await
    .expect("空答复恢复后应成功");

    let requests = server.join();
    assert_eq!(requests.len(), 2, "首次请求 + 一次恢复请求");
    assert!(
        requests[1].contains("[rab-recovery]"),
        "第二次请求应携带合成恢复消息"
    );
    assert!(requests[1].contains("可见"), "恢复请求应要求可见答复");

    let context = session.session().build_context().messages;
    assert!(
        context
            .iter()
            .any(|m| rab::agent::types::message_text(m) == "visible reply"),
        "最终可见答复应写入会话"
    );
    assert!(
        !context
            .iter()
            .any(rab::agent::recovery::is_recovery_message),
        "合成恢复消息不能进入会话历史"
    );
}

/// P2-45：Length 截断后追加续写消息，最终内容跨两段保留。
#[tokio::test]
async fn length_final_recovers_with_continuation() {
    let server = spawn_scripted_server(vec![Reply::SseLength("partial "), Reply::Sse("done")]);

    let dir = tempfile::tempdir().unwrap();
    let mut session = AgentSession::in_memory(dir.path());
    let mc = mock_model_config(server.port);
    let messages = session.session().build_context().messages;

    rab::cli::print_mode::run_print_mode(
        "hello".to_string(),
        "test-key".to_string(),
        mc,
        RabOpenAiCompat::default(),
        None,
        "system".to_string(),
        Vec::new(),
        messages,
        &mut session,
        None,
        true,
        None,
        Vec::new(),
        None,
    )
    .await
    .expect("长度截断恢复后应成功");

    let requests = server.join();
    assert_eq!(requests.len(), 2, "首次请求 + 一次续写请求");
    assert!(
        requests[1].contains("[rab-recovery]"),
        "续写请求应携带合成恢复消息"
    );

    let context = session.session().build_context().messages;
    let texts: Vec<String> = context
        .iter()
        .map(rab::agent::types::message_text)
        .collect();
    assert!(texts.iter().any(|text| text == "partial "));
    assert!(texts.iter().any(|text| text == "done"));
    assert!(
        !context
            .iter()
            .any(rab::agent::recovery::is_recovery_message),
        "合成恢复消息不能进入会话历史"
    );
}

/// P2-44：连续空答复达到预算后停止并返回错误，不能无限重试。
#[tokio::test]
async fn empty_final_stops_after_recovery_budget() {
    let server = spawn_scripted_server(vec![
        Reply::SseReasoning("thinking 1"),
        Reply::SseReasoning("thinking 2"),
        Reply::SseReasoning("thinking 3"),
    ]);

    let dir = tempfile::tempdir().unwrap();
    let mut session = AgentSession::in_memory(dir.path());
    let mc = mock_model_config(server.port);
    let messages = session.session().build_context().messages;

    let result = rab::cli::print_mode::run_print_mode(
        "hello".to_string(),
        "test-key".to_string(),
        mc,
        RabOpenAiCompat::default(),
        None,
        "system".to_string(),
        Vec::new(),
        messages,
        &mut session,
        None,
        true,
        None,
        Vec::new(),
        None,
    )
    .await;
    assert!(result.is_err(), "恢复预算耗尽后应返回错误");

    let requests = server.join();
    assert_eq!(requests.len(), 3, "首次请求 + 两次恢复请求");
}
