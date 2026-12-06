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
