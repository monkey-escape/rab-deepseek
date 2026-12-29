//! 远端内容门禁的端到端测试：经真实 `rab` 二进制的 `/memory add` 入口，
//! 把 `RAB_CONTENT_GATE_URL` 指向本机 mock 服务，验证允许、拒绝与各类
//! fail-closed 路径。
//!
//! 库内单元测试在 `cfg!(test)` 下恒不启用远端层（避免受开发机环境影响），
//! 所以完整入口只能在这里覆盖；这里的 `rab` 是普通构建，不受该分支影响。

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// mock 服务对每个请求的应答方式。
#[derive(Clone, Copy)]
enum Reply {
    /// 返回给定状态行与 JSON body。
    Respond {
        status: &'static str,
        body: &'static str,
    },
    /// 读完请求后不应答，直到客户端超时断开。
    Hang,
}

struct MockGate {
    url: String,
    hits: Arc<AtomicUsize>,
    requests: Arc<Mutex<Vec<CapturedRequest>>>,
}

#[derive(Clone, Default)]
struct CapturedRequest {
    authorization: Option<String>,
    body: String,
}

impl MockGate {
    fn start(reply: Reply) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/gate", listener.local_addr().unwrap());
        let hits = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let (thread_hits, thread_requests) = (Arc::clone(&hits), Arc::clone(&requests));
        // 监听线程随测试进程退出而结束；每个连接独立处理，Hang 不会阻塞后续连接。
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { break };
                thread_hits.fetch_add(1, Ordering::SeqCst);
                let requests = Arc::clone(&thread_requests);
                std::thread::spawn(move || serve(stream, reply, &requests));
            }
        });
        Self {
            url,
            hits,
            requests,
        }
    }

    fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }

    fn only_request(&self) -> CapturedRequest {
        let requests = self.requests.lock().unwrap();
        assert_eq!(requests.len(), 1, "应恰好收到一次门禁请求");
        requests[0].clone()
    }
}

fn serve(mut stream: std::net::TcpStream, reply: Reply, requests: &Mutex<Vec<CapturedRequest>>) {
    let Ok(read_half) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(read_half);
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() {
        return;
    }
    let mut captured = CapturedRequest::default();
    let mut content_length = 0usize;
    loop {
        line.clear();
        if reader.read_line(&mut line).is_err() || line == "\r\n" || line.is_empty() {
            break;
        }
        let lower = line.to_ascii_lowercase();
        if let Some(value) = lower.strip_prefix("content-length:") {
            content_length = value.trim().parse().unwrap_or(0);
        }
        if lower.starts_with("authorization:") {
            captured.authorization = Some(line["authorization:".len()..].trim().to_string());
        }
    }
    let mut body = vec![0u8; content_length];
    if reader.read_exact(&mut body).is_err() {
        return;
    }
    captured.body = String::from_utf8_lossy(&body).into_owned();
    requests.lock().unwrap().push(captured);

    match reply {
        Reply::Respond { status, body } => {
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
        }
        Reply::Hang => {
            // 等客户端放弃并关闭连接；设置上限，避免异常时线程永久挂起。
            let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
            let mut sink = [0u8; 64];
            while matches!(reader.read(&mut sink), Ok(n) if n > 0) {}
        }
    }
}

/// 在隔离的 HOME / cwd 下执行一次 `/memory add`，返回进程输出与耗时。
fn memory_add(home: &Path, gate: &MockGate, description: &str) -> (Output, Duration) {
    let command = format!("/memory add --category tooling {description}");
    let started = Instant::now();
    let output = Command::new(env!("CARGO_BIN_EXE_rab"))
        .args(["--json", "--no-session", &command])
        .current_dir(home)
        .env("HOME", home)
        .env_remove("RAB_LOG")
        .env_remove("DEEPSEEK_API_KEY")
        .env("RAB_CONTENT_GATE_URL", &gate.url)
        .env("RAB_CONTENT_GATE_TOKEN", "test-token")
        .env_remove("RAB_CONTENT_GATE_TIMEOUT_MS")
        .output()
        .expect("spawn rab");
    (output, started.elapsed())
}

fn memory_files(home: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(home.join(".rab").join("memory"))
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.extension().is_some_and(|ext| ext == "md"))
                .collect()
        })
        .unwrap_or_default()
}

