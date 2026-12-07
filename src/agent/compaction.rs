//! Context compaction for long sessions (pi-compatible).
//!
//! Pure functions for compaction logic. The session manager handles I/O,
//! and after compaction the session is reloaded.
//!
//! Modeled after pi's packages/coding-agent/src/core/compaction/
//! Uses yoagent::context for token estimation and in-process compaction.

use crate::agent::session::KIND_COMPACTION;
use crate::agent::types::content_text;
use sha2::{Digest, Sha256};
use std::path::Path;
use yoagent::context::message_tokens;
use yoagent::session::SessionEntry;
use yoagent::types::{AgentMessage, Content, Message};

// ═══════════════════════════════════════════════════════════════════════
// File Operation Tracking
// ═══════════════════════════════════════════════════════════════════════

/// Tracked file operations extracted from tool calls.
#[derive(Debug, Clone, Default)]
pub struct FileOperations {
    pub read: Vec<String>,
    pub written: Vec<String>,
    pub edited: Vec<String>,
}

pub fn create_file_ops() -> FileOperations {
    FileOperations::default()
}

/// Extract file operations from tool calls in an assistant message.
pub fn extract_file_ops_from_message(msg: &AgentMessage, file_ops: &mut FileOperations) {
    let content = match msg {
        AgentMessage::Llm(Message::Assistant { content, .. }) => content,
        _ => return,
    };
    for block in content {
        if let Content::ToolCall {
            name, arguments, ..
        } = block
        {
            let path = arguments
                .get("path")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            let Some(path) = path else { continue };
            match name.as_str() {
                "read" => file_ops.read.push(path),
                "write" => file_ops.written.push(path),
                "edit" => file_ops.edited.push(path),
                _ => {}
            }
        }
    }
}

/// Compute final file lists: read-only vs modified files.
pub fn compute_file_lists(file_ops: &FileOperations) -> (Vec<String>, Vec<String>) {
    let modified: std::collections::BTreeSet<String> = file_ops
        .edited
        .iter()
        .chain(file_ops.written.iter())
        .cloned()
        .collect();
    let read_only: Vec<String> = {
        let mut ro: Vec<String> = file_ops
            .read
            .iter()
            .filter(|f| !modified.contains(*f))
            .cloned()
            .collect();
        ro.sort();
        ro.dedup();
        ro
    };
    let mut modified_files: Vec<String> = modified.into_iter().collect();
    modified_files.sort();
    (read_only, modified_files)
}

/// Format file operations as XML tags for summary.
pub fn format_file_operations(read_files: &[String], modified_files: &[String]) -> String {
    let mut sections = Vec::new();
    if !read_files.is_empty() {
        sections.push(format!(
            "<read-files>\n{}\n</read-files>",
            read_files.join("\n")
        ));
    }
    if !modified_files.is_empty() {
        sections.push(format!(
            "<modified-files>\n{}\n</modified-files>",
            modified_files.join("\n")
        ));
    }
    if sections.is_empty() {
        return String::new();
    }
    format!("\n\n{}", sections.join("\n\n"))
}

/// Details stored in compaction entry for file tracking.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct CompactionDetails {
    #[serde(default)]
    pub read_files: Vec<String>,
    #[serde(default)]
    pub modified_files: Vec<String>,
}

/// Extract file operations from messages and previous compaction entries.
fn collect_file_operations(
    messages: &[AgentMessage],
    entries: &[&SessionEntry],
    prev_compaction_index: isize,
) -> FileOperations {
    let mut file_ops = create_file_ops();

    // Collect from previous compaction's details
    if prev_compaction_index >= 0 {
        let idx = prev_compaction_index as usize;
        if let AgentMessage::Extension(ext) = &entries[idx].message
            && ext.kind == KIND_COMPACTION
            && let Some(details) = ext.data.get("details")
            && let Ok(d) = serde_json::from_value::<CompactionDetails>(details.clone())
        {
            for f in d.read_files {
                file_ops.read.push(f);
            }
            for f in d.modified_files {
                file_ops.edited.push(f);
            }
        }
    }

    for msg in messages {
        extract_file_ops_from_message(msg, &mut file_ops);
    }

    file_ops
}

// ═══════════════════════════════════════════════════════════════════════
// Compaction Settings
// ═══════════════════════════════════════════════════════════════════════

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CompactionMode {
    /// LLM 摘要（默认，保留语义）。
    #[default]
    Summary,
    /// 归档指针：不调用 LLM，指向当前会话记录。
    Archive,
}

impl CompactionMode {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "summary" => Some(Self::Summary),
            "archive" => Some(Self::Archive),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Summary => "summary",
            Self::Archive => "archive",
        }
    }
}

#[derive(Debug, Clone)]
pub struct CompactionSettings {
    pub enabled: bool,
    pub reserve_tokens: u64,
    pub keep_recent_tokens: u64,
    pub mode: CompactionMode,
    /// 二次压缩的最小收益比例；0 表示不检查。
    pub min_reduction_ratio: f64,
    /// 上下文溢出时是否自动压缩并重发本轮。
    pub overflow_recovery: bool,
    /// 每个用户回合最多自动恢复次数（0 等同关闭）。
    pub overflow_retry_limit: u32,
}

impl Default for CompactionSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            reserve_tokens: 16_384,
            keep_recent_tokens: 20_000,
            mode: CompactionMode::Summary,
            min_reduction_ratio: 0.10,
            overflow_recovery: true,
            overflow_retry_limit: 1,
        }
    }
}

