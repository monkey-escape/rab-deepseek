//! 离线 CLI 冒烟测试：只覆盖不触网、可重复的契约与失败路径。

use std::path::Path;
use std::process::{Command, Output};

fn rab(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rab"))
        .args(args)
        .current_dir(home)
        .env("HOME", home)
        .env_remove("RAB_LOG")
        .env_remove("DEEPSEEK_API_KEY")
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
    for command in ["/session", "/cache-stats", "/memory"] {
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
        body.push_str(&format!(
            "{{\"id\":\"e{index}\",\"parent_id\":null,\"message\":{{\"role\":\"user\",\"content\":[{{\"type\":\"text\",\"text\":\"msg-{index}\"}},{{\"type\":\"image\",\"data\":\"QUJD\",\"mimeType\":\"image/png\"}}],\"timestamp\":{index}}},\"timestamp\":{index}}}\n"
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
        body.push_str(&format!(
            "{{\"id\":\"e{index}\",\"parent_id\":null,\"message\":{{\"role\":\"user\",\"content\":[{{\"type\":\"text\",\"text\":\"m{index}\"}},{{\"type\":\"image\",\"data\":\"QUJD\",\"mimeType\":\"image/png\"}}],\"timestamp\":{index}}},\"timestamp\":{index}}}\n"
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
