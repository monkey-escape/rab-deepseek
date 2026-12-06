use crate::agent::ui::theme::color;
use crate::extension::Cancel;
use crate::extension::{BeforeToolCallResult, ToolDefinition, ToolRenderContext, ToolRenderer};
use crate::tui::Style;
use crate::tui::components::StyledSegment;
use crate::tui::visual_truncate::truncate_to_visual_lines;
use crate::tui::{Component, Theme};
use crate::util::truncate::{DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES, TruncatedBy, truncate_tail};
use async_trait::async_trait;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;
use tokio::sync::{Mutex as TokioMutex, mpsc::UnboundedSender};
use yoagent::types::{AgentTool, Content, ToolContext, ToolError, ToolResult};

// ── BashOperations (pluggable) ────────────────────────────────────

/// Pluggable operations for the bash tool (matching pi's BashOperations).
/// Override these to delegate command execution to remote systems (for example SSH).
#[async_trait]
pub trait BashOperations: Send + Sync {
    /// Execute a command and stream output via the sender.
    /// Returns the exit code (0 = success, non-zero = error, None = killed).
    async fn exec(
        &self,
        command: &str,
        cwd: &Path,
        on_data: UnboundedSender<String>,
        signal: Option<&Cancel>,
        timeout: Option<u64>,
        env: Option<HashMap<String, String>>,
    ) -> Result<Option<i32>, anyhow::Error>;
}

/// Pluggable options for the bash tool.
#[derive(Clone, Default)]
pub struct BashToolOptions {
    /// Custom operations for command execution. Default: local shell.
    pub operations: Option<Arc<dyn BashOperations>>,
    /// Command prefix prepended to every command (for example shell setup commands).
    pub command_prefix: Option<String>,
    /// Optional explicit shell path from settings.
    pub shell_path: Option<String>,
}

/// Create a ToolDefinition for the bash tool.
pub(crate) fn make_bash_tool(
    cwd: PathBuf,
    shell_path: Option<String>,
    command_prefix: Option<String>,
    operations: Option<Arc<dyn BashOperations>>,
) -> ToolDefinition {
    ToolDefinition {
        tool: Box::new(BashTool {
            cwd,
            shell_path,
            command_prefix,
            operations,
        }),
        snippet: "执行 zsh 命令（ls、grep、find 等）",
        guidelines: &[],
        prepare_arguments: None,
        before_tool_call: Some(deny_destructive_command),
        after_tool_call: None,
        renderer: Some(std::sync::Arc::new(BashRenderer)),
    }
}

struct BashTool {
    cwd: PathBuf,
    shell_path: Option<String>,
    command_prefix: Option<String>,
    operations: Option<Arc<dyn BashOperations>>,
}

// ── Constants ────────────────────────────────────────────────────

// 截断上限来自 `util::truncate`，与 read/grep/find 共用。
const BASH_TEMP_FILE_PREFIX: &str = "rab-bash";

/// Maximum age before stale temp files are cleaned up (24 hours).
const TEMP_FILE_MAX_AGE_SECS: u64 = 24 * 60 * 60;

/// Grace period after child exit (ms) — matching pi's EXIT_STDIO_GRACE_MS.
/// Detached descendants may keep stdout/stderr pipes open; we poll until idle.
const EXIT_STDIO_GRACE_MS: u64 = 100;

// ── Shell resolution (matching pi's getShellConfig) ──────────────

/// Shell configuration: which shell binary to use and how to pass commands.
struct ShellConfig {
    shell: String,
    args: Vec<String>,
}

/// Resolve the shell to use for command execution (Linux/zsh specialized).
/// Resolution order:
/// 1. User-specified shell_path (from BashTool.shell_path)
/// 2. `zsh` on PATH (via `which zsh`)
/// 3. Fallback to plain `zsh` (spawn error surfaces if zsh is absent)
fn resolve_shell(shell_path: Option<&str>) -> ShellConfig {
    if let Some(path) = shell_path {
        return ShellConfig {
            shell: path.to_string(),
            args: vec!["-c".to_string()],
        };
    }

    // Try `which zsh`
    #[cfg(unix)]
    {
        if let Ok(output) = std::process::Command::new("which")
            .arg("zsh")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .output()
            && output.status.success()
        {
            let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if !path.is_empty() && std::path::Path::new(&path).exists() {
                return ShellConfig {
                    shell: path,
                    args: vec!["-c".to_string()],
                };
            }
        }
    }

    // Fallback to zsh on PATH
    ShellConfig {
        shell: "zsh".to_string(),
        args: vec!["-c".to_string()],
    }
}

// ── Helpers ──────────────────────────────────────────────────────

/// Kill a process group by its leader PID.
#[cfg(unix)]
pub(crate) fn kill_process_group(pid: u32) {
    if pid > 0 {
        let _ = std::process::Command::new("kill")
            .arg("--")
            .arg(format!("-{}", pid))
            .status();
    }
}

#[cfg(not(unix))]
pub(crate) fn kill_process_group(pid: u32) {
    let _ = pid;
}

/// Spawn a bash command with process group setup for clean cancellation.
pub(crate) fn spawn_bash_command(
    command: &str,
    cwd: &std::path::Path,
    shell_path: Option<&str>,
) -> std::io::Result<tokio::process::Child> {
    let shell_cfg = resolve_shell(shell_path);

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let mut std_cmd = std::process::Command::new(&shell_cfg.shell);
        std_cmd.args(&shell_cfg.args).arg(command).current_dir(cwd);
        unsafe {
            std_cmd.pre_exec(|| {
                libc::setpgid(0, 0);
                Ok(())
            });
        }
        let mut tokio_cmd = tokio::process::Command::from(std_cmd);
        tokio_cmd
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
    }
    #[cfg(not(unix))]
    {
        tokio::process::Command::new(&shell_cfg.shell)
            .args(&shell_cfg.args)
            .arg(command)
            .current_dir(cwd)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
    }
}

