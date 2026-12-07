//! Simplified session module — wraps `yoagent::Session` with cost tracking,
//! metadata, and file management. No traits, no type-of-entry enum, no lazy write.
//!
//! File format:
//!   Line 1: metadata JSON (id, cwd, createdAt, name, parentSession)
//!   Lines 2+: yoagent JSONL entries (one per line, append-friendly)
//!
//! Costs are stored as `AgentMessage::Extension` entries (kind = `session/cost`)
//! inside the JSONL stream, not in the header metadata.
//!
//! Metadata entries (model changes, compaction, etc.) are stored as
//! `AgentMessage::Extension` entries with well-known `kind` values.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use yoagent::Session as YoagentSession;
use yoagent::types::{AgentMessage, Content, ExtensionMessage, Message, StopReason, now_ms};

// ── Extension kinds for metadata entries ──────────────────────────

pub const KIND_MODEL_CHANGE: &str = "session/model_change";
pub const KIND_THINKING_LEVEL_CHANGE: &str = "session/thinking_level_change";
pub const KIND_ACTIVE_TOOLS_CHANGE: &str = "session/active_tools_change";
pub const KIND_COMPACTION: &str = "session/compaction";
pub const KIND_BRANCH_SUMMARY: &str = "session/branch_summary";
pub const KIND_LABEL: &str = "session/label";
const KIND_CUSTOM_MESSAGE: &str = "session/custom_message";
/// 裁剪后锚定当前分支的元数据条目：不进入 LLM 上下文，只利用
/// “append 推进 head、加载时 head=最后一行”的规则让分支选择持久化。
pub(crate) const KIND_HEAD_ANCHOR: &str = "session/head_anchor";

/// Extension kind for storing per-message cost (pre-computed at creation time).
pub const KIND_SESSION_COST: &str = "session/cost";

// ── MessageCost ───────────────────────────────────────────────────

/// Cost of a single message (pre-computed at creation time).
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct MessageCost {
    pub input: f64,
    pub output: f64,
    #[serde(rename = "cacheRead")]
    pub cache_read: f64,
    #[serde(rename = "cacheWrite")]
    pub cache_write: f64,
    pub total: f64,
}

impl MessageCost {
    pub const ZERO: Self = Self {
        input: 0.0,
        output: 0.0,
        cache_read: 0.0,
        cache_write: 0.0,
        total: 0.0,
    };

    pub fn new(input: f64, output: f64, cache_read: f64, cache_write: f64) -> Self {
        let total = input + output + cache_read + cache_write;
        Self {
            input,
            output,
            cache_read,
            cache_write,
            total,
        }
    }
}

// ── Session metadata (serialised as file line 1) ─────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SessionMeta {
    id: String,
    cwd: String,
    #[serde(rename = "createdAt")]
    created_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(rename = "parentSession", skip_serializing_if = "Option::is_none")]
    parent_session: Option<String>,
}

// ── Image prune ──────────────────────────────────────────────────

/// 会话图片清理结果。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ImagePruneReport {
    pub found: usize,
    pub kept: usize,
    pub removed: usize,
    pub bytes_before: u64,
    pub bytes_after: u64,
    pub dry_run: bool,
}

impl Session {
    /// 清理当前分支上较早的图片块：保留最新 `keep` 张，其余替换为文本占位。
    ///
    /// 只处理根→当前 head 这条分支；其他分支的图片原样保留。占位符优先并入
    /// 相邻文本块，避免额外增加内容块。只改内存与当前会话文件；`dry_run`
    /// 只统计不写入。分支头保持不变。
    pub fn prune_images(&mut self, keep: usize, dry_run: bool) -> anyhow::Result<ImagePruneReport> {
        // dry-run 允许在尚未落盘时只做统计（不写文件）；真正清理必须已有文件。
        let path = self.file_path.clone();
        if path.is_none() && !dry_run {
            anyhow::bail!("当前会话未持久化，无法清理图片");
        }
        let meta_line = serde_json::to_string(&self.meta)?;
        let entries_json = self.inner.to_jsonl();
        // 与正式清理写盘格式完全一致：meta 行 + 条目行 + 结尾换行。
        // 已持久化时也不取磁盘大小：dry-run 的基线应是“先 flush 再清理”的
        // 内存快照，否则未 flush 的条目会让预测与正式运行分叉（P3-44）。
        let bytes_before = (meta_line.len() + entries_json.len() + 2) as u64;

        let mut docs: Vec<serde_json::Value> = Vec::new();
        for (index, line) in entries_json.lines().enumerate() {
            let value = serde_json::from_str(line)
                .map_err(|e| anyhow::anyhow!("会话第 {} 行无法解析，已中止：{e}", index + 2))?;
            docs.push(value);
        }

        // 只统计当前分支（根→head）的图片；其他分支原样保留。
        let branch_ids: std::collections::HashSet<String> = self
            .get_branch(None)
            .into_iter()
            .map(|entry| entry.id.clone())
            .collect();
        let mut locations: Vec<(usize, usize)> = Vec::new();
        for (line_index, doc) in docs.iter().enumerate() {
            let Some(entry_id) = doc.get("id").and_then(|v| v.as_str()) else {
                continue;
            };
            if !branch_ids.contains(entry_id) {
                continue;
            }
            if let Some(content) = doc.pointer("/message/content").and_then(|v| v.as_array()) {
                for (block_index, block) in content.iter().enumerate() {
                    if block.get("type").and_then(|v| v.as_str()) == Some("image") {
                        locations.push((line_index, block_index));
                    }
                }
            }
        }

        let found = locations.len();
        let kept = found.min(keep);
        let removed = found - kept;
        if removed == 0 {
            return Ok(ImagePruneReport {
                found,
                kept,
                removed,
                bytes_before,
                bytes_after: bytes_before,
                dry_run,
            });
        }

        // 同一行内从后往前处理，删除块后前面的索引仍然有效。
        let mut removals = locations[..removed].to_vec();
        removals.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));
        for (line_index, block_index) in removals {
            if let Some(content) = docs[line_index]
                .pointer_mut("/message/content")
                .and_then(|v| v.as_array_mut())
            {
                merge_image_placeholder(content, block_index);
            }
        }

        let new_jsonl = docs
            .iter()
            .map(serde_json::to_string)
            .collect::<Result<Vec<_>, _>>()?
            .join("\n");
        let mut bytes_after = (meta_line.len() + new_jsonl.len() + 2) as u64;

        if !dry_run {
            let Some(path) = path else {
                anyhow::bail!("当前会话未持久化，无法清理图片");
            };
            let head = self.inner.head().map(str::to_string);
            let mut new_inner = YoagentSession::from_jsonl(&new_jsonl)
                .map_err(|e| anyhow::anyhow!("清理后的会话无法重建，已中止：{e}"))?;
            let new_entries = new_inner.entries().len();
            // 写盘前先恢复 head：失败时直接中止，避免落盘后无法回到原分支。
            if let Some(head) = head.as_deref()
                && let Err(e) = new_inner.seek(head)
            {
                anyhow::bail!("清理后无法恢复当前分支 head（{head}），已中止：{e}");
            }

            // 先落盘，成功后再替换内存与持久化状态：写失败时内存保持原样，
            // 后续 flush 会因 entry 数变化走全量重写，盘/内存不会永久分叉。
            write_session_atomic(&path, &format!("{meta_line}\n{new_jsonl}\n"))?;

            self.inner = new_inner;
            self.persisted_entries = new_entries;
            self.persisted_meta = Some(meta_line.clone());
            bytes_after = fs::metadata(&path).map(|m| m.len()).unwrap_or(bytes_after);
        }

        Ok(ImagePruneReport {
            found,
            kept,
            removed,
            bytes_before,
            bytes_after,
            dry_run,
        })
    }
}

/// 把图片块替换为占位符：优先并入相邻文本块，避免多出一个内容块。
fn merge_image_placeholder(content: &mut Vec<serde_json::Value>, index: usize) {
    const PLACEHOLDER: &str = "[图片已清理]";
    let is_text =
        |block: &serde_json::Value| block.get("type").and_then(|v| v.as_str()) == Some("text");

    if index > 0
        && is_text(&content[index - 1])
        && let Some(serde_json::Value::String(text)) = content[index - 1].get_mut("text")
    {
        text.push_str(PLACEHOLDER);
        content.remove(index);
        return;
    }
    if content.get(index + 1).is_some_and(is_text)
        && let Some(serde_json::Value::String(text)) = content[index + 1].get_mut("text")
    {
        text.insert_str(0, PLACEHOLDER);
        content.remove(index);
        return;
    }
    content[index] = serde_json::json!({
        "type": "text",
        "text": PLACEHOLDER,
    });
}

/// 解析失败后的空会话：保留原路径，`persisted_meta = None` 让下一次 flush
/// 全量重建文件（损坏内容已备份）。meta 行本身损坏时新建元数据。
fn recovered_session(cwd: &Path, path: &Path, meta: Option<SessionMeta>) -> Session {
    let mut session = match meta {
        Some(meta) => {
            Session::from_parts(YoagentSession::default(), meta, Some(path.to_path_buf()))
        }
        None => Session::new(cwd),
    };
    session.file_path = Some(path.to_path_buf());
    session.persisted_entries = 0;
    session.persisted_meta = None;
    session
}

/// 把损坏的会话备份为 `<原名>.corrupt-<sha8>`；相同内容只备份一次。
fn backup_corrupt_file(path: &Path, bytes: &[u8], reason: &str) {
    use sha2::{Digest, Sha256};

    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest: String = hasher
        .finalize()
        .iter()
        .take(4)
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let mut name = path
        .file_name()
        .map(|s| s.to_os_string())
        .unwrap_or_default();
    name.push(format!(".corrupt-{}", &digest[..8]));
    let backup = path.with_file_name(name);

    if backup.exists() {
        eprintln!(
            "warning: 会话文件解析失败（{reason}）；已有备份 {}，下次写入时重建。",
            backup.display()
        );
        return;
    }
    match fs::copy(path, &backup) {
        Ok(_) => eprintln!(
            "warning: 会话文件解析失败（{reason}），已备份到 {}；下次写入时重建。",
            backup.display()
        ),
        Err(err) => eprintln!(
            "warning: 会话文件解析失败（{reason}），备份失败（{err}）；原文件保持不变，下次写入时重建。"
        ),
    }
}

/// 原子替换会话文件，避免清理中途失败留下半截 JSONL。
fn write_session_atomic(path: &Path, contents: &str) -> anyhow::Result<()> {
    use std::io::Write as _;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("session");
    let temp_path = parent.join(format!(
        ".{file_name}.tmp-{}-{}",
        std::process::id(),
        NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
    ));

    let mut temp = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp_path)?;
    let written = temp
        .write_all(contents.as_bytes())
        .and_then(|_| temp.sync_all());
    drop(temp);
    if let Err(e) = written {
        let _ = fs::remove_file(&temp_path);
        return Err(e.into());
    }
    // 保留原文件权限，避免临时文件的 0600 意外收紧/放宽。
    if let Ok(metadata) = fs::metadata(path) {
        let _ = fs::set_permissions(&temp_path, metadata.permissions());
    }
    if let Err(e) = fs::rename(&temp_path, path) {
        let _ = fs::remove_file(&temp_path);
        return Err(e.into());
    }
    Ok(())
}

// ── Session ───────────────────────────────────────────────────────

/// High-level session: wraps `yoagent::Session`, adds cost tracking and metadata.
pub struct Session {
    /// The underlying yoagent session tree.
    inner: YoagentSession,
    /// Session-level metadata.
    meta: SessionMeta,
    /// File path on disk, if persisted.
    file_path: Option<PathBuf>,
    /// 已经落盘的 entry 行数；用于判断能否追加写。
    /// 任何 rewind / prune / 导入都会让它大于当前 entries，从而退回全量重写。
    persisted_entries: usize,
    /// 上次写入时的 meta 序列化结果；meta 变化（改名等）时触发全量重写。
    persisted_meta: Option<String>,
}

impl Session {
    fn from_parts(inner: YoagentSession, meta: SessionMeta, file_path: Option<PathBuf>) -> Self {
        Self {
            inner,
            meta,
            file_path,
            persisted_entries: 0,
            persisted_meta: None,
        }
    }

    fn append_ext(&mut self, kind: &str, data: serde_json::Value) -> String {
        self.inner
            .append(AgentMessage::Extension(ExtensionMessage::new(kind, data)))
    }

    // ── Constructors ─────────────────────────────────────────

    /// Create a new session (in-memory). Use `flush()` to persist.
    pub fn new(cwd: &Path) -> Self {
        let id = uuid::Uuid::new_v4().to_string();
        let created_at = Utc::now().to_rfc3339();
        Self {
            inner: YoagentSession::new(),
            meta: SessionMeta {
                id,
                cwd: cwd.to_string_lossy().to_string(),
                created_at,
                name: None,
                parent_session: None,
            },
            file_path: None,
            persisted_entries: 0,
            persisted_meta: None,
        }
    }

    /// Create a new session (in-memory). The session is persisted on first mutation.
    pub fn create(cwd: &Path, _session_dir: &Path) -> std::io::Result<Self> {
        Ok(Self::new(cwd))
    }

    /// Open an existing session file. Falls back to a new session on error.
    ///
    /// 解析失败时不静默丢数据：先把原文件备份为 `<name>.corrupt-<hash8>`，
    /// 保留 `file_path`、清空条目，并强制下一次 flush 全量重建文件。
    pub fn open(path: &Path, cwd_override: Option<&Path>) -> Self {
        let cwd = cwd_override.unwrap_or(Path::new("/"));

        let content = match fs::read_to_string(path) {
            Ok(content) => content,
            Err(err) => {
                if path.exists() {
                    eprintln!(
                        "warning: 无法读取会话文件 {}（{err}）；原文件保持不变，本次以空会话继续。",
                        path.display()
                    );
                }
                return Self::new(cwd);
            }
        };

        let (meta, jsonl) = match content.split_once('\n') {
            Some((first, rest)) => match serde_json::from_str::<SessionMeta>(first.trim()) {
                Ok(meta) => (meta, rest),
                Err(err) => {
                    backup_corrupt_file(
                        path,
                        content.as_bytes(),
                        &format!("meta 行解析失败（{err}）"),
                    );
                    return recovered_session(cwd, path, None);
                }
            },
            // 单行文件：空文件是正常新会话；否则必须是合法 meta（允许没有条目）。
            None => {
                if content.trim().is_empty() {
                    return Self::new(cwd);
                }
                match serde_json::from_str::<SessionMeta>(content.trim()) {
                    Ok(meta) => (meta, ""),
                    Err(err) => {
                        backup_corrupt_file(
                            path,
                            content.as_bytes(),
                            &format!("缺少 meta 行（{err}）"),
                        );
                        return recovered_session(cwd, path, None);
                    }
                }
            }
        };

        let inner = match YoagentSession::from_jsonl(jsonl) {
            Ok(inner) => inner,
            Err(err) => {
                if !jsonl.trim().is_empty() {
                    backup_corrupt_file(
                        path,
                        content.as_bytes(),
                        &format!("条目行解析失败（{err}）"),
                    );
                }
                // 保留已解析的 meta（会话 id 不变），但强制下一次 flush 全量重写，
                // 避免把新条目追加到坏行后面。
                return recovered_session(cwd, path, Some(meta));
            }
        };

        let persisted_entries = inner.entries().len();
        let persisted_meta = serde_json::to_string(&meta).ok();

        Self {
            inner,
            meta,
            file_path: Some(path.to_path_buf()),
            persisted_entries,
            persisted_meta,
        }
    }

