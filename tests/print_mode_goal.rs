//! print 模式有界 goal 的离线集成测试。
//!
//! 用脚本化 SSE mock 覆盖：验证通过即完成、达到最大轮数停止、
//! print 忽略 checkpoint、验证输出进入下一轮 prompt。

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rab::agent::AgentSession;
use rab::agent::goal::GoalSpec;
use rab::provider::compat::RabOpenAiCompat;
use yoagent::provider::model::{ApiProtocol, ModelConfig};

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

/// 接受固定数量的请求，每个都返回一段普通 SSE 文本。
fn spawn_server(replies: usize) -> MockServer {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock listener");
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let recorded = requests.clone();

    let handle = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut served = 0usize;
        while served < replies && Instant::now() < deadline {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let body = read_request(&mut stream);
                    recorded.lock().unwrap().push(body);
                    let payload = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\n\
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

fn goal_spec(verify: &str, max_iterations: u32, checkpoint_every: u32) -> GoalSpec {
    GoalSpec {
        objective: "修复测试".to_string(),
        verify_command: verify.to_string(),
        max_iterations,
        checkpoint_every,
        max_cost_usd: None,
        max_duration_seconds: 0,
        verify_timeout_seconds: 5,
        shell_path: None,
    }
    .normalized()
}

async fn run_goal(session: &mut AgentSession, port: u16, spec: GoalSpec) -> anyhow::Result<()> {
    rab::cli::print_mode::run_print_mode(
        "修复测试".to_string(),
        "test-key".to_string(),
        mock_model_config(port),
        RabOpenAiCompat::default(),
        None,
        "system".to_string(),
        Vec::new(),
        Vec::new(),
        session,
        None,
        false,
        None,
        Vec::new(),
        Some(spec),
    )
    .await
}

#[tokio::test]
async fn goal_completes_when_verification_passes() {
    let server = spawn_server(1);
    let dir = tempfile::tempdir().expect("temp dir");
    let mut session = AgentSession::in_memory(dir.path());

    run_goal(&mut session, server.port, goal_spec("true", 3, 0))
        .await
        .expect("验证通过后 goal 应成功结束");

    let requests = server.join();
    assert_eq!(requests.len(), 1, "验证通过后不应再请求下一轮");
    assert!(requests[0].contains("[goal 1/3]"));
    assert!(requests[0].contains("验证命令：true"));
}

#[tokio::test]
async fn goal_stops_at_max_iterations() {
    let server = spawn_server(1);
    let dir = tempfile::tempdir().expect("temp dir");
    let mut session = AgentSession::in_memory(dir.path());

    let error = run_goal(&mut session, server.port, goal_spec("false", 1, 0))
        .await
        .expect_err("达到最大轮数必须非零退出");
    assert!(
        error.to_string().contains("最大轮数"),
        "错误应说明轮数刹车：{error}"
    );

    let requests = server.join();
    assert_eq!(requests.len(), 1);
}

#[tokio::test]
async fn print_ignores_checkpoints_and_feeds_verification_output() {
    let server = spawn_server(2);
    let dir = tempfile::tempdir().expect("temp dir");
    let mut session = AgentSession::in_memory(dir.path());

    // checkpoint_every=1 只对 TUI 生效；print 必须继续跑完第二轮。
    let error = run_goal(
        &mut session,
        server.port,
        goal_spec("echo GOAL_NEEDLE; false", 2, 1),
    )
    .await
    .expect_err("两轮失败后应停止");

    let requests = server.join();
    assert_eq!(requests.len(), 2, "print 模式不应在 checkpoint 暂停");
    assert!(
        requests[1].contains("GOAL_NEEDLE"),
        "验证输出应进入下一轮 prompt"
    );
    assert!(
        error.to_string().contains("未修改文件") || error.to_string().contains("最大轮数"),
        "错误应说明刹车原因：{error}"
    );
}