/// Sanitize binary output for display/storage (matching pi's sanitizeBinaryOutput + stripAnsi).
pub(crate) fn sanitize_output(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut in_escape = false;
    for c in text.chars() {
        if in_escape {
            if c == '\x1b' || c == '\u{9b}' {
                continue;
            }
            if c.is_ascii_alphabetic() || c == '~' {
                in_escape = false;
            }
            continue;
        }
        if c == '\x1b' || c == '\u{9b}' {
            in_escape = true;
            continue;
        }
        let code = c as u32;
        if code <= 0x1f && code != 0x09 && code != 0x0a && code != 0x0d {
            continue;
        }
        if (0xfff9..=0xfffb).contains(&code) {
            continue;
        }
        result.push(c);
    }
    result
}

// ── Destructive command guard ────────────────────────────────────

/// 内置兜底：拒绝明显不可逆的破坏性命令。
///
/// 只覆盖“几乎不可能是本意”的少数模式：根目录/家目录递归强删、格式化块设备、
/// 直接写块设备、根目录递归 chmod 777、强推 main/master。不是权限引擎。
///
/// 局限：不解析子 shell、反引号、`&` 后台任务，也不会剥离所有包装命令；
/// 漏网命令由模型/用户自行负责。
pub(crate) fn deny_destructive_command(args: &serde_json::Value) -> Option<BeforeToolCallResult> {
    let command = args.get("command")?.as_str()?;
    let reason = detect_destructive(command)?;
    Some(BeforeToolCallResult {
        block: true,
        reason: format!("已拦截破坏性命令（{reason}）。如确需执行，请在终端手动运行：\n{command}"),
    })
}

fn detect_destructive(command: &str) -> Option<&'static str> {
    for segment in split_command_segments(command) {
        let tokens: Vec<&str> = segment.split_whitespace().collect();
        let tokens = strip_command_prefixes(tokens);
        let Some((program, args)) = tokens.split_first() else {
            continue;
        };
        let reason = if *program == "rm" && rm_targets_root(args) {
            Some("递归强制删除根目录/家目录")
        } else if program.starts_with("mkfs") && args.iter().any(|a| a.starts_with("/dev/")) {
            Some("格式化块设备")
        } else if *program == "dd" && args.iter().any(|a| a.starts_with("of=/dev/")) {
            Some("直接写入块设备")
        } else if *program == "chmod" && chmod_root_dangerous(args) {
            Some("对根目录递归 chmod 777")
        } else if *program == "git" && git_force_push_protected(args) {
            Some("强制推送 main/master")
        } else {
            None
        };
        if reason.is_some() {
            return reason;
        }
    }
    None
}

/// 按 `&&`、`||`、`;`、`|`、换行拆成独立命令段（只按 ASCII 字节判断）。
fn split_command_segments(command: &str) -> Vec<&str> {
    let bytes = command.as_bytes();
    let mut segments = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        let is_two = i + 1 < bytes.len()
            && ((bytes[i] == b'&' && bytes[i + 1] == b'&')
                || (bytes[i] == b'|' && bytes[i + 1] == b'|'));
        if is_two {
            segments.push(&command[start..i]);
            i += 2;
            start = i;
        } else if bytes[i] == b';' || bytes[i] == b'|' || bytes[i] == b'\n' {
            segments.push(&command[start..i]);
            i += 1;
            start = i;
        } else {
            i += 1;
        }
    }
    segments.push(&command[start..]);
    segments
}

fn is_env_assignment(token: &str) -> bool {
    match token.split_once('=') {
        Some((name, _)) if !name.is_empty() => {
            name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        }
        _ => false,
    }
}

/// 剥离常见包装：`VAR=1 cmd`、`sudo`、`env`、`timeout 5`、`nice -n 5` 等。
fn strip_command_prefixes(mut tokens: Vec<&str>) -> Vec<&str> {
    while let Some(first) = tokens.first().copied() {
        if is_env_assignment(first) {
            tokens.remove(0);
            continue;
        }
        match first {
            "env" => {
                tokens.remove(0);
                while tokens.first().is_some_and(|t| is_env_assignment(t)) {
                    tokens.remove(0);
                }
            }
            "sudo" => {
                tokens.remove(0);
                while let Some(token) = tokens.first().copied() {
                    if !token.starts_with('-') {
                        break;
                    }
                    tokens.remove(0);
                    // `sudo -u user` / `-g group` 带一个参数。
                    if (token == "-u" || token == "-g") && !tokens.is_empty() {
                        tokens.remove(0);
                    }
                }
            }
            "command" | "exec" | "nohup" | "time" => {
                tokens.remove(0);
            }
            "timeout" => {
                tokens.remove(0);
                // 选项可带独立参数（`-s KILL`、`-k 5`），也可能是 `--signal=KILL`
                // 形式；全部跳过后再移除必需的时长参数，否则时长会被当成程序名。
                while let Some(token) = tokens.first().copied() {
                    if matches!(token, "-s" | "--signal" | "-k" | "--kill-after") {
                        tokens.remove(0);
                        if !tokens.is_empty() {
                            tokens.remove(0);
                        }
                    } else if token.starts_with('-') {
                        tokens.remove(0);
                    } else {
                        break;
                    }
                }
                if !tokens.is_empty() {
                    tokens.remove(0);
                }
            }
            "nice" => {
                tokens.remove(0);
                // `-n 5`、`--adjustment=5`、`-5`、裸 `5` 都是 nice 的增量参数。
                while let Some(token) = tokens.first().copied() {
                    if token == "-n" || token == "--adjustment" {
                        tokens.remove(0);
                        if !tokens.is_empty() {
                            tokens.remove(0);
                        }
                    } else if token.starts_with('-')
                        || token.chars().next().is_some_and(|c| c.is_ascii_digit())
                    {
                        // 选项（含 `-5`）或裸增量 `5`。
                        tokens.remove(0);
                    } else {
                        break;
                    }
                }
            }
            "ionice" | "stdbuf" => {
                tokens.remove(0);
                while tokens.first().is_some_and(|t| t.starts_with('-')) {
                    tokens.remove(0);
                }
            }
            _ => break,
        }
    }
    tokens
}

