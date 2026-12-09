//! L-7 + 溢出恢复回归：steering 消息与主 user 消息属于同一失败回合，
//! 重试时必须整批裁剪并整批重发，不能留下重复的主请求或丢失 steering。

// 测试故意串行占用 TEST_LOCK 横跨整个异步回合，避免并发测试互相污染；
// 用 tokio 互斥量，不再跨 await 持有 std::sync::Mutex。

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rab::agent::AgentSession;
use rab::extension::{
    SteerContext, SteerHookRegistration, SteerMessage, clear_steer_hooks, register_steer_hooks,
};
use rab::provider::compat::RabOpenAiCompat;
use yoagent::provider::model::{ApiProtocol, ModelConfig};
use yoagent::types::{AgentMessage, Message};

enum Reply {
    HttpError(u16, &'static str),
    Sse(&'static str),
    SseLength(&'static str),
    SseUsage(&'static str, u64, u64),
}

/// 同一测试进程里的多个场景共享全局 steering 注册表，串行执行。
static TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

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

fn count_user_messages(session: &AgentSession, text: &str) -> usize {
    session
        .session()
        .build_context()
        .messages
        .iter()
        .filter(|message| rab::agent::types::message_text(message) == text)
        .count()
}

#[tokio::test]
async fn overflow_retry_prunes_and_resends_the_whole_steer_batch() {
    let _guard = TEST_LOCK.lock().await;
    clear_steer_hooks();
    register_steer_hooks(&[SteerHookRegistration {
        name: "test".into(),
        hook: Arc::new(|ctx: &SteerContext<'_>| {
            assert_eq!(ctx.prompt, "hello");
            vec![
                SteerMessage {
                    dedupe_key: "one".to_string(),
                    text: "steer-one".to_string(),
                },
                SteerMessage {
                    dedupe_key: "two".to_string(),
                    text: "steer-two".to_string(),
                },
            ]
        }),
    }]);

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
    .expect("steering 回合溢出后应恢复成功");

    let requests = server.join();
    assert_eq!(requests.len(), 4, "首次请求 + 两条摘要 + 重发请求");
    let retried = &requests[3];
    for text in ["hello", "steer-one", "steer-two"] {
        assert_eq!(
            count_occurrences(retried, text),
            1,
            "重发请求里 {text} 只能出现一次"
        );
    }

    for text in ["hello", "steer-one", "steer-two"] {
        let expected = if text == "hello" {
            text.to_string()
        } else {
            rab::extension::host_steer_text(text)
        };
        assert_eq!(
            count_user_messages(&session, &expected),
            1,
            "会话上下文里 {text} 只能保留一份"
        );
    }
    assert!(
        !session.session().get_entries().iter().any(|entry| matches!(
            entry.message.as_llm(),
            Some(Message::Assistant {
                error_message: Some(_),
                ..
            })
        )),
        "失败的错误 assistant 应被裁剪"
    );

    clear_steer_hooks();
}

/// 空答复/长度恢复提示是合成消息，不写入会话；恢复回合再次溢出时，
/// 重试必须回到上一批**已持久化**的 prompt，而不是把合成提示当成可裁剪批次。
#[tokio::test]
async fn recovery_turn_overflow_keeps_the_persisted_prompt_batch() {
    let _guard = TEST_LOCK.lock().await;
    clear_steer_hooks();
    register_steer_hooks(&[SteerHookRegistration {
        name: "test".into(),
        hook: Arc::new(|ctx: &SteerContext<'_>| {
            assert_eq!(ctx.prompt, "hello");
            vec![
                SteerMessage {
                    dedupe_key: "one".to_string(),
                    text: "steer-one".to_string(),
                },
                SteerMessage {
                    dedupe_key: "two".to_string(),
                    text: "steer-two".to_string(),
                },
            ]
        }),
    }]);

    let server = spawn_scripted_server(vec![
        // 首轮因长度截断触发恢复。
        Reply::SseLength("partial answer"),
        // 合成恢复提示的回合再次溢出。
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
    .expect("恢复回合溢出后应重发主请求");

    let requests = server.join();
    let retried = requests.last().expect("应有重试请求");
    for text in ["hello", "steer-one", "steer-two"] {
        assert_eq!(
            count_occurrences(retried, text),
            1,
            "重试请求里 {text} 只能出现一次"
        );
    }
    assert!(
        !retried.contains("rab-recovery"),
        "合成恢复提示不应进入重试请求"
    );

    for text in ["hello", "steer-one", "steer-two"] {
        let expected = if text == "hello" {
            text.to_string()
        } else {
            rab::extension::host_steer_text(text)
        };
        assert_eq!(
            count_user_messages(&session, &expected),
            1,
            "会话上下文里 {text} 只能保留一份"
        );
    }

    clear_steer_hooks();
}
