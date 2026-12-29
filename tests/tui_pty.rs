//! TUI 的伪终端级端到端测试：在 pty 里启动真实的 `rab` 二进制，对接本机的
//! 脚本化 SSE mock，像用户一样敲键盘，再检查磁盘、屏幕输出与发给模型的请求。
//!
//! 覆盖 `/undo` 的完整链路：模型调用 `write` 改写文件 → `/undo --dry-run` 不改动 →
//! `/undo` 恢复原内容 → 再次 `/undo` 提示无可撤销项 → 下一回合的请求里带有撤销提示。
//!
//! 所有等待都是“轮询条件 + 较长超时”，不依赖固定时长，避免在高负载的 CI 机器上偶发失败。

use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// 单个条件的最长等待时间。正常情况下几十毫秒就满足，上限只为兜住慢机器。
const WAIT: Duration = Duration::from_secs(60);
const POLL: Duration = Duration::from_millis(25);

fn wait_until(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !condition() {
        assert!(Instant::now() < deadline, "等待超时：{what}");
        std::thread::sleep(POLL);
    }
}

// ── 脚本化的模型端点 ───────────────────────────────────────────────

/// 第一个请求（只有一条 user、还没有工具结果）返回一次 `write` 工具调用，
/// 其余请求返回一段普通文本。
struct MockModel {
    port: u16,
    requests: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
}

impl MockModel {
    fn start(tool_arguments: serde_json::Value) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock listener");
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (recorded, stopping) = (Arc::clone(&requests), Arc::clone(&stop));
        std::thread::spawn(move || {
            while !stopping.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let body = read_request(&mut stream);
                        let payload = reply_for(&body, &tool_arguments);
                        recorded.lock().unwrap().push(body);
                        let response = format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{payload}",
                            payload.len()
                        );
                        let _ = stream.write_all(response.as_bytes());
                        let _ = stream.flush();
                    }
                    Err(ref err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => return,
                }
            }
        });
        Self {
            port,
            requests,
            stop,
        }
    }

    fn request_count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }

    fn last_request(&self) -> serde_json::Value {
        let requests = self.requests.lock().unwrap();
        serde_json::from_str(requests.last().expect("至少应有一个请求")).expect("请求体应为 JSON")
    }
}