fn rm_targets_root(args: &[&str]) -> bool {
    let mut recursive = false;
    let mut force = false;
    let mut targets = Vec::new();
    for arg in args {
        if let Some(flags) = arg.strip_prefix('-') {
            if flags.is_empty() {
                // 单独的 "-" 是目标。
                targets.push(*arg);
                continue;
            }
            recursive |= flags.chars().any(|c| c == 'r' || c == 'R') || flags.contains("recursive");
            force |= flags.chars().any(|c| c == 'f') || flags.contains("force");
        } else {
            targets.push(*arg);
        }
    }
    recursive
        && force
        && targets.iter().any(|t| {
            matches!(
                *t,
                "/" | "/*"
                    | "~"
                    | "~/"
                    | "~/*"
                    | "$HOME"
                    | "$HOME/"
                    | "$HOME/*"
                    | "${HOME}"
                    | "${HOME}/"
                    | "${HOME}/*"
            )
        })
}

fn chmod_root_dangerous(args: &[&str]) -> bool {
    let recursive = args.iter().any(|a| {
        a.strip_prefix('-')
            .is_some_and(|f| f.chars().any(|c| c == 'R') || f.contains("recursive"))
    });
    let permissive = args.iter().any(|a| *a == "777" || *a == "0777");
    let root = args.iter().any(|a| *a == "/" || *a == "/*");
    recursive && permissive && root
}

fn git_force_push_protected(args: &[&str]) -> bool {
    if args.first().copied() != Some("push") {
        return false;
    }
    // 精确匹配 `--force` / `-f`：`--force-with-lease` 不算。
    let forced = args.iter().skip(1).any(|a| *a == "--force" || *a == "-f");
    if !forced {
        return false;
    }
    args.iter()
        .skip(1)
        .any(|a| !a.starts_with('-') && is_protected_ref(a))
}

fn is_protected_ref(reference: &str) -> bool {
    let reference = reference.trim_start_matches('+');
    let branch = reference.rsplit(':').next().unwrap_or(reference);
    let branch = branch.trim_start_matches("refs/heads/");
    matches!(branch, "main" | "master")
}

// ── Result formatting ────────────────────────────────────────────

// tail 截断由 `crate::util::truncate::truncate_tail` 提供。

fn finish_bash_execution(
    combined: &str,
    exit_code: i32,
    cancelled: bool,
    timed_out: Option<u64>,
    ctx: &ToolContext,
) -> std::result::Result<ToolResult, ToolError> {
    let trunc = truncate_tail(combined, DEFAULT_MAX_LINES, DEFAULT_MAX_BYTES);

    let mut result_text = if trunc.content.is_empty() {
        "(无输出)".to_string()
    } else {
        trunc.content.clone()
    };

    // Save full output to temp file if truncated
    let full_output_path = if trunc.truncated {
        let tmp_dir = temp_output_dir();
        let _ = std::fs::create_dir_all(&tmp_dir);
        let tmp_path = tmp_dir.join(format!("{}.log", uuid::Uuid::new_v4()));
        let saved = std::fs::write(&tmp_path, combined).ok().map(|_| {
            cleanup_stale_temp_files();
            tmp_path
        });

        let start_line = trunc.total_lines - trunc.output_lines + 1;
        let end_line = trunc.total_lines;

        let notice = if trunc.truncated_by == Some(TruncatedBy::Lines) {
            format!(
                "\n\n[显示第 {}-{} 行，共 {} 行。完整输出：{}]",
                start_line,
                end_line,
                trunc.total_lines,
                saved
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_default()
            )
        } else {
            format!(
                "\n\n[显示第 {}-{} 行，共 {} 行（{} 上限）。完整输出：{}]",
                start_line,
                end_line,
                trunc.total_lines,
                crate::builtin::format_size(DEFAULT_MAX_BYTES),
                saved
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_default()
            )
        };
        result_text.push_str(&notice);
        saved
    } else {
        None
    };

    // Build structured details
    let details = if trunc.truncated || full_output_path.is_some() {
        Some(serde_json::json!({
            "truncation": {
                "truncated": trunc.truncated,
                "truncatedBy": trunc.truncated_by.map(TruncatedBy::as_str),
                "totalLines": trunc.total_lines,
                "outputLines": trunc.output_lines,
                "outputBytes": trunc.output_bytes,
                "lastLinePartial": trunc.last_line_partial,
                "maxLines": DEFAULT_MAX_LINES,
                "maxBytes": DEFAULT_MAX_BYTES,
            },
            "fullOutputPath": full_output_path.as_ref().map(|p| p.display().to_string()),
        }))
    } else {
        None
    };

    let final_output = if cancelled {
        format_status_output(&result_text, "命令已中止")
    } else if let Some(secs) = timed_out {
        format_status_output(&result_text, &format!("命令在 {} 秒后超时", secs))
    } else if exit_code != 0 {
        format_status_output(&result_text, &format!("命令以退出码 {} 结束", exit_code))
    } else {
        emit_update(ctx, result_text.clone(), details.clone());
        return Ok(into_tool_result(result_text, details));
    };

    emit_update(ctx, final_output.clone(), details.clone());
    Err(ToolError::Failed(final_output))
}

// ── Bash execution helpers (was AgentTool impl, now in yoagent) ──

// ── Bash tool renderer ───────────────────────────────────────────

struct BashRenderer;

impl ToolRenderer for BashRenderer {
    fn render_call(
        &self,
        args: &serde_json::Value,
        theme: &dyn Theme,
        _ctx: &ToolRenderContext,
    ) -> Box<dyn Component> {
        let cmd = args
            .get("command")
            .and_then(|v| v.as_str())
            .unwrap_or("...");
        let timeout = args.get("timeout").and_then(|v| v.as_i64());

        let mut segments = Vec::new();
        segments.push(StyledSegment {
            text: format!("$ {}", cmd),
            style: Some(
                Style::new()
                    .fg(theme.fg_ansi(color::ToolTitle).to_string())
                    .bold(),
            ),
        });
        if let Some(t) = timeout {
            segments.push(StyledSegment {
                text: format!(" (timeout {}s)", t),
                style: Some(Style::new().fg(theme.fg_ansi(color::Muted).to_string())),
            });
        }
        if args
            .get("background")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        {
            segments.push(StyledSegment {
                text: " (后台)".to_string(),
                style: Some(Style::new().fg(theme.fg_ansi(color::Muted).to_string())),
            });
        }

        std::boxed::Box::new(crate::tui::components::Text::from_segments(
            segments, 0, 0, None,
        ))
    }

