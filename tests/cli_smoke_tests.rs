//! 离线 CLI 冒烟测试：只覆盖不触网、可重复的契约与失败路径。

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Output};
use std::time::{Duration, Instant};

fn rab(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rab"))
        .args(args)
        .current_dir(home)
        .env("HOME", home)
        .env_remove("RAB_LOG")
        .env_remove("DEEPSEEK_API_KEY")
        // 门禁端点是可选的开发机配置；冒烟测试不得因本机环境发网络请求。
        .env_remove("RAB_CONTENT_GATE_URL")
        .env_remove("RAB_CONTENT_GATE_TOKEN")
        .env_remove("RAB_CONTENT_GATE_TIMEOUT_MS")
        .output()
        .expect("spawn rab")
}

fn jsonl_files(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|ext| ext == "jsonl"))
                .collect()
        })
        .unwrap_or_default();
    files.sort();
    files
}

fn parse_single_json(output: &Output) -> serde_json::Value {
    assert!(
        output.status.success(),
        "exit={:?} stderr={}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        stdout.lines().count(),
        1,
        "stdout 必须恰好一行 JSON：{stdout}"
    );
    serde_json::from_str(stdout.trim()).expect("stdout 不是有效 JSON")
}

#[test]
fn help_and_version_work() {
    let home = tempfile::tempdir().unwrap();
    let help = rab(home.path(), &["--help"]);
    assert!(help.status.success());
    let text = String::from_utf8_lossy(&help.stdout);
    assert!(text.contains("--thinking"));
    assert!(text.contains("--image"));
    assert!(text.contains("sync-models"));

    let version = rab(home.path(), &["--version"]);
    assert!(version.status.success());
    assert!(String::from_utf8_lossy(&version.stdout).starts_with("rab "));
}

#[test]
fn local_commands_preserve_json_contract() {
    for command in ["/session", "/cache-stats", "/memory", "/doctor"] {
        let home = tempfile::tempdir().unwrap();
        let output = rab(home.path(), &["--json", "--no-session", command]);
        let json = parse_single_json(&output);
        assert_eq!(json["ok"], true, "{command}: {json}");
        assert_eq!(json["model"], "deepseek-flash");
        assert_eq!(json["provider"], "deepseek");
        assert!(json["text"].is_string());
        assert!(json["usage"].is_object());
        assert!(json["tools"].is_array());
        assert!(json.get("stopReason").is_some());
        assert!(json.get("error").is_some());
    }
}

#[test]
fn missing_api_key_blocks_tui() {
    let home = tempfile::tempdir().unwrap();
    let output = rab(home.path(), &["--no-session"]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("DeepSeek API key"), "stderr={stderr}");
    assert!(stderr.contains("DEEPSEEK_API_KEY"), "stderr={stderr}");
    assert!(stderr.contains("auth.json"), "stderr={stderr}");
}

#[test]
fn missing_api_key_blocks_print_with_json_error() {
    let home = tempfile::tempdir().unwrap();
    let output = rab(home.path(), &["--json", "--no-session", "hi"]);
    assert!(!output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        stdout.lines().count(),
        1,
        "stdout 必须恰好一行 JSON：{stdout}"
    );
    let json: serde_json::Value =
        serde_json::from_str(stdout.trim()).expect("stdout 不是有效 JSON");
    assert_eq!(json["ok"], false, "json={json}");
    assert!(
        json["error"]
            .as_str()
            .is_some_and(|error| error.contains("DeepSeek API key")),
        "json={json}"
    );
}

