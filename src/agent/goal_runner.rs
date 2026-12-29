//! Goal 验证命令执行器。
//!
//! 验证命令由用户提供，直接通过 zsh 执行（本 fork 无沙箱）；这里只负责
//! 有界执行：cwd、超时、进程组清理、输出清理与尾部截断。

use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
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
/// 子进程退出后，读取任务在管道上连续等不到数据的宽限期；后代进程可能仍持有管道。
/// 由读取任务自己计时（见 `pump`），所以只在它真正被调度之后才开始计算。
const READER_GRACE: Duration = Duration::from_millis(500);
/// 子进程退出后继续排空管道的总时长上限：后代进程持续输出时也必须收尾。
const READER_DRAIN_CAP: Duration = Duration::from_secs(2);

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
    // 子进程退出后置位，通知读取任务进入“排空后收尾”阶段。
    let exited = Arc::new(AtomicBool::new(false));
    let mut stdout_task = ReaderTask::spawn(
        child.stdout.take(),
        Arc::clone(&stdout_buf),
        Arc::clone(&exited),
    );
    let mut stderr_task = ReaderTask::spawn(
        child.stderr.take(),
        Arc::clone(&stderr_buf),
        Arc::clone(&exited),
    );

    match tokio::time::timeout(timeout, child.wait()).await {
        Ok(Ok(status)) => {
            exited.store(true, Ordering::Release);
            let stdout_stuck = stdout_task.finish().await;
            let stderr_stuck = stderr_task.finish().await;
            if stdout_stuck || stderr_stuck {
                // 子进程已退出但后代仍持有管道：清理进程组，避免验证命令
                // 留下的后台进程继续改动工作区。
                kill_process_group(pid);
            }
            // guard 要等读取任务收尾后再解除：若 future 在收尾期间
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

/// 把管道内容增量读入 `buffer`（只保留尾部）。返回 `true` 表示没有读到 EOF 就收尾了：
/// 子进程已退出，但后代进程仍持有管道。
///
/// 收尾条件由本任务自己计时，而不是由调用方在外部设超时：外部定时器在 CPU 被占满、
/// 本任务拿不到调度时也会到期，那时管道里已有的验证输出还没被读走就被丢弃了。
/// 这里每一轮都先尝试读取，数据就绪时立即取走；只有在“确认子进程已退出之后”
/// 又完整等了一个 `READER_GRACE` 仍无数据，才认定管道被后代进程占着。
async fn pump<R>(mut reader: R, buffer: Arc<Mutex<VecDeque<u8>>>, exited: Arc<AtomicBool>) -> bool
where
    R: tokio::io::AsyncRead + Unpin,
{
    let mut chunk = [0u8; 8192];
    // 本任务第一次观察到子进程已退出的时刻，用于总时长上限。
    let mut exit_seen_at: Option<Instant> = None;
    loop {
        // 必须在本轮读取开始前采样：只有整轮等待都发生在退出之后才算数。
        let exited_before_read = exited.load(Ordering::Acquire);
        if exited_before_read {
            let seen_at = *exit_seen_at.get_or_insert_with(Instant::now);
            if seen_at.elapsed() >= READER_DRAIN_CAP {
                return true;
            }
        }
        match tokio::time::timeout(READER_GRACE, reader.read(&mut chunk)).await {
            Ok(Ok(0)) | Ok(Err(_)) => return false,
            Ok(Ok(n)) => {
                let mut bytes = buffer
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                bytes.extend(chunk[..n].iter().copied());
                while bytes.len() > OUTPUT_CAPTURE_BYTES {
                    bytes.pop_front();
                }
            }
            Err(_) if exited_before_read => return true,
            // 子进程仍在运行（或刚退出）：继续等下一轮。
            Err(_) => {}
        }
    }
}

/// 读取任务的 Drop guard：future 被取消时 abort，避免 detach 的任务
/// 永久阻塞在 read() 上并泄漏管道/缓冲区。
struct ReaderTask(Option<JoinHandle<bool>>);

impl ReaderTask {
    fn spawn<R>(pipe: Option<R>, buffer: Arc<Mutex<VecDeque<u8>>>, exited: Arc<AtomicBool>) -> Self
    where
        R: tokio::io::AsyncRead + Unpin + Send + 'static,
    {
        Self(pipe.map(|pipe| tokio::spawn(pump(pipe, buffer, exited))))
    }

    /// 等读取任务收尾，返回管道是否仍被后代进程占用。
    ///
    /// 调用前必须已置位 `exited`：此后 `pump` 会在 `READER_GRACE` 的空闲或
    /// `READER_DRAIN_CAP` 的总时长内自行结束，所以这里不再套外部超时。
    async fn finish(&mut self) -> bool {
        let Some(handle) = self.0.take() else {
            return false;
        };
        // 任务 panic 或被取消时没有可信的结论，按“未占用”处理。
        handle.await.unwrap_or(false)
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

fn kill_process_group(pid: Option<u32>) {
    if let Some(pid) = pid {
        unsafe {
            // SAFETY: killpg 只投递信号；组由 `spawn` 的 setpgid(0,0) 建立。
            libc::killpg(pid as libc::pid_t, libc::SIGKILL);
        }
    }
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
    async fn descendant_holding_the_pipe_keeps_parent_output() {
        // 后台子进程继承 stdout 并在父进程退出后继续存活：读取任务读不到 EOF，
        // 但父进程已写出的内容必须保留，且不能等到后台进程结束。
        let started = Instant::now();
        let result = run_verification(
            "printf 'PARENT_OUT'; sleep 30 &",
            &cwd(),
            Duration::from_secs(10),
            None,
        )
        .await;
        assert!(result.success);
        assert!(
            result.output_tail.contains("PARENT_OUT"),
            "父进程输出应保留：{}",
            result.output_tail
        );
        assert!(
            started.elapsed() < Duration::from_secs(8),
            "不应等待后台进程结束：{:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn pump_drains_buffered_data_before_reporting_a_held_pipe() {
        // 写端保持打开（模拟后代进程占着管道），数据在置位 exited 之前就已写入。
        let (mut writer, reader) = tokio::io::duplex(64 * 1024);
        tokio::io::AsyncWriteExt::write_all(&mut writer, b"buffered-output")
            .await
            .unwrap();
        let buffer = Arc::new(Mutex::new(VecDeque::new()));
        let exited = Arc::new(AtomicBool::new(true));
        let held = pump(reader, Arc::clone(&buffer), exited).await;
        assert!(held, "未读到 EOF 应报告管道仍被占用");
        let bytes: Vec<u8> = buffer.lock().unwrap().iter().copied().collect();
        assert_eq!(bytes, b"buffered-output");
        drop(writer);
    }

    #[tokio::test]
    async fn pump_keeps_waiting_while_the_child_is_running() {
        // exited 未置位时，超过一个宽限期没有数据也不能收尾。
        let (mut writer, reader) = tokio::io::duplex(1024);
        let buffer = Arc::new(Mutex::new(VecDeque::new()));
        let exited = Arc::new(AtomicBool::new(false));
        let task = tokio::spawn(pump(reader, Arc::clone(&buffer), Arc::clone(&exited)));
        tokio::time::sleep(READER_GRACE + Duration::from_millis(200)).await;
        assert!(!task.is_finished(), "子进程运行期间不应提前收尾");
        tokio::io::AsyncWriteExt::write_all(&mut writer, b"late")
            .await
            .unwrap();
        drop(writer);
        assert!(!task.await.unwrap(), "读到 EOF 应报告未占用");
        let bytes: Vec<u8> = buffer.lock().unwrap().iter().copied().collect();
        assert_eq!(bytes, b"late");
    }

    #[tokio::test]
    async fn pump_stops_draining_a_chatty_descendant_at_the_cap() {
        // 后代进程持续输出时没有空闲期，只能靠总时长上限收尾。
        let (mut writer, reader) = tokio::io::duplex(1024);
        let feeder = tokio::spawn(async move {
            loop {
                if tokio::io::AsyncWriteExt::write_all(&mut writer, b"x")
                    .await
                    .is_err()
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        });
        let buffer = Arc::new(Mutex::new(VecDeque::new()));
        let exited = Arc::new(AtomicBool::new(true));
        let started = Instant::now();
        let held = pump(reader, buffer, exited).await;
        feeder.abort();
        assert!(held);
        assert!(started.elapsed() >= READER_DRAIN_CAP);
        assert!(started.elapsed() < READER_DRAIN_CAP + Duration::from_secs(2));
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