    fn render_result(
        &self,
        content: &str,
        theme: &dyn Theme,
        ctx: &ToolRenderContext,
    ) -> Option<Box<dyn Component>> {
        let clean = strip_context_truncation_footer(content)
            .trim_end()
            .to_string();
        let all_lines: Vec<&str> = clean.lines().collect();

        if all_lines.is_empty() || (all_lines.len() == 1 && all_lines[0].is_empty()) {
            return None;
        }

        // Need width for truncation — use a reasonable default, the
        // Container will re-render with actual width through the tree.
        let preview_width = 80;
        let preview_count = 5;
        let (preview_lines, hidden_line_count) = if ctx.expanded {
            (all_lines.clone(), 0)
        } else {
            truncate_to_visual_lines(&all_lines, preview_width, preview_count)
        };

        let mut container = crate::tui::container::Container::new();

        // Pre-compute styles
        let muted_style = Style::new().fg(theme.fg_ansi(color::Muted).to_string());
        let dim_style = Style::new().fg(theme.fg_ansi(color::Dim).to_string());
        let warning_style = Style::new().fg(theme.fg_ansi(color::Warning).to_string());
        let output_fg_key = if ctx.is_error { "error" } else { "toolOutput" };
        let output_style = Style::new().fg(theme.fg_ansi(output_fg_key).to_string());

        // ── Preview hint ──
        if !ctx.expanded && hidden_line_count > 0 {
            if ctx.expand_key.is_empty() {
                container.add_child(std::boxed::Box::new(crate::tui::components::Text::new(
                    format!("... {} earlier lines", hidden_line_count),
                    0,
                    0,
                    Some(muted_style.clone()),
                )));
            } else {
                let hint_segments = vec![
                    StyledSegment {
                        text: format!("... ({} earlier lines, ", hidden_line_count),
                        style: Some(muted_style.clone()),
                    },
                    StyledSegment {
                        text: ctx.expand_key.clone(),
                        style: Some(dim_style.clone()),
                    },
                    StyledSegment {
                        text: " 展开)".to_string(),
                        style: Some(muted_style.clone()),
                    },
                ];
                container.add_child(std::boxed::Box::new(
                    crate::tui::components::Text::from_segments(hint_segments, 0, 0, None),
                ));
            }
        }

        // ── Output lines ──
        for line in &preview_lines {
            if line.is_empty() {
                container.add_child(std::boxed::Box::new(crate::tui::components::Text::new(
                    String::new(),
                    0,
                    0,
                    None,
                )));
            } else {
                container.add_child(std::boxed::Box::new(crate::tui::components::Text::new(
                    line.to_string(),
                    0,
                    0,
                    Some(output_style.clone()),
                )));
            }
        }

        // ── Duration ──
        if let Some(secs) = ctx.duration_secs {
            let is_complete = ctx.exit_code.is_some() || ctx.cancelled;
            let label = if is_complete { "Took" } else { "Elapsed" };
            container.add_child(std::boxed::Box::new(crate::tui::components::Text::new(
                format!("{} {:.1}s", label, secs),
                0,
                0,
                Some(muted_style.clone()),
            )));
        }

        // ── Truncation warning ──
        if ctx.was_truncated {
            let warning_text = if let Some(ref path) = ctx.full_output_path {
                format!("输出已截断。完整输出：{}", path)
            } else {
                "输出已截断。".to_string()
            };
            container.add_child(std::boxed::Box::new(crate::tui::components::Text::new(
                warning_text,
                0,
                0,
                Some(warning_style.clone()),
            )));
        }

        if container.is_empty() {
            None
        } else {
            Some(std::boxed::Box::new(container))
        }
    }
}

fn strip_context_truncation_footer(output: &str) -> String {
    let lines: Vec<&str> = output.lines().collect();
    if lines.len() < 3 {
        return output.to_string();
    }
    let last = lines.last().map_or("", |v| v).trim();
    if last.starts_with('[') && (last.contains("显示第")) && last.contains("完整输出：") {
        let before: Vec<&str> = lines[..lines.len() - 1].to_vec();
        if !before.is_empty() && before[before.len() - 1].is_empty() {
            before[..before.len() - 1].join("\n")
        } else {
            before.join("\n")
        }
    } else {
        output.to_string()
    }
}