    /// In-memory session (alias for `new`).
    pub fn in_memory(cwd: &Path) -> Self {
        Self::new(cwd)
    }

    /// Continue the most recent session in `session_dir`, or create new.
    pub fn continue_recent(cwd: &Path, session_dir: &Path) -> std::io::Result<Self> {
        let mut files: Vec<(PathBuf, std::time::SystemTime)> = Vec::new();
        if let Ok(entries) = fs::read_dir(session_dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.extension().is_some_and(|e| e == "jsonl")
                    && let Ok(meta) = p.metadata()
                    && let Ok(mtime) = meta.modified()
                {
                    files.push((p, mtime));
                }
            }
        }

        files.sort_by_key(|b| std::cmp::Reverse(b.1));
        match files.into_iter().next() {
            Some((path, _)) => Ok(Self::open(&path, Some(cwd))),
            None => Self::create(cwd, session_dir),
        }
    }

    /// Fork from an existing session file into a new one.
    pub fn fork_from(
        source: &Path,
        target_cwd: &Path,
        session_dir: &Path,
    ) -> std::io::Result<Self> {
        let source_content = fs::read_to_string(source)?;
        let jsonl = source_content
            .split_once('\n')
            .map(|(_, rest)| rest)
            .unwrap_or(&source_content);

        let inner = YoagentSession::from_jsonl(jsonl)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()))?;

        let id = uuid::Uuid::new_v4().to_string();
        let created_at = Utc::now().to_rfc3339();
        let cwd = target_cwd.to_string_lossy().to_string();
        let meta = SessionMeta {
            id,
            cwd,
            created_at,
            name: None,
            parent_session: Some(source.to_string_lossy().to_string()),
        };

        let mut s = Self::from_parts(inner, meta, None);
        s.flush(Some(session_dir))?;
        Ok(s)
    }

    // ── Persistence ──────────────────────────────────────────

    /// Write the session file. Creates the directory if needed.
    pub fn flush(&mut self, session_dir: Option<&Path>) -> std::io::Result<()> {
        let dir = match session_dir {
            Some(d) => d.to_path_buf(),
            None => match self.file_path {
                Some(ref p) => p.parent().unwrap().to_path_buf(),
                None => return Ok(()),
            },
        };

        // 优先写回已打开的文件（`--session <任意文件名>`、`/import`）。
        // 只有文件不在目标目录时才按元数据另起名字。
        let file_path = match self.file_path.as_ref() {
            Some(existing) if existing.parent() == Some(dir.as_path()) => existing.clone(),
            _ => {
                let file_ts = self.meta.created_at.replace([':', '.'], "-");
                dir.join(format!("{}_{}.jsonl", file_ts, self.meta.id))
            }
        };

        let meta_json = serde_json::to_string(&self.meta).map_err(std::io::Error::other)?;
        let entries_json = self.inner.to_jsonl();
        let entry_lines: Vec<&str> = entries_json.lines().collect();
        let total_entries = entry_lines.len();

        if let Some(parent) = file_path.parent() {
            fs::create_dir_all(parent)?;
        }

        // 追加条件：meta 未变、entries 只增不减、文件存在。
        // 其余情况（改名、rewind、prune、导入）退回原子全量重写。
        let file_len = file_path.metadata().map(|m| m.len()).unwrap_or(0);
        let can_append = self.persisted_meta.as_deref() == Some(meta_json.as_str())
            && total_entries >= self.persisted_entries
            && file_len > 0;

        if can_append {
            let new_lines = &entry_lines[self.persisted_entries..];
            if !new_lines.is_empty() {
                use std::io::{Seek, SeekFrom, Write as _};
                let mut file = fs::OpenOptions::new()
                    .read(true)
                    .append(true)
                    .open(&file_path)?;
                // 兼容手工编辑/旧版本文件：确保追加前以换行结尾。
                let needs_newline = file.metadata().map(|m| m.len() > 0).unwrap_or(false) && {
                    file.seek(SeekFrom::End(-1))?;
                    let mut last = [0u8; 1];
                    use std::io::Read as _;
                    file.read_exact(&mut last).is_ok() && last[0] != b'\n'
                };
                if needs_newline {
                    file.write_all(b"\n")?;
                }
                let mut chunk = String::with_capacity(new_lines.iter().map(|l| l.len() + 1).sum());
                for line in new_lines {
                    chunk.push_str(line);
                    chunk.push('\n');
                }
                file.write_all(chunk.as_bytes())?;
                file.flush()?;
            }
            self.persisted_entries = total_entries;
            // meta 已在文件首行，无需再加。
        } else {
            write_session_atomic(&file_path, &format!("{}\n{}\n", meta_json, entries_json))
                .map_err(|e| std::io::Error::other(e.to_string()))?;
            self.persisted_meta = Some(meta_json);
            self.persisted_entries = total_entries;
        }

        self.file_path = Some(file_path);
        Ok(())
    }

    /// Ensure the session file has been flushed to disk.
    /// Creates the file on first call, updates it on subsequent calls.
    pub fn ensure_flushed(&mut self, session_dir: Option<&Path>) {
        let _ = self.flush(session_dir);
    }

    /// Whether this session has been persisted to disk.
    pub fn is_persisted(&self) -> bool {
        self.file_path.is_some()
    }

    // ── Message appending ────────────────────────────────────

    /// Append a conversation message. Returns the entry id.
    pub fn append_message(&mut self, msg: AgentMessage) -> String {
        self.inner.append(msg)
    }

    /// Append a message with a pre-computed cost.
    /// The cost is stored as an extension entry in the JSONL stream.
    pub fn append_message_with_cost(&mut self, msg: AgentMessage, cost: MessageCost) -> String {
        let id = self.inner.append(msg);
        self.inner
            .append(AgentMessage::Extension(ExtensionMessage::new(
                KIND_SESSION_COST,
                serde_json::json!({
                    "targetId": id,
                    "input": cost.input,
                    "output": cost.output,
                    "cacheRead": cost.cache_read,
                    "cacheWrite": cost.cache_write,
                    "total": cost.total,
                }),
            )));
        id
    }

    /// Record the token usage/cost of a compaction or branch-summary LLM call.
    ///
    /// Summary requests do not produce a conversation message, so these entries
    /// carry no `targetId`; [`Session::entry_cost`] therefore never returns
    /// them. Aggregates must use [`Session::total_cost`] and
    /// [`Session::summary_usage`].
    pub fn append_summary_cost(
        &mut self,
        usage: &yoagent::types::Usage,
        cost: MessageCost,
    ) -> String {
        self.append_ext(
            KIND_SESSION_COST,
            serde_json::json!({
                "source": "summary",
                "input": cost.input,
                "output": cost.output,
                "cacheRead": cost.cache_read,
                "cacheWrite": cost.cache_write,
                "total": cost.total,
                "usage": {
                    "input": usage.input,
                    "output": usage.output,
                    "cacheRead": usage.cache_read,
                    "cacheWrite": usage.cache_write,
                    "totalTokens": usage.total_tokens,
                },
            }),
        )
    }

    /// Total cost of the whole session, including summary requests.
    pub fn total_cost(&self) -> f64 {
        self.inner
            .entries()
            .iter()
            .filter_map(|entry| match &entry.message {
                AgentMessage::Extension(ext) if ext.kind == KIND_SESSION_COST => {
                    ext.data["total"].as_f64()
                }
                _ => None,
            })
            .sum()
    }

    /// Token usage of summary (compaction/branch) requests, which have no
    /// assistant message of their own.
    pub fn summary_usage(&self) -> yoagent::types::Usage {
        let mut total = yoagent::types::Usage::default();
        for entry in self.inner.entries() {
            let AgentMessage::Extension(ext) = &entry.message else {
                continue;
            };
            if ext.kind != KIND_SESSION_COST || ext.data["source"].as_str() != Some("summary") {
                continue;
            }
            let usage = &ext.data["usage"];
            total.input += usage["input"].as_u64().unwrap_or(0);
            total.output += usage["output"].as_u64().unwrap_or(0);
            total.cache_read += usage["cacheRead"].as_u64().unwrap_or(0);
            total.cache_write += usage["cacheWrite"].as_u64().unwrap_or(0);
            total.total_tokens += usage["totalTokens"].as_u64().unwrap_or(0);
        }
        total
    }

    /// Get the cost for an entry, if any. Scans cost extension entries in
    /// reverse to find the most recent one targeting the given entry id.
    pub fn entry_cost(&self, id: &str) -> Option<MessageCost> {
        self.inner.entries().iter().rev().find_map(|e| {
            if let AgentMessage::Extension(ext) = &e.message {
                if ext.kind == KIND_SESSION_COST && ext.data["targetId"].as_str() == Some(id) {
                    Some(MessageCost {
                        input: ext.data["input"].as_f64().unwrap_or(0.0),
                        output: ext.data["output"].as_f64().unwrap_or(0.0),
                        cache_read: ext.data["cacheRead"].as_f64().unwrap_or(0.0),
                        cache_write: ext.data["cacheWrite"].as_f64().unwrap_or(0.0),
                        total: ext.data["total"].as_f64().unwrap_or(0.0),
                    })
                } else {
                    None
                }
            } else {
                None
            }
        })
    }

    // ── Metadata entries ─────────────────────────────────────

    pub fn append_model_change(&mut self, provider: &str, model_id: &str) -> String {
        self.append_ext(
            KIND_MODEL_CHANGE,
            serde_json::json!({"provider": provider, "modelId": model_id}),
        )
    }

    pub fn append_thinking_level_change(&mut self, level: &str) -> String {
        self.append_ext(
            KIND_THINKING_LEVEL_CHANGE,
            serde_json::json!({"level": level}),
        )
    }

    pub fn append_active_tools_change(&mut self, tools: &[String]) -> String {
        self.append_ext(
            KIND_ACTIVE_TOOLS_CHANGE,
            serde_json::json!({"tools": tools}),
        )
    }

    pub fn append_compaction(
        &mut self,
        summary: &str,
        first_kept_entry_id: &str,
        tokens_before: u64,
        details: Option<serde_json::Value>,
    ) -> String {
        let mut data = serde_json::json!({
            "summary": summary,
            "firstKeptEntryId": first_kept_entry_id,
            "tokensBefore": tokens_before,
        });
        if let Some(d) = details {
            data["details"] = d;
        }
        self.append_ext(KIND_COMPACTION, data)
    }

    pub fn append_branch_summary(
        &mut self,
        from_id: &str,
        summary: &str,
        details: Option<serde_json::Value>,
    ) -> String {
        let mut data = serde_json::json!({
            "fromId": from_id,
            "summary": summary,
        });
        if let Some(d) = details {
            data["details"] = d;
        }
        self.append_ext(KIND_BRANCH_SUMMARY, data)
    }

    pub fn append_session_info(&mut self, name: &str) -> String {
        let sanitized = name.replace(['\r', '\n'], " ").trim().to_string();
        self.meta.name = Some(sanitized);
        self.append_ext(
            KIND_CUSTOM_MESSAGE,
            serde_json::json!({"text": name, "display": true}),
        )
    }

    pub fn append_label_change(
        &mut self,
        target_id: &str,
        label: Option<&str>,
    ) -> Result<String, String> {
        if self.inner.entry(target_id).is_none() {
            return Err(format!("Entry {} not found", target_id));
        }
        Ok(self.append_ext(
            KIND_LABEL,
            serde_json::json!({
                "targetId": target_id,
                "label": label,
            }),
        ))
    }

    pub fn append_custom_message_entry(
        &mut self,
        custom_type: &str,
        content: serde_json::Value,
    ) -> String {
        self.append_ext(custom_type, content)
    }

    // ── Navigation ───────────────────────────────────────────

    /// Current leaf (head) entry id.
    pub fn get_leaf_id(&self) -> Option<String> {
        self.inner.head().map(|s| s.to_string())
    }

    /// Move the leaf to an existing entry (fork point).
    pub fn set_leaf_id(&mut self, id: &str) -> Result<(), String> {
        self.inner.seek(id).map_err(|e| e.to_string())
    }

    /// If the current branch ends without a usable assistant response, remove
    /// the failed user turn by rebuilding the session tree without it.
    ///
    /// Two shapes count as an orphan:
    /// - the last conversation entry is a user message (turn cancelled before
    ///   any response), or
    /// - it is an assistant error message (provider failure). The failed turn
    ///   may contain tool calls/results before the overflow/failure, so prune
    ///   starts at the **last user message** before it rather than requiring
    ///   the user to be immediately adjacent.
    ///
    /// Trailing `session/*` metadata (cost, model/thinking/tools changes,
    /// labels), which the event persistence writes after every message, is
    /// skipped when locating the last conversation entry.
    ///
    /// Returns `true` if a turn was pruned.
    pub fn prune_orphan_user_message(&mut self) -> bool {
        let (user_id, predecessor_id) = {
            let branch = self.get_branch(None);
            if branch.is_empty() {
                return false;
            }

            // 跳过所有尾部 `session/*` 条目（成本、设置、压缩、分支摘要、锚点等），
            // 其中 compaction 也必须在定位失败轮次时跳过（P2-40）。
            let mut idx = branch.len();
            let mut tail_has_branch_summary = false;
            while idx > 0 && is_non_turn_trailing_entry(&branch[idx - 1].message) {
                if is_branch_summary_entry(branch[idx - 1]) {
                    tail_has_branch_summary = true;
                }
                idx -= 1;
            }
            if idx == 0 {
                return false;
            }

            let prune = match &branch[idx - 1].message {
                // 切到一个 user 节点后追加的分支摘要，user 是用户主动选择的
                // 分支目标，不是失败回合留下的孤儿；删除会连同已付费的摘要
                // 一起丢掉（OCR review）。
                AgentMessage::Llm(Message::User { .. }) => !tail_has_branch_summary,
                AgentMessage::Llm(Message::Assistant {
                    error_message: Some(_),
                    ..
                }) => true,
                _ => false,
            };
            if !prune {
                return false;
            }
            // 失败轮次可能已经产生 tool call/result；从该轮最后一个 user
            // 开始整轮移除，不能要求 user 紧邻错误 assistant。
            match branch[..idx]
                .iter()
                .rposition(|entry| matches!(entry.message, AgentMessage::Llm(Message::User { .. })))
            {
                Some(user_index) => (
                    branch[user_index].id.clone(),
                    user_index
                        .checked_sub(1)
                        .map(|index| branch[index].id.clone()),
                ),
                None => return false,
            }
        };

        // 删除该 user 及其后的所有分支条目（错误助手、成本元数据等）。
        let mut remove_ids: std::collections::HashSet<String> = self
            .get_branch(None)
            .into_iter()
            .skip_while(|entry| entry.id != user_id)
            .map(|entry| entry.id.clone())
            .collect();
        if remove_ids.is_empty() {
            return false;
        }
        // 失败轮次上可能已分叉出其他分支；其 parent 若被删除，重写后的
        // JSONL 会因未知 parent 无法解析。把被删条目的后代一并移除。
        loop {
            let mut added = false;
            for entry in self.inner.entries() {
                if remove_ids.contains(&entry.id) {
                    continue;
                }
                if entry
                    .parent_id
                    .as_deref()
                    .is_some_and(|parent| remove_ids.contains(parent))
                {
                    remove_ids.insert(entry.id.clone());
                    added = true;
                }
            }
            if !added {
                break;
            }
        }

        // Rebuild the session from JSONL, dropping the pruned entries.
        // 线性会话裁剪后最后一条就是前驱，head 已经正确，不必写锚点；
        // 只有其它分支排在后面时才追加锚点，避免每次失败都累积空元数据。
        let (mut new_jsonl, last_kept_id) =
            filter_pruned_jsonl(&self.inner.to_jsonl(), &remove_ids);
        if let Some(predecessor) = predecessor_id.as_deref()
            && last_kept_id.as_deref() != Some(predecessor)
        {
            // P3-45：旧锚点没有保留后代时直接回收，避免“裁剪→切分支→再失败”
            // 每轮新增一个锚点。仍被其它分支引用的锚点必须保留。
            //
            // 这里依赖 `yoagent::Session::from_jsonl` 的树不变量（parent 必须
            // 已出现，故无环）。根级锚点（P1-27，parent=None）永不回收，因此
            // `effective` 总能走到一个保留条目；有前驱的锚点被回收后也总会
            // 收敛到最近的保留祖先。祖先/后代回溯仍不设 visited：合法 JSONL
            // 无环（P3-51，已评估为防御性缺口，不修复）。
            let parents: std::collections::HashMap<&str, Option<&str>> = self
                .inner
                .entries()
                .iter()
                .map(|entry| (entry.id.as_str(), entry.parent_id.as_deref()))
                .collect();
            let mut reclaim: std::collections::HashSet<String> = std::collections::HashSet::new();
            let mut candidates = Vec::new();
            let mut cursor = Some(predecessor);
            while let Some(id) = cursor {
                let Some(parent) = parents.get(id) else {
                    break;
                };
                // 根级锚点（无前驱分支的空分支标记）永不回收：它没有可回退的
                // 保留祖先，回收后新锚点会挂到待删父节点下成为孤儿。
                if parent.is_some()
                    && let Some(entry) = self.inner.entry(id)
                    && matches!(&entry.message, AgentMessage::Extension(ext) if ext.kind == KIND_HEAD_ANCHOR)
                {
                    candidates.push(id.to_string());
                }
                cursor = *parent;
            }
            loop {
                let mut changed = false;
                for candidate in &candidates {
                    if reclaim.contains(candidate) {
                        continue;
                    }
                    let has_kept_descendant = self.inner.entries().iter().any(|entry| {
                        if remove_ids.contains(&entry.id) || reclaim.contains(&entry.id) {
                            return false;
                        }
                        let mut parent = entry.parent_id.as_deref();
                        while let Some(id) = parent {
                            if id == candidate {
                                return true;
                            }
                            parent = parents.get(id).copied().flatten();
                        }
                        false
                    });
                    if !has_kept_descendant {
                        reclaim.insert(candidate.clone());
                        changed = true;
                    }
                }
                if !changed {
                    break;
                }
            }
            remove_ids.extend(reclaim.iter().cloned());

            // 锚点被回收后，新锚点挂到最近的保留祖先；上下文与旧锚点等价。
            let mut effective = predecessor;
            while remove_ids.contains(effective) {
                let Some(Some(parent)) = parents.get(effective) else {
                    break;
                };
                effective = *parent;
            }
            let mut source = self.inner.clone();
            if source.seek(effective).is_err() {
                return false;
            }
            // 在完整克隆树上追加，锚点 id 不会与被删条目冲突。
            source.append(AgentMessage::Extension(ExtensionMessage::new(
                KIND_HEAD_ANCHOR,
                serde_json::json!({}),
            )));
            (new_jsonl, _) = filter_pruned_jsonl(&source.to_jsonl(), &remove_ids);
        } else if predecessor_id.is_none() && !new_jsonl.trim().is_empty() {
            // P1-27：失败 user 本身是分支根时没有前驱可挂锚点。其它根若保留，
            // `from_jsonl` 会把 head 设到 JSONL 最后一行（可能是另一条根分支）。
            // 追加一条根级 head 锚点，使当前分支为空且其它根仍可切换。
            let Some(anchor) = root_head_anchor_line() else {
                return false;
            };
            new_jsonl.push('\n');
            new_jsonl.push_str(&anchor);
        }
        // 裁剪后可能为空（整段上下文只有这一轮）：from_jsonl("") 返回空会话。
        match yoagent::Session::from_jsonl(&new_jsonl) {
            Ok(new_inner) => {
                self.inner = new_inner;
                // 条目变少；强制下一次 flush 走全量重写，避免追加偏移错位。
                self.persisted_meta = None;
                true
            }
            Err(_) => false,
        }
    }

    // ── Entry access ─────────────────────────────────────────

    /// All entries (all branches) in insertion order.
    pub fn get_entries(&self) -> &[yoagent::session::SessionEntry] {
        self.inner.entries()
    }

    /// Look up a single entry by id.
    pub fn get_entry(&self, id: &str) -> Option<&yoagent::session::SessionEntry> {
        self.inner.entry(id)
    }

    /// Entries on the root→head path.
    pub fn get_branch(&self, from_id: Option<&str>) -> Vec<&yoagent::session::SessionEntry> {
        let ids = match from_id {
            Some(target) => {
                let mut ids = vec![target.to_string()];
                let mut cursor = self.inner.entry(target).and_then(|e| e.parent_id.clone());
                while let Some(pid) = cursor {
                    ids.push(pid.clone());
                    cursor = self.inner.entry(&pid).and_then(|e| e.parent_id.clone());
                }
                ids.reverse();
                ids
            }
            None => self.inner.path_ids(),
        };
        ids.iter().filter_map(|id| self.inner.entry(id)).collect()
    }

    /// Direct children of an entry.
    pub fn get_children(&self, parent_id: &str) -> Vec<&yoagent::session::SessionEntry> {
        self.inner.children(parent_id)
    }

    /// Find entries matching a type by checking Extension kind.
    /// Returns entries whose `message` is an Extension with matching `kind`,
    /// or (if `type_name` is "message") entries whose `message` is an LLM message.
    pub fn find_entries(&self, type_name: &str) -> Vec<&yoagent::session::SessionEntry> {
        if type_name == "message" {
            return self
                .inner
                .entries()
                .iter()
                .filter(|e| e.message.as_llm().is_some())
                .collect();
        }
        self.inner
            .entries()
            .iter()
            .filter(|e| {
                if let AgentMessage::Extension(ext) = &e.message {
                    ext.kind == type_name || ext.kind.strip_prefix("session/") == Some(type_name)
                } else {
                    false
                }
            })
            .collect()
    }

    // ── Label support ────────────────────────────────────────

    /// Get the human-readable label for an entry, if any.
    pub fn get_label(&self, id: &str) -> Option<String> {
        // Labels are stored as Extension entries with KIND_LABEL.
        // Find the most recent one targeting this id.
        self.inner
            .entries()
            .iter()
            .rev()
            .find(|e| {
                if let AgentMessage::Extension(ext) = &e.message {
                    ext.kind == KIND_LABEL && ext.data["targetId"].as_str() == Some(id)
                } else {
                    false
                }
            })
            .and_then(|e| {
                if let AgentMessage::Extension(ext) = &e.message {
                    ext.data["label"].as_str().map(|s| s.to_string())
                } else {
                    None
                }
            })
    }

    /// Get the timestamp of the latest label change for an entry.
    pub fn get_label_timestamp(&self, id: &str) -> Option<String> {
        self.inner
            .entries()
            .iter()
            .rev()
            .find(|e| {
                if let AgentMessage::Extension(ext) = &e.message {
                    ext.kind == KIND_LABEL && ext.data["targetId"].as_str() == Some(id)
                } else {
                    false
                }
            })
            .map(|e| {
                // Convert u64 timestamp to RFC3339
                let secs = e.timestamp / 1000;
                let nsecs = (e.timestamp % 1000) * 1_000_000;
                let dt = DateTime::from_timestamp(secs as i64, nsecs as u32).unwrap_or_default();
                dt.to_rfc3339()
            })
    }

    // ── Build context for LLM ─────────────────────────────────

    /// Build the session context (messages + resolved metadata) for the LLM.
    /// Walks the root→head path to find latest thinking level, model, tools,
    /// and handles compaction by replacing summarised prefix with a summary message.
    pub fn build_context(&self) -> SessionContext {
        let path = self.get_branch(None);
        let mut thinking_level = "off".to_string();
        let mut model: Option<(String, String)> = None;
        let mut active_tool_names: Option<Vec<String>> = None;
        let mut compaction_summary: Option<String> = None;
        let mut first_kept_id: Option<String> = None;

        for entry in &path {
            if let AgentMessage::Extension(ext) = &entry.message {
                match ext.kind.as_str() {
                    KIND_THINKING_LEVEL_CHANGE => {
                        if let Some(level) = ext.data["level"].as_str() {
                            thinking_level = level.to_string();
                        }
                    }
                    KIND_MODEL_CHANGE => {
                        let provider = ext.data["provider"].as_str();
                        let model_id = ext.data["modelId"].as_str();
                        if let (Some(p), Some(m)) = (provider, model_id) {
                            model = Some((p.to_string(), m.to_string()));
                        }
                    }
                    KIND_ACTIVE_TOOLS_CHANGE => {
                        if let Some(tools) = ext.data["tools"].as_array() {
                            active_tool_names = Some(
                                tools
                                    .iter()
                                    .filter_map(|v| v.as_str().map(|s| s.to_string()))
                                    .collect(),
                            );
                        }
                    }
                    KIND_COMPACTION => {
                        compaction_summary = ext.data["summary"].as_str().map(|s| s.to_string());
                        first_kept_id =
                            ext.data["firstKeptEntryId"].as_str().map(|s| s.to_string());
                    }
                    _ => {}
                }
            }
        }

        // Fallback: extract model from assistant messages.
        if model.is_none() {
            for entry in &path {
                if let Some(Message::Assistant {
                    model: m,
                    provider: p,
                    ..
                }) = entry.message.as_llm()
                    && !m.is_empty()
                    && !p.is_empty()
                {
                    model = Some((p.clone(), m.clone()));
                    break;
                }
            }
        }

        // Build messages list, handling compaction.
        let mut messages =
            if let (Some(summary), Some(first_kept)) = (&compaction_summary, &first_kept_id) {
                let mut msgs = Vec::new();

                // 1. Compaction summary as a user message.
                let comp_text = format!(
                    "此前的对话历史已压缩为以下摘要：\n\n<summary>\n{}\n</summary>",
                    summary
                );
                msgs.push(AgentMessage::Llm(Message::User {
                    content: vec![Content::Text { text: comp_text }],
                    timestamp: Utc::now().timestamp_millis() as u64,
                }));

                // 2. 只重放“最后一次压缩”保留的入口及之后的消息；更早压缩折叠过的
                //    内容不能再次出现（P1-29）。first_kept 缺失（例如其条目已被裁剪）
                //    时退化为只保留最后一次压缩之后的消息。
                let first_kept_index = path.iter().position(|entry| entry.id == *first_kept);
                let last_compaction = path.iter().rposition(|entry| is_compaction_entry(entry));
                let start = first_kept_index
                    .or_else(|| last_compaction.map(|index| index + 1))
                    .unwrap_or(path.len());
                for entry in &path[start..] {
                    if is_compaction_entry(entry) {
                        continue;
                    }
                    append_to_messages(entry, &mut msgs);
                }

                msgs
            } else {
                let mut msgs = Vec::new();
                for entry in &path {
                    append_to_messages(entry, &mut msgs);
                }
                msgs
            };

        cleanup_dangling_tool_calls(&mut messages);

        SessionContext {
            messages,
            thinking_level,
            model,
            active_tool_names,
        }
    }

    // ── Metadata accessors ───────────────────────────────────

    pub fn session_id(&self) -> &str {
        &self.meta.id
    }

    pub fn session_file(&self) -> Option<&Path> {
        self.file_path.as_deref()
    }

    pub fn session_name(&self) -> Option<&str> {
        self.meta.name.as_deref()
    }

    pub fn cwd(&self) -> &str {
        &self.meta.cwd
    }

    pub fn created_at(&self) -> &str {
        &self.meta.created_at
    }

    pub fn parent_session_path(&self) -> Option<&str> {
        self.meta.parent_session.as_deref()
    }

    /// Directory suitable for storing this session's file.
    pub fn default_session_dir(&self, base_dir: &Path) -> PathBuf {
        base_dir
            .join("sessions")
            .join(encode_cwd_for_dir(Path::new(&self.meta.cwd)))
    }
}

