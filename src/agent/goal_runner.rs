//! Goal 验证命令执行器。
//!
//! 验证命令由用户提供，直接通过 zsh 执行（本 fork 无沙箱）；这里只负责
//! 有界执行：cwd、超时、进程组清理、输出清理与尾部截断。

use std::path::Path;
use std::time::{Duration, Instant};

use crate::agent::goal::VerifyResult;
use crate::builtin::bash::{resolve_shell, sanitize_output};

/// 验证输出进入 prompt 前的尾部上限。
const OUTPUT_MAX_LINES: usize = 200;
const OUTPUT_MAX_BYTES: usize = 4000;

/// 执行一次验证命令。
pub async fn run_verification(command: &str, cwd: &Path, timeout: Duration) -> VerifyResult {
    let started = Instant::now();
    let config = resolve_shell(None);
    let child = match spawn(command, cwd, &config) {
        Ok(child) => child,
        Err(err) => {
            return VerifyResult {
                success: false,
                exit_code: None,
                output_tail: format!("无法启动验证命令：{err}"),
                duration: started.elapsed(),
                timed_out: false,
            };
        }
    };
    let pid = child.id();
    // 任务被 abort（/goal stop、暂停、会话切换）时 future 会被 drop；
    // guard 在 drop 时杀进程组，避免验证命令继续运行并改动工作区。
    let mut group_guard = ProcessGroupGuard::new(pid);

    match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Ok(Ok(output)) => {
            group_guard.disarm();
            let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
            let stderr = String::from_utf8_lossy(&output.stderr);
            if !stderr.is_empty() {
                if !text.is_empty() && !text.ends_with('\n') {
                    text.push('\n');
                }
                text.push_str(&stderr);
            }
            VerifyResult {
                success: output.status.success(),
                exit_code: output.status.code(),
                output_tail: output_tail(&text),
                duration: started.elapsed(),
                timed_out: false,
            }
        }
        Ok(Err(err)) => {
            group_guard.disarm();
            VerifyResult {
                success: false,
                exit_code: None,
                output_tail: format!("验证命令执行失败：{err}"),
                duration: started.elapsed(),
                timed_out: false,
            }
        }
        Err(_) => {
            kill_process_group(pid);
            group_guard.disarm();
            VerifyResult {
                success: false,
                exit_code: None,
                output_tail: format!("验证命令超时（{} 秒）。", timeout.as_secs()),
                duration: started.elapsed(),
                timed_out: true,
            }
        }
    }
}

fn output_tail(text: &str) -> String {
    let sanitized = sanitize_output(text);
    let trimmed = sanitized.trim_end();
    crate::util::truncate::truncate_tail(trimmed, OUTPUT_MAX_LINES, OUTPUT_MAX_BYTES).content
}

fn spawn(
    command: &str,
    cwd: &Path,
    config: &crate::builtin::bash::ShellConfig,
) -> std::io::Result<tokio::process::Child> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let mut std_cmd = std::process::Command::new(&config.shell);
        std_cmd
            .args(&config.args)
            .arg(command)
            .current_dir(cwd)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        // 独立进程组：超时/取消时可以连同子进程一起杀掉。
        unsafe {
            // SAFETY: pre_exec 只调用 async-signal-safe 的 setpgid；失败时让
            // spawn 返回错误，避免后续 killpg 打到一个不存在的进程组。
            std_cmd.pre_exec(|| {
                if libc::setpgid(0, 0) == 0 {
                    Ok(())
                } else {
                    Err(std::io::Error::last_os_error())
                }
            });
        }
        let mut cmd = tokio::process::Command::from(std_cmd);
        cmd.kill_on_drop(true);
        cmd.spawn()
    }
    #[cfg(not(unix))]
    {
        let mut cmd = tokio::process::Command::new(&config.shell);
        cmd.args(&config.args)
            .arg(command)
            .current_dir(cwd)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        cmd.spawn()
    }
}

fn kill_process_group(pid: Option<u32>) {
    #[cfg(unix)]
    if let Some(pid) = pid {
        unsafe {
            libc::killpg(pid as libc::pid_t, libc::SIGKILL);
        }
    }
    #[cfg(not(unix))]
    let _ = pid;
}

/// 在验证 future 被取消/drop 时清理整个进程组。
///
/// 正常完成会先 `disarm()`，避免对已结束的 pgid 再发信号（pgid 可能被复用）。
struct ProcessGroupGuard {
    pid: Option<u32>,
    armed: bool,
}

impl ProcessGroupGuard {
    fn new(pid: Option<u32>) -> Self {
        Self {
            pid,
            armed: pid.is_some(),
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for ProcessGroupGuard {
    fn drop(&mut self) {
        if self.armed {
            kill_process_group(self.pid);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cwd() -> std::path::PathBuf {
        std::env::temp_dir()
    }

    #[tokio::test]
    async fn true_command_succeeds() {
        let result = run_verification("true", &cwd(), Duration::from_secs(5)).await;
        assert!(result.success);
        assert_eq!(result.exit_code, Some(0));
        assert!(!result.timed_out);
    }

    #[tokio::test]
    async fn false_command_fails_with_exit_code() {
        let result = run_verification("false", &cwd(), Duration::from_secs(5)).await;
        assert!(!result.success);
        assert_eq!(result.exit_code, Some(1));
    }

    #[tokio::test]
    async fn timeout_kills_the_command() {
        let result = run_verification("sleep 5", &cwd(), Duration::from_millis(150)).await;
        assert!(result.timed_out);
        assert!(!result.success);
        assert!(result.output_tail.contains("超时"));
    }

    #[tokio::test]
    async fn captures_stdout_and_stderr() {
        let result = run_verification(
            "printf 'out'; printf 'err' >&2; exit 1",
            &cwd(),
            Duration::from_secs(5),
        )
        .await;
        assert!(!result.success);
        assert!(result.output_tail.contains("out"));
        assert!(result.output_tail.contains("err"));
    }
}