#[test]
fn json_requires_a_message() {
    let home = tempfile::tempdir().unwrap();
    let output = rab(home.path(), &["--json"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("requires a message"));
}

#[test]
fn unknown_explicit_model_fails_fast() {
    let home = tempfile::tempdir().unwrap();
    let output = rab(
        home.path(),
        &["--model", "does-not-exist", "--no-session", "hi"],
    );
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("does-not-exist"),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn unsupported_thinking_level_fails_before_network() {
    let home = tempfile::tempdir().unwrap();
    let output = rab(home.path(), &["--thinking", "bogus", "--no-session", "hi"]);
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("Thinking level"),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn missing_image_file_fails_before_network() {
    let home = tempfile::tempdir().unwrap();
    let output = rab(
        home.path(),
        &["--no-session", "-i", "missing.png", "describe"],
    );
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("无法读取图片"),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn unknown_flag_exits_with_usage_error() {
    let home = tempfile::tempdir().unwrap();
    let output = rab(home.path(), &["--unknown-flag"]);
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("未知参数"), "stderr={stderr}");
    assert!(stderr.contains("rab --help"), "stderr={stderr}");
}

#[test]
fn sync_models_unknown_flag_exits_with_usage_error() {
    let home = tempfile::tempdir().unwrap();
    let output = rab(home.path(), &["sync-models", "--bogus"]);
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("未知参数"), "stderr={stderr}");
}

#[test]
fn local_command_failure_keeps_single_json_object() {
    let home = tempfile::tempdir().unwrap();
    let output = rab(
        home.path(),
        &["--json", "--no-session", "/memory rm does.not.exist"],
    );
    assert!(!output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(stdout.lines().count(), 1, "stdout={stdout}");
    let json: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(json["ok"], false);
    assert!(
        json["error"]
            .as_str()
            .is_some_and(|e| e.contains("未找到记忆")),
        "json={json}"
    );
}

#[test]
fn early_image_modality_failure_keeps_single_json_object() {
    // deepseek-v4-pro 是 text-only：校验在发请求前失败，不触网。
    let home = tempfile::tempdir().unwrap();
    let image = home.path().join("x.png");
    std::fs::write(&image, b"not-a-real-png").unwrap();
    let output = rab(
        home.path(),
        &[
            "--json",
            "--no-session",
            "--model",
            "deepseek-v4-pro",
            "--image",
            image.to_str().unwrap(),
            "hi",
        ],
    );
    assert!(!output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(stdout.lines().count(), 1, "stdout={stdout}");
    let json: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(json["ok"], false);
    assert!(
        json["error"]
            .as_str()
            .is_some_and(|e| e.contains("不支持图片输入")),
        "json={json}"
    );
}

#[test]
fn bare_path_switches_workspace_and_keeps_the_command() {
    let home = tempfile::tempdir().unwrap();
    let project = home.path().join("proj");
    std::fs::create_dir_all(&project).unwrap();

    let output = rab(home.path(), &["./proj", "--no-session", "/doctor"]);
    assert!(
        output.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(&project.display().to_string()),
        "cwd not switched: {stdout}"
    );
}

#[test]
fn cd_flag_switches_workspace() {
    let home = tempfile::tempdir().unwrap();
    let project = home.path().join("proj");
    std::fs::create_dir_all(&project).unwrap();

    let output = rab(
        home.path(),
        &["-C", project.to_str().unwrap(), "--no-session", "/doctor"],
    );
    assert!(
        output.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(&project.display().to_string()),
        "cwd not switched: {stdout}"
    );
}

#[test]
fn export_flag_writes_html() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join("sessions");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("2026-12-01T00-00-00Z_s1.jsonl");
    std::fs::write(
        &path,
        concat!(
            "{\"id\":\"s1\",\"cwd\":\"/x\",\"createdAt\":\"2026-12-01T00:00:00Z\"}\n",
            "{\"id\":\"e1\",\"parent_id\":null,\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"hello export\"}],\"timestamp\":1},\"timestamp\":1}\n"
        ),
    )
    .unwrap();

    let out = home.path().join("out.html");
    let output = rab(
        home.path(),
        &[
            "--session-dir",
            dir.to_str().unwrap(),
            "--session",
            path.to_str().unwrap(),
            "--export",
            out.to_str().unwrap(),
        ],
    );
    assert!(
        output.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("out.html"),
        "stdout={}",
        String::from_utf8_lossy(&output.stdout)
    );
    let html = std::fs::read_to_string(&out).unwrap();
    assert!(html.to_ascii_lowercase().contains("<html"), "not html");
    // HTML 把会话数据以 base64 内嵌，明文不会出现在文件里；
    // 用 .jsonl 导出验证内容确实被写入。
    let jsonl_out = home.path().join("out.jsonl");
    let jsonl_run = rab(
        home.path(),
        &[
            "--session-dir",
            dir.to_str().unwrap(),
            "--session",
            path.to_str().unwrap(),
            "--export",
            jsonl_out.to_str().unwrap(),
        ],
    );
    assert!(
        jsonl_run.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&jsonl_run.stderr)
    );
    let jsonl = std::fs::read_to_string(&jsonl_out).unwrap();
    assert!(jsonl.contains("hello export"), "jsonl: {jsonl}");
}

#[test]
fn session_prune_images_dry_run_then_rewrite() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join("sessions");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("2026-12-01T00-00-00Z_s1.jsonl");
    let mut body =
        String::from("{\"id\":\"s1\",\"cwd\":\"/x\",\"createdAt\":\"2026-12-01T00:00:00Z\"}\n");
    for index in 1..=3 {
        // 同一分支：每个条目的 parent 指向前一条。
        let parent = if index == 1 {
            "null".to_string()
        } else {
            format!("\"e{}\"", index - 1)
        };
        body.push_str(&format!(
            "{{\"id\":\"e{index}\",\"parent_id\":{parent},\"message\":{{\"role\":\"user\",\"content\":[{{\"type\":\"text\",\"text\":\"msg-{index}\"}},{{\"type\":\"image\",\"data\":\"QUJD\",\"mimeType\":\"image/png\"}}],\"timestamp\":{index}}},\"timestamp\":{index}}}\n"
        ));
    }
    std::fs::write(&path, &body).unwrap();

    let dir_arg = dir.to_str().unwrap();
    let path_arg = path.to_str().unwrap();
    let dry = rab(
        home.path(),
        &[
            "--json",
            "--session-dir",
            dir_arg,
            "--session",
            path_arg,
            "/session prune-images --keep 1 --dry-run",
        ],
    );
    let json = parse_single_json(&dry);
    assert!(json["text"].as_str().unwrap().contains("dry-run"));
    let untouched = std::fs::read_to_string(&path).unwrap();
    assert_eq!(untouched.matches("\"type\":\"image\"").count(), 3);
    // dry-run 不得写盘，也不得按元数据另建副本（P0-1/P0-4 回归）。
    assert_eq!(
        jsonl_files(&dir).len(),
        1,
        "dry-run created a copy: {:?}",
        jsonl_files(&dir)
    );

    let real = rab(
        home.path(),
        &[
            "--json",
            "--session-dir",
            dir_arg,
            "--session",
            path_arg,
            "/session prune-images --keep 1",
        ],
    );
    let json = parse_single_json(&real);
    assert!(json["text"].as_str().unwrap().contains("清理 2 张"));
    // 仍写回原路径，不产生副本。
    assert_eq!(
        jsonl_files(&dir).len(),
        1,
        "prune created a copy: {:?}",
        jsonl_files(&dir)
    );
    let rewritten = std::fs::read_to_string(&path).unwrap();
    assert_eq!(rewritten.matches("\"type\":\"image\"").count(), 1);
    assert_eq!(rewritten.matches("[图片已清理]").count(), 2);
    assert!(rewritten.contains("msg-3"));
}

/// 相对 `--session-dir` 与相对 `--session` 组合时仍必须写回原文件。
#[test]
fn relative_session_dir_keeps_the_original_file() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join("sessions");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("x.jsonl");
    let mut body =
        String::from("{\"id\":\"rel-1\",\"cwd\":\"/x\",\"createdAt\":\"2026-12-01T00:00:00Z\"}\n");
    for index in 1..=2 {
        // 同一分支：每个条目的 parent 指向前一条。
        let parent = if index == 1 {
            "null".to_string()
        } else {
            format!("\"e{}\"", index - 1)
        };
        body.push_str(&format!(
            "{{\"id\":\"e{index}\",\"parent_id\":{parent},\"message\":{{\"role\":\"user\",\"content\":[{{\"type\":\"text\",\"text\":\"m{index}\"}},{{\"type\":\"image\",\"data\":\"QUJD\",\"mimeType\":\"image/png\"}}],\"timestamp\":{index}}},\"timestamp\":{index}}}\n"
        ));
    }
    std::fs::write(&path, &body).unwrap();

    let output = rab(
        home.path(),
        &[
            "--session-dir",
            "sessions",
            "--session",
            "sessions/x.jsonl",
            "/session prune-images --keep 1",
        ],
    );
    assert!(
        output.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("清理 1 张"),
        "stdout={}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(
        jsonl_files(&dir).len(),
        1,
        "relative dir created a copy: {:?}",
        jsonl_files(&dir)
    );
    let rewritten = std::fs::read_to_string(&path).unwrap();
    assert_eq!(rewritten.matches("\"type\":\"image\"").count(), 1);
}

