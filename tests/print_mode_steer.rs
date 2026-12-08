//! L-7 回归测试：print 模式把扩展可见 steering 消息作为普通 user 消息
//! 写入会话，并随首轮 prompt 发送。

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::Arc;

use rab::agent::AgentSession;
use rab::extension::{
    SteerContext, SteerHookRegistration, SteerMessage, clear_steer_hooks, register_steer_hooks,
};
use rab::provider::compat::RabOpenAiCompat;
use yoagent::provider::model::{ApiProtocol, ModelConfig};
use yoagent::types::Message;

fn spawn_sse_server() -> (u16, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock listener");
    let port = listener.local_addr().expect("local addr").port();
    let handle = std::thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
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
async fn print_mode_persists_visible_steer_messages() {
    clear_steer_hooks();
    register_steer_hooks(&[SteerHookRegistration {
        name: "test".into(),
        hook: Arc::new(|ctx: &SteerContext<'_>| {
            assert_eq!(ctx.prompt, "hello");
            vec![SteerMessage {
                dedupe_key: "notice".to_string(),
                text: "先跑测试再改代码".to_string(),
            }]
        }),
    }]);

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

    let user_texts: Vec<String> = session
        .session()
        .get_entries()
        .iter()
        .filter_map(|entry| match entry.message.as_llm() {
            Some(Message::User { content, .. }) => Some(
                content
                    .iter()
                    .filter_map(|block| match block {
                        yoagent::types::Content::Text { text } => Some(text.clone()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join(""),
            ),
            _ => None,
        })
        .collect();
    assert_eq!(
        user_texts,
        vec![
            "hello".to_string(),
            rab::extension::host_steer_text("先跑测试再改代码")
        ],
        "用户消息 + host 归属的 steering 消息都应按顺序持久化"
    );

    clear_steer_hooks();
    let _ = server.join();
}