impl Drop for MockModel {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn read_request(stream: &mut std::net::TcpStream) -> String {
    let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
    let mut content_length = 0usize;
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" || line == "\n" {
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

fn reply_for(body: &str, tool_arguments: &serde_json::Value) -> String {
    let request: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
    let messages = request["messages"].as_array().cloned().unwrap_or_default();
    let role_count = |role: &str| messages.iter().filter(|m| m["role"] == role).count();
    let chunks = if role_count("user") == 1 && role_count("tool") == 0 {
        vec![
            serde_json::json!({"choices": [{"delta": {"tool_calls": [{
                "index": 0,
                "id": "call_1",
                "type": "function",
                "function": {"name": "write", "arguments": tool_arguments.to_string()},
            }]}}]}),
            serde_json::json!({"choices": [{"delta": {}, "finish_reason": "tool_calls"}]}),
        ]
    } else {
        vec![
            serde_json::json!({"choices": [{"delta": {"content": "done"}}]}),
            serde_json::json!({"choices": [{"delta": {}, "finish_reason": "stop"}]}),
        ]
    };
    let mut payload = String::new();
    for chunk in chunks {
        payload.push_str(&format!("data: {chunk}\n\n"));
    }
    payload.push_str("data: [DONE]\n\n");
    payload
}

// ── pty 里的 rab ──────────────────────────────────────────────────

struct Tui {
    child: Child,
    master: File,
    output: Arc<Mutex<Vec<u8>>>,
}

impl Tui {
    /// 在 `cwd` 下以隔离的 `home` 启动 TUI，并等到它接管终端。
    fn spawn(home: &Path, cwd: &Path) -> Self {
        let (master, slave) = open_pty(40, 120);
        let slave_fd = slave.as_raw_fd();
        let mut command = Command::new(env!("CARGO_BIN_EXE_rab"));
        command
            .current_dir(cwd)
            .env_clear()
            .env("HOME", home)
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("TERM", "xterm-256color")
            .env("LANG", "en_US.UTF-8")
            .env("DEEPSEEK_API_KEY", "test-key")
            .stdin(Stdio::from(slave.try_clone().expect("dup pty slave")))
            .stdout(Stdio::from(slave.try_clone().expect("dup pty slave")))
            .stderr(Stdio::from(slave.try_clone().expect("dup pty slave")));
        // SAFETY: 闭包只在 fork 之后、exec 之前运行，且只调用 async-signal-safe 的
        // `setsid` 与 `ioctl`：新建会话并把 pty 设为控制终端，TUI 才能拿到窗口尺寸与信号。
        unsafe {
            command.pre_exec(move || {
                if libc::setsid() < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::ioctl(slave_fd, libc::TIOCSCTTY as _, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = command.spawn().expect("spawn rab in pty");
        // 父进程不再持有 slave：子进程退出后 master 才能读到 EOF。
        drop(slave);

        let output = Arc::new(Mutex::new(Vec::new()));
        let mut reader = File::from(master.try_clone().expect("dup pty master"));
        let sink = Arc::clone(&output);
        std::thread::spawn(move || {
            let mut chunk = [0u8; 8192];
            while let Ok(read) = reader.read(&mut chunk) {
                if read == 0 {
                    break;
                }
                sink.lock().unwrap().extend_from_slice(&chunk[..read]);
            }
        });

        let tui = Self {
            child,
            master: File::from(master),
            output,
        };
        // 启用 bracketed paste 是 TUI 接管终端的标志；在此之前敲的键可能被行规程回显或丢弃。
        tui.wait_for_raw("TUI 启动", "\x1b[?2004h");
        tui
    }

    fn raw(&self) -> String {
        String::from_utf8_lossy(&self.output.lock().unwrap()).into_owned()
    }

    /// 去掉转义序列后的屏幕文本（按输出顺序拼接，不模拟光标定位）。
    fn text(&self) -> String {
        strip_escapes(&self.raw())
    }

    fn wait_for_raw(&self, what: &str, needle: &str) {
        wait_until(what, || self.raw().contains(needle));
    }

    fn wait_for_text(&self, needle: &str) {
        let deadline = Instant::now() + WAIT;
        while !self.text().contains(needle) {
            assert!(
                Instant::now() < deadline,
                "屏幕上没有出现「{needle}」；屏幕末尾：\n{}",
                tail(&self.text(), 2000)
            );
            std::thread::sleep(POLL);
        }
    }

    /// 等输出静止一小段时间：上一条命令的重绘结束后再敲下一条。
    fn settle(&self) {
        let deadline = Instant::now() + WAIT;
        let mut last_len = self.output.lock().unwrap().len();
        let mut quiet_since = Instant::now();
        while quiet_since.elapsed() < Duration::from_millis(300) {
            assert!(Instant::now() < deadline, "输出一直没有静止");
            std::thread::sleep(POLL);
            let len = self.output.lock().unwrap().len();
            if len != last_len {
                last_len = len;
                quiet_since = Instant::now();
            }
        }
    }

    /// 输入一行并回车。文本与回车分开发送：一次性写入会被当成粘贴，回车不会触发提交。
    fn submit(&mut self, line: &str) {
        self.settle();
        self.master
            .write_all(line.as_bytes())
            .expect("write to pty");
        self.wait_for_text(line);
        self.settle();
        self.master.write_all(b"\r").expect("write to pty");
    }

    fn quit(mut self) {
        self.submit("/quit");
        let deadline = Instant::now() + WAIT;
        loop {
            match self.child.try_wait().expect("wait for rab") {
                Some(status) => {
                    assert!(status.success(), "rab 应正常退出：{status:?}");
                    return;
                }
                None if Instant::now() < deadline => std::thread::sleep(POLL),
                None => panic!("/quit 之后 rab 没有退出"),
            }
        }
    }
}

impl Drop for Tui {
    fn drop(&mut self) {
        // 断言失败时也不能把子进程留在后台。
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn open_pty(rows: u16, cols: u16) -> (OwnedFd, OwnedFd) {
    let (mut master, mut slave) = (0, 0);
    let size = libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: 两个出参指向有效的 c_int；name 与 termios 传空指针表示使用默认值；
    // `size` 在调用期间有效。成功后两个 fd 由本进程独占，交给 `OwnedFd` 负责关闭。
    unsafe {
        let status = libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &size as *const libc::winsize as *mut libc::winsize,
        );
        assert_eq!(status, 0, "openpty: {}", std::io::Error::last_os_error());
        (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave))
    }
}

/// 去掉 CSI / OSC / DCS 等转义序列，只保留可见文本。
fn strip_escapes(raw: &str) -> String {
    let mut text = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\x1b' {
            text.push(ch);
            continue;
        }
        match chars.next() {
            // CSI：参数与中间字节之后以 0x40..=0x7e 结束。
            Some('[') => {
                for next in chars.by_ref() {
                    if ('\x40'..='\x7e').contains(&next) {
                        break;
                    }
                }
            }
            // OSC / DCS / SOS / PM / APC：以 BEL 或 ST（ESC \）结束。
            Some(']' | 'P' | 'X' | '^' | '_') => {
                while let Some(next) = chars.next() {
                    if next == '\x07' {
                        break;
                    }
                    if next == '\x1b' && chars.peek() == Some(&'\\') {
                        chars.next();
                        break;
                    }
                }
            }
            // 其余双字符序列（ESC 7、ESC = 等）直接丢弃。
            _ => {}
        }
    }
    text
}

fn tail(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    text.chars().skip(count.saturating_sub(max_chars)).collect()
}

/// 写出把内置 `deepseek` 目录指向 mock 端点的用户 `models.json`。
fn write_models_override(home: &Path, port: u16) {
    let mut catalog: serde_json::Value =
        serde_json::from_str(include_str!("../src/provider/models.json")).expect("内置模型目录");
    let base_url = format!("http://127.0.0.1:{port}");
    let provider = &mut catalog["providers"]["deepseek"];
    provider["baseUrl"] = base_url.clone().into();
    for model in provider["models"].as_array_mut().expect("models 数组") {
        model["baseUrl"] = base_url.clone().into();
    }
    let agent_dir = home.join(".rab").join("agent");
    std::fs::create_dir_all(&agent_dir).unwrap();
    std::fs::write(agent_dir.join("models.json"), catalog.to_string()).unwrap();
}

fn read(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

#[test]
fn undo_restores_a_file_changed_by_the_write_tool() {
    let home = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let target = work.path().join("hello.txt");
    std::fs::write(&target, "original\n").unwrap();

    let model = MockModel::start(serde_json::json!({
        "path": "hello.txt",
        "content": "by model\n",
    }));
    write_models_override(home.path(), model.port);
    let mut tui = Tui::spawn(home.path(), work.path());

    // 1. 模型用 write 工具改写文件，回合结束。
    tui.submit("change hello.txt");
    wait_until("write 工具改写文件", || {
        read(&target).as_deref() == Some("by model\n")
    });
    wait_until("工具结果回传后的第二个请求", || {
        model.request_count() >= 2
    });

    // 2. 预览不改动任何东西。
    tui.submit("/undo --dry-run");
    tui.wait_for_text("预览，未修改");
    assert_eq!(read(&target).as_deref(), Some("by model\n"));

    // 3. 真正撤销：恢复原内容，并在屏幕上报告。
    tui.submit("/undo");
    wait_until("/undo 恢复文件", || {
        read(&target).as_deref() == Some("original\n")
    });
    tui.wait_for_text("已撤销回合");

    // 4. 已经没有可撤销的回合。
    tui.submit("/undo");
    tui.wait_for_text("没有可撤销的文件改动");
    assert_eq!(read(&target).as_deref(), Some("original\n"));

    // 5. 下一回合：撤销提示作为用户消息发给模型，历史不被改写。
    let before = model.request_count();
    tui.submit("continue");
    wait_until("撤销后的下一回合请求", || {
        model.request_count() > before
    });
    let request = model.last_request();
    let users: Vec<String> = request["messages"]
        .as_array()
        .expect("messages 数组")
        .iter()
        .filter(|message| message["role"] == "user")
        .map(|message| message["content"].to_string())
        .collect();
    assert!(
        users
            .iter()
            .any(|content| content.contains("/undo") && content.contains("hello.txt")),
        "下一回合应带有撤销提示：{users:?}"
    );
    assert!(
        users
            .iter()
            .any(|content| content.contains("change hello.txt")),
        "原始用户消息应保留在历史里：{users:?}"
    );

    tui.quit();
}