/// 写入一份把 `deepseek` 指向本地 mock 的配置，便于验证 print 模式的失败契约。
fn write_mock_deepseek_config(home: &Path, port: u16) {
    let dir = home.join(".rab").join("agent");
    std::fs::create_dir_all(&dir).unwrap();
    let models = format!(
        r#"{{"providers":{{"deepseek":{{"name":"Mock","baseUrl":"http://127.0.0.1:{port}","api":"openai-completions","models":[{{"id":"deepseek-flash","name":"Mock Flash","contextWindow":128000,"maxTokens":8192}}]}}}}}}"#
    );
    std::fs::write(dir.join("models.json"), models).unwrap();
    std::fs::write(
        dir.join("auth.json"),
        r#"{"deepseek":{"type":"api_key","key":"test-key"}}"#,
    )
    .unwrap();
}

/// 只服务一个请求并返回指定 HTTP 错误的本地 mock。
fn spawn_http_error_server(status: u16, body: &'static str) -> (u16, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock listener");
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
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
                        if let Some(value) =
                            line.to_ascii_lowercase().strip_prefix("content-length:")
                        {
                            content_length = value.trim().parse().unwrap_or(0);
                        }
                    }
                    let mut request_body = vec![0u8; content_length];
                    let _ = reader.read_exact(&mut request_body);
                    let response = format!(
                        "HTTP/1.1 {status} Mock Error\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(response.as_bytes());
                    let _ = stream.flush();
                    return;
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => return,
            }
        }
    });
    (port, handle)
}