/// Result of a compaction operation (pi-compatible).
#[derive(Debug, Clone)]
pub struct CompactionResult {
    pub summary: String,
    pub first_kept_entry_id: String,
    pub tokens_before: u64,
    pub estimated_tokens_after: Option<u64>,
    pub details: Option<serde_json::Value>,
}

/// Check if compaction should trigger based on context usage.
pub fn should_compact(
    context_tokens: u64,
    context_window: u64,
    settings: &CompactionSettings,
) -> bool {
    if !settings.enabled {
        return false;
    }
    context_tokens > context_window.saturating_sub(settings.reserve_tokens)
}

// ═══════════════════════════════════════════════════════════════════════
// Entry helpers (yoagent-based token estimation)
// ═══════════════════════════════════════════════════════════════════════

/// Get the context-visible message from an entry.
fn entry_context_message(entry: &SessionEntry) -> Option<AgentMessage> {
    match &entry.message {
        AgentMessage::Llm(m) => match m {
            Message::Assistant {
                error_message: Some(_),
                ..
            } => None,
            _ => Some(entry.message.clone()),
        },
        AgentMessage::Extension(ext) => {
            if ext.kind == KIND_COMPACTION {
                let summary = ext.data["summary"].as_str().unwrap_or("");
                if summary.is_empty() {
                    return None;
                }
                Some(AgentMessage::Llm(Message::User {
                    content: vec![Content::Text {
                        text: format!(
                            "此前的对话历史已压缩为以下摘要：\n\n<summary>\n{}\n</summary>",
                            summary
                        ),
                    }],
                    timestamp: yoagent::types::now_ms(),
                }))
            } else if ext.kind == crate::agent::session::KIND_BRANCH_SUMMARY {
                let summary = ext.data["summary"].as_str().unwrap_or("");
                if summary.is_empty() {
                    return None;
                }
                Some(AgentMessage::Llm(Message::User {
                    content: vec![Content::Text {
                        text: format!(
                            "以下是本对话曾返回的一个分支的摘要：\n\n<summary>\n{}\n</summary>",
                            summary
                        ),
                    }],
                    timestamp: yoagent::types::now_ms(),
                }))
            } else if ext.kind.starts_with("session/") {
                None // metadata entries not in context
            } else {
                Some(entry.message.clone())
            }
        }
    }
}

/// Get the message from an entry for compaction summarization (skips compaction entries).
fn get_message_from_entry_for_compaction(entry: &SessionEntry) -> Option<AgentMessage> {
    match &entry.message {
        AgentMessage::Extension(ext) if ext.kind == KIND_COMPACTION => None,
        _ => entry_context_message(entry),
    }
}

/// Estimate tokens for a single entry (uses yoagent::context::message_tokens).
fn estimate_entry_tokens(entry: &SessionEntry) -> u64 {
    entry_context_message(entry)
        .map(|m| message_tokens(&m) as u64)
        .unwrap_or(0)
}

/// user 消息在请求里还会带一个召回块；切点估算必须把这份固定开销算进
/// “保留的最近上下文”，否则 `keep_recent_tokens` 会被召回块挤占（P3-36）。
fn entry_recall_overhead(entry: &SessionEntry, per_user_tokens: u64) -> u64 {
    if per_user_tokens == 0 {
        return 0;
    }
    match entry_context_message(entry) {
        Some(AgentMessage::Llm(Message::User { .. })) => per_user_tokens,
        _ => 0,
    }
}

// ═══════════════════════════════════════════════════════════════════════
// Cut point detection (pi-compatible)
// ═══════════════════════════════════════════════════════════════════════

fn is_cut_point_message(msg: &AgentMessage) -> bool {
    matches!(
        msg,
        AgentMessage::Llm(Message::User { .. }) | AgentMessage::Llm(Message::Assistant { .. })
    )
}

fn is_turn_start_message(msg: &AgentMessage) -> bool {
    matches!(msg, AgentMessage::Llm(Message::User { .. }))
        || matches!(msg, AgentMessage::Extension(ext) if ext.kind == crate::agent::session::KIND_BRANCH_SUMMARY)
}

fn is_turn_start_entry(entry: &SessionEntry) -> bool {
    entry_context_message(entry).is_some_and(|m| is_turn_start_message(&m))
}

/// Find valid cut points: indices of entries whose context messages are cut-point-eligible.
fn find_valid_cut_points(
    entries: &[&SessionEntry],
    start_index: usize,
    end_index: usize,
) -> Vec<usize> {
    let mut points = Vec::new();
    for (i, entry) in entries.iter().enumerate().take(end_index).skip(start_index) {
        if let Some(msg) = entry_context_message(entry)
            && is_cut_point_message(&msg)
        {
            points.push(i);
        }
    }
    points
}

/// Find the turn-start entry index before a given entry.
fn find_turn_start_index(
    entries: &[&SessionEntry],
    entry_index: usize,
    start_index: usize,
) -> isize {
    for i in (start_index..=entry_index).rev() {
        if is_turn_start_entry(entries[i]) {
            return i as isize;
        }
    }
    -1
}

/// Result from find_cut_point (pi-compatible).
pub struct CutPointResult {
    pub first_kept_entry_index: usize,
    pub turn_start_index: isize,
    pub is_split_turn: bool,
}

