//! 后台任务：让 `bash` 可以非阻塞运行，并配套 `task_output` / `task_kill`。
//!
//! 设计目标是「够用且精简」：
//! - 任务只存在于当前进程内存，不落盘、不跨会话；
//! - 输出保留最后 [`OUTPUT_CAP_BYTES`]，避免长任务吃掉内存；
//! - 复用 bash 工具的 shell 解析、进程组与输出清洗逻辑。
//!
//! 与前台 `bash` 的区别只在于语义：工具立即返回任务 ID，模型之后用
//! `task_output` 取回输出。进程退出后仍可读取最后一次输出。

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use yoagent::types::{AgentTool, Content, ToolContext, ToolError, ToolResult};

use crate::extension::ToolDefinition;
use crate::util::truncate::{DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES, truncate_tail};

/// 每个任务保留的输出上限（尾部）。
const OUTPUT_CAP_BYTES: usize = 256 * 1024;

/// 已完成任务最多保留多少个，超出后按开始时间淘汰最旧的。
const MAX_RETAINED_TASKS: usize = 32;

/// `task_output` 单次等待上限（1 小时）。
const MAX_WAIT_MS: u64 = 60 * 60 * 1000;

// ── Task registry ────────────────────────────────────────────────

struct TaskEntry {
    id: String,
    command: String,
    pid: u32,
    started_at: Instant,
    output: Arc<Mutex<Vec<u8>>>,
    /// `None` 表示仍在运行；`Some` 为退出码（被信号终止或无退出码时为 -1）。
    exit_code: Arc<Mutex<Option<i32>>>,
    kill_requested: Arc<AtomicBool>,
}

static TASKS: LazyLock<Mutex<HashMap<String, TaskEntry>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// 一个任务的可读快照。
pub struct TaskSnapshot {
    pub id: String,
    pub command: String,
    pub running: bool,
    pub exit_code: Option<i32>,
    pub elapsed: Duration,
    pub output: String,
}

/// 在后台启动一条命令，立即返回任务 ID。
pub fn start(command: &str, cwd: &Path, shell_path: Option<&str>) -> Result<String, String> {
    if !cwd.exists() {
        return Err(format!("工作目录不存在：{}", cwd.display()));
    }

    let mut child = crate::builtin::bash::spawn_bash_command(command, cwd, shell_path)
        .map_err(|e| format!("启动后台命令失败：{e}"))?;
    let pid = child.id().unwrap_or(0);

    let id = format!("task-{}", uuid::Uuid::new_v4().simple());
    let output = Arc::new(Mutex::new(Vec::new()));
    let exit_code = Arc::new(Mutex::new(None));
    let kill_requested = Arc::new(AtomicBool::new(false));

    let stdout_pipe = child
        .stdout
        .take()
        .ok_or_else(|| "捕获 stdout 失败".to_string())?;
    let stderr_pipe = child
        .stderr
        .take()
        .ok_or_else(|| "捕获 stderr 失败".to_string())?;

    // ── 输出读取：合并 stdout/stderr，只保留尾部 ──
    let buffer = output.clone();
    tokio::spawn(async move {
        use tokio::io::AsyncReadExt;
        let mut stdout = stdout_pipe;
        let mut stderr = stderr_pipe;
        // 两个独立缓冲区：`select!` 同时借用同一个 buf 会冲突。
        let mut stdout_buf = vec![0u8; 65536];
        let mut stderr_buf = vec![0u8; 65536];
        let mut stdout_done = false;
        let mut stderr_done = false;
        while !(stdout_done && stderr_done) {
            tokio::select! {
                result = stdout.read(&mut stdout_buf), if !stdout_done => {
                    match result {
                        Ok(0) | Err(_) => stdout_done = true,
                        Ok(n) => append_output(&buffer, &stdout_buf[..n]),
                    }
                }
                result = stderr.read(&mut stderr_buf), if !stderr_done => {
                    match result {
                        Ok(0) | Err(_) => stderr_done = true,
                        Ok(n) => append_output(&buffer, &stderr_buf[..n]),
                    }
                }
            }
        }
    });

    // ── 等待退出，记录退出码 ──
    let exit_slot = exit_code.clone();
    tokio::spawn(async move {
        let status = child.wait().await;
        let code = status.ok().and_then(|s| s.code()).unwrap_or(-1);
        if let Ok(mut slot) = exit_slot.lock() {
            *slot = Some(code);
        }
    });

    let entry = TaskEntry {
        id: id.clone(),
        command: command.to_string(),
        pid,
        started_at: Instant::now(),
        output,
        exit_code,
        kill_requested,
    };

    let mut tasks = TASKS.lock().unwrap_or_else(|e| e.into_inner());
    prune_finished(&mut tasks);
    tasks.insert(id.clone(), entry);
    Ok(id)
}

