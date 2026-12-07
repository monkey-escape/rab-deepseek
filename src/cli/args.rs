//! CLI argument parsing and helper functions for rab.
//!
//! Matches pi's `packages/coding-agent/src/cli/args.ts` for argument parsing
//! and `packages/coding-agent/src/core/agent-session-runtime.ts` for
//! SYSTEM.md / APPEND_SYSTEM.md loading.

use std::path::{Path, PathBuf};

/// Parsed CLI arguments.
#[derive(Debug, Default)]
pub struct CliArgs {
    pub model_override: Option<String>,
    /// Explicit thinking level from `--thinking` (e.g. "low", "high", "max").
    pub thinking_override: Option<String>,
    pub message_parts: Vec<String>,
    /// Image files attached to the initial prompt (`-i` / `--image`, repeatable).
    pub images: Vec<String>,
    pub continue_session: bool,
    pub resume_session: bool,
    pub session_path: Option<String>,
    pub session_id: Option<String>,
    pub fork_source: Option<String>,
    pub export_path: Option<String>,
    pub no_session: bool,
    pub session_name: Option<String>,
    pub session_dir_override: Option<String>,
    /// `-C/--cd`：启动时切换到该目录作为工作区。
    pub cd_path: Option<String>,
    pub no_context_files: bool,
    pub system_prompt_override: Option<String>,
    pub append_system_prompt_override: Option<String>,
    /// Print mode: emit one JSON result object on stdout instead of
    /// streaming plain text.
    pub json_output: bool,
    /// Print mode: bounded goal supervisor.
    pub goal: bool,
    pub goal_verify: Option<String>,
    pub goal_max_iterations: Option<u32>,
    pub goal_checkpoint_every: Option<u32>,
    pub goal_max_cost_usd: Option<f64>,
    pub goal_max_duration_seconds: Option<u64>,
    pub goal_verify_timeout_seconds: Option<u64>,
    /// 参数解析错误（未知参数、缺少取值）；调用方应在启动前报告并退出。
    pub cli_errors: Vec<String>,
}