/// P1-25：溢出恢复失败（无可压缩历史）必须非零退出，且 `--json` 只输出一个对象。
#[test]
fn overflow_recovery_failure_exits_nonzero_with_single_json_object() {
    let (port, server) =
        spawn_http_error_server(413, r#"{"error":{"message":"context_length_exceeded"}}"#);
    let home = tempfile::tempdir().unwrap();
    write_mock_deepseek_config(home.path(), port);

    let output = rab(home.path(), &["--json", "--no-session", "hello"]);
    server.join().unwrap();

    assert!(
        !output.status.success(),
        "溢出未恢复时退出码必须非零，stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        stdout.lines().count(),
        1,
        "stdout 必须恰好一行 JSON：{stdout}"
    );
    let json: serde_json::Value =
        serde_json::from_str(stdout.trim()).expect("stdout 不是有效 JSON");
    assert_eq!(json["ok"], false, "json={json}");
    assert!(
        json["error"]
            .as_str()
            .is_some_and(|e| e.contains("上下文溢出")),
        "json={json}"
    );
}

/// P2-32：print 模式提示词被 UserPromptSubmit 拒绝时，仍必须触发 SessionEnd。
#[test]
fn print_prompt_rejection_still_runs_session_end() {
    let home = tempfile::tempdir().unwrap();
    let extensions = home.path().join(".rab").join("agent").join("extensions");
    std::fs::create_dir_all(&extensions).unwrap();
    std::fs::write(
        extensions.join("hooks.rhai"),
        r#"
            fn on_load() {
                let ext = Extension("p2-32-hooks");
                ext.add_user_prompt_hook(|ctx| {
                    if ctx.prompt == "blocked" { "missing ticket" } else { () }
                });
                ext.add_session_end_hook(|ctx| {
                    print("SESSION_END:" + ctx.reason);
                });
                ext
            }
        "#,
    )
    .unwrap();

    let output = rab(home.path(), &["--json", "--no-session", "blocked"]);
    assert!(
        !output.status.success(),
        "拒绝必须非零退出：{:?}",
        output.status.code()
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        stdout.lines().count(),
        1,
        "stdout 必须只有一个 JSON：{stdout}"
    );
    let json: serde_json::Value = serde_json::from_str(stdout.trim()).expect("valid JSON");
    assert_eq!(json["ok"], false);
    assert!(
        json["error"]
            .as_str()
            .unwrap_or_default()
            .contains("missing ticket"),
        "json={json}"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("SESSION_END:print"),
        "拒绝路径也必须运行 SessionEnd；stderr={stderr}"
    );
}