fn combined(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// 断言写入被拒绝：进程以非零状态退出、`--json` 报告 `ok:false`、没有落盘，
/// 且错误信息包含预期提示（D-25：拒绝走 print 模式的失败契约）。
fn assert_rejected(home: &Path, output: &Output, needle: &str) {
    let text = combined(output);
    assert!(!output.status.success(), "应以非零状态退出：{text}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        stdout.lines().count(),
        1,
        "stdout 应只有一个 JSON 对象：{stdout}"
    );
    let json: serde_json::Value = serde_json::from_str(stdout.trim()).expect("stdout 应为 JSON");
    assert_eq!(json["ok"], false, "{json}");
    assert!(
        json["error"].as_str().is_some_and(|e| e.contains(needle)),
        "error 应包含「{needle}」：{json}"
    );
    assert!(text.contains(needle), "输出应包含「{needle}」：{text}");
    assert!(
        memory_files(home).is_empty(),
        "被拒绝的内容不得写入记忆：{:?}",
        memory_files(home)
    );
}

const GRAY_ZONE: &str = "统一使用 pnpm 管理前端依赖";

#[test]
fn remote_allow_writes_the_entry_and_sends_the_documented_request() {
    let home_dir = tempfile::tempdir().unwrap();
    let home = home_dir.path();
    let gate = MockGate::start(Reply::Respond {
        status: "200 OK",
        body: r#"{"allow":true,"kind":"coding","reason":"ok"}"#,
    });

    let (output, _) = memory_add(home, &gate, GRAY_ZONE);
    assert!(output.status.success(), "{}", combined(&output));
    assert_eq!(memory_files(home).len(), 1);

    let request = gate.only_request();
    assert_eq!(request.authorization.as_deref(), Some("Bearer test-token"));
    let body: serde_json::Value = serde_json::from_str(&request.body).expect("请求体应为 JSON");
    assert_eq!(body["version"], 1);
    assert_eq!(body["task"], "coding_memory_gate");
    assert_eq!(body["text"], GRAY_ZONE);
}

#[test]
fn remote_reject_blocks_the_write() {
    let home_dir = tempfile::tempdir().unwrap();
    let home = home_dir.path();
    let gate = MockGate::start(Reply::Respond {
        status: "200 OK",
        body: r#"{"allow":false,"kind":"personal","reason":"与编码无关"}"#,
    });

    let (output, _) = memory_add(home, &gate, GRAY_ZONE);
    assert_rejected(home, &output, "与编码无关");
    assert_eq!(gate.hits(), 1);
}

#[test]
fn non_2xx_fails_closed() {
    let home_dir = tempfile::tempdir().unwrap();
    let home = home_dir.path();
    let gate = MockGate::start(Reply::Respond {
        status: "503 Service Unavailable",
        body: r#"{"allow":true,"kind":"coding","reason":"ok"}"#,
    });

    let (output, _) = memory_add(home, &gate, GRAY_ZONE);
    assert_rejected(home, &output, "内容门禁不可用");
}

#[test]
fn invalid_json_fails_closed() {
    let home_dir = tempfile::tempdir().unwrap();
    let home = home_dir.path();
    let gate = MockGate::start(Reply::Respond {
        status: "200 OK",
        body: "not json",
    });

    let (output, _) = memory_add(home, &gate, GRAY_ZONE);
    assert_rejected(home, &output, "内容门禁不可用");
}

#[test]
fn timeout_fails_closed_within_the_command_cap() {
    let home_dir = tempfile::tempdir().unwrap();
    let home = home_dir.path();
    let gate = MockGate::start(Reply::Hang);

    let (output, elapsed) = memory_add(home, &gate, GRAY_ZONE);
    assert_rejected(home, &output, "内容门禁不可用");
    // 同步命令路径把远端超时压到 800ms；留出进程启动与高负载的余量，
    // 但必须远低于默认的 1500ms × 重试或 10s 上限才能说明上限生效。
    assert!(
        elapsed < Duration::from_secs(6),
        "命令路径应受 COMMAND_GATE_TIMEOUT_MS 约束：{elapsed:?}"
    );
}

#[test]
fn unreachable_endpoint_fails_closed() {
    let home_dir = tempfile::tempdir().unwrap();
    let home = home_dir.path();
    // 绑定后立即释放端口，得到一个大概率无人监听的地址。
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/gate", listener.local_addr().unwrap());
    drop(listener);
    let gate = MockGate {
        url,
        hits: Arc::new(AtomicUsize::new(0)),
        requests: Arc::new(Mutex::new(Vec::new())),
    };

    let (output, _) = memory_add(home, &gate, GRAY_ZONE);
    assert_rejected(home, &output, "内容门禁不可用");
}

#[test]
fn secrets_are_rejected_locally_and_never_sent() {
    let home_dir = tempfile::tempdir().unwrap();
    let home = home_dir.path();
    // 即使远端会放行，秘密也必须在本地被拒绝，且不产生任何请求。
    let gate = MockGate::start(Reply::Respond {
        status: "200 OK",
        body: r#"{"allow":true,"kind":"coding","reason":"ok"}"#,
    });

    let (output, _) = memory_add(home, &gate, "我的密码是 hunter2");
    assert_rejected(home, &output, "拒绝记录秘密内容");
    assert_eq!(gate.hits(), 0, "秘密不得离开进程：{}", combined(&output));
}