/// 追加输出并裁剪到 [`OUTPUT_CAP_BYTES`]。
fn append_output(buffer: &Arc<Mutex<Vec<u8>>>, chunk: &[u8]) {
    let Ok(mut buf) = buffer.lock() else {
        return;
    };
    buf.extend_from_slice(chunk);
    if buf.len() > OUTPUT_CAP_BYTES {
        let overflow = buf.len() - OUTPUT_CAP_BYTES;
        buf.drain(..overflow);
    }
}

/// 取任务当前快照（不等待）。
pub fn snapshot(id: &str) -> Option<TaskSnapshot> {
    let entry = {
        let tasks = TASKS.lock().unwrap_or_else(|e| e.into_inner());
        tasks.get(id).map(|t| {
            (
                t.id.clone(),
                t.command.clone(),
                t.started_at,
                t.output.clone(),
                t.exit_code.clone(),
            )
        })
    }?;

    let (task_id, command, started_at, output, exit_code) = entry;
    let code = *exit_code.lock().unwrap_or_else(|e| e.into_inner());
    let raw = output.lock().unwrap_or_else(|e| e.into_inner()).clone();
    Some(TaskSnapshot {
        id: task_id,
        command,
        running: code.is_none(),
        exit_code: code,
        elapsed: started_at.elapsed(),
        output: crate::builtin::bash::sanitize_output(&String::from_utf8_lossy(&raw)),
    })
}

/// 等待任务结束或超时后返回快照（`wait_ms == 0` 等价于立即取快照）。
pub async fn wait_snapshot(id: &str, wait_ms: u64) -> Option<TaskSnapshot> {
    let deadline = Instant::now() + Duration::from_millis(wait_ms.min(MAX_WAIT_MS));
    loop {
        let snap = snapshot(id)?;
        if !snap.running || wait_ms == 0 || Instant::now() >= deadline {
            return Some(snap);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// 终止任务（向进程组发送 SIGTERM）。返回是否找到了任务。
pub fn kill(id: &str) -> bool {
    let target = {
        let tasks = TASKS.lock().unwrap_or_else(|e| e.into_inner());
        tasks.get(id).map(|t| (t.pid, t.kill_requested.clone()))
    };
    let Some((pid, flag)) = target else {
        return false;
    };
    flag.store(true, Ordering::SeqCst);
    crate::builtin::bash::kill_process_group(pid);
    true
}

/// 当前仍在运行的后台任务数量（供 footer 展示）。
pub fn running_count() -> usize {
    let tasks = TASKS.lock().unwrap_or_else(|e| e.into_inner());
    tasks
        .values()
        .filter(|t| t.exit_code.lock().map(|c| c.is_none()).unwrap_or(false))
        .count()
}

/// 进程退出前清理所有后台任务（TUI 退出 / print 模式结束）。
pub fn kill_all() {
    let pids: Vec<u32> = {
        let tasks = TASKS.lock().unwrap_or_else(|e| e.into_inner());
        tasks.values().map(|t| t.pid).collect()
    };
    for pid in pids {
        crate::builtin::bash::kill_process_group(pid);
    }
}

/// 淘汰最旧的已完成任务，保持注册表有界。
fn prune_finished(tasks: &mut HashMap<String, TaskEntry>) {
    if tasks.len() < MAX_RETAINED_TASKS {
        return;
    }
    let mut finished: Vec<(String, Instant)> = tasks
        .iter()
        .filter(|(_, t)| t.exit_code.lock().map(|c| c.is_some()).unwrap_or(false))
        .map(|(id, t)| (id.clone(), t.started_at))
        .collect();
    finished.sort_by_key(|(_, started)| *started);
    for (id, _) in finished {
        tasks.remove(&id);
        if tasks.len() < MAX_RETAINED_TASKS {
            break;
        }
    }
}

// ── Tools ────────────────────────────────────────────────────────

pub(crate) fn make_task_output_tool() -> ToolDefinition {
    ToolDefinition {
        tool: Box::new(TaskOutputTool),
        snippet: "读取后台任务输出（可选等待完成）",
        guidelines: &[],
        prepare_arguments: None,
        before_tool_call: None,
        after_tool_call: None,
        renderer: None,
    }
}

pub(crate) fn make_task_kill_tool() -> ToolDefinition {
    ToolDefinition {
        tool: Box::new(TaskKillTool),
        snippet: "终止后台任务",
        guidelines: &[],
        prepare_arguments: None,
        before_tool_call: None,
        after_tool_call: None,
        renderer: None,
    }
}

struct TaskOutputTool;

#[async_trait]
impl AgentTool for TaskOutputTool {
    fn name(&self) -> &str {
        "task_output"
    }
    fn label(&self) -> &str {
        "task_output"
    }
    fn description(&self) -> &str {
        "读取 bash 后台任务的输出。timeout_ms>0 时等待任务结束（上限 1 小时）；否则立即返回当前快照。"
    }
    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "required": ["id"],
            "properties": {
                "id": {"type": "string", "description": "bash 返回的后台任务 ID"},
                "timeout_ms": {"type": "number", "description": "等待任务结束的毫秒数（可选，0 表示不等待）"}
            }
        })
    }

    async fn execute(
        &self,
        params: serde_json::Value,
        ctx: ToolContext,
    ) -> std::result::Result<ToolResult, ToolError> {
        let id = params["id"]
            .as_str()
            .ok_or_else(|| ToolError::InvalidArgs("缺少 'id' 参数".into()))?;
        let wait_ms = params["timeout_ms"].as_u64().unwrap_or(0);
        if ctx.cancel.is_cancelled() {
            return Err(ToolError::Cancelled);
        }

        let snap = wait_snapshot(id, wait_ms)
            .await
            .ok_or_else(|| ToolError::Failed(format!("任务不存在：{id}")))?;

        let status = if snap.running {
            format!("运行中（已运行 {:.1}s）", snap.elapsed.as_secs_f64())
        } else {
            match snap.exit_code {
                Some(0) => format!(
                    "已结束（退出码 0，耗时 {:.1}s）",
                    snap.elapsed.as_secs_f64()
                ),
                Some(code) => format!(
                    "已结束（退出码 {code}，耗时 {:.1}s）",
                    snap.elapsed.as_secs_f64()
                ),
                None => "已结束".to_string(),
            }
        };

        let trunc = truncate_tail(&snap.output, DEFAULT_MAX_LINES, DEFAULT_MAX_BYTES);
        let body = if trunc.content.trim().is_empty() {
            "(无输出)".to_string()
        } else {
            trunc.content
        };
        let text = format!(
            "{}：{}\n命令：{}\n--- 输出 ---\n{}",
            snap.id, status, snap.command, body
        );
        Ok(ToolResult {
            content: vec![Content::Text { text }],
            details: serde_json::Value::Null,
        })
    }
}