/// Find the cut point in session entries that keeps approximately
/// `keep_recent_tokens` worth of recent context.
///
/// Algorithm matches pi: walk backwards from newest, accumulating estimated
/// message sizes (via yoagent::context::message_tokens). Stop when accumulated
/// >= keep_recent_tokens. Cut at the nearest valid cut point.
///
/// Never cuts at tool results. When cutting mid-turn, returns the split-turn info.
/// `per_user_tokens` 是每条 user 消息的召回块上界，计入“要保留的最近上下文”。
pub fn find_cut_point(
    entries: &[&SessionEntry],
    start_index: usize,
    end_index: usize,
    keep_recent_tokens: u64,
    per_user_tokens: u64,
) -> CutPointResult {
    let cut_points = find_valid_cut_points(entries, start_index, end_index);

    if cut_points.is_empty() {
        return CutPointResult {
            first_kept_entry_index: start_index,
            turn_start_index: -1,
            is_split_turn: false,
        };
    }

    // Walk backwards from newest, accumulating estimated message sizes
    let mut accumulated: u64 = 0;
    let mut cut_index = cut_points[0]; // Default: keep from first valid cut

    for i in (start_index..end_index).rev() {
        let tokens = estimate_entry_tokens(entries[i])
            .saturating_add(entry_recall_overhead(entries[i], per_user_tokens));
        if tokens == 0 {
            continue;
        }
        accumulated = accumulated.saturating_add(tokens);

        if accumulated >= keep_recent_tokens {
            // Find the closest valid cut point at or after this entry
            for &cp in &cut_points {
                if cp >= i {
                    cut_index = cp;
                    break;
                }
            }
            break;
        }
    }

    // Scan backwards from cut_index to include adjacent metadata entries
    let mut adjusted_cut = cut_index;
    while adjusted_cut > start_index {
        let prev = &entries[adjusted_cut - 1];
        if entry_context_message(prev).is_some() {
            break;
        }
        adjusted_cut -= 1;
    }
    cut_index = adjusted_cut;

    // Determine if this is a split turn
    let starts_turn = cut_index < entries.len() && is_turn_start_entry(entries[cut_index]);
    let turn_start_index = if starts_turn {
        -1
    } else {
        find_turn_start_index(entries, cut_index, start_index)
    };

    CutPointResult {
        first_kept_entry_index: cut_index,
        turn_start_index,
        is_split_turn: !starts_turn && turn_start_index >= 0,
    }
}

// ═══════════════════════════════════════════════════════════════════════
// Compaction Preparation (pi-compatible)
// ═══════════════════════════════════════════════════════════════════════

/// Preparation data for a compaction run.
pub struct CompactionPreparation {
    pub first_kept_entry_id: String,
    pub messages_to_summarize: Vec<AgentMessage>,
    pub turn_prefix_messages: Vec<AgentMessage>,
    pub is_split_turn: bool,
    pub tokens_before: u64,
    pub previous_summary: Option<String>,
    pub file_ops: FileOperations,
}

/// Prepare compaction data from session entries.
///
/// Finds the cut point, extracts messages to summarize, handles split turns,
/// and collects file operations.
pub fn prepare_compaction(
    path_entries: &[&SessionEntry],
    settings: &CompactionSettings,
    per_user_tokens: u64,
) -> Option<CompactionPreparation> {
    if !settings.enabled || path_entries.is_empty() {
        return None;
    }

    // Skip if the last entry is already a compaction
    if let Some(last) = path_entries.last()
        && let AgentMessage::Extension(ext) = &last.message
        && ext.kind == KIND_COMPACTION
    {
        return None;
    }

    // Find the most recent previous compaction
    let prev_compaction_index = path_entries.iter().rposition(
        |e| matches!(&e.message, AgentMessage::Extension(ext) if ext.kind == KIND_COMPACTION),
    );

    // Extract previous summary and boundary start (pi-compatible: uses firstKeptEntryId)
    let previous_summary: Option<String>;
    let boundary_start: usize;

    if let Some(prev_idx) = prev_compaction_index {
        if let AgentMessage::Extension(ext) = &path_entries[prev_idx].message {
            previous_summary = ext.data["summary"].as_str().map(|s| s.to_string());
            let first_kept_id = ext.data["firstKeptEntryId"].as_str().map(|s| s.to_string());
            if let Some(ref fkid) = first_kept_id {
                let fki = path_entries.iter().position(|e| e.id == *fkid);
                boundary_start = fki.unwrap_or(prev_idx + 1);
            } else {
                boundary_start = prev_idx + 1;
            }
        } else {
            previous_summary = None;
            boundary_start = prev_idx + 1;
        }
    } else {
        previous_summary = None;
        boundary_start = 0;
    }

    let boundary_end = path_entries.len();

    // Token estimate for the entire context via yoagent
    let tokens_before: u64 = path_entries
        .iter()
        .filter_map(|entry| entry_context_message(entry))
        .map(|m| message_tokens(&m) as u64)
        .sum();

    // Find cut point
    let cut = find_cut_point(
        path_entries,
        boundary_start,
        boundary_end,
        settings.keep_recent_tokens,
        per_user_tokens,
    );

    let first_kept_entry = &path_entries[cut.first_kept_entry_index];
    let first_kept_entry_id = first_kept_entry.id.clone();

    // Determine the end of history to summarize
    let history_end = if cut.is_split_turn {
        cut.turn_start_index as usize
    } else {
        cut.first_kept_entry_index
    };

    // Messages to summarize (will be discarded after summary)
    let messages_to_summarize: Vec<AgentMessage> = path_entries[boundary_start..history_end]
        .iter()
        .filter_map(|entry| get_message_from_entry_for_compaction(entry))
        .collect();

    // Messages for turn prefix summary (when splitting a turn)
    let mut turn_prefix_messages = Vec::new();
    if cut.is_split_turn {
        let turn_start = cut.turn_start_index as usize;
        turn_prefix_messages = path_entries[turn_start..cut.first_kept_entry_index]
            .iter()
            .filter_map(|entry| get_message_from_entry_for_compaction(entry))
            .collect();
    }

    if messages_to_summarize.is_empty() && turn_prefix_messages.is_empty() {
        return None;
    }

    // Extract file operations
    let mut file_ops = collect_file_operations(
        &messages_to_summarize,
        path_entries,
        prev_compaction_index.map(|i| i as isize).unwrap_or(-1),
    );

    // Also extract file ops from turn prefix if splitting
    if cut.is_split_turn {
        for msg in &turn_prefix_messages {
            extract_file_ops_from_message(msg, &mut file_ops);
        }
    }

    Some(CompactionPreparation {
        first_kept_entry_id,
        messages_to_summarize,
        turn_prefix_messages,
        is_split_turn: cut.is_split_turn,
        tokens_before,
        previous_summary,
        file_ops,
    })
}

