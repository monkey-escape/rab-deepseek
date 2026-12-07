//! 回归测试：print 模式不应把同一条用户消息持久化两次。
//!
//! Agent 会为每条 prompt 用户消息发出一次 `MessageEnd`，`AgentSession` 据此
//! 持久化；print 模式若再手工 append 一次，会话历史里就会出现两条相同的提问。
//! 这里用本地 SSE mock 跑一整轮 print 模式，直接检查会话条目。

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;

use rab::agent::AgentSession;
use rab::provider::compat::RabOpenAiCompat;
use yoagent::provider::model::{ApiProtocol, ModelConfig};
use yoagent::types::{AgentMessage, Message};

/// 启动一个只返回固定 SSE 的最小 chat/completions mock。
fn spawn_sse_server() -> (u16, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock listener");
    let port = listener.local_addr().expect("local addr").port();
    let handle = std::thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        // 读完请求头（忽略请求体：这里只需要及时给出响应）。
        let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
        let mut line = String::new();
        loop {
            line.clear();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                break;
            }
            if line == "\r\n" || line == "\n" {
                break;
            }
        }
        let body = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n",
        );
        let response = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n{body}"
        );
        let _ = stream.write_all(response.as_bytes());
        let _ = stream.flush();
    });
    (port, handle)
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

#[tokio::test]
async fn print_mode_persists_the_user_message_once() {
    let (port, server) = spawn_sse_server();
    let dir = tempfile::tempdir().expect("temp dir");
    let mut session = AgentSession::in_memory(dir.path());

    rab::cli::print_mode::run_print_mode(
        "hello".to_string(),
        "test-key".to_string(),
        mock_model_config(port),
        RabOpenAiCompat::default(),
        None,
        "system".to_string(),
        Vec::new(),
        Vec::new(),
        &mut session,
        None,
        true,
        None,
        Vec::new(),
        None,
    )
    .await
    .expect("print mode should succeed");

    let user_messages: Vec<_> = session
        .session()
        .get_entries()
        .iter()
        .filter(|entry| matches!(entry.message.as_llm(), Some(Message::User { .. })))
        .collect();
    assert_eq!(
        user_messages.len(),
        1,
        "用户消息必须只持久化一次，实际 {} 条",
        user_messages.len()
    );
    // 回复本身也应被持久化，证明事件驱动路径确实在工作。
    assert!(
        session
            .session()
            .get_entries()
            .iter()
            .any(|entry| matches!(entry.message, AgentMessage::Llm(Message::Assistant { .. }))),
        "助手回复应出现在会话中"
    );

    let _ = server.join();
}
