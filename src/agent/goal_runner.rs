//! Goal 验证命令执行器。
//!
//! 验证命令由用户提供，直接通过 zsh 执行（本 fork 无沙箱）；这里只负责
//! 有界执行：cwd、超时、进程组清理、输出清理与尾部截断。

use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::io::AsyncReadExt;
use tokio::task::JoinHandle;

use crate::agent::goal::VerifyResult;
use crate::builtin::bash::{resolve_shell, sanitize_output};

/// 验证输出进入 prompt 前的尾部上限。
const OUTPUT_MAX_LINES: usize = 200;
const OUTPUT_MAX_BYTES: usize = 4000;
/// 每个流在内存中保留的原始字节上限（只保留尾部）。
const OUTPUT_CAPTURE_BYTES: usize = 64 * 1024;
/// 子进程退出后等待读取任务收尾的宽限期；后代进程可能仍持有管道。
const READER_GRACE: Duration = Duration::from_millis(500);

/// 执行一次验证命令。
pub async fn run_verification(
    command: &str,
    cwd: &Path,
    timeout: Duration,
    shell_path: Option<&str>,
) -> VerifyResult {
    let started = Instant::now();
    let config = resolve_shell(shell_path);
    let mut child = match spawn(command, cwd, &config) {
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

    // 增量读取并只保留尾部：验证命令可能输出大量日志，不能整体缓冲。
    let stdout_buf = Arc::new(Mutex::new(VecDeque::new()));
    let stderr_buf = Arc::new(Mutex::new(VecDeque::new()));
    let mut stdout_task = ReaderTask::spawn(child.stdout.take(), Arc::clone(&stdout_buf));
    let mut stderr_task = ReaderTask::spawn(child.stderr.take(), Arc::clone(&stderr_buf));

    match tokio::time::timeout(timeout, child.wait()).await {
        Ok(Ok(status)) => {
            let stdout_stuck = stdout_task.finish().await;
            let stderr_stuck = stderr_task.finish().await;
            if stdout_stuck || stderr_stuck {
                // 子进程已退出但后代仍持有管道：清理进程组，避免验证命令
                // 留下的后台进程继续改动工作区。
                kill_process_group(pid);
            }
            // guard 要等读取任务收尾后再解除：若 future 在 500ms 宽限期内
            // 被取消，仍应由 guard 杀掉进程组。
            group_guard.disarm();
            let text = combine_output(&stdout_buf, &stderr_buf);
            VerifyResult {
                success: status.success(),
                exit_code: status.code(),
                output_tail: output_tail(&text),
                duration: started.elapsed(),
                timed_out: false,
            }
        }
        Ok(Err(err)) => {
            group_guard.disarm();
            stdout_task.abort();
            stderr_task.abort();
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
            stdout_task.abort();
            stderr_task.abort();
            let mut text = format!("验证命令超时（{} 秒）。", timeout.as_secs());
            let partial = combine_output(&stdout_buf, &stderr_buf);
            if !partial.is_empty() {
                text.push('\n');
                text.push_str(&partial);
            }
            VerifyResult {
                success: false,
                exit_code: None,
                output_tail: output_tail(&text),
                duration: started.elapsed(),
                timed_out: true,
            }
        }
    }
}

async fn pump<R>(mut reader: R, buffer: Arc<Mutex<VecDeque<u8>>>)
where
    R: tokio::io::AsyncRead + Unpin,
{
    let mut chunk = [0u8; 8192];
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) => break,
            Ok(n) => {
                let mut bytes = buffer
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                bytes.extend(chunk[..n].iter().copied());
                while bytes.len() > OUTPUT_CAPTURE_BYTES {
                    bytes.pop_front();
                }
            }
            Err(_) => break,
        }
    }
}

/// 读取任务的 Drop guard：future 被取消时 abort，避免 detach 的任务
/// 永久阻塞在 read() 上并泄漏管道/缓冲区。
struct ReaderTask(Option<JoinHandle<()>>);

impl ReaderTask {
    fn spawn<R>(pipe: Option<R>, buffer: Arc<Mutex<VecDeque<u8>>>) -> Self
    where
        R: tokio::io::AsyncRead + Unpin + Send + 'static,
    {
        Self(pipe.map(|pipe| tokio::spawn(pump(pipe, buffer))))
    }

    /// 等读取任务收尾；宽限期内未结束则 abort，返回是否超时。
    async fn finish(&mut self) -> bool {
        let Some(handle) = self.0.as_mut() else {
            return false;
        };
        let stuck = tokio::time::timeout(READER_GRACE, &mut *handle)
            .await
            .is_err();
        if stuck {
            handle.abort();
        }
        self.0 = None;
        stuck
    }

    fn abort(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
        }
    }
}

impl Drop for ReaderTask {
    fn drop(&mut self) {
        self.abort();
    }
}

fn combine_output(stdout: &Arc<Mutex<VecDeque<u8>>>, stderr: &Arc<Mutex<VecDeque<u8>>>) -> String {
    let stdout = stdout
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let stderr = stderr
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let stdout: Vec<u8> = stdout.iter().copied().collect();
    let mut text = String::from_utf8_lossy(&stdout).into_owned();
    if !stderr.is_empty() {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        let stderr: Vec<u8> = stderr.iter().copied().collect();
        text.push_str(&String::from_utf8_lossy(&stderr));
    }
    text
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

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn cwd() -> std::path::PathBuf {
        std::env::temp_dir()
    }

    #[tokio::test]
    async fn true_command_succeeds() {
        let result = run_verification("true", &cwd(), Duration::from_secs(5), None).await;
        assert!(result.success);
        assert_eq!(result.exit_code, Some(0));
        assert!(!result.timed_out);
    }

    #[tokio::test]
    async fn false_command_fails_with_exit_code() {
        let result = run_verification("false", &cwd(), Duration::from_secs(5), None).await;
        assert!(!result.success);
        assert_eq!(result.exit_code, Some(1));
    }

    #[tokio::test]
    async fn timeout_kills_the_command() {
        let result = run_verification(
            "printf 'partial'; sleep 5",
            &cwd(),
            Duration::from_millis(150),
            None,
        )
        .await;
        assert!(result.timed_out);
        assert!(!result.success);
        assert!(result.output_tail.contains("超时"));
        assert!(
            result.output_tail.contains("partial"),
            "超时前已捕获的输出应保留：{}",
            result.output_tail
        );
    }

    #[tokio::test]
    async fn captures_stdout_and_stderr() {
        let result = run_verification(
            "printf 'out'; printf 'err' >&2; exit 1",
            &cwd(),
            Duration::from_secs(5),
            None,
        )
        .await;
        assert!(!result.success);
        assert!(result.output_tail.contains("out"));
        assert!(result.output_tail.contains("err"));
    }

    #[tokio::test]
    async fn keeps_only_the_output_tail() {
        // 约 180 KB 输出，超过 64 KiB 捕获上限，覆盖 VecDeque 裁剪分支。
        let result = run_verification(
            "i=0; while [ $i -lt 4000 ]; do echo \"line-$i-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\"; i=$((i+1)); done; echo LAST",
            &cwd(),
            Duration::from_secs(10),
            None,
        )
        .await;
        assert!(result.success);
        assert!(result.output_tail.contains("LAST"));
        assert!(result.output_tail.len() <= OUTPUT_MAX_BYTES + 8);
        assert!(!result.output_tail.contains("line-0"));
    }
}