// ── Context for LLM ───────────────────────────────────────────────

/// Resolved conversation context sent to the LLM.
#[derive(Debug, Clone)]
pub struct SessionContext {
    pub messages: Vec<AgentMessage>,
    pub thinking_level: String,
    pub model: Option<(String, String)>,
    pub active_tool_names: Option<Vec<String>>,
}

/// 生成一条根级 `session/head_anchor` 的 JSONL 行（`parent_id: null`）。
///
/// 用临时 `yoagent::Session` 序列化，保证字段格式与 `SessionEntry` 完全一致；
/// 只把 id 换成唯一值，避免与保留条目冲突。失败时返回 None（调用方放弃裁剪）。
fn root_head_anchor_line() -> Option<String> {
    let mut session = yoagent::Session::new();
    session.append(AgentMessage::Extension(ExtensionMessage::new(
        KIND_HEAD_ANCHOR,
        serde_json::json!({}),
    )));
    let raw = session.to_jsonl();
    let mut value: serde_json::Value = serde_json::from_str(raw.trim()).ok()?;
    let object = value.as_object_mut()?;
    object.insert(
        "id".to_string(),
        serde_json::Value::String(format!("head-anchor-{}", uuid::Uuid::new_v4())),
    );
    Some(value.to_string())
}

/// 过滤被裁剪条目，返回（新 JSONL，最后一条保留条目的 id）。
/// 最后一条可能是无关分支；调用方据此决定是否需要写 head 锚点。
fn filter_pruned_jsonl(
    jsonl: &str,
    remove_ids: &std::collections::HashSet<String>,
) -> (String, Option<String>) {
    let mut kept = Vec::new();
    let mut last_id = None;
    for line in jsonl.lines() {
        let id = serde_json::from_str::<serde_json::Value>(line)
            .ok()
            .and_then(|value| value.get("id")?.as_str().map(str::to_string));
        if id.as_ref().is_some_and(|id| remove_ids.contains(id)) {
            continue;
        }
        last_id = id;
        kept.push(line);
    }
    (kept.join("\n"), last_id)
}

/// Append a session entry's message to the messages list.
/// 尾部非对话条目：所有 `session/*` 扩展（成本、模型/思考/工具变更、标签、
/// 压缩、分支摘要、head 锚点、custom_message）。
///
/// 定位失败轮次时必须跳过它们，否则失败后追加的 compaction 会遮住
/// error assistant，使孤儿 user 无法被裁剪（P2-40）。
fn is_non_turn_trailing_entry(msg: &AgentMessage) -> bool {
    matches!(
        msg,
        AgentMessage::Extension(ext) if ext.kind.starts_with("session/")
    )
}

fn is_compaction_entry(entry: &yoagent::session::SessionEntry) -> bool {
    matches!(&entry.message, AgentMessage::Extension(ext) if ext.kind == KIND_COMPACTION)
}

fn is_branch_summary_entry(entry: &yoagent::session::SessionEntry) -> bool {
    matches!(&entry.message, AgentMessage::Extension(ext) if ext.kind == KIND_BRANCH_SUMMARY)
}