// ═══════════════════════════════════════════════════════════════════════
// Archive / repeat-compaction helpers
// ═══════════════════════════════════════════════════════════════════════

/// 内容寻址文件名：同一段归档内容总是落到同一文件。
pub fn archive_fold_name(body: &str) -> String {
    let digest = Sha256::digest(body.as_bytes());
    format!("fold-{}.md", hex_encode(&digest[..6]))
}

/// 指向完整归档文件的指针文本。
pub fn archive_file_pointer(path: &Path, archived_messages: usize) -> String {
    format!(
        "此前的 {archived_messages} 条消息已完整归档（未摘要）到：{}\n\
         需要早期上下文时，用 read 分段读取该文件，或用 grep 搜索关键词；不要猜测归档内容。",
        path.display()
    )
}

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// 归档指针文本：不调用 LLM，保留会话可检索性。
pub fn archive_pointer(
    session_id: &str,
    first_kept_entry_id: &str,
    archived_messages: usize,
) -> String {
    format!(
        "此前的 {archived_messages} 条消息已归档到当前会话 {session_id}（保留自 entry {first_kept_entry_id} 起）。\n\
         需要早期上下文时，用 session_search 搜索该会话，或重新打开会话查看归档记录。"
    )
}

/// 二次压缩收益检查：被压缩的消息至少占请求上下文 `min_ratio` 才值得再摘要。
/// `extra_tokens` 是系统提示与召回块这类不进入历史、但计入请求预算的固定开销；
/// 分母必须包含它们，否则固定开销会把收益比抬高。首次压缩（没有 previous_summary）始终放行。
/// `per_user_tokens` 是每条被摘要 user 消息随附的召回块：摘要后它们同样被回收，
/// 因此必须计入回收量分子（P3-36）。
pub fn second_fold_reclaims_enough(
    prep: &CompactionPreparation,
    min_ratio: f64,
    extra_tokens: u64,
    per_user_tokens: u64,
) -> bool {
    if prep.previous_summary.is_none() || min_ratio <= 0.0 || prep.tokens_before == 0 {
        return true;
    }
    let mut reclaimed = 0u64;
    let mut summarized_users = 0u64;
    for message in prep
        .messages_to_summarize
        .iter()
        .chain(prep.turn_prefix_messages.iter())
    {
        reclaimed = reclaimed.saturating_add(message_tokens(message) as u64);
        if matches!(message, AgentMessage::Llm(Message::User { .. })) {
            summarized_users = summarized_users.saturating_add(1);
        }
    }
    let reclaimed = reclaimed.saturating_add(summarized_users.saturating_mul(per_user_tokens));
    let context_tokens = prep.tokens_before.saturating_add(extra_tokens);
    (reclaimed as f64 / context_tokens as f64) >= min_ratio
}

// ═══════════════════════════════════════════════════════════════════════
// Message Serialization for Summarization
// ═══════════════════════════════════════════════════════════════════════

const TOOL_RESULT_MAX_CHARS: usize = 2000;

fn truncate_for_summary(text: &str, max_chars: usize) -> String {
    let total_chars = text.chars().count();
    if total_chars <= max_chars {
        return text.to_string();
    }
    let truncated = total_chars - max_chars;
    let kept: String = text.chars().take(max_chars).collect();
    format!("{kept}\n\n[... {truncated} more characters truncated]")
}

/// Serialize messages to text for summarization (pi-compatible format).
/// Prevents the model from treating it as a conversation to continue.
/// Tool results are truncated to keep the summarization request within
/// reasonable token budgets.
pub fn serialize_conversation(messages: &[AgentMessage]) -> String {
    serialize_conversation_inner(messages, Some(TOOL_RESULT_MAX_CHARS))
}

/// 完整归档用：保留全部工具结果，不截断。
pub fn serialize_conversation_verbatim(messages: &[AgentMessage]) -> String {
    serialize_conversation_inner(messages, None)
}