/// Parse CLI flags from raw argument strings.
pub fn parse_args(args: &[String]) -> CliArgs {
    let mut result = CliArgs::default();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--model" => {
                i += 1;
                if i < args.len() {
                    result.model_override = Some(args[i].clone());
                } else {
                    result.cli_errors.push("参数 --model 缺少取值".into());
                }
            }
            "--thinking" => {
                i += 1;
                if i < args.len() {
                    result.thinking_override = Some(args[i].clone());
                } else {
                    result.cli_errors.push("参数 --thinking 缺少取值".into());
                }
            }
            "-i" | "--image" => {
                i += 1;
                if i < args.len() {
                    // Codex-style: allow comma-separated paths in one flag.
                    result.images.extend(
                        args[i]
                            .split(',')
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string),
                    );
                } else {
                    result
                        .cli_errors
                        .push(format!("参数 {} 缺少取值", args[i - 1]));
                }
            }
            "--json" => {
                result.json_output = true;
            }
            "--goal" => {
                result.goal = true;
            }
            "--goal-verify" => {
                i += 1;
                if i < args.len() {
                    result.goal_verify = Some(args[i].clone());
                } else {
                    result.cli_errors.push("参数 --goal-verify 缺少取值".into());
                }
            }
            "--goal-max-iterations" => {
                i += 1;
                if let Some(raw) = args.get(i) {
                    result.goal_max_iterations =
                        parse_cli_number(raw, "--goal-max-iterations", &mut result.cli_errors);
                } else {
                    result
                        .cli_errors
                        .push("参数 --goal-max-iterations 缺少取值".into());
                }
            }
            "--goal-checkpoint-every" => {
                i += 1;
                if let Some(raw) = args.get(i) {
                    result.goal_checkpoint_every =
                        parse_cli_number(raw, "--goal-checkpoint-every", &mut result.cli_errors);
                } else {
                    result
                        .cli_errors
                        .push("参数 --goal-checkpoint-every 缺少取值".into());
                }
            }
            "--goal-max-cost" => {
                i += 1;
                if let Some(raw) = args.get(i) {
                    result.goal_max_cost_usd =
                        parse_cli_number(raw, "--goal-max-cost", &mut result.cli_errors);
                } else {
                    result
                        .cli_errors
                        .push("参数 --goal-max-cost 缺少取值".into());
                }
            }
            "--goal-max-duration" => {
                i += 1;
                if let Some(raw) = args.get(i) {
                    result.goal_max_duration_seconds =
                        parse_cli_number(raw, "--goal-max-duration", &mut result.cli_errors);
                } else {
                    result
                        .cli_errors
                        .push("参数 --goal-max-duration 缺少取值".into());
                }
            }
            "--goal-verify-timeout" => {
                i += 1;
                if let Some(raw) = args.get(i) {
                    result.goal_verify_timeout_seconds =
                        parse_cli_number(raw, "--goal-verify-timeout", &mut result.cli_errors);
                } else {
                    result
                        .cli_errors
                        .push("参数 --goal-verify-timeout 缺少取值".into());
                }
            }
            "--help" | "-h" => {
                print_help();
                std::process::exit(0);
            }
            "--version" | "-v" => {
                println!("rab {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            "-c" | "--continue" => {
                result.continue_session = true;
            }
            "-r" | "--resume" => {
                result.resume_session = true;
            }
            "--session" => {
                i += 1;
                if i < args.len() {
                    result.session_path = Some(args[i].clone());
                } else {
                    result.cli_errors.push("参数 --session 缺少取值".into());
                }
            }
            "--session-id" => {
                i += 1;
                if i < args.len() {
                    result.session_id = Some(args[i].clone());
                } else {
                    result.cli_errors.push("参数 --session-id 缺少取值".into());
                }
            }
            "--fork" => {
                i += 1;
                if i < args.len() {
                    result.fork_source = Some(args[i].clone());
                } else {
                    result.cli_errors.push("参数 --fork 缺少取值".into());
                }
            }
            "--export" => {
                i += 1;
                if i < args.len() {
                    result.export_path = Some(args[i].clone());
                } else {
                    result.cli_errors.push("参数 --export 缺少取值".into());
                }
            }
            "--no-session" => {
                result.no_session = true;
            }
            "--name" | "-n" => {
                i += 1;
                if i < args.len() {
                    result.session_name = Some(args[i].clone());
                } else {
                    result.cli_errors.push("参数 --name 缺少取值".into());
                }
            }
            "--no-context-files" | "-nc" => {
                result.no_context_files = true;
            }
            "--system-prompt" => {
                i += 1;
                if i < args.len() {
                    result.system_prompt_override = Some(args[i].clone());
                } else {
                    result
                        .cli_errors
                        .push("参数 --system-prompt 缺少取值".into());
                }
            }
            "--append-system-prompt" => {
                i += 1;
                if i < args.len() {
                    result.append_system_prompt_override = Some(args[i].clone());
                } else {
                    result
                        .cli_errors
                        .push("参数 --append-system-prompt 缺少取值".into());
                }
            }
            "-C" | "--cd" => {
                i += 1;
                if i < args.len() {
                    result.cd_path = Some(args[i].clone());
                } else {
                    result.cli_errors.push("参数 --cd 缺少取值".into());
                }
            }
            "--session-dir" => {
                i += 1;
                if i < args.len() {
                    result.session_dir_override = Some(args[i].clone());
                } else {
                    result.cli_errors.push("参数 --session-dir 缺少取值".into());
                }
            }
            other if other.starts_with('-') => {
                result.cli_errors.push(format!("未知参数：{other}"));
            }
            other => {
                result.message_parts.push(other.to_string());
            }
        }
        i += 1;
    }
    result
}