fn append_to_messages(entry: &yoagent::session::SessionEntry, msgs: &mut Vec<AgentMessage>) {
    if let Some(llm_msg) = entry.message.as_llm() {
        // Skip provider/diagnostic error messages.
        if let Message::Assistant {
            error_message: Some(_),
            ..
        } = llm_msg
        {
            return;
        }
        msgs.push(AgentMessage::Llm(llm_msg.clone()));
    } else if let AgentMessage::Extension(ext) = &entry.message {
        if ext.kind == KIND_BRANCH_SUMMARY {
            if let Some(summary) = ext.data["summary"].as_str()
                && !summary.is_empty()
            {
                let bs_text = format!(
                    "以下是本对话曾返回的一个分支的摘要：\n\n<summary>\n{}\n</summary>",
                    summary
                );
                msgs.push(AgentMessage::Llm(Message::User {
                    content: vec![Content::Text { text: bs_text }],
                    timestamp: Utc::now().timestamp_millis() as u64,
                }));
            }
        } else if ext.kind.starts_with("session/") {
            // Extension messages (metadata, etc.) are not sent to the LLM.
        } else {
            // Unknown extension kinds: include as extension messages.
            msgs.push(AgentMessage::Extension(ext.clone()));
        }
    }
}

// ── SessionInfo (for listing) ──────────────────────────────────────

/// Lightweight metadata about a session, used for listing and selection.
#[derive(Debug, Clone)]
pub struct SessionInfo {
    pub path: PathBuf,
    pub id: String,
    pub cwd: String,
    pub name: Option<String>,
    pub parent_session_path: Option<String>,
    pub created: DateTime<Utc>,
    pub modified: DateTime<Utc>,
    pub message_count: usize,
    pub first_message: String,
    pub all_messages_text: String,
}

use crate::agent::types::{
    message_is_assistant, message_is_tool_result, message_is_user, message_tool_call_count,
    message_usage,
};

/// Format a detailed session info string for /session display.
pub fn format_session_info(session: &Session) -> String {
    let entries = session.get_entries();
    let mut message_count: usize = 0;
    let mut user_messages: usize = 0;
    let mut assistant_messages: usize = 0;
    let mut tool_calls: usize = 0;
    let mut tool_results: usize = 0;
    let mut total_tokens: u64 = 0;
    let mut input_tokens: u64 = 0;
    let mut output_tokens: u64 = 0;
    let mut cache_read_tokens: u64 = 0;
    let mut cache_write_tokens: u64 = 0;

    for entry in entries {
        if let Some(llm_msg) = entry.message.as_llm() {
            message_count += 1;
            if message_is_user(&AgentMessage::Llm(llm_msg.clone())) {
                user_messages += 1;
            } else if message_is_assistant(&AgentMessage::Llm(llm_msg.clone())) {
                assistant_messages += 1;
                let tc_count = message_tool_call_count(&AgentMessage::Llm(llm_msg.clone()));
                tool_calls += tc_count;
            } else if message_is_tool_result(&AgentMessage::Llm(llm_msg.clone())) {
                tool_results += 1;
            }
            if let Some(usage) = message_usage(&AgentMessage::Llm(llm_msg.clone())) {
                input_tokens += usage.input;
                output_tokens += usage.output;
                cache_read_tokens += usage.cache_read;
                cache_write_tokens += usage.cache_write;
                total_tokens += usage.input + usage.output + usage.cache_read + usage.cache_write;
            }
        }
    }

    // 摘要请求没有 assistant 消息，usage 与成本来自独立的 session/cost 条目。
    let summary = session.summary_usage();
    input_tokens += summary.input;
    output_tokens += summary.output;
    cache_read_tokens += summary.cache_read;
    cache_write_tokens += summary.cache_write;
    total_tokens += summary.input + summary.output + summary.cache_read + summary.cache_write;
    let cost = session.total_cost();

    let session_id = session.session_id();
    let file_path = session.session_file();
    let name = session.session_name();

    let name_display = name
        .map(|n| n.to_string())
        .unwrap_or_else(|| "unnamed".to_string());
    let file_display = file_path
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "in-memory".to_string());

    let mut info = format!(
        "Session Info\n\n\
         Name: {name_display}\n\
         File: {file_display}\n\
         ID: {session_id}\n\
         \n\
         Messages\n\
         User: {user_messages}\n\
         Assistant: {assistant_messages}\n\
         Tool Calls: {tool_calls}\n\
         Tool Results: {tool_results}\n\
         Total: {message_count}\n\
         \n\
         Tokens\n\
         Input: {}\n\
         Output: {}",
        format_number(input_tokens),
        format_number(output_tokens),
    );
    if cache_read_tokens > 0 {
        info += &format!("\nCache Read: {}", format_number(cache_read_tokens));
    }
    if cache_write_tokens > 0 {
        info += &format!("\nCache Write: {}", format_number(cache_write_tokens));
    }
    info += &format!("\nTotal: {}", format_number(total_tokens));

    if cost > 0.0 {
        info += &format!("\n\nCost\nTotal: {:.4}", cost);
    }

    info
}

/// Per-(provider, model) prompt-cache statistics for `/cache-stats`.
/// Derived from persisted assistant usage entries; savings are priced
/// from the registry's catalog cost when a registry is available.
pub fn format_cache_stats(
    session: &Session,
    registry: Option<&crate::provider::ProviderRegistry>,
) -> String {
    #[derive(Default)]
    struct Stats {
        turns: u64,
        input_miss: u64,
        cache_read: u64,
        output: u64,
    }

    let mut by_model: std::collections::BTreeMap<(String, String), Stats> = Default::default();
    for entry in session.get_entries() {
        if let Some(Message::Assistant {
            provider,
            model,
            usage,
            error_message: None,
            ..
        }) = entry.message.as_llm()
        {
            let s = by_model
                .entry((provider.clone(), model.clone()))
                .or_default();
            s.turns += 1;
            s.input_miss += usage.input;
            s.cache_read += usage.cache_read;
            s.output += usage.output;
        }
    }

    if by_model.is_empty() {
        return "暂无缓存统计（尚未发起请求）。".to_string();
    }

    let mut out = String::from("缓存统计（本会话，按模型）");
    let (mut total_turns, mut total_miss, mut total_read) = (0u64, 0u64, 0u64);
    for ((provider, model), s) in &by_model {
        let prompt = s.input_miss + s.cache_read;
        let hit_pct = if prompt > 0 {
            s.cache_read as f64 / prompt as f64 * 100.0
        } else {
            0.0
        };
        out += &format!("\n\n{provider} / {model}");
        out += &format!(
            "\n  回合：{}  输入(未命中)：{}  缓存命中：{}  输出：{}",
            s.turns,
            format_number(s.input_miss),
            format_number(s.cache_read),
            format_number(s.output)
        );
        out += &format!("\n  命中率：{hit_pct:.1}%");
        if let Some(reg) = registry
            && let Ok(resolved) = reg.resolve(model, Some(provider))
        {
            let c = &resolved.model_config.cost;
            let saved = s.cache_read as f64
                * (c.input_per_million - c.cache_read_per_million).max(0.0)
                / 1_000_000.0;
            out += &format!(
                "  预估节省：${saved:.4}（目录价：输入 ${}/M、缓存 ${}/M）",
                c.input_per_million, c.cache_read_per_million
            );
        }
        total_turns += s.turns;
        total_miss += s.input_miss;
        total_read += s.cache_read;
    }
    let total_prompt = total_miss + total_read;
    let total_hit = if total_prompt > 0 {
        total_read as f64 / total_prompt as f64 * 100.0
    } else {
        0.0
    };
    out += &format!(
        "\n\n总计：{} 回合，命中率 {:.1}%，缓存命中 {} tokens",
        total_turns,
        total_hit,
        format_number(total_read)
    );
    out
}

/// Format a number in human-readable form (e.g. 1500 -> "1.5K", 1200000 -> "1.2M").
fn format_number(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}K", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

// ── Free functions ─────────────────────────────────────────────────

/// Encode a working directory path into a safe directory name.
pub fn encode_cwd_for_dir(cwd: &Path) -> String {
    let s = cwd.to_string_lossy();
    let cleaned = s
        .trim_start_matches('/')
        .trim_start_matches('\\')
        .replace(['/', '\\', ':'], "-");
    format!("--{}--", cleaned)
}

/// List all sessions in a directory, newest first.
pub fn list_sessions(session_dir: &Path) -> Vec<SessionInfo> {
    let mut sessions: Vec<SessionInfo> = Vec::new();
    let dir = match fs::read_dir(session_dir) {
        Ok(d) => d,
        Err(_) => return sessions,
    };
    for entry in dir.flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "jsonl")
            && let Some(info) = load_session_info(&path)
        {
            sessions.push(info);
        }
    }
    sessions.sort_by_key(|b| std::cmp::Reverse(b.created));
    sessions
}

/// List sessions across all project directories under a base directory.
pub fn list_all_sessions(
    base_dir: &Path,
    progress: Option<&dyn Fn(usize, usize)>,
) -> Vec<SessionInfo> {
    let dir = base_dir.to_path_buf();
    let mut all_sessions: Vec<SessionInfo> = Vec::new();

    let mut dirs = vec![dir.clone()];
    if let Ok(read_dir) = std::fs::read_dir(&dir) {
        for entry in read_dir.flatten() {
            let path = entry.path();
            if path.is_dir() {
                dirs.push(path);
            }
        }
    }

    let total_dirs = dirs.len();
    let mut loaded = 0;

    for session_dir in &dirs {
        let sessions = list_sessions(session_dir);
        loaded += 1;
        if let Some(ref cb) = progress {
            cb(loaded, total_dirs);
        }
        all_sessions.extend(sessions);
    }

    all_sessions.sort_by_key(|b| std::cmp::Reverse(b.created));
    all_sessions
}

/// Load metadata for a single session file.
pub fn load_session_info(path: &Path) -> Option<SessionInfo> {
    let content = fs::read_to_string(path).ok()?;
    let first_line = content.lines().next()?;
    let meta: SessionMeta = serde_json::from_str(first_line.trim()).ok()?;
    let created = DateTime::parse_from_rfc3339(&meta.created_at)
        .ok()?
        .with_timezone(&Utc);
    let modified = path.metadata().ok()?.modified().ok()?;
    let modified_dt: DateTime<Utc> = modified.into();

    // Parse entries for message count / text.
    let jsonl = content.split_once('\n').map(|(_, rest)| rest).unwrap_or("");
    let session = YoagentSession::from_jsonl(jsonl).ok()?;
    let all_entries = session.entries();

    let message_count = all_entries
        .iter()
        .filter(|e| e.message.as_llm().is_some())
        .count();

    let first_message = all_entries
        .iter()
        .find_map(|e| message_text(&e.message))
        .unwrap_or_default();

    let all_messages_text = all_entries
        .iter()
        .filter_map(|e| message_text(&e.message))
        .collect::<Vec<_>>()
        .join("\n");

    Some(SessionInfo {
        path: path.to_path_buf(),
        id: meta.id,
        cwd: meta.cwd,
        name: meta.name,
        parent_session_path: meta.parent_session,
        created,
        modified: modified_dt,
        message_count,
        first_message,
        all_messages_text,
    })
}

fn message_text(msg: &AgentMessage) -> Option<String> {
    match msg {
        AgentMessage::Llm(m) => match m {
            Message::User { content, .. }
            | Message::Assistant { content, .. }
            | Message::ToolResult { content, .. } => Some(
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
                    .join(""),
            ),
        },
        AgentMessage::Extension(ext) => ext
            .data
            .get("text")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
    }
}

/// Delete a session file.
pub fn delete_session(path: &Path) -> std::io::Result<()> {
    if path.exists() {
        fs::remove_file(path)?;
    }
    Ok(())
}

/// Fork a session: create a new session file from an existing one.
pub fn fork_session(
    source_path: &Path,
    target_dir: &Path,
    target_cwd: &Path,
    entry_id: Option<&str>,
    position: Option<&str>,
) -> std::io::Result<String> {
    let source_content = fs::read_to_string(source_path)?;
    let (_, jsonl) = source_content
        .split_once('\n')
        .unwrap_or(("", &source_content));

    let source_session = YoagentSession::from_jsonl(jsonl)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()))?;

    // Get entries for the fork.
    let entries = if let Some(target_id) = entry_id {
        let effective_leaf = match position.unwrap_or("before") {
            "at" => Some(target_id.to_string()),
            _ => {
                // "before" position: use target's parent as the leaf.
                source_session
                    .entry(target_id)
                    .and_then(|e| e.parent_id.clone())
            }
        };

        let Some(ref leaf) = effective_leaf else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Could not determine fork point",
            ));
        };

        // Get path from leaf to root.
        get_path_to_root(&source_session, leaf)
    } else {
        source_session.entries().to_vec()
    };

    // Create new session.
    let id = uuid::Uuid::new_v4().to_string();
    let created_at = Utc::now().to_rfc3339();
    let meta = SessionMeta {
        id: id.clone(),
        // 与 Session::fork_from 保持一致：fork 后的会话属于当前项目目录，
        // 而不是 "."（否则重开会提示 “session from different project: .”）。
        cwd: target_cwd.to_string_lossy().to_string(),
        created_at,
        name: None,
        parent_session: Some(source_path.to_string_lossy().to_string()),
    };

    let mut inner = YoagentSession::new();
    for entry in &entries {
        inner.append(entry.message.clone());
    }

    let meta_json = serde_json::to_string(&meta).map_err(std::io::Error::other)?;
    let entries_json = inner.to_jsonl();

    fs::create_dir_all(target_dir)?;
    let file_ts = meta.created_at.replace([':', '.'], "-");
    let file_name = format!("{}_{}.jsonl", file_ts, meta.id);
    let target_path = target_dir.join(&file_name);
    // 会话文件一律原子写（同 `flush`）：避免中途失败留下半截 JSONL。
    write_session_atomic(&target_path, &format!("{}\n{}\n", meta_json, entries_json))
        .map_err(|e| std::io::Error::other(e.to_string()))?;

    Ok(id)
}

fn get_path_to_root(
    session: &YoagentSession,
    leaf_id: &str,
) -> Vec<yoagent::session::SessionEntry> {
    let mut path = Vec::new();
    let mut cursor = Some(leaf_id.to_string());
    while let Some(id) = cursor {
        if let Some(entry) = session.entry(&id) {
            cursor = entry.parent_id.clone();
            path.push(entry.clone());
        } else {
            break;
        }
    }
    path.reverse();
    path
}

// Re-export yoagent's SessionEntry for convenience.
pub use yoagent::session::SessionEntry;

// ── Helpers ──────────────────────────────────────────────────────────