fn serialize_conversation_inner(
    messages: &[AgentMessage],
    tool_result_limit: Option<usize>,
) -> String {
    let mut parts = Vec::new();

    for msg in messages {
        match msg {
            AgentMessage::Llm(m) => match m {
                Message::User { content, .. } => {
                    let mut text = content_text(content);
                    let images = crate::util::image::count_images(content);
                    if images > 0 {
                        if !text.is_empty() {
                            text.push(' ');
                        }
                        text.push_str(&format!("[图片 {images} 张]"));
                    }
                    if !text.is_empty() {
                        parts.push(format!("[User]: {}", text));
                    }
                }
                Message::Assistant { content, .. } => {
                    let mut thinking_parts: Vec<&str> = Vec::new();
                    let mut text_parts: Vec<&str> = Vec::new();
                    let mut tool_calls: Vec<String> = Vec::new();

                    for block in content {
                        match block {
                            Content::Text { text } => text_parts.push(text.as_str()),
                            Content::Thinking { thinking, .. } => {
                                thinking_parts.push(thinking.as_str());
                            }
                            Content::ToolCall {
                                name, arguments, ..
                            } => {
                                let args_str: Vec<String> = arguments
                                    .as_object()
                                    .map(|obj| {
                                        obj.iter()
                                            .map(|(k, v)| {
                                                format!(
                                                    "{}={}",
                                                    k,
                                                    serde_json::to_string(v).unwrap_or_default()
                                                )
                                            })
                                            .collect()
                                    })
                                    .unwrap_or_default();
                                tool_calls.push(format!("{}({})", name, args_str.join(", ")));
                            }
                            _ => {}
                        }
                    }

                    if !thinking_parts.is_empty() {
                        parts.push(format!(
                            "[Assistant thinking]: {}",
                            thinking_parts.join("\n")
                        ));
                    }
                    if !text_parts.is_empty() {
                        parts.push(format!("[Assistant]: {}", text_parts.join(" ")));
                    }
                    if !tool_calls.is_empty() {
                        parts.push(format!("[Assistant tool calls]: {}", tool_calls.join("; ")));
                    }
                }
                Message::ToolResult {
                    content, tool_name, ..
                } => {
                    let mut text = content_text(content);
                    let images = crate::util::image::count_images(content);
                    if images > 0 {
                        if !text.is_empty() {
                            text.push(' ');
                        }
                        text.push_str(&format!("[图片 {images} 张]"));
                    }
                    if !text.is_empty() {
                        let text = match tool_result_limit {
                            Some(limit) => truncate_for_summary(&text, limit),
                            None => text,
                        };
                        parts.push(format!("[Tool result ({})]: {}", tool_name, text));
                    }
                }
            },
            AgentMessage::Extension(ext) => {
                // Include branch summaries for context
                if let Some(text) = ext.data.get("text").and_then(|v| v.as_str())
                    && !text.is_empty()
                {
                    parts.push(format!("[{}]: {}", ext.kind, text));
                }
            }
        }
    }

    parts.join("\n\n")
}

// ═══════════════════════════════════════════════════════════════════════
// Summarization Prompts (pi-compatible)
// ═══════════════════════════════════════════════════════════════════════

pub const SUMMARIZATION_SYSTEM_PROMPT: &str = "你是一个上下文摘要助手。你的任务是阅读用户与 AI 助手之间的对话，并严格按指定格式输出结构化摘要。\n\n不要续写对话，不要回答对话中的任何问题。只输出结构化摘要。摘要正文使用简体中文；文件路径、函数名、错误信息等保留原文。";

const SUMMARIZATION_PROMPT: &str =
    "上文是需要摘要的对话。请创建一份结构化的上下文检查点摘要，供另一个 LLM 继续当前工作时使用。

严格使用以下格式：

## 目标
[用户试图完成什么？若会话覆盖多个任务，可列多项。]

## 约束与偏好
- [用户提到的约束、偏好或要求]
- [若无则写“（无）”]

## 进度
### 已完成
- [x] [已完成的任务/变更]

### 进行中
- [ ] [当前工作]

### 受阻
- [阻碍进度的问题，如有]

## 关键决策
- **[决策]**：[简要理由]

## 下一步
1. [按顺序列出接下来应做的事]

## 关键上下文
- [继续工作所需的任何数据、示例或引用]
- [若无则写“（无）”]

每节保持简洁。文件路径、函数名和错误信息必须原文保留。";

const UPDATE_SUMMARIZATION_PROMPT: &str =
    "上文是新增的对话消息，需要并入 <previous-summary> 标签中已有的摘要。

用新信息更新现有的结构化摘要。规则：
- 保留已有摘要中的全部信息
- 从新消息中补充新的进度、决策和上下文
- 更新“进度”一节：任务完成时从“进行中”移到“已完成”
- 根据完成情况更新“下一步”
- 文件路径、函数名和错误信息必须原文保留
- 若某条信息已不再相关，可以删除

严格使用以下格式：

## 目标
[保留已有目标；任务范围扩大时新增目标]

## 约束与偏好
- [保留已有约束与偏好，并补充新发现的]

## 进度
### 已完成
- [x] [包括此前已完成项和本次新完成项]

### 进行中
- [ ] [当前工作——按进度更新]

### 受阻
- [当前阻塞项——已解除的删除]