/// Print usage information and supported flags.
fn parse_cli_number<T>(raw: &str, name: &str, errors: &mut Vec<String>) -> Option<T>
where
    T: std::str::FromStr,
{
    match raw.parse::<T>() {
        Ok(value) => Some(value),
        Err(_) => {
            errors.push(format!("参数 {name} 取值无效：{raw}"));
            None
        }
    }
}

/// Goal 子参数必须配合 `--goal`；返回需要报告的中文错误。
pub fn goal_parent_error(args: &CliArgs) -> Option<String> {
    if args.goal {
        return None;
    }
    let mut used = Vec::new();
    if args.goal_verify.is_some() {
        used.push("--goal-verify");
    }
    if args.goal_max_iterations.is_some() {
        used.push("--goal-max-iterations");
    }
    if args.goal_checkpoint_every.is_some() {
        used.push("--goal-checkpoint-every");
    }
    if args.goal_max_cost_usd.is_some() {
        used.push("--goal-max-cost");
    }
    if args.goal_max_duration_seconds.is_some() {
        used.push("--goal-max-duration");
    }
    if args.goal_verify_timeout_seconds.is_some() {
        used.push("--goal-verify-timeout");
    }
    (!used.is_empty()).then(|| format!("{} 需要配合 --goal 使用。", used.join("、")))
}

pub fn print_help() {
    let help = r#"rab — 轻量、可扩展的 Rust 编码代理。

用法：
  rab [选项] [<消息>...]
  rab generate-models
  rab sync-models [--provider <id>] [--path <file>] [--add-new] [--dry-run]

选项：
  --model <模型>               覆盖模型：裸 id（"deepseek-v4-pro"）或
                               供应商限定（"deepseek/deepseek-v4-pro"）
  --thinking <档位>            思考强度：max、high、medium、low 或 off
                               （按模型支持的档位校验）
  -i, --image <路径>           给提示词附加图片（可重复或逗号分隔；
                               PNG/JPEG/GIF/WebP）
  --json                       打印模式：在 stdout 输出单个 JSON 结果对象
                               （文本、思考、用量、工具调用、停止原因）
  --goal                       打印模式：启用有界目标自驱（需 --goal-verify）
  --goal-verify <命令>         完成判定命令；退出码 0 才算完成
  --goal-max-iterations <n>    最大轮数（默认 28，上限 50）
  --goal-checkpoint-every <n>  TUI 每 N 轮暂停；打印模式忽略
  --goal-max-cost <USD>        单目标费用上限（0=不限）
  --goal-max-duration <秒>     单目标总时长（0=不限）
  --goal-verify-timeout <秒>   单次验证超时（默认 900）
  -c, --continue               继续最近的会话
  -r, --resume                 选择要恢复的会话
  --session <路径|id>          使用指定会话文件或部分 UUID
  --session-id <id>            使用精确的项目会话 ID，不存在则创建
  --fork <路径|id>             将会话 fork 为新会话
  --export <文件>              导出会话为 HTML（或指定 .jsonl 路径）
  --no-session                 不保存会话（临时）
  -n, --name <名称>            设置会话显示名称
  --no-context-files, -nc      禁用 AGENTS.md / CLAUDE.md 发现
  --system-prompt <文本>       覆盖系统提示词
  --append-system-prompt <文本> 追加到系统提示词
  --session-dir <目录>         会话存储目录
  -C, --cd <目录>              切换到该目录作为工作区（也可直接 rab <路径>）
  -h, --help                   显示本帮助
  -v, --version                显示版本

示例：
  rab                           交互模式
  rab "列出所有 .rs 文件"       交互模式并附带初始提示
  rab ./subproject              以该目录为工作区打开交互模式
  rab ./subproject "修复问题"   切换工作区并发送提示词
  rab -C ../other               显式切换工作区（目录名不必像路径）
  rab -c "我们刚才聊了什么？"   继续上一个会话
  rab -n "重构" "修复这个问题"  带消息的命名会话
  rab --model deepseek-v4-pro "修复这个问题"  指定模型
  rab --thinking low "修复这个问题"  最快、最省钱的 DeepSeek 档位
  rab --json "总结 README"      面向脚本/CI 的结构化结果
  rab --goal --goal-verify "cargo test" "修复测试"
                               有界自驱到验证命令通过（默认最多 28 轮）
  rab -i screenshot.png "这个报错什么意思？"
                               给打印模式提示附加图片
  rab --image a.png,b.png "对比这两张图"
  rab generate-models           生成模型定义
  rab sync-models --provider deepseek --dry-run  预览线上元数据差异
"#;
    print!("{help}");
}