#[async_trait::async_trait]
impl AgentTool for BashTool {
    fn name(&self) -> &str {
        "bash"
    }
    fn label(&self) -> &str {
        "bash"
    }
    fn description(&self) -> &str {
        "在当前工作目录执行一条 zsh 命令，返回 stdout 与 stderr。输出截断至最后 2000 行或 50KB（先到者为准）；截断时完整输出会保存到临时文件。可选 timeout（秒）。background=true 时立即返回任务 ID，用 task_output 读取输出、task_kill 终止。"
    }
    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "required": ["command"],
            "properties": {
                "command": {
                    "type": "string",
                    "description": "要执行的 zsh 命令"
                },
                "timeout": {
                    "type": "number",
                    "description": "超时秒数（可选，默认无超时）"
                },
                "background": {
                    "type": "boolean",
                    "description": "后台运行：立即返回任务 ID，不阻塞本轮对话（用 task_output 查看输出）"
                }
            }
        })
    }
    async fn execute(
        &self,
        params: serde_json::Value,
        ctx: ToolContext,
    ) -> std::result::Result<ToolResult, ToolError> {
        let command = params["command"]
            .as_str()
            .ok_or_else(|| ToolError::InvalidArgs("缺少 'command' 参数".into()))?;
        let timeout = params["timeout"].as_u64();
        let started_at = Instant::now();

        if ctx.cancel.is_cancelled() {
            return Err(ToolError::Cancelled);
        }

        // Apply command prefix if set
        let effective_command = if let Some(ref prefix) = self.command_prefix {
            format!("{}\n{}", prefix, command)
        } else {
            command.to_string()
        };

        // Check that the working directory exists
        if !self.cwd.exists() {
            return Err(ToolError::Failed(format!(
                "工作目录不存在：{}\n无法执行 zsh 命令。",
                self.cwd.display()
            )));
        }

        // 后台运行：交给任务注册表，立即返回任务 ID。
        if params["background"].as_bool().unwrap_or(false) {
            let id = crate::builtin::tasks::start(
                &effective_command,
                &self.cwd,
                self.shell_path.as_deref(),
            )
            .map_err(ToolError::Failed)?;
            emit_update(&ctx, format!("已在后台启动：{id}"), None);
            return Ok(into_tool_result(
                format!(
                    "已在后台启动：{id}\n命令：{command}\n用 task_output 查看输出（timeout_ms 可等待结束），task_kill 终止。"
                ),
                None,
            ));
        }

        // If custom operations are provided, delegate entirely
        if let Some(ref ops) = self.operations {
            let (output_tx, mut output_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
            let ops_cancel = Cancel::new();

            // Link yoagent cancellation to rab Cancel
            let yo_cancel = ctx.cancel.clone();
            let watch_cancel = ops_cancel.clone();
            tokio::spawn(async move {
                yo_cancel.cancelled().await;
                watch_cancel.cancel();
            });

            let ops_command = effective_command.clone();
            let ops_cwd = self.cwd.clone();
            let ops = ops.clone();
            let ops_handle = tokio::spawn(async move {
                ops.exec(
                    &ops_command,
                    &ops_cwd,
                    output_tx,
                    Some(&ops_cancel),
                    timeout,
                    None,
                )
                .await
            });

            // Collect output from the channel
            let mut combined = String::new();
            while let Some(chunk) = output_rx.recv().await {
                combined.push_str(&chunk);
                emit_update(&ctx, combined.clone(), None);
            }

            let exit_code = ops_handle.await.unwrap_or(Ok(None)).unwrap_or(None);
            let code = exit_code.unwrap_or(-1);

            return finish_bash_execution(&combined, code, ctx.cancel.is_cancelled(), None, &ctx);
        }

        let mut child =
            spawn_bash_command(&effective_command, &self.cwd, self.shell_path.as_deref())
                .map_err(|e| ToolError::Failed(format!("启动命令失败：{}", e)))?;

        let pid = child.id().unwrap_or(0);

        // Shared output buffer for streaming reads
        let combined = Arc::new(TokioMutex::new(String::new()));
        let combined_clone = combined.clone();

        let stdout_pipe = child
            .stdout
            .take()
            .ok_or_else(|| ToolError::Failed("捕获 stdout 失败".into()))?;
        let stderr_pipe = child
            .stderr
            .take()
            .ok_or_else(|| ToolError::Failed("捕获 stderr 失败".into()))?;

        use tokio::io::AsyncReadExt;
        let read_task = tokio::spawn(async move {
            let mut stdout_buf = vec![0u8; 65536];
            let mut stderr_buf = vec![0u8; 65536];
            let mut stdout_reader = stdout_pipe;
            let mut stderr_reader = stderr_pipe;
            let mut stdout_done = false;
            let mut stderr_done = false;
            loop {
                tokio::select! {
                    result = stdout_reader.read(&mut stdout_buf), if !stdout_done => {
                        match result {
                            Ok(0) => stdout_done = true,
                            Ok(n) => {
                                let text = String::from_utf8_lossy(&stdout_buf[..n]);
                                let sanitized = sanitize_output(&text);
                                let mut out = combined_clone.lock().await;
                                out.push_str(&sanitized);
                            }
                            Err(_) => stdout_done = true,
                        }
                    }
                    result = stderr_reader.read(&mut stderr_buf), if !stderr_done => {
                        match result {
                            Ok(0) => stderr_done = true,
                            Ok(n) => {
                                let text = String::from_utf8_lossy(&stderr_buf[..n]);
                                let sanitized = sanitize_output(&text);
                                let mut out = combined_clone.lock().await;
                                out.push_str(&sanitized);
                            }
                            Err(_) => stderr_done = true,
                        }
                    }
                }
                if stdout_done && stderr_done {
                    break;
                }
            }
        });

        // ── PID tracking for cleanup on shutdown signals ──
        let _pid_guard = ProcessGuard::new(pid);

        // Set up cancellation monitor: kill the process group if cancelled
        let cancelled = Arc::new(AtomicBool::new(false));
        let cancel_flag = cancelled.clone();
        let yo_cancel = ctx.cancel.clone();
        let _cancel_monitor: tokio::task::JoinHandle<()> = tokio::spawn(async move {
            yo_cancel.cancelled().await;
            cancel_flag.store(true, Ordering::SeqCst);
            kill_process_group(pid);
        });

        // Send initial empty update
        if let Some(ref on_update) = ctx.on_update {
            on_update(ToolResult {
                content: vec![],
                details: serde_json::Value::Null,
            });
        }

        // Wait for the process to exit, with optional timeout and streaming updates
        let timeout_dur = timeout.map(std::time::Duration::from_secs);
        let throttle_ms = 100u64;
        let mut last_update_at = Instant::now();

        let exit_code: i32;

        loop {
            if cancelled.load(Ordering::SeqCst) {
                kill_process_group(pid);
                read_task.abort();
                let combined_str = combined.lock().await.clone();
                return finish_bash_execution(&combined_str, -1, true, None, &ctx);
            }

            if let Some(dur) = timeout_dur
                && started_at.elapsed() > dur
            {
                kill_process_group(pid);
                read_task.abort();
                let combined_str = combined.lock().await.clone();
                return finish_bash_execution(&combined_str, -1, false, timeout, &ctx);
            }

            if last_update_at.elapsed().as_millis() as u64 >= throttle_ms {
                let out = combined.lock().await.clone();
                if !out.is_empty() {
                    last_update_at = Instant::now();
                    emit_update(&ctx, out, None);
                }
            }

            match child.try_wait() {
                Ok(Some(status)) => {
                    exit_code = status.code().unwrap_or(-1);
                    // Idle grace period — after child exit, wait for pipes to go idle
                    let mut last_len = combined.lock().await.len();
                    loop {
                        tokio::time::sleep(std::time::Duration::from_millis(EXIT_STDIO_GRACE_MS))
                            .await;
                        let new_len = combined.lock().await.len();
                        if new_len == last_len {
                            break;
                        }
                        last_len = new_len;
                    }
                    read_task.abort();
                    break;
                }
                Ok(None) => {
                    tokio::time::sleep(std::time::Duration::from_millis(throttle_ms)).await;
                }
                Err(_) => {
                    read_task.await.ok();
                    exit_code = -1;
                    break;
                }
            }
        }

        let combined_str = combined.lock().await.clone();
        if !combined_str.is_empty() {
            emit_update(&ctx, combined_str.clone(), None);
        }

        finish_bash_execution(&combined_str, exit_code, false, None, &ctx)
    }
}