/// Insert synthetic `ToolResult` messages for orphaned tool calls.
///
/// When the user interrupts the agent mid-tool-execution (e.g. pressing
/// Escape) the session may have `Assistant` messages with `ToolCall`
/// content blocks that never received a matching `ToolResult`. Sending
/// such messages to an LLM API would produce an invalid conversation
/// history and cause an "Upstream request failed" error.
///
/// Pi-compatible: mirrors pi's `transform-messages.ts` second pass.
/// Also skips errored/aborted assistant messages (partial/incomplete).
fn cleanup_dangling_tool_calls(messages: &mut Vec<AgentMessage>) {
    use std::collections::HashSet;

    let mut result: Vec<AgentMessage> = Vec::with_capacity(messages.len());
    let mut pending_tool_calls: Vec<(String, String)> = Vec::new();
    let mut existing_result_ids: HashSet<String> = HashSet::new();

    for msg in messages.drain(..) {
        match &msg {
            AgentMessage::Llm(Message::Assistant {
                content,
                stop_reason,
                ..
            }) => {
                // Flush pending orphaned tool calls before next assistant.
                insert_synthetic_results(
                    &mut result,
                    &mut pending_tool_calls,
                    &mut existing_result_ids,
                );

                // Skip errored/aborted assistant messages — partial/incomplete.
                if matches!(stop_reason, StopReason::Error | StopReason::Aborted) {
                    continue;
                }

                // Track tool calls from this assistant message.
                let tool_calls: Vec<(String, String)> = content
                    .iter()
                    .filter_map(|c| {
                        if let Content::ToolCall { id, name, .. } = c {
                            Some((id.clone(), name.clone()))
                        } else {
                            None
                        }
                    })
                    .collect();

                if !tool_calls.is_empty() {
                    pending_tool_calls = tool_calls;
                    existing_result_ids = HashSet::new();
                }

                result.push(msg);
            }
            AgentMessage::Llm(Message::ToolResult { tool_call_id, .. }) => {
                existing_result_ids.insert(tool_call_id.clone());
                result.push(msg);
            }
            AgentMessage::Llm(Message::User { .. }) => {
                // User message interrupts tool flow — insert synthetic results.
                insert_synthetic_results(
                    &mut result,
                    &mut pending_tool_calls,
                    &mut existing_result_ids,
                );
                result.push(msg);
            }
            _ => {
                result.push(msg);
            }
        }
    }

    // Handle any remaining unresolved tool calls at the end of conversation.
    insert_synthetic_results(
        &mut result,
        &mut pending_tool_calls,
        &mut existing_result_ids,
    );

    *messages = result;
}

/// Insert synthetic error tool results for all pending orphaned tool calls.
fn insert_synthetic_results(
    result: &mut Vec<AgentMessage>,
    pending: &mut Vec<(String, String)>,
    existing: &mut HashSet<String>,
) {
    if pending.is_empty() {
        return;
    }
    for (id, name) in pending.drain(..) {
        if !existing.contains(&id) {
            result.push(AgentMessage::Llm(Message::ToolResult {
                tool_call_id: id,
                tool_name: name,
                content: vec![Content::Text {
                    text: "No result provided".into(),
                }],
                is_error: true,
                timestamp: now_ms(),
            }));
        }
    }
    existing.clear();
}

// ── get_default_session_dir ─────────────────────────────────────

/// Get the default session directory for a cwd.
pub fn get_default_session_dir(cwd: &Path) -> PathBuf {
    let rab_dir = directories::BaseDirs::new()
        .expect("Could not determine home directory")
        .home_dir()
        .join(".rab");
    rab_dir.join("sessions").join(encode_cwd_for_dir(cwd))
}