/// Get the agent config directory (~/.rab/agent).
pub fn get_agent_dir() -> PathBuf {
    directories::BaseDirs::new()
        .map(|d| d.home_dir().join(".rab").join("agent"))
        .unwrap_or_else(|| PathBuf::from("/tmp/.rab/agent"))
}

/// Load SYSTEM.md: project `.rab/SYSTEM.md` first, then global `~/.rab/agent/SYSTEM.md`.
pub fn load_system_md(cwd: &Path, agent_dir: &Path) -> Option<String> {
    let project_path = cwd.join(".rab").join("SYSTEM.md");
    if project_path.exists() {
        return std::fs::read_to_string(&project_path).ok();
    }
    let global_path = agent_dir.join("SYSTEM.md");
    if global_path.exists() {
        return std::fs::read_to_string(&global_path).ok();
    }
    None
}

/// Load APPEND_SYSTEM.md: project `.rab/APPEND_SYSTEM.md` first, then global.
pub fn load_append_system_md(cwd: &Path, agent_dir: &Path) -> Option<String> {
    let project_path = cwd.join(".rab").join("APPEND_SYSTEM.md");
    if project_path.exists() {
        return std::fs::read_to_string(&project_path).ok();
    }
    let global_path = agent_dir.join("APPEND_SYSTEM.md");
    if global_path.exists() {
        return std::fs::read_to_string(&global_path).ok();
    }
    None
}