struct TaskKillTool;

#[async_trait]
impl AgentTool for TaskKillTool {
    fn name(&self) -> &str {
        "task_kill"
    }
    fn label(&self) -> &str {
        "task_kill"
    }
    fn description(&self) -> &str {
        "终止一个 bash 后台任务（向进程组发送 SIGTERM）。"
    }
    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "required": ["id"],
            "properties": {
                "id": {"type": "string", "description": "要终止的后台任务 ID"}
            }
        })
    }

    async fn execute(
        &self,
        params: serde_json::Value,
        _ctx: ToolContext,
    ) -> std::result::Result<ToolResult, ToolError> {
        let id = params["id"]
            .as_str()
            .ok_or_else(|| ToolError::InvalidArgs("缺少 'id' 参数".into()))?;
        if kill(id) {
            Ok(ToolResult {
                content: vec![Content::Text {
                    text: format!("已向 {id} 的进程组发送 SIGTERM。"),
                }],
                details: serde_json::Value::Null,
            })
        } else {
            Err(ToolError::Failed(format!("任务不存在：{id}")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_dir() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("rab-task-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[tokio::test]
    async fn background_task_captures_output_and_exit() {
        let dir = tmp_dir();
        let id = start("echo hi; sleep 0.05; echo done", &dir, None).unwrap();
        let snap = wait_snapshot(&id, 5000).await.expect("task should exist");
        assert!(!snap.running, "task should have finished");
        assert_eq!(snap.exit_code, Some(0));
        assert!(snap.output.contains("hi"), "output: {}", snap.output);
        assert!(snap.output.contains("done"), "output: {}", snap.output);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn kill_terminates_running_task() {
        let dir = tmp_dir();
        let id = start("sleep 30", &dir, None).unwrap();
        assert!(running_count() >= 1);
        assert!(kill(&id));
        let snap = wait_snapshot(&id, 5000).await.expect("task should exist");
        assert!(!snap.running, "task should stop after kill");
        assert_eq!(snap.exit_code, Some(-1));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn missing_task_reports_none() {
        assert!(snapshot("task-nope").is_none());
        assert!(!kill("task-nope"));
    }
}
