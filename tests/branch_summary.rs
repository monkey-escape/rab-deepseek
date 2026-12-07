//! 分支导航摘要必须持久化到新分支，而不是生成后丢弃（P2-39）。

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rab::agent::AgentSession;
use rab::provider::compat::RabOpenAiCompat;
use yoagent::provider::model::{ApiProtocol, ModelConfig};
use yoagent::types::{AgentMessage, Content, Message, StopReason, Usage};

fn mock_model_config(port: u16) -> ModelConfig {
    ModelConfig::custom(
        ApiProtocol::OpenAiCompletions,
        "mock",
        format!("http://127.0.0.1:{port}"),
        "mock-model",
        "mock-model",
    )
}

fn user(text: &str) -> AgentMessage {
    AgentMessage::Llm(Message::user(text))
}

fn assistant(text: &str) -> AgentMessage {
    AgentMessage::Llm(Message::assistant(
        vec![Content::Text {
            text: text.to_string(),
        }],
        StopReason::Stop,
        "mock-model",
        "mock",
        Usage::default(),
    ))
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

fn spawn_summary_server() -> MockServer {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock listener");
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let recorded = requests.clone();

    let handle = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut served = 0usize;
        while served < 1 && Instant::now() < deadline {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    recorded.lock().unwrap().push(read_request(&mut stream));
                    let payload = "data: {\"choices\":[{\"delta\":{\"content\":\"BRANCH-SUMMARY\"}}]}\n\n\
                                   data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n\
                                   data: [DONE]\n\n";
                    let response = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{payload}",
                        payload.len()
                    );
                    let _ = stream.write_all(response.as_bytes());
                    let _ = stream.flush();
                    served += 1;
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });

    MockServer {
        port,
        requests,
        handle,
    }
}

#[tokio::test]
async fn branch_switch_persists_the_summary_on_the_new_branch() {
    let server = spawn_summary_server();
    let tmp = tempfile::TempDir::new().unwrap();
    let mut session = AgentSession::in_memory(tmp.path());
    session.set_compaction_config(
        "test-key".to_string(),
        "mock-model",
        128_000,
        Some(mock_model_config(server.port)),
        Some(RabOpenAiCompat::default()),
        None,
    );

    let m1 = session.session_mut().append_message(user("main branch"));
    let a1 = session
        .session_mut()
        .append_message(assistant("main answer"));
    session.session_mut().set_leaf_id(&m1).unwrap();
    session
        .session_mut()
        .append_message(user("abandoned branch"));

    let summary = session.set_branch(&a1, None).await.unwrap();
    assert!(
        summary
            .as_deref()
            .unwrap_or_default()
            .contains("BRANCH-SUMMARY")
    );

    let entries = session.session().get_entries();
    let branch_entry = entries
        .iter()
        .find(|entry| {
            matches!(
                &entry.message,
                AgentMessage::Extension(ext)
                    if ext.kind == rab::agent::session::KIND_BRANCH_SUMMARY
            )
        })
        .expect("branch summary entry must be persisted");
    assert_eq!(branch_entry.parent_id.as_deref(), Some(a1.as_str()));
    assert_eq!(
        session.session().get_leaf_id().as_deref(),
        Some(branch_entry.id.as_str())
    );

    let context: Vec<String> = session
        .session()
        .build_context()
        .messages
        .iter()
        .map(rab::agent::types::message_text)
        .collect();
    assert!(
        context.iter().any(|text| text.contains("BRANCH-SUMMARY")),
        "branch summary must be replayed in context: {context:?}"
    );

    let requests = server.join();
    assert_eq!(requests.len(), 1, "one summarization request");
}