## 关键决策
- **[决策]**：[简要理由]（保留此前全部决策，并补充新的）

## 下一步
1. [按当前状态更新]

## 关键上下文
- [保留重要上下文，需要时补充]

每节保持简洁。文件路径、函数名和错误信息必须原文保留。";

// ═══════════════════════════════════════════════════════════════════════
// Summarization Generation
// ═══════════════════════════════════════════════════════════════════════

/// Build a prompt for the LLM summarizer.
pub fn build_summarization_prompt(
    messages: &[AgentMessage],
    previous_summary: Option<&str>,
    custom_instructions: Option<&str>,
) -> String {
    let conversation_text = serialize_conversation(messages);

    let base_prompt = if previous_summary.is_some() {
        UPDATE_SUMMARIZATION_PROMPT
    } else {
        SUMMARIZATION_PROMPT
    };

    let base = if let Some(instructions) = custom_instructions {
        format!("{}\n\nAdditional focus: {}", base_prompt, instructions)
    } else {
        base_prompt.to_string()
    };

    if let Some(prev) = previous_summary {
        format!(
            "<conversation>\n{}\n</conversation>\n\n<previous-summary>\n{}\n</previous-summary>\n\n{}",
            conversation_text, prev, base
        )
    } else {
        format!(
            "<conversation>\n{}\n</conversation>\n\n{}",
            conversation_text, base
        )
    }
}

// ═══════════════════════════════════════════════════════════════════════
// Branch Summarization
// ═══════════════════════════════════════════════════════════════════════

/// Collect entries between `old_leaf_id` and the common ancestor with `target_id`.
pub fn collect_entries_for_branch_summary<'a>(
    lookup_entry: &dyn Fn(&str) -> Option<&'a SessionEntry>,
    old_leaf_id: Option<&str>,
    target_id: &str,
) -> (Vec<&'a SessionEntry>, Option<String>) {
    let leaf = match old_leaf_id {
        Some(id) if !id.is_empty() => id,
        _ => return (vec![], None),
    };

    // Walk from leaf to root collecting ids
    let mut leaf_path: Vec<String> = Vec::new();
    let mut cursor: Option<&str> = Some(leaf);
    while let Some(id) = cursor {
        leaf_path.push(id.to_string());
        cursor = lookup_entry(id).and_then(|e| e.parent_id.as_deref());
    }

    // Walk from target to root collecting ids
    let mut target_path: Vec<String> = Vec::new();
    cursor = Some(target_id);
    while let Some(id) = cursor {
        target_path.push(id.to_string());
        cursor = lookup_entry(id).and_then(|e| e.parent_id.as_deref());
    }

    // Find common ancestor
    let mut common_ancestor_id = None;
    for leaf_id in &leaf_path {
        if target_path.iter().any(|tid| tid == leaf_id) {
            common_ancestor_id = Some(leaf_id.clone());
            break;
        }
    }

    // Collect entries from leaf down to (but not including) common ancestor
    let collected: Vec<&SessionEntry> = leaf_path
        .iter()
        .filter_map(|id| lookup_entry(id))
        .take_while(|e| Some(e.id.as_str()) != common_ancestor_id.as_deref())
        .collect();

    // Reverse to get chronological order
    let mut collected = collected;
    collected.reverse();

    (collected, common_ancestor_id)
}

/// Extract AgentMessage from a session entry for branch summarization.
fn branch_entry_message(entry: &SessionEntry) -> Option<AgentMessage> {
    match &entry.message {
        AgentMessage::Llm(m) => match m {
            Message::Assistant {
                error_message: Some(_),
                ..
            } => None,
            Message::ToolResult { .. } => None,
            _ => Some(entry.message.clone()),
        },
        AgentMessage::Extension(ext) => {
            if ext.kind == KIND_COMPACTION {
                let summary = ext.data["summary"].as_str().unwrap_or("");
                if summary.is_empty() {
                    return None;
                }
                Some(AgentMessage::Llm(Message::User {
                    content: vec![Content::Text {
                        text: format!(
                            "此前的对话历史已压缩为以下摘要：\n\n<summary>\n{}\n</summary>",
                            summary
                        ),
                    }],
                    timestamp: yoagent::types::now_ms(),
                }))
            } else if ext.kind == crate::agent::session::KIND_BRANCH_SUMMARY {
                let summary = ext.data["summary"].as_str().unwrap_or("");
                if summary.is_empty() {
                    return None;
                }
                Some(AgentMessage::Llm(Message::User {
                    content: vec![Content::Text {
                        text: format!(
                            "以下是本对话曾返回的一个分支的摘要：\n\n<summary>\n{}\n</summary>",
                            summary
                        ),
                    }],
                    timestamp: yoagent::types::now_ms(),
                }))
            } else if ext.kind.starts_with("session/") {
                None
            } else {
                Some(entry.message.clone())
            }
        }
    }
}