// ── Tests ─────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use yoagent::types::Message;

    fn user_msg(text: &str) -> AgentMessage {
        AgentMessage::Llm(Message::User {
            content: vec![yoagent::types::Content::Text {
                text: text.to_string(),
            }],
            timestamp: yoagent::types::now_ms(),
        })
    }

    fn asst_msg(text: &str) -> AgentMessage {
        AgentMessage::Llm(
            Message::assistant(
                vec![yoagent::types::Content::Text {
                    text: text.to_string(),
                }],
                yoagent::types::StopReason::Stop,
                "test-model",
                "test-provider",
                yoagent::types::Usage::default(),
            )
            .with_timestamp(yoagent::types::now_ms()),
        )
    }

    #[test]
    fn test_create_does_not_flush() {
        let tmp = tempfile::TempDir::new().unwrap();
        let sessions_dir = tmp.path().join("sessions");
        let cwd = tmp.path().join("project");
        std::fs::create_dir_all(&cwd).unwrap();

        let mut s = Session::create(&cwd, &sessions_dir).unwrap();
        // create no longer flushes — session is persisted on first mutation
        assert!(!s.is_persisted());

        // First mutation triggers flush
        s.append_message(user_msg("hello"));
        // append_message doesn't auto-flush at Session level either —
        // ensure_flushed is called from AgentSession level.
        // Verify flush works when called explicitly.
        s.flush(Some(&sessions_dir)).unwrap();
        assert!(s.is_persisted());
        assert!(s.session_file().unwrap().exists());
    }

    #[test]
    fn test_append_and_context() {
        let tmp = tempfile::TempDir::new().unwrap();
        let sessions_dir = tmp.path().join("sessions");
        let cwd = tmp.path().join("project");
        std::fs::create_dir_all(&cwd).unwrap();

        let mut s = Session::create(&cwd, &sessions_dir).unwrap();
        s.append_message(user_msg("hello"));
        s.append_message(asst_msg("hi there"));

        let ctx = s.build_context();
        assert_eq!(ctx.messages.len(), 2);
    }

    #[test]
    fn prune_images_keeps_newest_and_rewrites_file() {
        let tmp = tempfile::TempDir::new().unwrap();
        let sessions_dir = tmp.path().join("sessions");
        let cwd = tmp.path().join("project");
        std::fs::create_dir_all(&cwd).unwrap();

        let mut s = Session::create(&cwd, &sessions_dir).unwrap();
        for index in 1u64..=3 {
            s.append_message(AgentMessage::Llm(Message::User {
                content: vec![
                    Content::Text {
                        text: format!("msg-{index}"),
                    },
                    Content::Image {
                        data: "QUJD".to_string(),
                        mime_type: "image/png".to_string(),
                    },
                ],
                timestamp: index,
            }));
        }
        s.flush(Some(&sessions_dir)).unwrap();
        let path = s.session_file().unwrap().to_path_buf();
        let before = fs::read_to_string(&path).unwrap();
        assert_eq!(before.matches("\"type\":\"image\"").count(), 3);

        let dry = s.prune_images(1, true).unwrap();
        assert_eq!((dry.found, dry.kept, dry.removed), (3, 1, 2));
        // 已 flush 时，dry-run 基线必须等于磁盘字节数（含两个结尾换行）。
        assert_eq!(dry.bytes_before, before.len() as u64);
        assert_eq!(
            fs::read_to_string(&path)
                .unwrap()
                .matches("\"type\":\"image\"")
                .count(),
            3,
            "dry-run 不得写入"
        );

        let report = s.prune_images(1, false).unwrap();
        assert_eq!((report.found, report.kept, report.removed), (3, 1, 2));
        // dry-run 报告的就是将要写出的完整 JSONL 字节数。
        assert_eq!(dry.bytes_after, report.bytes_after);
        let after = fs::read_to_string(&path).unwrap();
        assert_eq!(after.matches("\"type\":\"image\"").count(), 1);
        assert_eq!(after.matches("[图片已清理]").count(), 2);
        assert!(after.contains("msg-3"));
        // 内存上下文同步更新，不依赖下次 flush。
        let images: usize = s
            .build_context()
            .messages
            .iter()
            .map(|msg| match msg {
                AgentMessage::Llm(Message::User { content, .. }) => {
                    crate::util::image::count_images(content)
                }
                _ => 0,
            })
            .sum();
        assert_eq!(images, 1);
    }

    /// P3-44：未持久化会话的 dry-run 也必须按写盘格式（含两个换行）估算。
    #[test]
    fn prune_images_dry_run_uses_write_format_for_unpersisted_session() {
        let mut s = Session::in_memory(Path::new("/tmp/test"));
        s.append_message(user_msg("hello"));
        s.append_message(asst_msg("hi"));
        let meta_line = serde_json::to_string(&s.meta).unwrap();
        let expected = (meta_line.len() + s.inner.to_jsonl().len() + 2) as u64;
        let report = s.prune_images(0, true).unwrap();
        assert_eq!(report.removed, 0, "没有图片时只做统计");
        assert_eq!(report.bytes_before, expected);
        assert_eq!(report.bytes_after, expected);
    }

    #[test]
    fn test_metadata_tracking() {
        let mut s = Session::in_memory(Path::new("/tmp/test"));
        s.append_message(user_msg("hello"));
        s.append_thinking_level_change("high");
        s.append_model_change("deepseek", "deepseek-v4-pro");
        s.append_active_tools_change(&["read".to_string(), "write".to_string()]);
        s.append_message(asst_msg("response"));

        let ctx = s.build_context();
        assert_eq!(ctx.thinking_level, "high");
        assert_eq!(
            ctx.model,
            Some(("deepseek".to_string(), "deepseek-v4-pro".to_string()))
        );
        assert_eq!(
            ctx.active_tool_names,
            Some(vec!["read".to_string(), "write".to_string()])
        );
        assert_eq!(ctx.messages.len(), 2); // only conversation messages
    }

    #[test]
    fn test_branch_navigation() {
        let mut s = Session::in_memory(Path::new("/tmp/test"));
        let m1 = s.append_message(user_msg("one"));
        s.append_message(asst_msg("response one"));
        let _m2 = s.append_message(user_msg("two"));
        s.append_message(asst_msg("response two"));

        assert_eq!(s.get_entries().len(), 4);
        assert_eq!(
            s.get_leaf_id().as_deref(),
            Some(s.get_entries().last().unwrap().id.as_str())
        );

        // Branch back to first user message.
        s.set_leaf_id(&m1).unwrap();
        assert_eq!(s.get_leaf_id().as_deref(), Some(m1.as_str()));

        // Append a new branch.
        s.append_message(asst_msg("alternate response"));
        assert_eq!(s.get_entries().len(), 5);

        let ctx = s.build_context();
        assert_eq!(ctx.messages.len(), 2);
        assert_eq!(ctx.thinking_level, "off");
    }

    #[test]
    fn test_label_support() {
        let mut s = Session::in_memory(Path::new("/tmp/test"));
        let msg_id = s.append_message(user_msg("important message"));
        s.append_message(asst_msg("ok"));

        // Set label.
        s.append_label_change(&msg_id, Some("important")).unwrap();
        assert_eq!(s.get_label(&msg_id).as_deref(), Some("important"));

        // Clear label.
        s.append_label_change(&msg_id, None).unwrap();
        assert_eq!(s.get_label(&msg_id), None);
    }

    #[test]
    fn test_list_sessions() {
        let tmp = tempfile::TempDir::new().unwrap();
        let sessions_dir = tmp.path().join("sessions");
        let cwd = tmp.path().join("project");
        std::fs::create_dir_all(&cwd).unwrap();

        let mut s = Session::create(&cwd, &sessions_dir).unwrap();
        s.append_message(user_msg("first"));
        s.append_message(asst_msg("response"));
        s.flush(Some(&sessions_dir)).unwrap();
        drop(s);

        let sessions = list_sessions(&sessions_dir);
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].message_count, 2);
    }

    #[test]
    fn test_delete_session() {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("test.jsonl");
        // Write a minimal session file
        let meta = SessionMeta {
            id: "test".to_string(),
            cwd: "/".to_string(),
            created_at: Utc::now().to_rfc3339(),
            name: None,
            parent_session: None,
        };
        let meta_json = serde_json::to_string(&meta).unwrap();
        std::fs::write(&path, format!("{}\n", meta_json)).unwrap();
        assert!(path.exists());
        delete_session(&path).unwrap();
        assert!(!path.exists());
        delete_session(&path).unwrap(); // deleting non-existent should be ok
    }

    #[test]
    fn test_encode_cwd() {
        assert_eq!(
            encode_cwd_for_dir(Path::new("/home/user/project")),
            "--home-user-project--"
        );
    }

    #[test]
    fn test_compaction_context() {
        let mut s = Session::in_memory(Path::new("/tmp/test"));
        s.append_message(user_msg("old message"));
        s.append_compaction("earlier work summarized", "entry_kept", 5000, None);
        s.append_message(user_msg("new message"));

        let ctx = s.build_context();
        // compaction summary + new message
        assert!(matches!(
            &ctx.messages[0],
            AgentMessage::Llm(Message::User { .. })
        ));
        let text = crate::agent::types::message_text(&ctx.messages[0]);
        assert!(text.contains("earlier work summarized"));
        assert_eq!(ctx.messages.len(), 2);
    }

    /// P1-29：第二次压缩后只使用最新摘要 + 它保留的条目，不重放已折叠消息。
    #[test]
    fn multiple_compactions_do_not_replay_summarized_messages() {
        let mut s = Session::in_memory(Path::new("/tmp/test"));
        s.append_message(user_msg("m1"));
        let a1 = s.append_message(asst_msg("a1"));
        s.append_compaction("summary1", &a1, 10, None);
        s.append_message(user_msg("m2"));
        let a2 = s.append_message(asst_msg("a2"));
        s.append_compaction("summary2", &a2, 10, None);
        s.append_message(user_msg("m3"));

        let texts: Vec<String> = s
            .build_context()
            .messages
            .iter()
            .map(crate::agent::types::message_text)
            .collect();
        assert_eq!(texts.len(), 3, "{texts:?}");
        assert!(texts[0].contains("summary2"), "{texts:?}");
        assert_eq!(texts[1], "a2");
        assert_eq!(texts[2], "m3");
        assert!(
            !texts.iter().any(|text| text.contains("m1")
                || text.contains("m2")
                || text.contains("summary1")),
            "messages folded by the last summary must not be replayed: {texts:?}"
        );
    }

    #[test]
    fn test_branch_summary_in_context() {
        let mut s = Session::in_memory(Path::new("/tmp/test"));
        s.append_message(user_msg("first"));
        s.append_branch_summary("some_entry", "Abandoned branch work", None);
        s.append_message(asst_msg("continued"));

        let ctx = s.build_context();
        // branch summary should be included as a user message
        assert_eq!(ctx.messages.len(), 3);
        assert!(
            crate::agent::types::message_text(&ctx.messages[1]).contains("Abandoned branch work")
        );
    }

    #[test]
    fn test_open_missing_file() {
        let s = Session::open(Path::new("/nonexistent/file.jsonl"), None);
        assert!(!s.session_id().is_empty());
        assert!(s.get_entries().is_empty());
    }

    #[test]
    fn test_find_entries() {
        let mut s = Session::in_memory(Path::new("/tmp/test"));
        s.append_message(user_msg("hello"));
        s.append_thinking_level_change("high");
        s.append_model_change("p", "m");

        let msgs = s.find_entries("message");
        assert_eq!(msgs.len(), 1);
        let thinking = s.find_entries("thinking_level_change");
        assert_eq!(thinking.len(), 1);
        let models = s.find_entries("model_change");
        assert_eq!(models.len(), 1);
    }

    #[test]
    fn test_session_name() {
        let mut s = Session::in_memory(Path::new("/tmp/test"));
        assert!(s.session_name().is_none());
        s.append_session_info("My Task");
        assert_eq!(s.session_name(), Some("My Task"));
        s.append_session_info("");
        assert_eq!(s.session_name(), Some(""));
    }

    #[test]
    fn test_append_message_with_cost() {
        let mut s = Session::in_memory(Path::new("/tmp/test"));
        let cost = MessageCost::new(0.001, 0.002, 0.0, 0.0);
        let id = s.append_message_with_cost(asst_msg("costly"), cost);
        let stored = s.entry_cost(&id);
        assert!(stored.is_some());
        assert!((stored.unwrap().total - 0.003).abs() < f64::EPSILON);
    }

    #[test]
    fn test_continue_recent_creates_new_when_empty() {
        let tmp = tempfile::TempDir::new().unwrap();
        let sessions_dir = tmp.path().join("sessions");
        let cwd = tmp.path().join("project");
        std::fs::create_dir_all(&cwd).unwrap();

        let s = Session::continue_recent(&cwd, &sessions_dir).unwrap();
        assert!(!s.session_id().is_empty());
        assert!(s.get_entries().is_empty());
    }

    #[test]
    fn test_full_persistence_flow() {
        let tmp = tempfile::TempDir::new().unwrap();
        let cwd = tmp.path().join("project");
        std::fs::create_dir_all(&cwd).unwrap();

        let mut session = crate::agent::AgentSession::create(&cwd, None);
        assert!(!session.is_persisted(), "should not persist on create");

        session.on_model_change("anthropic", "claude-sonnet-4-20250514");
        session.on_thinking_level_change("high");
        assert!(
            !session.is_persisted(),
            "should not persist on metadata only"
        );

        use yoagent::types::*;
        let user_msg = AgentMessage::Llm(Message::User {
            content: vec![Content::Text {
                text: "hello".to_string(),
            }],
            timestamp: 1000,
        });
        session.on_agent_event(&AgentEvent::MessageEnd { message: user_msg });

        assert!(session.is_persisted(), "should persist after first message");
        let path = session.session_file().expect("should have a file path");
        assert!(path.exists(), "file should exist on disk");

        let content = std::fs::read_to_string(&path).unwrap();
        assert!(
            content.contains("hello"),
            "file should contain the message text"
        );
        assert!(
            content.contains("claude-sonnet-4-20250514"),
            "file should contain model info"
        );

        // Second message — ensure_flushed now always writes, so it should update the file
        let asst_msg = AgentMessage::Llm(Message::assistant(
            vec![Content::Text {
                text: "hi there".to_string(),
            }],
            yoagent::types::StopReason::Stop,
            "claude-sonnet-4-20250514",
            "anthropic",
            yoagent::types::Usage::default(),
        ));
        session.on_agent_event(&AgentEvent::MessageEnd { message: asst_msg });

        let content2 = std::fs::read_to_string(&path).unwrap();
        assert!(
            content2.contains("hello"),
            "file should still contain user message"
        );
        assert!(
            content2.contains("hi there"),
            "file should contain assistant response"
        );
        assert!(content2.len() > content.len(), "file should have grown");
    }

    // ── cleanup_dangling_tool_calls tests ──────────────────────

    fn asst_with_tool_call(id: &str, name: &str) -> AgentMessage {
        AgentMessage::Llm(
            Message::assistant(
                vec![
                    yoagent::types::Content::Text {
                        text: "Let me calculate that".into(),
                    },
                    yoagent::types::Content::tool_call(
                        id,
                        name,
                        serde_json::json!({ "expression": "2 + 2" }),
                    ),
                ],
                yoagent::types::StopReason::ToolUse,
                "test-model",
                "test-provider",
                yoagent::types::Usage::default(),
            )
            .with_timestamp(yoagent::types::now_ms()),
        )
    }

    fn tool_result_msg(tool_call_id: &str) -> AgentMessage {
        AgentMessage::Llm(Message::ToolResult {
            tool_call_id: tool_call_id.into(),
            tool_name: "test-tool".into(),
            content: vec![yoagent::types::Content::Text { text: "4".into() }],
            is_error: false,
            timestamp: yoagent::types::now_ms(),
        })
    }

    #[test]
    fn test_cleanup_dangling_tool_call_inserts_synthetic_result() {
        // Assistant makes a tool call, user responds without providing result.
        let mut msgs = vec![
            user_msg("calculate 2+2"),
            asst_with_tool_call("call_123", "calculate"),
            user_msg("never mind, what's your name?"),
        ];

        cleanup_dangling_tool_calls(&mut msgs);

        // Should have 4 messages: user, assistant (tool call), synthetic tool result, user
        assert_eq!(msgs.len(), 4);

        // The synthetic tool result should be an error with "No result provided"
        if let AgentMessage::Llm(Message::ToolResult {
            tool_call_id,
            is_error,
            content,
            ..
        }) = &msgs[2]
        {
            assert_eq!(tool_call_id, "call_123");
            assert!(*is_error);
            if let yoagent::types::Content::Text { text } = &content[0] {
                assert_eq!(text, "No result provided");
            } else {
                panic!("expected text content");
            }
        } else {
            panic!("expected synthetic ToolResult at index 2");
        }
    }

    #[test]
    fn test_cleanup_preserves_matching_tool_result() {
        // Normal flow: assistant makes tool call, tool result is provided.
        let mut msgs = vec![
            user_msg("calculate 2+2"),
            asst_with_tool_call("call_456", "calculate"),
            tool_result_msg("call_456"),
            user_msg("thanks"),
        ];

        cleanup_dangling_tool_calls(&mut msgs);

        // Should be unchanged — the tool call has a matching result.
        assert_eq!(msgs.len(), 4);
        if let AgentMessage::Llm(Message::ToolResult {
            tool_call_id,
            is_error,
            ..
        }) = &msgs[2]
        {
            assert_eq!(tool_call_id, "call_456");
            assert!(!*is_error, "original result should not be marked error");
        } else {
            panic!("expected ToolResult at index 2");
        }
    }

    #[test]
    fn test_cleanup_skips_errored_assistant() {
        // Errored/aborted assistant messages should be removed entirely.
        let mut msgs = vec![
            user_msg("hello"),
            AgentMessage::Llm(
                Message::assistant(
                    vec![],
                    yoagent::types::StopReason::Error,
                    "test-model",
                    "test-provider",
                    yoagent::types::Usage::default(),
                )
                .with_timestamp(yoagent::types::now_ms()),
            ),
            user_msg("hello again"),
        ];

        cleanup_dangling_tool_calls(&mut msgs);

        // The errored assistant should be removed.
        assert_eq!(msgs.len(), 2);
        assert!(
            matches!(&msgs[0], AgentMessage::Llm(Message::User { .. })),
            "first msg should be user"
        );
        assert!(
            matches!(&msgs[1], AgentMessage::Llm(Message::User { .. })),
            "second msg should be user"
        );
    }

    #[test]
    fn test_cleanup_handles_end_of_conversation() {
        // Conversation ends with assistant tool calls (user interrupted mid-execution).
        let mut msgs = vec![
            user_msg("do something"),
            asst_with_tool_call("call_789", "some_tool"),
        ];

        cleanup_dangling_tool_calls(&mut msgs);

        // Should have 3 messages: user, assistant, synthetic tool result.
        assert_eq!(msgs.len(), 3);
        if let AgentMessage::Llm(Message::ToolResult {
            tool_call_id,
            is_error,
            ..
        }) = &msgs[2]
        {
            assert_eq!(tool_call_id, "call_789");
            assert!(*is_error);
        } else {
            panic!("expected synthetic ToolResult at end");
        }
    }

    #[test]
    fn test_cleanup_consecutive_assistants() {
        // Two assistant messages in a row (usually shouldn't happen, but be safe).
        let mut msgs = vec![
            user_msg("hello"),
            asst_with_tool_call("call_111", "tool_a"),
            // Second assistant without resolving first tool call
            asst_msg("actually let me just answer"),
        ];

        cleanup_dangling_tool_calls(&mut msgs);

        // Should have 4: user, first asst, synthetic result, second asst.
        assert_eq!(msgs.len(), 4);
        if let AgentMessage::Llm(Message::ToolResult {
            tool_call_id,
            is_error,
            ..
        }) = &msgs[2]
        {
            assert_eq!(tool_call_id, "call_111");
            assert!(*is_error);
        } else {
            panic!("expected synthetic ToolResult at index 2");
        }
    }

    #[test]
    fn test_cleanup_handles_aborted_assistant() {
        // Aborted assistant messages should be skipped like errored ones.
        let mut msgs = vec![
            user_msg("hello"),
            AgentMessage::Llm(
                Message::assistant(
                    vec![],
                    yoagent::types::StopReason::Aborted,
                    "test-model",
                    "test-provider",
                    yoagent::types::Usage::default(),
                )
                .with_timestamp(yoagent::types::now_ms()),
            ),
            user_msg("continue"),
        ];

        cleanup_dangling_tool_calls(&mut msgs);

        assert_eq!(msgs.len(), 2);
        assert!(
            matches!(&msgs[0], AgentMessage::Llm(Message::User { .. })),
            "first msg should be user"
        );
        assert!(
            matches!(&msgs[1], AgentMessage::Llm(Message::User { .. })),
            "second msg should be user"
        );
    }

    #[test]
    fn test_cleanup_multiple_orphaned_tool_calls() {
        // Assistant makes multiple tool calls, none are resolved.
        let mut msgs = vec![
            user_msg("do everything"),
            AgentMessage::Llm(
                Message::assistant(
                    vec![
                        yoagent::types::Content::Text {
                            text: "Running all tools".into(),
                        },
                        yoagent::types::Content::tool_call(
                            "call_1",
                            "tool_a",
                            serde_json::json!({}),
                        ),
                        yoagent::types::Content::tool_call(
                            "call_2",
                            "tool_b",
                            serde_json::json!({}),
                        ),
                    ],
                    yoagent::types::StopReason::ToolUse,
                    "test-model",
                    "test-provider",
                    yoagent::types::Usage::default(),
                )
                .with_timestamp(yoagent::types::now_ms()),
            ),
            user_msg("actually stop"),
        ];

        cleanup_dangling_tool_calls(&mut msgs);

        // Should have: user, assistant, synthetic result for call_1, synthetic result for call_2, user
        assert_eq!(msgs.len(), 5);

        // Check both synthetic results exist
        let synthetic_ids: Vec<&str> = msgs
            .iter()
            .filter_map(|msg| {
                if let AgentMessage::Llm(Message::ToolResult {
                    tool_call_id,
                    is_error,
                    ..
                }) = msg
                {
                    if *is_error {
                        Some(tool_call_id.as_str())
                    } else {
                        None
                    }
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(synthetic_ids, vec!["call_1", "call_2"]);
    }

    #[test]
    fn test_format_cache_stats_aggregates_per_model() {
        let tmp = tempfile::TempDir::new().unwrap();
        let cwd = tmp.path().join("project");
        std::fs::create_dir_all(&cwd).unwrap();
        let sessions_dir = tmp.path().join("sessions");
        let mut session = Session::create(&cwd, &sessions_dir).unwrap();

        let usage = |input: u64, cache_read: u64, output: u64| yoagent::types::Usage {
            input,
            cache_read,
            cache_write: 0,
            output,
            total_tokens: input + cache_read + output,
        };
        let append =
            |session: &mut Session, provider: &str, model: &str, u: yoagent::types::Usage| {
                session.append_message(AgentMessage::Llm(Message::assistant(
                    vec![Content::Text { text: "ok".into() }],
                    yoagent::types::StopReason::Stop,
                    model.to_string(),
                    provider.to_string(),
                    u,
                )));
            };
        append(
            &mut session,
            "deepseek",
            "deepseek-flash",
            usage(100, 900, 10),
        );
        append(&mut session, "deepseek", "deepseek-flash", usage(100, 0, 5));
        append(&mut session, "other", "other-model", usage(50, 50, 5));

        let text = format_cache_stats(&session, None);
        // deepseek-flash: 900 / (200 + 900) = 81.8%
        assert!(text.contains("deepseek-flash"), "text: {text}");
        assert!(text.contains("81.8%"), "text: {text}");
        assert!(text.contains("other-model"), "text: {text}");
        assert!(text.contains("总计"), "text: {text}");
    }

    #[test]
    fn test_format_cache_stats_empty_session() {
        let session = Session::in_memory(Path::new("/tmp/test"));
        assert!(format_cache_stats(&session, None).contains("暂无缓存统计"));
    }

    fn jsonl_names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|n| n.ends_with(".jsonl"))
            .collect();
        names.sort();
        names
    }

    fn backup_names(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|n| n.contains(".corrupt-"))
            .collect()
    }

    fn image_count(session: &Session) -> usize {
        session
            .get_entries()
            .iter()
            .filter_map(|entry| entry.message.as_llm())
            .map(|message| match message {
                Message::User { content, .. } | Message::ToolResult { content, .. } => {
                    crate::util::image::count_images(content)
                }
                _ => 0,
            })
            .sum()
    }

    /// `--session <自定义文件名>` 必须写回原文件，而不是按元数据另建副本。
    #[test]
    fn flush_writes_back_to_opened_path_and_appends() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path().join("s");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("custom.jsonl");
        let meta =
            "{\"id\":\"custom-id-1\",\"cwd\":\"/tmp\",\"createdAt\":\"2026-12-01T00:00:00Z\"}";
        std::fs::write(&path, format!("{meta}\n")).unwrap();

        let mut s = Session::open(&path, None);
        s.append_message(user_msg("one"));
        s.flush(Some(&dir)).unwrap();
        assert_eq!(jsonl_names(&dir), vec!["custom.jsonl".to_string()]);
        let body = std::fs::read_to_string(&path).unwrap();
        assert!(body.contains("\"one\""), "body: {body}");

        // 第二次 flush 走追加路径：仍只有一个文件，且只有一份 one。
        s.append_message(user_msg("two"));
        s.flush(Some(&dir)).unwrap();
        assert_eq!(jsonl_names(&dir), vec!["custom.jsonl".to_string()]);
        let body = std::fs::read_to_string(&path).unwrap();
        assert!(body.contains("\"one\""), "body: {body}");
        assert!(body.contains("\"two\""), "body: {body}");
        assert_eq!(body.matches("\"one\"").count(), 1, "duplicated: {body}");
    }

    /// 解析失败时备份原文件并以空会话继续，不能静默丢历史。
    #[test]
    fn open_backs_up_corrupt_session() {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("broken.jsonl");
        let meta = "{\"id\":\"broken-1\",\"cwd\":\"/tmp\",\"createdAt\":\"2026-12-01T00:00:00Z\"}";
        std::fs::write(&path, format!("{meta}\n{{\"id\":\"e1\",broken\n")).unwrap();

        let mut s = Session::open(&path, None);
        assert!(s.get_entries().is_empty());
        assert_eq!(backup_names(tmp.path()).len(), 1);
        // 写入前原文件保持不变（只备份）。
        assert!(std::fs::read_to_string(&path).unwrap().contains("broken"));

        // 首次写入必须全量重建：坏行消失，文件可再次解析，且不追加到坏行之后。
        s.append_message(user_msg("recovered"));
        s.flush(Some(tmp.path())).unwrap();
        let body = std::fs::read_to_string(&path).unwrap();
        assert!(!body.contains("\"e1\",broken"), "bad line survived: {body}");
        assert!(body.contains("recovered"), "body: {body}");
        let reopened = Session::open(&path, None);
        assert_eq!(reopened.get_entries().len(), 1);
    }

    /// meta 行损坏同样要备份并可在下次写入时自愈。
    #[test]
    fn open_recovers_corrupt_meta() {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("badmeta.jsonl");
        let entry = "{\"id\":\"e1\",\"parent_id\":null,\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"hi\"}],\"timestamp\":1},\"timestamp\":1}";
        std::fs::write(&path, format!("{{NOT-META\n{entry}\n")).unwrap();

        let mut s = Session::open(&path, None);
        assert!(s.get_entries().is_empty());
        assert_eq!(backup_names(tmp.path()).len(), 1);

        s.append_message(user_msg("after-recovery"));
        s.flush(Some(tmp.path())).unwrap();
        let reopened = Session::open(&path, None);
        assert_eq!(reopened.get_entries().len(), 1);
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .lines()
                .next()
                .unwrap()
                .contains("\"id\""),
            "meta line should be rebuilt"
        );
    }

    /// 同一份损坏内容重复打开只产生一个备份。
    #[test]
    fn corrupt_backup_is_deduplicated() {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("broken.jsonl");
        let meta = "{\"id\":\"broken-1\",\"cwd\":\"/tmp\",\"createdAt\":\"2026-12-01T00:00:00Z\"}";
        std::fs::write(&path, format!("{meta}\n{{\"id\":\"e1\",broken\n")).unwrap();

        let _ = Session::open(&path, None);
        let _ = Session::open(&path, None);
        assert_eq!(backup_names(tmp.path()).len(), 1);
    }

    /// prune 写盘失败时内存与持久化状态必须保持原样。
    #[test]
    fn prune_write_failure_keeps_memory_and_state() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path().join("s");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("images.jsonl");
        let meta = "{\"id\":\"img-1\",\"cwd\":\"/tmp\",\"createdAt\":\"2026-12-01T00:00:00Z\"}";
        let mut body = String::from(meta);
        body.push('\n');
        for index in 1..=2 {
            // 同一分支：e2 的 parent 指向 e1（否则当前分支只含 e2）。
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

        let mut session = Session::open(&path, None);
        assert_eq!(image_count(&session), 2);
        assert_eq!(session.persisted_entries, 2);

        // 用目录顶替文件，让原子 rename 失败。
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();

        assert!(session.prune_images(1, false).is_err());
        assert_eq!(
            image_count(&session),
            2,
            "memory must not change on failure"
        );
        assert_eq!(
            session.persisted_entries, 2,
            "persisted state must not advance"
        );
    }

    /// fork 后的会话必须记录目标项目目录，而不是 "."。
    #[test]
    fn fork_session_records_target_cwd() {
        let tmp = tempfile::TempDir::new().unwrap();
        let source = tmp.path().join("source.jsonl");
        let meta = "{\"id\":\"src-1\",\"cwd\":\"/old\",\"createdAt\":\"2026-12-01T00:00:00Z\"}";
        let entry = "{\"id\":\"e1\",\"parent_id\":null,\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"hi\"}],\"timestamp\":1},\"timestamp\":1}";
        std::fs::write(&source, format!("{meta}\n{entry}\n")).unwrap();

        let target_dir = tmp.path().join("forked");
        let id = fork_session(&source, &target_dir, Path::new("/new-proj"), None, None).unwrap();
        let mut files: Vec<_> = std::fs::read_dir(&target_dir)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .collect();
        files.sort();
        assert_eq!(files.len(), 1);
        let body = std::fs::read_to_string(&files[0]).unwrap();
        assert!(body.contains("\"cwd\":\"/new-proj\""), "body: {body}");
        assert!(body.contains(&id), "body: {body}");
        assert!(!body.contains("\"cwd\":\".\""), "body: {body}");
    }

    /// dry-run 即使会话尚未落盘也不写文件。
    #[test]
    fn prune_dry_run_never_writes() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut s = Session::in_memory(tmp.path());
        s.append_message(user_msg("hello"));
        let report = s.prune_images(1, true).unwrap();
        assert!(report.dry_run);
        assert_eq!(jsonl_names(tmp.path()), Vec::<String>::new());
    }

    fn error_msg(text: &str) -> AgentMessage {
        AgentMessage::Llm(
            Message::assistant(
                vec![],
                yoagent::types::StopReason::Error,
                "test-model",
                "test-provider",
                yoagent::types::Usage::default(),
            )
            .with_error_message(text)
            .with_timestamp(yoagent::types::now_ms()),
        )
    }

    fn count_user_text(messages: &[AgentMessage], text: &str) -> usize {
        messages
            .iter()
            .filter(|m| {
                matches!(m, AgentMessage::Llm(Message::User { .. }))
                    && crate::agent::types::message_text(m) == text
            })
            .count()
    }

    /// P2-29：溢出重试前裁剪失败回合，只删除尾部那一份；更早的同文 user
    /// 与其后续助手回复必须保留。裁剪后再重发，上下文里该请求仍只有一份。
    #[test]
    fn prune_failed_turn_keeps_earlier_same_text_context() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut s = Session::in_memory(tmp.path());
        s.append_message(user_msg("same"));
        s.append_message_with_cost(asst_msg("old answer"), MessageCost::ZERO);
        // 本轮失败：user + 错误 assistant，事件持久化会各带一条成本元数据。
        s.append_message_with_cost(user_msg("same"), MessageCost::ZERO);
        s.append_message_with_cost(error_msg("429 too many requests"), MessageCost::ZERO);

        assert!(s.prune_orphan_user_message(), "失败回合应被裁剪");

        let context = s.build_context().messages;
        assert_eq!(count_user_text(&context, "same"), 1);
        assert!(
            context
                .iter()
                .any(|m| crate::agent::types::message_text(m) == "old answer"),
            "更早的合法上下文不能被删除"
        );

        // 重发本轮请求（模拟溢出恢复）：出现第二份属于新回合，而不是第三条。
        s.append_message(user_msg("same"));
        let context = s.build_context().messages;
        assert_eq!(count_user_text(&context, "same"), 2);
        assert_eq!(context.len(), 3, "历史 user/assistant + 重发 user");
    }

    /// P3-31：摘要请求的 usage/cost 单独入账，并计入 /session 的汇总。
    #[test]
    fn summary_cost_and_usage_are_counted() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut s = Session::in_memory(tmp.path());
        s.append_message_with_cost(asst_msg("costly"), MessageCost::new(0.001, 0.002, 0.0, 0.0));
        let usage = yoagent::types::Usage {
            input: 10,
            output: 5,
            cache_read: 2,
            cache_write: 1,
            total_tokens: 18,
        };
        s.append_summary_cost(&usage, MessageCost::new(0.01, 0.02, 0.003, 0.004));

        assert!((s.total_cost() - 0.04).abs() < 1e-9);
        let aggregate = s.summary_usage();
        assert_eq!(aggregate.input, 10);
        assert_eq!(aggregate.output, 5);
        assert_eq!(aggregate.cache_read, 2);
        assert_eq!(aggregate.cache_write, 1);
        assert_eq!(aggregate.total_tokens, 18);

        let info = format_session_info(&s);
        assert!(info.contains("Cost"), "info={info}");
        assert!(info.contains("Input: 10"), "info={info}");
        assert!(info.contains("Output: 5"), "info={info}");
        assert!(info.contains("Cache Read: 2"), "info={info}");
    }

    /// 裁剪后 head 必须回到失败轮次的前驱，而不是 JSONL 最后一行（无关分支）。
    #[test]
    fn prune_keeps_head_on_the_failed_turn_predecessor() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut s = Session::in_memory(tmp.path());
        s.append_message(user_msg("one"));
        let predecessor = s.append_message(asst_msg("ok"));
        let root = s.get_entries()[0].id.clone();
        s.set_leaf_id(&root).unwrap();
        let unrelated = s.append_message(user_msg("unrelated branch"));
        s.set_leaf_id(&predecessor).unwrap();
        let failed = s.append_message(user_msg("failed"));
        s.append_message(error_msg("context_length_exceeded"));

        assert!(s.prune_orphan_user_message());
        let branch = s.get_branch(None);
        let anchor = branch.last().expect("head anchor");
        assert!(matches!(
            &anchor.message,
            AgentMessage::Extension(ext) if ext.kind == KIND_HEAD_ANCHOR
        ));
        assert_eq!(branch[branch.len() - 2].id, predecessor);
        assert_eq!(s.get_leaf_id().as_deref(), Some(anchor.id.as_str()));
        assert!(s.get_entry(&failed).is_none());
        assert!(s.get_entry(&unrelated).is_some(), "无关分支应保留");
        let context = s.build_context().messages;
        assert_eq!(context.len(), 2);
        assert_eq!(crate::agent::types::message_text(&context[0]), "one");
    }

    /// 线性会话裁剪后最后一条仍是前驱，不应写锚点（避免重复失败累积元数据）。
    #[test]
    fn prune_linear_turn_needs_no_anchor() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut s = Session::in_memory(tmp.path());
        s.append_message(user_msg("one"));
        let predecessor = s.append_message(asst_msg("ok"));
        s.append_message(user_msg("failed"));
        s.append_message(error_msg("context_length_exceeded"));

        assert!(s.prune_orphan_user_message());
        assert_eq!(s.get_leaf_id().as_deref(), Some(predecessor.as_str()));
        assert!(
            !s.get_entries().iter().any(|entry| matches!(
                &entry.message,
                AgentMessage::Extension(ext) if ext.kind == KIND_HEAD_ANCHOR
            )),
            "线性裁剪不应产生 head 锚点"
        );
        let context = s.build_context().messages;
        assert_eq!(context.len(), 2);
    }

    /// P1-27：锚点不仅修内存 head；flush 后重开也必须回到原分支。
    #[test]
    fn prune_anchor_keeps_branch_across_reopen() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path().join("sessions");
        let cwd = tmp.path().join("project");
        std::fs::create_dir_all(&cwd).unwrap();
        let mut s = Session::create(&cwd, &dir).unwrap();
        s.append_message(user_msg("one"));
        let predecessor = s.append_message(asst_msg("ok"));
        let root = s.get_entries()[0].id.clone();
        s.set_leaf_id(&root).unwrap();
        let unrelated = s.append_message(user_msg("unrelated branch"));
        s.set_leaf_id(&predecessor).unwrap();
        let failed = s.append_message(user_msg("failed"));
        s.append_message(error_msg("context_length_exceeded"));
        s.flush(Some(&dir)).unwrap();

        assert!(s.prune_orphan_user_message());
        s.flush(Some(&dir)).unwrap();

        let path = s.session_file().unwrap().to_path_buf();
        let mut reopened = Session::open(&path, Some(&cwd));
        let anchor_id = {
            let branch = reopened.get_branch(None);
            let anchor = branch.last().expect("head anchor");
            assert!(matches!(
                &anchor.message,
                AgentMessage::Extension(ext) if ext.kind == KIND_HEAD_ANCHOR
            ));
            assert_eq!(branch[branch.len() - 2].id, predecessor);
            anchor.id.clone()
        };
        assert_eq!(reopened.get_leaf_id().as_deref(), Some(anchor_id.as_str()));
        assert!(reopened.get_entry(&failed).is_none());
        assert!(reopened.get_entry(&unrelated).is_some(), "无关分支应保留");
        let texts: Vec<String> = reopened
            .build_context()
            .messages
            .iter()
            .map(crate::agent::types::message_text)
            .collect();
        assert_eq!(texts, vec!["one".to_string(), "ok".to_string()]);

        // 重开后的新消息仍挂在原分支的锚点上。
        let after = reopened.append_message(user_msg("after reopen"));
        assert_eq!(
            reopened.get_entry(&after).unwrap().parent_id.as_deref(),
            Some(anchor_id.as_str())
        );
        reopened.flush(Some(&dir)).unwrap();
        let reopened_again = Session::open(&path, Some(&cwd));
        let texts: Vec<String> = reopened_again
            .build_context()
            .messages
            .iter()
            .map(crate::agent::types::message_text)
            .collect();
        assert_eq!(
            texts,
            vec![
                "one".to_string(),
                "ok".to_string(),
                "after reopen".to_string()
            ]
        );
    }

    /// 当前会话里的 head 锚点 id（按插入顺序）。
    fn head_anchor_ids(session: &Session) -> Vec<String> {
        session
            .get_entries()
            .iter()
            .filter(|entry| {
                matches!(
                    &entry.message,
                    AgentMessage::Extension(ext) if ext.kind == KIND_HEAD_ANCHOR
                )
            })
            .map(|entry| entry.id.clone())
            .collect()
    }

    /// P3-45：重复“裁剪→切分支追加→再失败”不得累积 head 锚点。
    #[test]
    fn repeated_prune_reclaims_superseded_head_anchors() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut s = Session::in_memory(tmp.path());
        s.append_message(user_msg("one"));
        let predecessor = s.append_message(asst_msg("ok"));
        let root = s.get_entries()[0].id.clone();
        s.set_leaf_id(&root).unwrap();
        let unrelated = s.append_message(user_msg("other"));

        s.set_leaf_id(&predecessor).unwrap();
        s.append_message(user_msg("failed"));
        s.append_message(error_msg("context_length_exceeded"));
        assert!(s.prune_orphan_user_message());
        let mut anchor = s.get_leaf_id().expect("head anchor");
        assert_eq!(head_anchor_ids(&s).len(), 1);

        for round in 0..3 {
            // 锚点之后追加另一分支，迫使下一轮写锚点。
            s.set_leaf_id(&unrelated).unwrap();
            s.append_message(user_msg(&format!("side {round}")));
            s.set_leaf_id(&anchor).unwrap();
            s.append_message(user_msg(&format!("failed {round}")));
            s.append_message(error_msg("context_length_exceeded"));
            assert!(s.prune_orphan_user_message());
            let next = s.get_leaf_id().expect("head anchor");
            assert_ne!(next, anchor, "新一轮失败应落到新锚点");
            assert_eq!(
                head_anchor_ids(&s).len(),
                1,
                "第 {round} 轮后锚点不应累积：{:?}",
                head_anchor_ids(&s)
            );
            anchor = next;
        }

        let texts: Vec<String> = s
            .build_context()
            .messages
            .iter()
            .map(crate::agent::types::message_text)
            .collect();
        assert_eq!(texts, vec!["one".to_string(), "ok".to_string()]);
        assert!(s.get_entry(&unrelated).is_some(), "无关分支应保留");
    }

    /// P3-45：仍被其它分支引用的旧锚点必须保留，只回收已被取代的锚点。
    #[test]
    fn prune_keeps_anchor_referenced_by_other_branch() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut s = Session::in_memory(tmp.path());
        s.append_message(user_msg("one"));
        let predecessor = s.append_message(asst_msg("ok"));
        let root = s.get_entries()[0].id.clone();
        s.set_leaf_id(&root).unwrap();
        s.append_message(user_msg("other"));
        s.set_leaf_id(&predecessor).unwrap();
        s.append_message(user_msg("failed"));
        s.append_message(error_msg("context_length_exceeded"));
        assert!(s.prune_orphan_user_message());
        let anchor = s.get_leaf_id().expect("head anchor");

        // 在锚点下分叉出保留分支，再从锚点失败。
        s.set_leaf_id(&anchor).unwrap();
        let side = s.append_message(user_msg("side"));
        s.set_leaf_id(&anchor).unwrap();
        s.append_message(user_msg("failed again"));
        s.append_message(error_msg("context_length_exceeded"));
        assert!(s.prune_orphan_user_message());

        let anchors = head_anchor_ids(&s);
        assert_eq!(anchors.len(), 2, "被分支引用的锚点应保留：{anchors:?}");
        assert!(anchors.contains(&anchor), "旧锚点仍有保留后代");
        let second = s.get_leaf_id().expect("new anchor");
        assert_ne!(second, anchor);
        assert!(s.get_entry(&side).is_some());

        // 再从新锚点失败：新锚点可回收，旧锚点仍保留。
        s.set_leaf_id(&side).unwrap();
        s.append_message(user_msg("side 2"));
        s.set_leaf_id(&second).unwrap();
        s.append_message(user_msg("failed third"));
        s.append_message(error_msg("context_length_exceeded"));
        assert!(s.prune_orphan_user_message());

        let anchors = head_anchor_ids(&s);
        assert_eq!(anchors.len(), 2, "锚点数量应保持稳定：{anchors:?}");
        assert!(anchors.contains(&anchor), "仍被分支引用的锚点不能回收");
        assert!(!anchors.contains(&second), "被取代的锚点应回收");
        let texts: Vec<String> = s
            .build_context()
            .messages
            .iter()
            .map(crate::agent::types::message_text)
            .collect();
        assert_eq!(texts, vec!["one".to_string(), "ok".to_string()]);
    }

    /// P1-27：失败 user 本身是分支根时，裁剪后当前分支为空（根级 head 锚点），
    /// 其它根保留且可切换；不会把 head 落到其它根末尾。
    #[test]
    fn prune_multi_root_failed_root_leaves_an_empty_branch() {
        fn entry_line(id: &str, parent: Option<&str>, message: AgentMessage) -> String {
            serde_json::json!({
                "id": id,
                "parent_id": parent,
                "message": serde_json::to_value(&message).unwrap(),
                "timestamp": 1,
            })
            .to_string()
        }

        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("multi-root.jsonl");
        let meta = "{\"id\":\"multi-1\",\"cwd\":\"/tmp\",\"createdAt\":\"2026-12-01T00:00:00Z\"}";
        let entries = [
            entry_line("e1", None, user_msg("other root")),
            entry_line("e2", None, user_msg("failed root")),
            entry_line("e3", Some("e2"), error_msg("context_length_exceeded")),
        ];
        std::fs::write(&path, format!("{meta}\n{}\n", entries.join("\n"))).unwrap();

        let mut s = Session::open(&path, None);
        assert!(s.prune_orphan_user_message());
        assert!(s.get_entry("e1").is_some(), "其它根应保留");
        assert!(s.get_entry("e2").is_none());
        assert!(s.get_entry("e3").is_none());

        let leaf = s.get_leaf_id().expect("root head anchor");
        assert_ne!(leaf, "e1", "head 不能落到其它根");
        let anchor = s.get_entry(&leaf).expect("anchor entry");
        assert!(anchor.parent_id.is_none(), "锚点必须是根节点");
        assert!(matches!(
            &anchor.message,
            AgentMessage::Extension(ext) if ext.kind == KIND_HEAD_ANCHOR
        ));
        assert!(
            s.build_context().messages.is_empty(),
            "当前分支上下文应为空"
        );

        // 落盘重开仍是同一空分支；新消息挂在锚点下，不污染其它根。
        s.flush(Some(tmp.path())).unwrap();
        let mut reopened = Session::open(&path, None);
        assert_eq!(reopened.get_leaf_id().as_deref(), Some(leaf.as_str()));
        assert!(reopened.get_entry("e1").is_some());
        let after = reopened.append_message(user_msg("after"));
        assert_eq!(
            reopened.get_entry(&after).unwrap().parent_id.as_deref(),
            Some(leaf.as_str())
        );
        let texts: Vec<String> = reopened
            .build_context()
            .messages
            .iter()
            .map(crate::agent::types::message_text)
            .collect();
        assert_eq!(texts, vec!["after".to_string()]);
    }

    /// P1-27 后续：根锚点下的失败回合可重复裁剪，根锚点保留且不累积锚点。
    #[test]
    fn repeated_prune_under_a_root_anchor_keeps_the_empty_branch() {
        fn entry_line(id: &str, parent: Option<&str>, message: AgentMessage) -> String {
            serde_json::json!({
                "id": id,
                "parent_id": parent,
                "message": serde_json::to_value(&message).unwrap(),
                "timestamp": 1,
            })
            .to_string()
        }

        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("multi-root.jsonl");
        let meta = "{\"id\":\"multi-1\",\"cwd\":\"/tmp\",\"createdAt\":\"2026-12-01T00:00:00Z\"}";
        let entries = [
            entry_line("e1", None, user_msg("other root")),
            entry_line("e2", None, user_msg("failed root")),
            entry_line("e3", Some("e2"), error_msg("context_length_exceeded")),
        ];
        std::fs::write(&path, format!("{meta}\n{}\n", entries.join("\n"))).unwrap();

        let mut s = Session::open(&path, None);
        assert!(s.prune_orphan_user_message());
        let root_anchor = s.get_leaf_id().expect("root head anchor");

        // 让其它分支排在锚点之后，迫使下一轮写子锚点。
        s.set_leaf_id("e1").unwrap();
        let other = s.append_message(user_msg("other branch"));
        s.set_leaf_id(&root_anchor).unwrap();
        s.append_message(user_msg("failed again"));
        s.append_message(error_msg("context_length_exceeded"));
        assert!(s.prune_orphan_user_message());
        let mut anchors = head_anchor_ids(&s);
        assert_eq!(anchors.len(), 2, "根锚点 + 一个子锚点：{anchors:?}");
        assert!(anchors.contains(&root_anchor), "根锚点不能回收");
        let mut current = s.get_leaf_id().unwrap();
        assert_ne!(current, root_anchor);

        // 再来一轮：子锚点被取代，根锚点保留，数量不增长。
        s.set_leaf_id(&other).unwrap();
        s.append_message(user_msg("other branch 2"));
        s.set_leaf_id(&current).unwrap();
        s.append_message(user_msg("failed third"));
        s.append_message(error_msg("context_length_exceeded"));
        assert!(s.prune_orphan_user_message());
        anchors = head_anchor_ids(&s);
        assert_eq!(anchors.len(), 2, "锚点不应累积：{anchors:?}");
        assert!(anchors.contains(&root_anchor));
        assert!(!anchors.contains(&current), "被取代的子锚点应回收");
        current = s.get_leaf_id().unwrap();
        assert!(s.build_context().messages.is_empty(), "当前分支仍为空");
        assert_ne!(current, root_anchor);
    }

    /// P1-27：唯一根就是失败回合时，裁剪后会话为空；下一次 append 成为新根。
    #[test]
    fn prune_only_root_clears_the_session() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut s = Session::in_memory(tmp.path());
        s.append_message(user_msg("failed root"));
        s.append_message(error_msg("context_length_exceeded"));

        assert!(s.prune_orphan_user_message());
        assert!(s.get_entries().is_empty());
        assert!(s.get_leaf_id().is_none());

        let after = s.append_message(user_msg("after"));
        assert_eq!(s.get_entry(&after).unwrap().parent_id, None);
        let texts: Vec<String> = s
            .build_context()
            .messages
            .iter()
            .map(crate::agent::types::message_text)
            .collect();
        assert_eq!(texts, vec!["after".to_string()]);
    }

    /// P2-40：失败轮次之后追加的 compaction 不能遮住 error assistant。
    #[test]
    fn prune_sees_through_a_trailing_compaction() {
        let mut s = Session::in_memory(Path::new("/tmp/test"));
        s.append_message(user_msg("prior"));
        let kept = s.append_message(user_msg("prior kept"));
        s.append_message(user_msg("failed"));
        s.append_message(error_msg("boom"));
        s.append_compaction("summary of prior", &kept, 10, None);

        assert!(
            s.prune_orphan_user_message(),
            "trailing compaction must not hide the failed turn"
        );
        assert!(!s.get_entries().iter().any(|entry| matches!(
            &entry.message,
            AgentMessage::Extension(ext) if ext.kind == KIND_COMPACTION
        )));
        let texts: Vec<String> = s
            .build_context()
            .messages
            .iter()
            .map(crate::agent::types::message_text)
            .collect();
        assert_eq!(texts, vec!["prior".to_string(), "prior kept".to_string()]);
    }

    /// 裁剪后条目变少，必须强制下一次 flush 全量重写而不是按旧偏移追加。
    #[test]
    fn prune_invalidates_persisted_state_for_full_rewrite() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path().join("sessions");
        let cwd = tmp.path().join("project");
        std::fs::create_dir_all(&cwd).unwrap();
        let mut s = Session::create(&cwd, &dir).unwrap();
        s.append_message(user_msg("failed prompt"));
        s.append_message(error_msg("context_length_exceeded"));
        s.flush(Some(&dir)).unwrap();

        assert!(s.prune_orphan_user_message());
        assert!(s.persisted_meta.is_none());
        s.append_message(user_msg("next prompt"));
        s.flush(Some(&dir)).unwrap();
        let body = fs::read_to_string(s.session_file().unwrap()).unwrap();
        assert!(!body.contains("failed prompt"), "body={body}");
        assert!(body.contains("next prompt"), "body={body}");
    }

    /// 重命名条目是 session/custom_message，不应阻止失败轮次裁剪。
    #[test]
    fn prune_skips_custom_message_metadata() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut s = Session::in_memory(tmp.path());
        s.append_message(user_msg("failed"));
        s.append_message(error_msg("context_length_exceeded"));
        s.append_session_info("renamed session");

        assert!(s.prune_orphan_user_message());
        assert!(s.build_context().messages.is_empty());
    }

    /// 失败轮次上分叉出的子分支也一并移除，避免重写后出现未知 parent。
    #[test]
    fn prune_failed_turn_removes_off_branch_children() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut s = Session::in_memory(tmp.path());
        s.append_message(user_msg("one"));
        s.append_message(asst_msg("ok"));
        let failed_user = s.append_message(user_msg("failed"));
        let failed_error = s.append_message(error_msg("context_length_exceeded"));
        s.set_leaf_id(&failed_user).unwrap();
        let child = s.append_message(user_msg("child of failed turn"));
        s.set_leaf_id(&failed_error).unwrap();

        assert!(s.prune_orphan_user_message());
        assert!(s.get_entry(&child).is_none(), "子分支应随失败轮次移除");
        let context = s.build_context().messages;
        assert_eq!(context.len(), 2);
        assert_eq!(crate::agent::types::message_text(&context[0]), "one");
    }

    /// 相邻 text 块结构异常（text 非字符串）时不能把图片删得无占位符。
    #[test]
    fn placeholder_survives_malformed_neighbor_text() {
        let mut content = vec![
            serde_json::json!({"type": "text", "text": 42}),
            serde_json::json!({"type": "image", "data": "QUJD", "mimeType": "image/png"}),
        ];
        merge_image_placeholder(&mut content, 1);
        assert_eq!(content.len(), 2);
        assert_eq!(content[1]["type"], "text");
        assert_eq!(content[1]["text"], "[图片已清理]");
    }

    /// 失败轮次已经产生 tool call/result 时，仍要从该轮 user 起整轮裁剪。
    #[test]
    fn prune_failed_turn_after_tool_calls() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut s = Session::in_memory(tmp.path());
        s.append_message(user_msg("read the big file"));
        s.append_message(AgentMessage::Llm(
            Message::assistant(
                vec![Content::tool_call(
                    "call-1".to_string(),
                    "read".to_string(),
                    serde_json::json!({"path": "big.txt"}),
                )],
                yoagent::types::StopReason::ToolUse,
                "test-model",
                "test-provider",
                yoagent::types::Usage::default(),
            )
            .with_timestamp(yoagent::types::now_ms()),
        ));
        s.append_message(AgentMessage::Llm(Message::ToolResult {
            tool_call_id: "call-1".to_string(),
            tool_name: "read".to_string(),
            content: vec![Content::Text {
                text: "huge output".to_string(),
            }],
            is_error: false,
            timestamp: yoagent::types::now_ms(),
        }));
        s.append_message(error_msg("context_length_exceeded"));

        assert!(s.prune_orphan_user_message());
        assert!(s.build_context().messages.is_empty());
    }

    /// 只有 user（回合在响应前被取消）时也能裁剪。
    #[test]
    fn prune_trailing_user_without_response() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut s = Session::in_memory(tmp.path());
        s.append_message(user_msg("hello"));
        assert!(s.prune_orphan_user_message());
        assert!(s.build_context().messages.is_empty());
        // 没有孤儿时是 no-op。
        assert!(!s.prune_orphan_user_message());
    }

    /// 切到一个 user 节点后追加的分支摘要不能被下一回合的孤儿裁剪误删：
    /// 该 user 是用户主动选择的分支目标，不是失败回合留下的孤儿。
    #[test]
    fn prune_keeps_branch_target_before_trailing_summary() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut s = Session::in_memory(tmp.path());
        s.append_message(user_msg("root"));
        s.append_message(asst_msg("root answer"));
        let target = s.append_message(user_msg("branch target"));
        s.append_message(asst_msg("target answer"));
        s.set_leaf_id(&target).unwrap();
        s.append_branch_summary("abandoned", "abandoned branch summary", None);

        assert!(
            !s.prune_orphan_user_message(),
            "分支摘要前的 user 是分支目标，不是孤儿"
        );
        assert!(s.get_entry(&target).is_some(), "分支目标不能被删除");
        assert!(
            s.build_context()
                .messages
                .iter()
                .any(|m| crate::agent::types::message_text(m).contains("abandoned branch summary")),
            "已付费的分支摘要必须保留在上下文中"
        );
    }

    fn image_user(text: &str, timestamp: u64) -> AgentMessage {
        AgentMessage::Llm(Message::User {
            content: vec![
                Content::Text {
                    text: text.to_string(),
                },
                Content::Image {
                    data: "QUJD".to_string(),
                    mime_type: "image/png".to_string(),
                },
            ],
            timestamp,
        })
    }

    /// P1-8/D-4：prune-images 只处理当前分支，其他分支的图片原样保留；
    /// 占位符并入相邻文本块，不额外增加内容块。
    #[test]
    fn prune_images_only_touches_the_current_branch() {
        let tmp = tempfile::TempDir::new().unwrap();
        let sessions_dir = tmp.path().join("sessions");
        let cwd = tmp.path().join("project");
        std::fs::create_dir_all(&cwd).unwrap();
        let mut s = Session::create(&cwd, &sessions_dir).unwrap();

        let main_1 = s.append_message(image_user("main-1", 1));
        let main_2 = s.append_message(image_user("main-2", 2));
        s.set_leaf_id(&main_1).unwrap();
        let branch_1 = s.append_message(image_user("branch-1", 3));
        let branch_2 = s.append_message(image_user("branch-2", 4));
        s.set_leaf_id(&main_2).unwrap();
        s.flush(Some(&sessions_dir)).unwrap();

        let report = s.prune_images(1, false).unwrap();
        assert_eq!((report.found, report.kept, report.removed), (2, 1, 1));
        assert_eq!(s.get_leaf_id().as_deref(), Some(main_2.as_str()));

        let context = s.build_context().messages;
        let current_images: usize = context
            .iter()
            .map(|msg| match msg {
                AgentMessage::Llm(Message::User { content, .. }) => {
                    crate::util::image::count_images(content)
                }
                _ => 0,
            })
            .sum();
        assert_eq!(current_images, 1, "当前分支应只保留最新 1 张图片");
        match context.first() {
            Some(AgentMessage::Llm(Message::User { content, .. })) => {
                assert_eq!(content.len(), 1, "占位符应并入相邻文本块");
                assert!(
                    crate::agent::types::content_text(content).contains("main-1[图片已清理]"),
                    "content={content:?}"
                );
            }
            other => panic!("unexpected first message: {other:?}"),
        }

        for id in [branch_1, branch_2] {
            let entry = s.get_entry(&id).expect("branch entry kept");
            match &entry.message {
                AgentMessage::Llm(Message::User { content, .. }) => {
                    assert_eq!(crate::util::image::count_images(content), 1);
                    assert!(!crate::agent::types::content_text(content).contains("已清理"));
                }
                other => panic!("unexpected branch message: {other:?}"),
            }
        }
    }
}