/// Remove temp files in the bash output directory that are older than the max age.
/// This is best-effort — failures are silently ignored.
fn cleanup_stale_temp_files() {
    let dir = temp_output_dir();
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    let Ok(cutoff) = std::time::SystemTime::now()
        .checked_sub(std::time::Duration::from_secs(TEMP_FILE_MAX_AGE_SECS))
        .ok_or(())
    else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|e| e != "log") {
            continue;
        }
        if let Ok(metadata) = path.metadata()
            && let Ok(modified) = metadata.modified()
            && modified < cutoff
        {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// Return the directory where truncated bash output is saved.
fn temp_output_dir() -> PathBuf {
    std::env::temp_dir().join(BASH_TEMP_FILE_PREFIX)
}

/// Format a status message (cancelled/timeout/exit code) with optional preceding output.
fn format_status_output(result_text: &str, status_msg: &str) -> String {
    if result_text.is_empty() || result_text == "(无输出)" {
        status_msg.to_string()
    } else {
        format!("{}\n\n{}", result_text, status_msg)
    }
}

/// Build a ToolResult with text content and optional details.
fn into_tool_result(text: String, details: Option<serde_json::Value>) -> ToolResult {
    ToolResult {
        content: vec![Content::Text { text }],
        details: details.unwrap_or(serde_json::Value::Null),
    }
}

/// Send an update to the context callback.
fn emit_update(ctx: &ToolContext, text: String, details: Option<serde_json::Value>) {
    if let Some(ref on_update) = ctx.on_update {
        on_update(into_tool_result(text, details));
    }
}

// ── PID tracking for cleanup on shutdown signals ────────────────
// Matching pi's trackDetachedChildPid / untrackDetachedChildPid.
// On SIGTERM/SIGHUP, all tracked PIDs are killed before exit.

use std::sync::Mutex;

static TRACKED_PIDS: Mutex<Vec<u32>> = std::sync::Mutex::new(Vec::new());

fn track_pid(pid: u32) {
    if let Ok(mut pids) = TRACKED_PIDS.lock() {
        pids.push(pid);
    }
}

fn untrack_pid(pid: u32) {
    if let Ok(mut pids) = TRACKED_PIDS.lock() {
        pids.retain(|&p| p != pid);
    }
}

struct ProcessGuard {
    pid: u32,
}

impl ProcessGuard {
    fn new(pid: u32) -> Self {
        if pid > 0 {
            track_pid(pid);
        }
        Self { pid }
    }
}

impl Drop for ProcessGuard {
    fn drop(&mut self) {
        if self.pid > 0 {
            untrack_pid(self.pid);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yoagent::AgentTool;

    fn tool_ctx() -> ToolContext {
        ToolContext {
            tool_call_id: "id".into(),
            tool_name: "bash".into(),
            cancel: tokio_util::sync::CancellationToken::new(),
            on_update: None,
            on_progress: None,
        }
    }

    fn yo_msg_text(content: &[Content]) -> String {
        content
            .iter()
            .filter_map(|c| {
                if let Content::Text { text } = c {
                    Some(text.as_str())
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
            .join("")
    }

    fn make_tool() -> BashTool {
        BashTool {
            cwd: std::env::temp_dir(),
            shell_path: None,
            command_prefix: None,
            operations: None,
        }
    }

    #[tokio::test]
    async fn runs_simple_command() {
        let tool = make_tool();
        let output = tool
            .execute(serde_json::json!({"command": "echo hello"}), tool_ctx())
            .await
            .unwrap();
        assert!(yo_msg_text(&output.content).contains("hello"));
    }

    #[tokio::test]
    async fn captures_stderr() {
        let tool = make_tool();
        let output = tool
            .execute(serde_json::json!({"command": "echo err >&2"}), tool_ctx())
            .await
            .unwrap();
        assert!(yo_msg_text(&output.content).contains("err"));
    }

    #[tokio::test]
    async fn cancel_aborts() {
        let tool = make_tool();
        let cancel = tokio_util::sync::CancellationToken::new();
        cancel.cancel();
        let result = tool
            .execute(
                serde_json::json!({"command": "sleep 10"}),
                ToolContext {
                    tool_call_id: "id".into(),
                    tool_name: "bash".into(),
                    cancel,
                    on_update: None,
                    on_progress: None,
                },
            )
            .await;
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("Cancelled") || err.contains("已中止"),
            "expected cancellation error, got: {}",
            err
        );
    }

    #[tokio::test]
    async fn timeout_works() {
        let tool = make_tool();
        let result = tool
            .execute(
                serde_json::json!({"command": "sleep 10", "timeout": 1}),
                tool_ctx(),
            )
            .await;
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("超时"));
    }

    #[test]
    fn test_truncate_tail_no_truncation() {
        let result = truncate_tail("hello\nworld\n", 2000, 50000);
        assert!(!result.truncated);
        assert_eq!(result.content, "hello\nworld\n");
    }

    #[test]
    fn test_truncate_tail_by_lines() {
        let content: String = (1..=5000).map(|i| format!("line {}\n", i)).collect();
        let result = truncate_tail(&content, 2000, 50000);
        assert!(result.truncated);
        assert!(result.content.starts_with("line 3001"));
        assert_eq!(result.content.lines().count(), 2000);
    }

    #[test]
    fn test_truncate_tail_by_bytes() {
        let content: String = (1..=100)
            .map(|i| format!("line {} {}\n", i, "x".repeat(1000)))
            .collect();
        let result = truncate_tail(&content, 2000, 50000);
        assert!(result.truncated);
        assert!(result.content.len() <= 50000);
        assert!(result.content.lines().count() < 100);
    }

    #[test]
    fn test_truncate_tail_partial_last_line() {
        let content = format!("short\n{}\n", "x".repeat(60000));
        let result = truncate_tail(&content, 2000, 50000);
        assert!(result.truncated);
        assert!(!result.content.starts_with("short"));
        assert!(result.content.len() <= 50000);
    }

    #[test]
    fn test_truncate_tail_empty() {
        let result = truncate_tail("", 2000, 50000);
        assert!(!result.truncated);
        assert_eq!(result.content, "");
    }

    #[tokio::test]
    async fn exit_code_nonzero() {
        let tool = make_tool();
        let result = tool
            .execute(serde_json::json!({"command": "exit 42"}), tool_ctx())
            .await;
        assert!(result.is_err(), "non-zero exit should return error");
        let err = result.unwrap_err().to_string();
        assert!(err.contains("退出码 42"), "got: {}", err);
    }

    #[tokio::test]
    async fn exit_code_with_output() {
        let tool = make_tool();
        let result = tool
            .execute(
                serde_json::json!({"command": "echo before && exit 1"}),
                tool_ctx(),
            )
            .await;
        assert!(result.is_err(), "non-zero exit should return error");
        let err = result.unwrap_err().to_string();
        assert!(err.contains("before"), "got: {}", err);
        assert!(err.contains("退出码 1"), "got: {}", err);
    }

    #[tokio::test]
    async fn no_output() {
        let tool = make_tool();
        let output = tool
            .execute(serde_json::json!({"command": "true"}), tool_ctx())
            .await
            .unwrap();
        assert!(
            yo_msg_text(&output.content).contains("(无输出)"),
            "got: {}",
            yo_msg_text(&output.content)
        );
    }

    #[tokio::test]
    async fn combined_stdout_stderr() {
        let tool = make_tool();
        let output = tool
            .execute(
                serde_json::json!({"command": "echo out; echo err >&2"}),
                tool_ctx(),
            )
            .await
            .unwrap();
        assert!(
            yo_msg_text(&output.content).contains("out"),
            "got: {}",
            yo_msg_text(&output.content)
        );
        assert!(
            yo_msg_text(&output.content).contains("err"),
            "got: {}",
            yo_msg_text(&output.content)
        );
    }

    #[tokio::test]
    async fn runs_in_cwd() {
        let tmp = std::env::temp_dir().join(format!("rab-bash-cwd-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(tmp.join("marker.txt"), "hello").unwrap();

        let tool = BashTool {
            cwd: tmp.clone(),
            shell_path: None,
            command_prefix: None,
            operations: None,
        };
        let output = tool
            .execute(serde_json::json!({"command": "cat marker.txt"}), tool_ctx())
            .await
            .unwrap();
        assert!(
            yo_msg_text(&output.content).contains("hello"),
            "got: {}",
            yo_msg_text(&output.content)
        );
    }

    #[tokio::test]
    async fn background_returns_task_id_readable_later() {
        let tool = make_tool();
        let output = tool
            .execute(
                serde_json::json!({"command": "echo bg-hi", "background": true}),
                tool_ctx(),
            )
            .await
            .unwrap();
        let text = yo_msg_text(&output.content);
        let id = text
            .lines()
            .next()
            .and_then(|line| line.strip_prefix("已在后台启动："))
            .unwrap_or_else(|| panic!("unexpected background reply: {text}"));
        let snap = crate::builtin::tasks::wait_snapshot(id, 5000)
            .await
            .expect("background task should exist");
        assert!(snap.output.contains("bg-hi"), "output: {}", snap.output);
        assert_eq!(snap.exit_code, Some(0));
    }

    #[tokio::test]
    async fn missing_command_errors() {
        let tool = make_tool();
        let result = tool.execute(serde_json::json!({}), tool_ctx()).await;
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("command"), "got: {}", err);
    }

    #[tokio::test]
    async fn timeout_with_partial_output() {
        let tool = make_tool();
        let result = tool
            .execute(
                serde_json::json!({"command": "echo start && sleep 10 && echo end", "timeout": 1}),
                tool_ctx(),
            )
            .await;
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("超时"), "got: {}", err);
    }

    #[tokio::test]
    async fn cancel_during_long_command() {
        let tool = make_tool();
        let cancel = tokio_util::sync::CancellationToken::new();
        let cancel_ctx = cancel.clone();

        let handle = tokio::spawn(async move {
            tool.execute(
                serde_json::json!({"command": "sleep 30"}),
                ToolContext {
                    tool_call_id: "id".into(),
                    tool_name: "bash".into(),
                    cancel: cancel_ctx,
                    on_update: None,
                    on_progress: None,
                },
            )
            .await
        });

        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        cancel.cancel();

        let result = handle.await.unwrap();
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("已中止") || err.contains("Cancelled"),
            "expected cancellation error, got: {}",
            err
        );
    }

    #[test]
    fn test_truncate_tail_exact_line_fit() {
        let lines: String = (1..=2000).map(|i| format!("line {}\n", i)).collect();
        let result = truncate_tail(&lines, 2000, 50000);
        assert!(!result.truncated);
        assert!(result.content.lines().count() == 2000);
    }

    #[test]
    fn test_truncate_tail_one_over_line_limit() {
        let lines: String = (1..=2001).map(|i| format!("line {}\n", i)).collect();
        let result = truncate_tail(&lines, 2000, 50000);
        assert!(result.truncated);
        assert_eq!(result.content.lines().count(), 2000);
        assert!(result.content.starts_with("line 2"));
    }

    #[test]
    fn test_truncate_tail_exact_byte_fit() {
        let line = "a".repeat(50000);
        let result = truncate_tail(&line, 2000, 50000);
        assert!(!result.truncated);
    }

    #[test]
    fn test_truncate_tail_one_byte_over() {
        let line = "a".repeat(50001);
        let result = truncate_tail(&line, 2000, 50000);
        assert!(result.truncated);
        assert!(result.content.len() <= 50000);
    }

    #[test]
    fn test_truncate_tail_single_line_under_limit() {
        let result = truncate_tail("hello world", 2000, 50000);
        assert!(!result.truncated);
        assert_eq!(result.content, "hello world");
    }

    #[test]
    fn test_truncate_tail_trailing_newline() {
        let result = truncate_tail("a\nb\n", 2000, 50000);
        assert!(!result.truncated);
        assert_eq!(result.content, "a\nb\n");
    }

    #[test]
    fn test_truncate_tail_no_trailing_newline() {
        let result = truncate_tail("a\nb", 2000, 50000);
        assert!(!result.truncated);
        assert_eq!(result.content, "a\nb");
    }

    #[test]
    fn test_truncate_tail_single_line_exceeds_limit() {
        let content = "x".repeat(60000);
        let result = truncate_tail(&content, 2000, 50000);
        assert!(result.truncated);
        assert!(result.last_line_partial);
        assert_eq!(result.content.len(), 50000);
        assert!(result.content.ends_with("x".repeat(50000).as_str()));
    }

    #[test]
    fn test_truncate_tail_byte_count_respects_newlines() {
        let content: String = (1..=100)
            .map(|i| format!("line {} {}\n", i, "x".repeat(1000)))
            .collect();
        let result = truncate_tail(&content, 2000, 50000);
        assert!(result.truncated);
        assert!(result.output_bytes <= 50000);
    }

    #[tokio::test]
    async fn truncated_by_lines_shows_footer() {
        let tool = make_tool();
        let cmd = "for i in $(seq 1 3000); do echo \"line $i\"; done";
        let output = tool
            .execute(serde_json::json!({"command": cmd}), tool_ctx())
            .await
            .unwrap();
        assert!(
            yo_msg_text(&output.content).contains("显示第"),
            "got: {}",
            yo_msg_text(&output.content)
        );
        assert!(
            yo_msg_text(&output.content).contains("完整输出："),
            "got: {}",
            yo_msg_text(&output.content)
        );
    }

    #[tokio::test]
    async fn small_output_no_footer() {
        let tool = make_tool();
        let output = tool
            .execute(serde_json::json!({"command": "echo hello"}), tool_ctx())
            .await
            .unwrap();
        assert!(!yo_msg_text(&output.content).contains("输出已截断"));
        assert!(!yo_msg_text(&output.content).contains("完整输出："));
    }

    #[tokio::test]
    async fn truncated_saves_temp_file() {
        let tool = make_tool();
        let cmd = "for i in $(seq 1 3000); do echo \"line $i\"; done";
        let output = tool
            .execute(serde_json::json!({"command": cmd}), tool_ctx())
            .await
            .unwrap();
        assert!(
            yo_msg_text(&output.content).contains("/rab-bash/"),
            "expected temp file path with /rab-bash/, got: {}",
            yo_msg_text(&output.content)
        );
    }

    #[test]
    fn test_cleanup_stale_temp_files_nonexistent_dir() {
        // Should not panic on missing directory
        cleanup_stale_temp_files();
    }

    #[test]
    fn test_truncate_tail_many_short_lines() {
        let content: String = (1..=10000).map(|i| format!("{}\n", i)).collect();
        let result = truncate_tail(&content, 2000, 50000);
        assert!(result.truncated);
        assert_eq!(result.truncated_by, Some(TruncatedBy::Lines));
        assert_eq!(result.output_lines, 2000);
        assert!(
            result.content.starts_with("8001"),
            "starts with: {:?}",
            &result.content[..10]
        );
    }

    #[test]
    fn test_truncate_tail_lines_and_bytes_both_exceeded() {
        let content: String = (1..=5000)
            .map(|i| format!("line {} {}\n", i, "x".repeat(100)))
            .collect();
        let result = truncate_tail(&content, 2000, 30000);
        assert!(result.truncated);
        assert_eq!(result.truncated_by, Some(TruncatedBy::Bytes));
        assert!(result.output_lines < 2000);
    }

    // ── ProcessGuard tests ──────────────────────────────────────

    #[test]
    fn test_process_guard_tracks_pid() {
        let pid = 12345u32;
        {
            let _guard = ProcessGuard::new(pid);
            let pids = TRACKED_PIDS.lock().unwrap();
            assert!(pids.contains(&pid));
        }
        let pids = TRACKED_PIDS.lock().unwrap();
        assert!(!pids.contains(&pid));
    }

    #[test]
    fn test_process_guard_zero_pid() {
        {
            let _guard = ProcessGuard::new(0);
            let pids = TRACKED_PIDS.lock().unwrap();
            assert!(!pids.contains(&0));
        }
    }

    // ── Destructive command guard ───────────────────────────────

    fn guard_blocks(command: &str) -> bool {
        deny_destructive_command(&serde_json::json!({ "command": command })).is_some()
    }

    #[test]
    fn guard_blocks_catastrophic_commands() {
        for cmd in [
            "rm -rf /",
            "rm -fr /",
            "rm -rf /*",
            "rm -rf ~",
            "rm -rf ~/*",
            "rm -rf $HOME",
            "sudo rm -rf /",
            "timeout 5 rm -rf /",
            "timeout -s KILL 5 rm -rf /",
            "timeout --signal=KILL 5 rm -rf /",
            "nice -n 5 rm -rf /",
            "nice -5 rm -rf /",
            "nice 5 rm -rf /",
            "env FOO=1 timeout 5 rm -rf /",
            "cd /tmp && rm -rf /",
            "mkfs.ext4 /dev/sda1",
            "dd if=/dev/zero of=/dev/sda",
            "chmod -R 777 /",
            "git push --force origin main",
            "git push -f origin master",
        ] {
            assert!(guard_blocks(cmd), "should block: {cmd}");
        }
    }

    #[test]
    fn guard_allows_normal_commands() {
        for cmd in [
            "rm -rf build/",
            "rm -rf /tmp/rab-cache",
            "rm -f file.txt",
            "echo rm -rf /",
            "ls /",
            "mkfs --help",
            "chmod -R 755 src",
            "git push origin feature",
            "git push --force-with-lease origin main",
            "git status",
        ] {
            assert!(!guard_blocks(cmd), "should allow: {cmd}");
        }
    }

    #[test]
    fn guard_ignores_non_bash_args() {
        assert!(deny_destructive_command(&serde_json::json!({})).is_none());
    }
}