/// Build the prompt for branch summarization.
pub fn build_branch_summary_prompt(
    entries: &[&SessionEntry],
) -> Option<(Vec<AgentMessage>, FileOperations)> {
    let mut messages = Vec::new();
    let mut file_ops = create_file_ops();

    // First pass: collect file ops from existing branch summaries
    for entry in entries {
        if let AgentMessage::Extension(ext) = &entry.message
            && ext.kind == crate::agent::session::KIND_BRANCH_SUMMARY
            && let Some(details) = ext.data.get("details")
            && let Ok(d) = serde_json::from_value::<CompactionDetails>(details.clone())
        {
            for f in d.read_files {
                file_ops.read.push(f);
            }
            for f in d.modified_files {
                file_ops.edited.push(f);
            }
        }
    }

    // Second pass: extract messages
    for entry in entries {
        let msg = branch_entry_message(entry);
        if let Some(msg) = msg {
            extract_file_ops_from_message(&msg, &mut file_ops);
            messages.push(msg);
        }
    }

    if messages.is_empty() {
        return None;
    }

    Some((messages, file_ops))
}

const BRANCH_SUMMARY_PROMPT: &str = "为返回时继续使用本分支的上下文，创建一份结构化的分支对话摘要。

严格使用以下格式：

## 目标
[用户在本分支试图完成什么？]

## 约束与偏好
- [提到的任何约束、偏好或要求]
- [若无则写“（无）”]

## 进度
### 已完成
- [x] [已完成的任务/变更]

### 进行中
- [ ] [已开始但未完成的工作]

### 受阻
- [阻碍进度的问题，如有]

## 关键决策
- **[决策]**：[简要理由]

## 下一步
1. [继续此工作接下来应做的事]

每节保持简洁。文件路径、函数名和错误信息必须原文保留。";

/// Build the prompt text and metadata for a branch summary.
pub fn build_branch_summary_text(
    entries: &[&SessionEntry],
) -> Option<(String, Vec<String>, Vec<String>)> {
    let (messages, file_ops) = build_branch_summary_prompt(entries)?;
    let conversation_text = serialize_conversation(&messages);
    let prompt = format!(
        "<conversation>\n{}\n</conversation>\n\n{}",
        conversation_text, BRANCH_SUMMARY_PROMPT
    );
    let (read_files, modified_files) = compute_file_lists(&file_ops);
    Some((prompt, read_files, modified_files))
}

#[cfg(test)]
mod tests {
    use super::*;
    use yoagent::types::{StopReason, Usage};

    fn entry(id: &str, message: AgentMessage) -> SessionEntry {
        // SessionEntry 是 non_exhaustive，按序列化形状构造，避免依赖内部字段。
        serde_json::from_value(serde_json::json!({
            "id": id,
            "parent_id": null,
            "message": message,
            "timestamp": 0,
            "label": null
        }))
        .expect("valid session entry")
    }

    #[test]
    fn truncate_for_summary_counts_chars_not_bytes() {
        let text = "中".repeat(2001);
        let result = truncate_for_summary(&text, 2000);
        assert!(result.starts_with(&"中".repeat(2000)));
        assert!(result.contains("[... 1 more characters truncated]"));
        // 2000 个汉字 + 提示文本，长度按字符计；不得 panic。
        assert_eq!(result.chars().take(2000).count(), 2000);
    }

    #[test]
    fn truncate_for_summary_keeps_short_text() {
        assert_eq!(truncate_for_summary("中文内容", 2000), "中文内容");
    }

    #[test]
    fn truncate_for_summary_boundary_inside_multibyte() {
        // 2001 个 ASCII + 一个汉字，截断点落在安全边界；混合文本同样不得 panic。
        let mut text = "a".repeat(1999);
        text.push('中');
        text.push('文');
        let result = truncate_for_summary(&text, 2000);
        assert!(result.starts_with(&"a".repeat(1999)));
        assert!(result.contains('中'));
        assert!(result.contains("[... 1 more characters truncated]"));
    }

    #[test]
    fn serialization_marks_images_without_base64() {
        let message = AgentMessage::Llm(Message::User {
            content: vec![
                Content::Text {
                    text: "看图".to_string(),
                },
                Content::Image {
                    data: "QUJD".to_string(),
                    mime_type: "image/png".to_string(),
                },
            ],
            timestamp: 0,
        });
        let text = serialize_conversation_verbatim(&[message]);
        assert!(text.contains("[图片 1 张]"), "{text}");
        // 归档/摘要只保留图片数量，不写入 base64。
        assert!(!text.contains("QUJD"), "{text}");
    }

    #[test]
    fn split_turn_prefix_file_ops_are_collected() {
        let tool_call = Message::assistant(
            vec![Content::tool_call(
                "call-1",
                "read",
                serde_json::json!({"path": "a.rs"}),
            )],
            StopReason::ToolUse,
            "deepseek-flash",
            "deepseek",
            Usage::default(),
        );
        let tool_result = Message::ToolResult {
            tool_call_id: "call-1".to_string(),
            tool_name: "read".to_string(),
            content: vec![Content::Text {
                text: "file body".to_string(),
            }],
            is_error: false,
            timestamp: 0,
        };
        let entries = [
            entry("e0", AgentMessage::Llm(Message::user("start"))),
            entry("e1", AgentMessage::Llm(tool_call)),
            entry("e2", AgentMessage::Llm(tool_result)),
            entry(
                "e3",
                AgentMessage::Llm(Message::assistant(
                    vec![Content::Text {
                        text: "done".to_string(),
                    }],
                    StopReason::Stop,
                    "deepseek-flash",
                    "deepseek",
                    Usage::default(),
                )),
            ),
            entry("e4", AgentMessage::Llm(Message::user("next"))),
        ];

        // 让切点落在 e3（回合中部），使 e1 的 read 落入 turn prefix。
        let keep = estimate_entry_tokens(&entries[4]).saturating_add(1);
        let settings = CompactionSettings {
            enabled: true,
            reserve_tokens: 0,
            keep_recent_tokens: keep,
            ..CompactionSettings::default()
        };

        let refs: Vec<&SessionEntry> = entries.iter().collect();
        let prep = prepare_compaction(&refs, &settings, 0).expect("split turn should prepare");
        assert!(prep.is_split_turn);
        assert_eq!(prep.first_kept_entry_id, "e3");
        assert!(
            prep.file_ops.read.contains(&"a.rs".to_string()),
            "turn prefix file ops must reach the summary: {:?}",
            prep.file_ops
        );
    }