/// Format a context file path for display, pi-style:
/// - Show path relative to cwd if under cwd
/// - Otherwise replace home directory with `~/`
pub fn format_context_path(path: &Path, cwd: &Path) -> String {
    // Try relative to cwd first
    if let Ok(rel) = path.strip_prefix(cwd) {
        return rel.to_string_lossy().to_string();
    }
    // Replace home dir with ~/
    if let Some(home) = directories::BaseDirs::new().map(|d| d.home_dir().to_path_buf())
        && let Ok(rel) = path.strip_prefix(&home)
    {
        return format!("~/{}", rel.display());
    }
    // Try parent of cwd (for subdirectory cases)
    if let Some(parent) = cwd.parent()
        && let Ok(rel) = path.strip_prefix(parent)
    {
        return format!("..{}{}", std::path::MAIN_SEPARATOR_STR, rel.display());
    }
    // Fallback: absolute path
    path.to_string_lossy().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_args_empty() {
        let args = parse_args(&[]);
        assert!(args.message_parts.is_empty());
        assert!(!args.continue_session);
        assert!(args.model_override.is_none());
    }

    #[test]
    fn parse_args_model_override() {
        let args = parse_args(&["--model".into(), "anthropic/claude-4".into()]);
        assert_eq!(args.model_override.unwrap(), "anthropic/claude-4");
    }

    #[test]
    fn parse_args_continue_flags() {
        let args = parse_args(&["-c".into()]);
        assert!(args.continue_session);

        let args = parse_args(&["--continue".into()]);
        assert!(args.continue_session);

        let args = parse_args(&["-r".into()]);
        assert!(args.resume_session);

        let args = parse_args(&["--resume".into()]);
        assert!(args.resume_session);
    }

    #[test]
    fn parse_args_session_path() {
        let args = parse_args(&["--session".into(), "/tmp/mysession.jsonl".into()]);
        assert_eq!(args.session_path.unwrap(), "/tmp/mysession.jsonl");
    }

    #[test]
    fn parse_args_session_id() {
        let args = parse_args(&["--session-id".into(), "abc-123".into()]);
        assert_eq!(args.session_id.unwrap(), "abc-123");
    }

    #[test]
    fn parse_args_fork() {
        let args = parse_args(&["--fork".into(), "abc-123".into()]);
        assert_eq!(args.fork_source.unwrap(), "abc-123");
    }

    #[test]
    fn parse_args_no_session() {
        let args = parse_args(&["--no-session".into()]);
        assert!(args.no_session);
    }

    #[test]
    fn parse_args_name() {
        let args = parse_args(&["-n".into(), "my-session".into()]);
        assert_eq!(args.session_name.unwrap(), "my-session");

        let args = parse_args(&["--name".into(), "other".into()]);
        assert_eq!(args.session_name.unwrap(), "other");
    }

    #[test]
    fn parse_args_no_context_files() {
        let args = parse_args(&["--no-context-files".into()]);
        assert!(args.no_context_files);

        let args = parse_args(&["-nc".into()]);
        assert!(args.no_context_files);
    }

    #[test]
    fn parse_args_system_prompt() {
        let args = parse_args(&["--system-prompt".into(), "be concise".into()]);
        assert_eq!(args.system_prompt_override.unwrap(), "be concise");
    }

    #[test]
    fn parse_args_append_system_prompt() {
        let args = parse_args(&["--append-system-prompt".into(), "extra instructions".into()]);
        assert_eq!(
            args.append_system_prompt_override.unwrap(),
            "extra instructions"
        );
    }

    #[test]
    fn parse_args_session_dir() {
        let args = parse_args(&["--session-dir".into(), "/tmp/sessions".into()]);
        assert_eq!(args.session_dir_override.unwrap(), "/tmp/sessions");
    }

    #[test]
    fn parse_args_message_parts() {
        let args = parse_args(&["hello".into(), "world".into()]);
        assert_eq!(args.message_parts, vec!["hello", "world"]);
    }

    #[test]
    fn parse_args_mixed_flags_and_message() {
        let args = parse_args(&[
            "--model".into(),
            "claude-4".into(),
            "list".into(),
            "files".into(),
        ]);
        assert_eq!(args.model_override.unwrap(), "claude-4");
        assert_eq!(args.message_parts, vec!["list", "files"]);
    }

    #[test]
    fn parse_args_thinking_flag() {
        let args = parse_args(&["--thinking".into(), "max".into(), "hi".into()]);
        assert_eq!(args.thinking_override.as_deref(), Some("max"));
        assert_eq!(args.message_parts, vec!["hi"]);
    }

    #[test]
    fn parse_args_thinking_without_value_reports_error() {
        let args = parse_args(&["--thinking".into()]);
        assert_eq!(args.thinking_override, None);
        assert_eq!(args.cli_errors, vec!["参数 --thinking 缺少取值"]);
    }

    #[test]
    fn parse_args_json_flag() {
        let args = parse_args(&["--json".into(), "hi".into()]);
        assert!(args.json_output);
        assert_eq!(args.message_parts, vec!["hi"]);
    }

    #[test]
    fn parse_args_goal_flags() {
        let args = parse_args(&[
            "--goal".into(),
            "--goal-verify".into(),
            "cargo test".into(),
            "--goal-max-iterations".into(),
            "5".into(),
            "--goal-checkpoint-every".into(),
            "0".into(),
            "--goal-max-cost".into(),
            "2.5".into(),
            "--goal-max-duration".into(),
            "60".into(),
            "--goal-verify-timeout".into(),
            "30".into(),
            "修复".into(),
        ]);
        assert!(args.goal);
        assert_eq!(args.goal_verify.as_deref(), Some("cargo test"));
        assert_eq!(args.goal_max_iterations, Some(5));
        assert_eq!(args.goal_checkpoint_every, Some(0));
        assert_eq!(args.goal_max_cost_usd, Some(2.5));
        assert_eq!(args.goal_max_duration_seconds, Some(60));
        assert_eq!(args.goal_verify_timeout_seconds, Some(30));
        assert_eq!(args.message_parts, vec!["修复"]);
        assert!(args.cli_errors.is_empty());
    }

    #[test]
    fn parse_args_goal_invalid_number_reports_error() {
        let args = parse_args(&[
            "--goal".into(),
            "--goal-max-iterations".into(),
            "abc".into(),
            "修复".into(),
        ]);
        assert_eq!(args.goal_max_iterations, None);
        assert!(
            args.cli_errors
                .iter()
                .any(|error| error.contains("--goal-max-iterations")),
            "{:?}",
            args.cli_errors
        );
    }

    #[test]
    fn goal_subflags_require_goal_parent() {
        let args = parse_args(&[
            "--goal-max-cost".into(),
            "2".into(),
            "--goal-verify-timeout".into(),
            "30".into(),
            "hi".into(),
        ]);
        let message = goal_parent_error(&args).expect("sub-flags without --goal must error");
        assert!(message.contains("--goal-max-cost"));
        assert!(message.contains("--goal-verify-timeout"));
        assert!(message.contains("--goal"));

        let args = parse_args(&[
            "--goal".into(),
            "--goal-verify".into(),
            "true".into(),
            "hi".into(),
        ]);
        assert!(goal_parent_error(&args).is_none());
    }

    #[test]
    fn parse_args_unknown_flag_reports_error() {
        let args = parse_args(&["--unknown-flag".into(), "value".into(), "hello".into()]);
        assert_eq!(args.cli_errors, vec!["未知参数：--unknown-flag"]);
        // 未知参数不再被静默吞掉；后续 token 仍按提示词处理，但进程会因
        // cli_errors 在启动前退出。
        assert_eq!(args.message_parts, vec!["value", "hello"]);
    }

    #[test]
    fn parse_args_image_flags() {
        let args = parse_args(&[
            "-i".into(),
            "shot.png".into(),
            "--image".into(),
            "a.png,b.jpg".into(),
            "描述".into(),
        ]);
        assert_eq!(args.images, vec!["shot.png", "a.png", "b.jpg"]);
        assert_eq!(args.message_parts, vec!["描述"]);
    }

    #[test]
    fn parse_args_image_without_value_reports_error() {
        let args = parse_args(&["--image".into()]);
        assert!(args.images.is_empty());
        assert_eq!(args.cli_errors, vec!["参数 --image 缺少取值"]);
    }

    #[test]
    fn parse_args_model_without_value_reports_error() {
        let args = parse_args(&["--model".into()]);
        assert_eq!(args.cli_errors, vec!["参数 --model 缺少取值"]);
    }

    #[test]
    fn format_context_path_relative_to_cwd() {
        let path = Path::new("/project/sub/AGENTS.md");
        let cwd = Path::new("/project");
        let result = format_context_path(path, cwd);
        assert_eq!(result, "sub/AGENTS.md");
    }

    #[test]
    fn format_context_path_absolute_fallback() {
        let path = Path::new("/some/other/path");
        let cwd = Path::new("/project");
        let result = format_context_path(path, cwd);
        // Falls through to parent check: cwd.parent() = "/", path starts with "/"
        assert!(result.ends_with("some/other/path"));
    }

    #[test]
    fn format_context_path_with_parent() {
        let path = Path::new("/project/sibling/file.md");
        let cwd = Path::new("/project/sub");
        let result = format_context_path(path, cwd);
        assert_eq!(result, "../sibling/file.md");
    }

    #[test]
    fn get_agent_dir_returns_something() {
        let dir = get_agent_dir();
        assert!(dir.ends_with(".rab/agent"));
    }
}