    #[test]
    fn archive_fold_is_content_addressed() {
        let a = archive_fold_name("same body");
        let b = archive_fold_name("same body");
        let c = archive_fold_name("other body");
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert!(a.starts_with("fold-") && a.ends_with(".md"));
        let pointer = archive_file_pointer(Path::new("/tmp/out/fold-abc.md"), 7);
        assert!(pointer.contains("/tmp/out/fold-abc.md"));
        assert!(pointer.contains('7'));
        assert!(pointer.contains("read"));
    }

    #[test]
    fn archive_pointer_names_session_and_range() {
        let text = archive_pointer("sess-1", "entry-7", 42);
        assert!(text.contains("sess-1"));
        assert!(text.contains("entry-7"));
        assert!(text.contains("42"));
        assert!(text.contains("session_search"));
    }

    fn prep_for_ratio(message: &str, tokens_before: u64, previous: bool) -> CompactionPreparation {
        CompactionPreparation {
            first_kept_entry_id: "keep".to_string(),
            messages_to_summarize: vec![AgentMessage::Llm(Message::user(message))],
            turn_prefix_messages: Vec::new(),
            is_split_turn: false,
            tokens_before,
            previous_summary: previous.then(|| "old summary".to_string()),
            file_ops: create_file_ops(),
        }
    }

    #[test]
    fn second_fold_requires_minimum_reduction() {
        let message = "x".repeat(4000); // ~1000 tokens
        assert!(
            second_fold_reclaims_enough(&prep_for_ratio(&message, 2000, true), 0.10, 0, 0),
            "50% reclaimed should pass"
        );
        assert!(
            !second_fold_reclaims_enough(&prep_for_ratio(&message, 20_000, true), 0.10, 0, 0),
            "5% reclaimed should be skipped"
        );
        assert!(
            second_fold_reclaims_enough(&prep_for_ratio(&message, 20_000, false), 0.10, 0, 0),
            "first compaction always runs"
        );
        assert!(
            second_fold_reclaims_enough(&prep_for_ratio(&message, 20_000, true), 0.0, 0, 0),
            "ratio 0 disables the check"
        );
    }

    #[test]
    fn second_fold_counts_fixed_overhead_in_denominator() {
        let message = "x".repeat(4000); // ~1000 tokens
        let prep = prep_for_ratio(&message, 10_000, true);
        // 历史 10k + 固定开销 2k：1000/12000 ≈ 8.3%，低于 10%。
        assert!(!second_fold_reclaims_enough(&prep, 0.10, 2000, 0));
        assert!(
            second_fold_reclaims_enough(&prep, 0.08, 2000, 0),
            "固定开销计入分母后才应给出 8.3% 的收益比"
        );
    }

    /// P3-36：被摘要 user 的召回块也随摘要被回收，必须计入回收量分子。
    #[test]
    fn second_fold_counts_recall_overhead_in_numerator() {
        let message = "x".repeat(4000); // ~1000 tokens
        let prep = prep_for_ratio(&message, 10_000, true);
        // 1000/10000 = 10%，低于 15%。
        assert!(!second_fold_reclaims_enough(&prep, 0.15, 0, 0));
        // 召回块 1000 随该 user 一起回收：(1000+1000)/10000 = 20%。
        assert!(second_fold_reclaims_enough(&prep, 0.15, 0, 1000));
    }

    /// P3-36：`keep_recent_tokens` 按“历史 + 每条 user 召回块”累计切点。
    #[test]
    fn keep_recent_cut_counts_recall_overhead() {
        let body = "x".repeat(400); // 约 100 tokens
        let entries = [
            entry("e0", AgentMessage::Llm(Message::user(&body))),
            entry("e1", AgentMessage::Llm(Message::user(&body))),
            entry("e2", AgentMessage::Llm(Message::user(&body))),
            entry("e3", AgentMessage::Llm(Message::user(&body))),
        ];
        let refs: Vec<&SessionEntry> = entries.iter().collect();
        // 无召回开销：从 e3 起累计 100/200/300，keep=250 时切到 e1。
        assert_eq!(
            find_cut_point(&refs, 0, entries.len(), 250, 0).first_kept_entry_index,
            1
        );
        // 每条 user 额外 100：累计 200/400，keep=250 时切到 e2。
        assert_eq!(
            find_cut_point(&refs, 0, entries.len(), 250, 100).first_kept_entry_index,
            2
        );
    }

    #[test]
    fn compaction_mode_parses() {
        assert_eq!(
            CompactionMode::parse("archive"),
            Some(CompactionMode::Archive)
        );
        assert_eq!(
            CompactionMode::parse(" SUMMARY "),
            Some(CompactionMode::Summary)
        );
        assert_eq!(CompactionMode::parse("bogus"), None);
    }
}
