//! Custom OpenAI-compatible streaming provider with pi-level compat support.
//!
//! Replaces `yoagent::provider::OpenAiCompatProvider` with richer compat handling:
//! - DeepSeek `thinking: { type }` format (not `reasoning_effort`)
//! - `reasoning_content` on replayed assistant messages
//! - Configurable max_tokens field name
//! - All pi `OpenAICompletionsCompat` flags

use super::compat::{RabMaxTokensField, RabOpenAiCompat, RabThinkingFormat};
use crate::util::tls;
use async_trait::async_trait;
use futures::StreamExt;
use reqwest_eventsource::EventSource;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;
use tracing::{debug, warn};
use yoagent::provider::model::ModelConfig;
use yoagent::provider::traits::*;
use yoagent::types::*;

/// Outcome of observing a new canonical request prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PrefixOutcome {
    /// First request on this provider instance.
    First,
    /// Byte-identical resent prefix.
    Same,
    /// Previous prefix plus appended messages (cache-friendly).
    Append,
    /// Returned to a previously seen prefix (e.g. branch switch back).
    Return,
    /// Earlier content changed in place — busts the prefix cache.
    Rewrite,
}

/// Detailed observation for cache diagnostics.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PrefixObservation {
    outcome: PrefixOutcome,
    /// For `Rewrite`: first changed message/tools description.
    change: Option<String>,
    /// Short content hash of messages + tools.
    hash_short: String,
    message_count: usize,
    message_bytes: usize,
    tool_count: usize,
}

/// Compact per-message fingerprint kept between requests. Storing hashes,
/// roles and byte counts (instead of cloned `serde_json::Value`s) keeps the
/// cache diagnostic from retaining a full copy of an image-heavy context.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PrefixMessage {
    hash: [u8; 32],
    role: Option<String>,
    bytes: usize,
}

/// Streams serialized JSON into SHA-256 while counting bytes, so prefix
/// diagnostics never allocate a second copy of an 8 KiB message body.
struct HashingWriter {
    hasher: Sha256,
    bytes: usize,
}

impl HashingWriter {
    fn new() -> Self {
        Self {
            hasher: Sha256::new(),
            bytes: 0,
        }
    }

    fn finish(self) -> ([u8; 32], usize) {
        (self.hasher.finalize().into(), self.bytes)
    }
}

impl std::io::Write for HashingWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.hasher.update(buf);
        self.bytes += buf.len();
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Tracks request prefixes (`messages` + `tools`) across calls on one
/// provider instance and classifies each new prefix. Comparison is
/// structural (per-message fingerprints, in order) rather than string-prefix
/// based: appending a message changes the serialized array's closing bracket,
/// so a naive `starts_with` on JSON text would misfire on every tool-loop
/// step. A changed earlier message, changed tools, or a shrunk never-seen
/// history is a `Rewrite`. Seen-hash set is bounded (cleared wholesale at 64
/// entries) to cap memory.
#[derive(Debug, Default)]
struct PrefixGuard {
    last_messages: Option<Vec<PrefixMessage>>,
    last_tools_hash: Option<[u8; 32]>,
    seen_hashes: HashSet<[u8; 32]>,
}

impl PrefixGuard {
    #[cfg(test)]
    fn observe(
        &mut self,
        messages: &[serde_json::Value],
        tools: &serde_json::Value,
    ) -> PrefixOutcome {
        self.observe_detailed(messages, tools).outcome
    }

    fn observe_detailed(
        &mut self,
        messages: &[serde_json::Value],
        tools: &serde_json::Value,
    ) -> PrefixObservation {
        let mut tools_writer = HashingWriter::new();
        let _ = serde_json::to_writer(&mut tools_writer, tools);
        let (tools_hash, _) = tools_writer.finish();

        let mut fingerprints = Vec::with_capacity(messages.len());
        let mut message_bytes = 0usize;
        let mut hasher = Sha256::new();
        hasher.update(tools_hash);
        for message in messages {
            // Loop context is a transient request tail, not history. Ignoring
            // it keeps cache diagnostics focused on the replayed prefix.
            if is_loop_context_message(message) {
                continue;
            }
            let mut writer = HashingWriter::new();
            let _ = serde_json::to_writer(&mut writer, message);
            let (hash, bytes) = writer.finish();
            message_bytes += bytes;
            hasher.update(hash);
            fingerprints.push(PrefixMessage {
                hash,
                role: message
                    .get("role")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string),
                bytes,
            });
        }
        let hash: [u8; 32] = hasher.finalize().into();

        let tools_changed = self.last_tools_hash != Some(tools_hash);
        let tools_unchanged = !tools_changed;
        let outcome = match &self.last_messages {
            None => PrefixOutcome::First,
            Some(last) if tools_unchanged && fingerprints == *last => PrefixOutcome::Same,
            Some(last)
                if tools_unchanged
                    && fingerprints.len() > last.len()
                    && fingerprints[..last.len()] == last[..] =>
            {
                PrefixOutcome::Append
            }
            _ if self.seen_hashes.contains(&hash) => PrefixOutcome::Return,
            _ => PrefixOutcome::Rewrite,
        };
        let change = (outcome == PrefixOutcome::Rewrite)
            .then(|| {
                self.last_messages
                    .as_ref()
                    .and_then(|last| describe_prefix_change(last, &fingerprints, tools_changed))
            })
            .flatten();
        let observation = PrefixObservation {
            outcome,
            change,
            hash_short: short_hash(&hash),
            message_count: messages.len(),
            message_bytes,
            tool_count: tools.as_array().map(Vec::len).unwrap_or(0),
        };

        if self.seen_hashes.len() >= 64 {
            self.seen_hashes.clear();
        }
        self.seen_hashes.insert(hash);
        self.last_messages = Some(fingerprints);
        self.last_tools_hash = Some(tools_hash);
        observation
    }
}

fn is_loop_context_message(message: &serde_json::Value) -> bool {
    if message.get("role").and_then(serde_json::Value::as_str) != Some("user") {
        return false;
    }
    match message.get("content") {
        Some(serde_json::Value::String(text)) => text.starts_with(LOOP_CONTEXT_PREFIX),
        Some(serde_json::Value::Array(parts)) => parts
            .first()
            .and_then(|part| part.get("text"))
            .and_then(serde_json::Value::as_str)
            .is_some_and(|text| text.starts_with(LOOP_CONTEXT_PREFIX)),
        _ => false,
    }
}

/// First changed element between the previous and current request prefix.
fn describe_prefix_change(
    previous: &[PrefixMessage],
    current: &[PrefixMessage],
    tools_changed: bool,
) -> Option<String> {
    if tools_changed {
        return Some("tools 变化".to_string());
    }
    for (index, (old, new)) in previous.iter().zip(current).enumerate() {
        if old.hash != new.hash {
            let role = new.role.as_deref().unwrap_or("?");
            return Some(format!(
                "message[{index}] role={role} 变化（{}→{} 字节）",
                old.bytes, new.bytes
            ));
        }
    }
    if current.len() < previous.len() {
        return Some(format!(
            "历史被截断（{}→{} 条消息）",
            previous.len(),
            current.len()
        ));
    }
    None
}

fn short_hash(hash: &[u8; 32]) -> String {
    hash[..8].iter().map(|byte| format!("{byte:02x}")).collect()
}

/// 缓存命中率（按 prompt token 计，0 表示没有可比较的输入）。
fn cache_hit_ratio(cache_read: u64, cache_miss: u64) -> f64 {
    let total = cache_read.saturating_add(cache_miss);
    if total == 0 {
        0.0
    } else {
        cache_read as f64 * 100.0 / total as f64
    }
}

/// Our custom OpenAI-compatible streaming provider.
///
/// Rich compat is passed directly via the `compat` field (no longer read
/// from `ModelConfig::headers`). Falls back to yoagent's `OpenAiCompat`
/// if absent.
/// Marker for hidden per-request loop context appended at the request tail.
pub const LOOP_CONTEXT_PREFIX: &str = "[loop-context]";

/// Per-request loop context provider (set by rab; returns already-sanitized
/// fragments).
pub type LoopContextFn = Arc<dyn Fn(&[Message]) -> Vec<String> + Send + Sync>;

pub struct RabOpenAiCompatProvider {
    pub compat: RabOpenAiCompat,
    /// Model `thinkingLevelMap` (level name → effort string, or null when
    /// unsupported). When present it takes precedence over the built-in
    /// effort mapping in [`reasoning_effort_for`].
    pub thinking_map: Option<HashMap<String, serde_json::Value>>,
    /// Shared current effort for levels yoagent's `ThinkingLevel` cannot
    /// express (currently DeepSeek `max`). The UI updates this cell when the
    /// thinking level changes, so a reused provider always sends the right
    /// `reasoning_effort`. Computed by
    /// `crate::agent::types::effort_override_for`.
    pub effort_override: Option<std::sync::Arc<Mutex<Option<String>>>>,
    /// 每轮尾部自动召回；仅修改请求体，不影响会话历史。
    pub memory_recall: Option<MemoryRecall>,
    /// 每轮请求尾部的隐藏循环上下文；仅修改请求体，不写入历史。
    pub loop_context: Option<LoopContextFn>,
    /// Tracks the canonical request prefix across calls on this provider
    /// instance so non-append rewrites (which bust prefix caches) can be
    /// diagnosed. See [`PrefixGuard`].
    prefix_guard: Mutex<PrefixGuard>,
}

/// 自动召回配置：会话开始时的记忆快照 + 预算。
///
/// 快照保证同一会话内历史召回结果不变，避免中途记忆变更改写旧消息前缀、
/// 击穿 DeepSeek 前缀缓存；记忆改动按约定在下次会话生效。
#[derive(Debug, Clone)]
pub struct MemoryRecall {
    pub entries: Vec<crate::memory::MemoryEntry>,
    pub config: crate::memory::RecallConfig,
    /// 会话快照时间：过期与新鲜度均按此时间判断，历史召回重放不会因为
    /// 墙钟推移而改写。TUI 在会话级别复用该快照，agent 重建不刷新它。
    pub snapshot_at: chrono::DateTime<chrono::Local>,
}

impl MemoryRecall {
    /// 从存储读取 active 记忆并固定为本次会话快照。
    pub fn new(store: &crate::memory::MemoryStore, config: crate::memory::RecallConfig) -> Self {
        Self::new_at(store, config, chrono::Local::now())
    }

    /// 以调用方给定的时间建立快照；同一会话的 pinned/index 与召回必须共享
    /// 这个时间，避免过期边界上两个视图分叉。
    pub fn new_at(
        store: &crate::memory::MemoryStore,
        config: crate::memory::RecallConfig,
        snapshot_at: chrono::DateTime<chrono::Local>,
    ) -> Self {
        Self {
            entries: store.active_at(snapshot_at),
            config,
            snapshot_at,
        }
    }
}

impl RabOpenAiCompatProvider {
    pub fn new(compat: RabOpenAiCompat) -> Self {
        Self {
            compat,
            thinking_map: None,
            effort_override: None,
            memory_recall: None,
            loop_context: None,
            prefix_guard: Mutex::new(PrefixGuard::default()),
        }
    }

    /// 附加每轮记忆召回配置（None 表示关闭）。
    pub fn with_memory_recall(mut self, memory_recall: Option<MemoryRecall>) -> Self {
        self.memory_recall = memory_recall;
        self
    }

    /// 附加每轮请求尾部的隐藏上下文提供器（None 表示关闭）。
    pub fn with_loop_context(mut self, loop_context: Option<LoopContextFn>) -> Self {
        self.loop_context = loop_context;
        self
    }

    pub fn with_thinking_map(
        mut self,
        thinking_map: Option<HashMap<String, serde_json::Value>>,
    ) -> Self {
        self.thinking_map = thinking_map;
        self
    }

    /// Attach the shared explicit-effort cell (see
    /// `crate::agent::types::effort_override_for`).
    pub fn with_effort_override(
        mut self,
        effort_override: std::sync::Arc<Mutex<Option<String>>>,
    ) -> Self {
        self.effort_override = Some(effort_override);
        self
    }
}

#[async_trait]
impl StreamProvider for RabOpenAiCompatProvider {
    async fn stream(
        &self,
        mut config: StreamConfig,
        tx: mpsc::UnboundedSender<StreamEvent>,
        cancel: tokio_util::sync::CancellationToken,
    ) -> Result<Message, ProviderError> {
        // 确定性重放召回：对请求体中的每条用户消息重算并按同样顺序拼接，
        // 不写入会话历史（见 inject_memory_recall）。
        if let Some(ref recall) = self.memory_recall
            && let Some(count) = inject_memory_recall(&mut config.messages, recall)
        {
            debug!("memory recall: injected {count} entries");
        }

        // 每轮请求尾部的隐藏上下文：只在本次请求生效，不写入历史。
        if let Some(ref provider) = self.loop_context {
            let fragments = provider(&config.messages);
            if inject_loop_context(&mut config.messages, &fragments) {
                debug!("loop context: injected {} fragment(s)", fragments.len());
            }
        }

        // 发送前守卫：read / MCP 等工具结果里的图片也计入上下文预算，
        // 超限时拒绝本轮请求而不是静默丢弃。
        let image_count: usize = config
            .messages
            .iter()
            .map(|message| match message {
                Message::User { content, .. } | Message::ToolResult { content, .. } => {
                    crate::util::image::count_images(content)
                }
                _ => 0,
            })
            .sum();
        if let Err(msg) = crate::util::image::check_context_image_budget(image_count) {
            return Err(ProviderError::Other(msg));
        }

        let model_config = config.model_config.as_ref().ok_or_else(|| {
            ProviderError::Other("ModelConfig required for OpenAI provider".into())
        })?;

        let rab_compat = &self.compat;

        let base_url = &model_config.base_url;
        let url = format!("{}/chat/completions", base_url);

        let effort_override = self
            .effort_override
            .as_ref()
            .and_then(|cell| cell.lock().ok().and_then(|guard| guard.clone()));

        let body = build_request_body(
            &config,
            model_config,
            rab_compat,
            self.thinking_map.as_ref(),
            effort_override.as_deref(),
        );
        debug!(
            "OpenAI compat request: model={} url={} thinking={:?} effort={:?}",
            config.model,
            url,
            config.thinking_level,
            body.get("reasoning_effort")
        );

        // Prefix-cache diagnostics: warn only when an existing prefix is
        // rewritten in place; normal appends and returns to a previously
        // seen prefix (branch/compaction rollback) are expected.
        // Prefix-cache diagnostics are opt-in (RAB_LOG=debug/info): hashing a
        // large image context cost tens of milliseconds per request, so skip it
        // entirely when no debug/warn subscriber is interested.
        let cache_observation = if tracing::enabled!(tracing::Level::DEBUG)
            || tracing::enabled!(tracing::Level::WARN)
        {
            let empty_tools = serde_json::json!([]);
            let messages_arr = body["messages"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let tools_val = body.get("tools").unwrap_or(&empty_tools);
            let mut guard = self.prefix_guard.lock().unwrap_or_else(|e| e.into_inner());
            let observation = guard.observe_detailed(messages_arr, tools_val);
            debug!(
                hash = %observation.hash_short,
                messages = observation.message_count,
                bytes = observation.message_bytes,
                tools = observation.tool_count,
                outcome = ?observation.outcome,
                effort = %body
                    .get("reasoning_effort")
                    .and_then(|v| v.as_str())
                    .unwrap_or("-"),
                "cache shape"
            );
            if observation.outcome == PrefixOutcome::Rewrite {
                warn!(
                    change = %observation.change.as_deref().unwrap_or("未知变化"),
                    "cache prefix rewritten in place; expect a prefix-cache miss this turn"
                );
            }
            Some(observation)
        } else {
            None
        };

        let client = tls::reqwest_client();
        let mut request = client
            .post(&url)
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {}", config.api_key));

        // Add any extra headers from model config.
        // Skip `anthropic-*` headers injected for Anthropic provider models
        // at resolution time — they must not be sent to OpenAI-compatible endpoints.
        for (k, v) in &model_config.headers {
            if !k.starts_with("anthropic-") {
                request = request.header(k, v);
            }
        }

        let request = request.json(&body);

        let mut es =
            EventSource::new(request).map_err(|e| ProviderError::Network(e.to_string()))?;

        let mut content: Vec<Content> = Vec::new();
        let mut usage = Usage::default();
        let mut stop_reason = StopReason::Stop;
        let mut saw_finish_reason = false;
        let mut tool_call_buffers: Vec<ToolCallBuffer> = Vec::new();

        let _ = tx.send(StreamEvent::Start);

        loop {
            tokio::select! {
                _ = cancel.cancelled() => {
                    es.close();
                    return Err(ProviderError::Cancelled);
                }
                event = es.next() => {
                    match event {
                        None => break,
                        Some(Ok(reqwest_eventsource::Event::Open)) => {}
                        Some(Ok(reqwest_eventsource::Event::Message(msg))) => {
                            if msg.data == "[DONE]" {
                                break;
                            }

                            let chunk: OpenAiChunk = match serde_json::from_str(&msg.data) {
                                Ok(c) => c,
                                Err(e) => {
                                    debug!("Failed to parse OpenAI chunk: {} data={}", e, &msg.data);
                                    continue;
                                }
                            };

                            // Process usage
                            if let Some(u) = &chunk.usage {
                                let cache_read = u
                                    .prompt_cache_hit_tokens
                                    .or_else(|| {
                                        u.prompt_tokens_details.as_ref().map(|d| d.cached_tokens)
                                    })
                                    .unwrap_or(0);
                                usage.input = u.prompt_cache_miss_tokens.unwrap_or_else(|| {
                                    u.prompt_tokens.saturating_sub(cache_read)
                                });
                                usage.output = u.completion_tokens;
                                usage.total_tokens = u.total_tokens;
                                usage.cache_read = cache_read;
                            }

                            for choice in &chunk.choices {
                                let delta = &choice.delta;

                                // Handle reasoning/thinking content
                                let reasoning = match rab_compat.thinking_format {
                                    RabThinkingFormat::DeepSeek
                                    | RabThinkingFormat::OpenAi
                                    | RabThinkingFormat::OpenRouter
                                    | RabThinkingFormat::Together
                                    | RabThinkingFormat::Zai
                                    | RabThinkingFormat::Qwen
                                    | RabThinkingFormat::ChatTemplate
                                    | RabThinkingFormat::QwenChatTemplate
                                    | RabThinkingFormat::StringThinking
                                    | RabThinkingFormat::AntLing => delta.reasoning_content.as_deref(),
                                };
                                if let Some(reasoning_text) = reasoning {
                                    let thinking_idx = content.iter().position(|c| matches!(c, Content::Thinking { .. }));
                                    let idx = match thinking_idx {
                                        Some(i) => i,
                                        None => {
                                            content.push(Content::thinking(String::new()));
                                            content.len() - 1
                                        }
                                    };
                                    if let Some(Content::Thinking { thinking, .. }) = content.get_mut(idx) {
                                        thinking.push_str(reasoning_text);
                                    }
                                    let _ = tx.send(StreamEvent::ThinkingDelta {
                                        content_index: idx,
                                        delta: reasoning_text.to_string(),
                                    });
                                }

                                // Handle text content
                                if let Some(text) = &delta.content {
                                    let text_idx = content.iter().position(|c| matches!(c, Content::Text { .. }));
                                    let idx = match text_idx {
                                        Some(i) => i,
                                        None => {
                                            content.push(Content::Text { text: String::new() });
                                            content.len() - 1
                                        }
                                    };
                                    if let Some(Content::Text { text: t }) = content.get_mut(idx) {
                                        t.push_str(text);
                                    }
                                    let _ = tx.send(StreamEvent::TextDelta {
                                        content_index: idx,
                                        delta: text.clone(),
                                    });
                                }

                                // Handle tool calls
                                if let Some(tool_calls) = &delta.tool_calls {
                                    for tc in tool_calls {
                                        let tc_index = tc.index as usize;
                                        while tool_call_buffers.len() <= tc_index {
                                            tool_call_buffers.push(ToolCallBuffer::default());
                                        }
                                        let buf = &mut tool_call_buffers[tc_index];
                                        if let Some(id) = &tc.id {
                                            buf.id = id.clone();
                                        }
                                        if let Some(f) = &tc.function {
                                            if let Some(name) = &f.name {
                                                buf.name.clone_from(name);
                                                let _ = tx.send(StreamEvent::ToolCallStart {
                                                    content_index: content.len() + tc_index,
                                                    id: buf.id.clone(),
                                                    name: name.clone(),
                                                });
                                            }
                                            if let Some(args) = &f.arguments {
                                                buf.arguments.push_str(args);
                                                let _ = tx.send(StreamEvent::ToolCallDelta {
                                                    content_index: content.len() + tc_index,
                                                    delta: args.clone(),
                                                });
                                            }
                                        }
                                    }
                                }

                                // Handle finish reason
                                if let Some(reason) = &choice.finish_reason {
                                    saw_finish_reason = true;
                                    stop_reason = match reason.as_str() {
                                        "stop" => StopReason::Stop,
                                        "length" => StopReason::Length,
                                        "tool_calls" => StopReason::ToolUse,
                                        _ => StopReason::Stop,
                                    };
                                }
                            }
                        }
                        // Some providers (e.g. MiniMax) close the connection
                        // without the OpenAI-standard `data: [DONE]` terminator.
                        // If a finish_reason was already received, the response
                        // is complete — treat as clean EOF. (This eventsource
                        // surfaces every body close as StreamEnded; network
                        // drops surface as Transport instead.) A StreamEnded
                        // with NO finish_reason is genuine truncation and
                        // stays an error.
                        Some(Err(reqwest_eventsource::Error::StreamEnded)) if saw_finish_reason => {
                            debug!("provider closed stream without [DONE] after finish_reason");
                            break;
                        }
                        Some(Err(e)) => {
                            let provider_err = classify_eventsource_error(e).await;
                            // HTTP 421 Misdirected Request: caused by HTTP/2 connection
                            // coalescing right after login. Reclassify as retryable so
                            // the agent retries on a fresh connection.
                            let provider_err = match &provider_err {
                                ProviderError::Api(msg) if msg.contains("421") => {
                                    ProviderError::Network(msg.clone())
                                }
                                _ => provider_err,
                            };
                            warn!("OpenAI SSE error: {}", provider_err);
                            return Err(provider_err);
                        }
                    }
                }
            }
        }

        // Finalize tool calls
        for buf in &tool_call_buffers {
            let args = serde_json::from_str(&buf.arguments).unwrap_or_else(|e| {
                if !buf.arguments.is_empty() {
                    warn!(
                        tool = %buf.name,
                        len = buf.arguments.len(),
                        "tool-call arguments failed to parse ({e}); using empty object"
                    );
                }
                serde_json::Value::Object(Default::default())
            });
            content.push(Content::tool_call(buf.id.clone(), buf.name.clone(), args));
            let _ = tx.send(StreamEvent::ToolCallEnd {
                content_index: content.len() - 1,
            });
        }

        if !tool_call_buffers.is_empty() {
            stop_reason = StopReason::ToolUse;
        }

        let (prefix_hash, prefix_messages) = cache_observation
            .as_ref()
            .map(|observation| (observation.hash_short.as_str(), observation.message_count))
            .unwrap_or(("-", 0));
        debug!(
            cache_hit = usage.cache_read,
            cache_miss = usage.input,
            cache_hit_ratio = format!("{:.1}%", cache_hit_ratio(usage.cache_read, usage.input)),
            prefix = %prefix_hash,
            messages = prefix_messages,
            "cache usage"
        );

        let message = Message::assistant(
            content,
            stop_reason,
            config.model.clone(),
            model_config.provider.clone(),
            usage,
        )
        .with_timestamp(now_ms());

        let _ = tx.send(StreamEvent::Done {
            message: message.clone(),
        });
        Ok(message)
    }
}

#[derive(Default)]
struct ToolCallBuffer {
    id: String,
    name: String,
    arguments: String,
}

/// Map a thinking level to a `reasoning_effort` value.
///
/// When a model `thinkingLevelMap` is present it wins: the returned value
/// is the map's string for the requested level, falling back to the next
/// supported level when the requested one maps to `null` (unsupported).
/// Without a map, DeepSeek (thinking format `deepseek`, which only accepts
/// `low`/`high`/`max`) clamps `medium` to `high`; other formats keep the
/// pi-style mapping.
fn reasoning_effort_for(
    level: ThinkingLevel,
    format: RabThinkingFormat,
    thinking_map: Option<&HashMap<String, serde_json::Value>>,
) -> Option<String> {
    if level == ThinkingLevel::Off {
        return None;
    }
    if let Some(map) = thinking_map {
        // Preference order per requested level: exact level first, then
        // progressively stronger/weaker supported neighbours.
        let keys: &[&str] = match level {
            ThinkingLevel::Minimal => &["minimal", "low", "medium", "high"],
            ThinkingLevel::Low => &["low", "medium", "high", "minimal"],
            ThinkingLevel::Medium => &["medium", "high", "low", "minimal"],
            ThinkingLevel::High => &["high", "medium", "low", "minimal"],
            ThinkingLevel::Off => unreachable!(),
        };
        for key in keys {
            if let Some(serde_json::Value::String(s)) = map.get(*key)
                && !s.is_empty()
            {
                return Some(s.clone());
            }
        }
        return None;
    }
    Some(
        match level {
            ThinkingLevel::Off => unreachable!(),
            ThinkingLevel::Minimal | ThinkingLevel::Low => "low",
            ThinkingLevel::Medium => {
                if format == RabThinkingFormat::DeepSeek {
                    "high"
                } else {
                    "medium"
                }
            }
            ThinkingLevel::High => "high",
        }
        .to_string(),
    )
}

/// Append hidden loop context to the request tail.
///
/// The message is request-only: it is never written to session history. The
/// `[loop-context]` marker lets prefix diagnostics ignore this transient tail
/// when comparing the underlying history.
fn inject_loop_context(messages: &mut Vec<Message>, fragments: &[String]) -> bool {
    let text = fragments
        .iter()
        .map(|fragment| fragment.trim())
        .filter(|fragment| !fragment.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    if text.is_empty() {
        return false;
    }
    messages.push(Message::User {
        content: vec![Content::Text {
            text: format!("{LOOP_CONTEXT_PREFIX}\n{text}"),
        }],
        timestamp: now_ms(),
    });
    true
}

/// 把召回块确定性地重放到请求体中的每条用户消息。
///
/// 只修改本次请求的副本：会话历史、磁盘会话文件都保持原样。
///
/// 为什么历史用户消息也要重放：上一轮发出的 `u1` 已带召回块；若本轮改发
/// `u1` 原文，服务端前缀缓存会从 `u1` 起全部失效。只要记忆库不变，
/// 重算结果与上一轮逐字节一致，历史前缀就能继续命中。
fn inject_memory_recall(messages: &mut [Message], recall: &MemoryRecall) -> Option<usize> {
    let active = &recall.entries;
    let mut hits = 0usize;
    let mut total = 0usize;
    for message in messages.iter_mut() {
        let Message::User { content, .. } = message else {
            continue;
        };
        let query = crate::agent::types::content_text(content);
        if query.trim().is_empty() {
            continue;
        }
        let Some((block, count)) =
            crate::memory::recall_block_at(active, &query, &recall.config, recall.snapshot_at)
        else {
            continue;
        };
        // 合并到第一条文本部分，保持单文本 content（DeepSeek 对字符串 content 最稳定）。
        if let Some(Content::Text { text }) = content
            .iter_mut()
            .find(|part| matches!(part, Content::Text { .. }))
        {
            *text = format!("{block}\n\n{text}");
        } else {
            content.insert(0, Content::Text { text: block });
        }
        hits += 1;
        total += count;
    }
    (hits > 0).then_some(total)
}

fn build_request_body(
    config: &StreamConfig,
    model_config: &ModelConfig,
    rab_compat: &RabOpenAiCompat,
    thinking_map: Option<&HashMap<String, serde_json::Value>>,
    effort_override: Option<&str>,
) -> serde_json::Value {
    let mut messages: Vec<serde_json::Value> = Vec::new();

    // System prompt
    if !config.system_prompt.is_empty() {
        let role = if rab_compat.supports_developer_role {
            "developer"
        } else {
            "system"
        };
        messages.push(serde_json::json!({
            "role": role,
            "content": config.system_prompt,
        }));
    }

    for msg in &config.messages {
        match msg {
            Message::User { content, .. } => {
                messages.push(serde_json::json!({
                    "role": "user",
                    "content": content_to_openai(content, rab_compat),
                }));
            }
            Message::Assistant { content, .. } => {
                let mut parts: Vec<serde_json::Value> = Vec::new();
                let mut tool_calls: Vec<serde_json::Value> = Vec::new();
                let mut reasoning_content: Option<String> = None;

                for c in content {
                    match c {
                        Content::Text { text } if text.is_empty() => {}
                        Content::Text { text } => {
                            parts.push(serde_json::json!({"type": "text", "text": text}));
                        }
                        Content::Thinking { thinking, .. } => {
                            // DeepSeek requires reasoning_content on replayed assistant messages
                            if rab_compat.requires_reasoning_content_on_assistant_messages {
                                reasoning_content = Some(thinking.clone());
                            } else {
                                parts.push(serde_json::json!({"type": "text", "text": thinking}));
                            }
                        }
                        Content::ToolCall {
                            id,
                            name,
                            arguments,
                            ..
                        } => {
                            tool_calls.push(serde_json::json!({
                                "id": id,
                                "type": "function",
                                "function": {"name": name, "arguments": arguments.to_string()},
                            }));
                        }
                        _ => {}
                    }
                }

                // Skip assistant messages with no content and no tool calls.
                // Some providers (e.g. DeepSeek) require "content or tool_calls must be set".
                // Mirrors pi's guard in openai-completions.ts which prevents API errors
                // from aborted/partial responses that got no content.
                if parts.is_empty() && tool_calls.is_empty() {
                    continue;
                }

                let mut msg_obj = serde_json::json!({"role": "assistant"});
                if !parts.is_empty() {
                    msg_obj["content"] = serde_json::json!(parts);
                }
                if !tool_calls.is_empty() {
                    msg_obj["tool_calls"] = serde_json::json!(tool_calls);
                }
                if let Some(rc) = reasoning_content {
                    msg_obj["reasoning_content"] = serde_json::json!(rc);
                }
                messages.push(msg_obj);
            }
            Message::ToolResult {
                tool_call_id,
                tool_name,
                content,
                ..
            } => {
                let content_val = if content.iter().any(|c| matches!(c, Content::Image { .. })) {
                    content_to_openai(content, rab_compat)
                } else {
                    // 保留工具结果的全部文本块（MCP 等可能返回多个），
                    // 不能只发送第一段（P2-41）；空文本块不参与拼接，
                    // 避免产生多余的前后换行（OCR review）。
                    let text = content
                        .iter()
                        .filter_map(|c| match c {
                            Content::Text { text } if !text.is_empty() => Some(text.as_str()),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    serde_json::json!(text)
                };

                let mut msg_obj = serde_json::json!({
                    "role": "tool",
                    "tool_call_id": tool_call_id,
                    "content": content_val,
                });
                if rab_compat.requires_tool_result_name {
                    msg_obj["name"] = serde_json::json!(tool_name);
                }
                messages.push(msg_obj);
            }
        }
    }
    maybe_insert_assistant_after_tool_results(&mut messages, rab_compat);

    let max_tokens_val = config.max_tokens.unwrap_or(model_config.max_tokens);
    let mut body = serde_json::json!({
        "model": config.model,
        "stream": true,
        "stream_options": {"include_usage": rab_compat.supports_usage_in_streaming},
        "messages": messages,
    });

    match rab_compat.max_tokens_field {
        RabMaxTokensField::MaxCompletionTokens => {
            body["max_completion_tokens"] = serde_json::json!(max_tokens_val);
        }
        RabMaxTokensField::MaxTokens => {
            body["max_tokens"] = serde_json::json!(max_tokens_val);
        }
    }

    // Thinking control — DeepSeek uses thinking.type, not reasoning_effort
    if rab_compat.supports_thinking_control {
        let thinking_type = if config.thinking_level == ThinkingLevel::Off {
            "disabled"
        } else {
            "enabled"
        };
        body["thinking"] = serde_json::json!({ "type": thinking_type });
    }

    if !config.tools.is_empty() {
        let tools: Vec<serde_json::Value> = config
            .tools
            .iter()
            .map(|t| {
                serde_json::json!({
                    "type": "function",
                    "function": {
                        "name": t.name,
                        "description": t.description,
                        "parameters": t.parameters,
                    }
                })
            })
            .collect();
        body["tools"] = serde_json::json!(tools);
    }

    // reasoning_effort — only if the provider supports it. An explicit
    // override wins: it carries levels yoagent's enum cannot express
    // (e.g. DeepSeek `max`).
    if rab_compat.supports_reasoning_effort
        && let Some(effort) = effort_override.map(str::to_string).or_else(|| {
            reasoning_effort_for(
                config.thinking_level,
                rab_compat.thinking_format,
                thinking_map,
            )
        })
    {
        body["reasoning_effort"] = serde_json::json!(effort);
    }

    if let Some(temp) = config.temperature {
        body["temperature"] = serde_json::json!(temp);
    }

    body
}

fn maybe_insert_assistant_after_tool_results(
    messages: &mut Vec<serde_json::Value>,
    rab_compat: &RabOpenAiCompat,
) {
    if !rab_compat.requires_assistant_after_tool_result {
        return;
    }

    let last_is_tool = messages
        .last()
        .and_then(|m| m.get("role"))
        .and_then(|role| role.as_str())
        == Some("tool");
    if last_is_tool {
        messages.push(serde_json::json!({
            "role": "assistant",
            "content": "",
        }));
    }
}

fn content_to_openai(content: &[Content], _rab_compat: &RabOpenAiCompat) -> serde_json::Value {
    if content.len() == 1
        && let Content::Text { text } = &content[0]
        && !text.is_empty()
    {
        return serde_json::json!(text);
    }
    let parts: Vec<serde_json::Value> = content
        .iter()
        .filter(|c| !matches!(c, Content::Text { text } if text.is_empty()))
        .filter_map(|c| match c {
            Content::Text { text } => Some(serde_json::json!({"type": "text", "text": text})),
            Content::Image { data, mime_type } => Some(serde_json::json!({
                "type": "image_url",
                "image_url": {"url": format!("data:{};base64,{}", mime_type, data)},
            })),
            _ => None,
        })
        .collect();
    serde_json::json!(parts)
}

// ── SSE response types ─────────────────────────────────────────────

#[derive(Deserialize)]
struct OpenAiChunk {
    #[serde(default)]
    choices: Vec<OpenAiChoice>,
    #[serde(default)]
    usage: Option<OpenAiUsage>,
}

#[derive(Deserialize)]
struct OpenAiChoice {
    delta: OpenAiDelta,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Deserialize, Default)]
struct OpenAiDelta {
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    reasoning_content: Option<String>,
    #[serde(default)]
    tool_calls: Option<Vec<OpenAiToolCallDelta>>,
}

#[derive(Deserialize)]
struct OpenAiToolCallDelta {
    #[serde(default)]
    index: u32,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    function: Option<OpenAiFunctionDelta>,
}

#[derive(Deserialize)]
struct OpenAiFunctionDelta {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    arguments: Option<String>,
}

#[derive(Deserialize)]
struct OpenAiUsage {
    #[serde(default)]
    prompt_tokens: u64,
    #[serde(default)]
    completion_tokens: u64,
    #[serde(default)]
    total_tokens: u64,
    #[serde(default)]
    prompt_cache_hit_tokens: Option<u64>,
    #[serde(default)]
    prompt_cache_miss_tokens: Option<u64>,
    #[serde(default)]
    prompt_tokens_details: Option<PromptTokensDetails>,
}

#[derive(Deserialize)]
struct PromptTokensDetails {
    #[serde(default)]
    cached_tokens: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deepseek_effort_clamps_medium_to_high() {
        assert_eq!(
            reasoning_effort_for(ThinkingLevel::Medium, RabThinkingFormat::DeepSeek, None),
            Some("high".to_string())
        );
        assert_eq!(
            reasoning_effort_for(ThinkingLevel::Low, RabThinkingFormat::DeepSeek, None),
            Some("low".to_string())
        );
        assert_eq!(
            reasoning_effort_for(ThinkingLevel::High, RabThinkingFormat::DeepSeek, None),
            Some("high".to_string())
        );
        assert_eq!(
            reasoning_effort_for(ThinkingLevel::Off, RabThinkingFormat::DeepSeek, None),
            None
        );
    }

    #[test]
    fn openai_effort_keeps_medium() {
        assert_eq!(
            reasoning_effort_for(ThinkingLevel::Medium, RabThinkingFormat::OpenAi, None),
            Some("medium".to_string())
        );
    }

    #[test]
    fn thinking_map_fallback_skips_null_levels() {
        // DeepSeek v4 map shape: only high/max are supported.
        let map: HashMap<String, serde_json::Value> = [
            ("minimal", serde_json::Value::Null),
            ("low", serde_json::Value::Null),
            ("medium", serde_json::Value::Null),
            ("high", serde_json::json!("high")),
            ("max", serde_json::json!("max")),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
        assert_eq!(
            reasoning_effort_for(
                ThinkingLevel::Medium,
                RabThinkingFormat::DeepSeek,
                Some(&map)
            ),
            Some("high".to_string())
        );
        assert_eq!(
            reasoning_effort_for(ThinkingLevel::Low, RabThinkingFormat::DeepSeek, Some(&map)),
            Some("high".to_string())
        );
        assert_eq!(
            reasoning_effort_for(ThinkingLevel::Off, RabThinkingFormat::DeepSeek, Some(&map)),
            None
        );
    }

    #[test]
    fn thinking_map_string_value_passes_through() {
        let map: HashMap<String, serde_json::Value> = [("high", serde_json::json!("max"))]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect();
        assert_eq!(
            reasoning_effort_for(ThinkingLevel::High, RabThinkingFormat::DeepSeek, Some(&map)),
            Some("max".to_string())
        );
    }

    // ── build_request_body replay / effort behaviour ──────────────

    fn deepseek_compat() -> RabOpenAiCompat {
        RabOpenAiCompat {
            supports_developer_role: false,
            supports_thinking_control: true,
            supports_reasoning_effort: true,
            max_tokens_field: RabMaxTokensField::MaxTokens,
            requires_reasoning_content_on_assistant_messages: true,
            thinking_format: RabThinkingFormat::DeepSeek,
            ..Default::default()
        }
    }

    fn test_config() -> (StreamConfig, ModelConfig) {
        let mc = crate::agent::base_model_config("deepseek-flash");
        let mut config = StreamConfig::new("deepseek-flash", "test-key");
        config.system_prompt = "sys".into();
        config.model_config = Some(mc.clone());
        (config, mc)
    }

    fn replay_messages() -> Vec<Message> {
        vec![
            Message::User {
                content: vec![Content::Text { text: "hi".into() }],
                timestamp: 0,
            },
            Message::assistant(
                vec![
                    Content::thinking("reasoning here"),
                    Content::Text {
                        text: "answer".into(),
                    },
                    Content::tool_call("call_1", "read", serde_json::json!({"path": "a.rs"})),
                ],
                StopReason::ToolUse,
                "deepseek-flash",
                "deepseek",
                Usage::default(),
            ),
        ]
    }

    #[tokio::test]
    async fn stream_rejects_over_budget_tool_images_before_network() {
        let (mut config, _mc) = test_config();
        let images = (0..=crate::util::image::DEFAULT_MAX_IMAGES_PER_SESSION)
            .map(|_| Content::Image {
                data: "QUJD".into(),
                mime_type: "image/png".into(),
            })
            .collect();
        config.messages = vec![Message::ToolResult {
            tool_call_id: "call_1".into(),
            tool_name: "read".into(),
            content: images,
            is_error: false,
            timestamp: 0,
        }];

        let provider = RabOpenAiCompatProvider::new(deepseek_compat());
        let (tx, _rx) = mpsc::unbounded_channel();
        let err = provider
            .stream(config, tx, tokio_util::sync::CancellationToken::new())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("超过上限"), "{err}");
    }

    #[test]
    fn replay_includes_reasoning_content_and_tool_calls() {
        let (mut config, mc) = test_config();
        config.messages = replay_messages();
        let body = build_request_body(&config, &mc, &deepseek_compat(), None, None);
        let assistant = &body["messages"][2];
        assert_eq!(assistant["role"], "assistant");
        assert_eq!(assistant["reasoning_content"], "reasoning here");
        // Thinking must not also appear as a text part.
        let parts = assistant["content"].as_array().expect("content parts");
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0]["text"], "answer");
        let tool_calls = assistant["tool_calls"].as_array().expect("tool_calls");
        assert_eq!(tool_calls[0]["function"]["name"], "read");
        assert!(
            tool_calls[0]["function"]["arguments"]
                .as_str()
                .expect("arguments string")
                .contains("a.rs")
        );
    }

    #[test]
    fn request_body_extends_existing_messages_without_rewriting_prefix() {
        let (mut config, mc) = test_config();
        config.messages = replay_messages();
        let first = build_request_body(&config, &mc, &deepseek_compat(), None, None);
        let first_messages = first["messages"].as_array().expect("messages");

        config.messages.push(Message::ToolResult {
            tool_call_id: "call_1".into(),
            tool_name: "read".into(),
            content: vec![Content::Text {
                text: "file contents".into(),
            }],
            is_error: false,
            timestamp: 0,
        });
        config.messages.push(Message::User {
            content: vec![Content::Text {
                text: "next".into(),
            }],
            timestamp: 0,
        });
        let second = build_request_body(&config, &mc, &deepseek_compat(), None, None);
        let second_messages = second["messages"].as_array().expect("messages");
        assert!(second_messages.len() > first_messages.len());
        assert_eq!(
            serde_json::to_vec(first_messages).unwrap(),
            serde_json::to_vec(&second_messages[..first_messages.len()]).unwrap(),
            "请求 N 的消息数组必须是请求 N+1 的字节前缀"
        );
    }

    #[test]
    fn replay_without_reasoning_flag_turns_thinking_into_text() {
        let (mut config, mc) = test_config();
        config.messages = replay_messages();
        let mut compat = deepseek_compat();
        compat.requires_reasoning_content_on_assistant_messages = false;
        let body = build_request_body(&config, &mc, &compat, None, None);
        let assistant = &body["messages"][2];
        assert!(assistant.get("reasoning_content").is_none());
        let parts = assistant["content"].as_array().expect("content parts");
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0]["text"], "reasoning here");
    }

    #[test]
    fn body_effort_uses_thinking_map_with_null_fallback() {
        let (mut config, mc) = test_config();
        config.thinking_level = ThinkingLevel::Medium;
        let map: HashMap<String, serde_json::Value> = [
            ("medium", serde_json::Value::Null),
            ("high", serde_json::json!("high")),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
        let body = build_request_body(&config, &mc, &deepseek_compat(), Some(&map), None);
        assert_eq!(body["reasoning_effort"], "high");
    }

    #[test]
    fn body_effort_override_wins_for_unexpressible_levels() {
        let (mut config, mc) = test_config();
        // "max" parses to High (yoagent has no Max variant); the explicit
        // override must still carry DeepSeek's native "max" effort.
        config.thinking_level = ThinkingLevel::High;
        let body = build_request_body(&config, &mc, &deepseek_compat(), None, Some("max"));
        assert_eq!(body["reasoning_effort"], "max");
        assert_eq!(body["thinking"]["type"], "enabled");
    }

    #[test]
    fn body_off_sends_thinking_disabled_and_no_effort() {
        let (config, mc) = test_config();
        let body = build_request_body(&config, &mc, &deepseek_compat(), None, None);
        assert_eq!(body["thinking"]["type"], "disabled");
        assert!(body.get("reasoning_effort").is_none());
    }

    #[test]
    fn prefix_guard_classifies_append_same_rewrite_return() {
        let tools = serde_json::json!([]);
        let msgs = |items: &[&str]| -> Vec<serde_json::Value> {
            items.iter().map(|s| serde_json::json!({"t": s})).collect()
        };
        let mut guard = PrefixGuard::default();
        assert_eq!(guard.observe(&msgs(&["a"]), &tools), PrefixOutcome::First);
        assert_eq!(
            guard.observe(&msgs(&["a", "b"]), &tools),
            PrefixOutcome::Append
        );
        assert_eq!(
            guard.observe(&msgs(&["a", "b"]), &tools),
            PrefixOutcome::Same
        );
        // In-place change to an earlier message is a rewrite.
        assert_eq!(
            guard.observe(&msgs(&["a", "X"]), &tools),
            PrefixOutcome::Rewrite
        );
        // Rolling back to a previously seen prefix is a return, not a rewrite.
        assert_eq!(
            guard.observe(&msgs(&["a", "b"]), &tools),
            PrefixOutcome::Return
        );
        // Shrinking to a never-seen prefix is a rewrite.
        assert_eq!(guard.observe(&msgs(&["z"]), &tools), PrefixOutcome::Rewrite);
        // A tools change counts as a rewrite even with identical messages.
        let other_tools = serde_json::json!([{"name": "t2"}]);
        assert_eq!(
            guard.observe(&msgs(&["z"]), &other_tools),
            PrefixOutcome::Rewrite
        );
        // After the guard adopts the new tool list, appends classify
        // normally again.
        assert_eq!(
            guard.observe(&msgs(&["z", "b"]), &other_tools),
            PrefixOutcome::Append
        );
    }

    #[test]
    fn loop_context_is_appended_as_marked_user_message() {
        let mut messages = vec![Message::User {
            content: vec![Content::Text {
                text: "hello".to_string(),
            }],
            timestamp: 0,
        }];
        let fragments = vec!["alpha".to_string(), " beta ".to_string(), "  ".to_string()];
        assert!(inject_loop_context(&mut messages, &fragments));
        assert_eq!(messages.len(), 2);
        let text = crate::agent::types::content_text(match &messages[1] {
            Message::User { content, .. } => content,
            _ => panic!("loop context must be a user message"),
        });
        assert!(text.starts_with(LOOP_CONTEXT_PREFIX));
        assert!(text.contains("alpha"));
        assert!(text.contains("beta"));
        assert!(!text.contains("  \n"));
        assert!(!inject_loop_context(&mut messages, &["  ".to_string()]));
    }

    #[test]
    fn prefix_guard_ignores_transient_loop_context() {
        let tools = serde_json::json!([]);
        let base = vec![serde_json::json!({"role": "user", "content": "hello"})];
        let with_context = vec![
            serde_json::json!({"role": "user", "content": "hello"}),
            serde_json::json!({"role": "user", "content": "[loop-context]\nfact"}),
        ];
        let mut guard = PrefixGuard::default();
        assert_eq!(guard.observe(&base, &tools), PrefixOutcome::First);
        assert_eq!(
            guard.observe(&with_context, &tools),
            PrefixOutcome::Same,
            "transient loop context must not be treated as history"
        );
        assert_eq!(
            guard.observe(
                &[
                    serde_json::json!({"role": "user", "content": "hello"}),
                    serde_json::json!({"role": "assistant", "content": "ok"}),
                ],
                &tools,
            ),
            PrefixOutcome::Append
        );
    }

    #[test]
    fn prefix_guard_reports_first_changed_message() {
        let tools = serde_json::json!([]);
        let mut guard = PrefixGuard::default();
        guard.observe(
            &[
                serde_json::json!({"role": "system", "content": "s"}),
                serde_json::json!({"role": "user", "content": "a"}),
            ],
            &tools,
        );
        let observation = guard.observe_detailed(
            &[
                serde_json::json!({"role": "system", "content": "s"}),
                serde_json::json!({"role": "user", "content": "b"}),
            ],
            &tools,
        );
        assert_eq!(observation.outcome, PrefixOutcome::Rewrite);
        let change = observation.change.expect("rewrite must explain change");
        assert!(change.contains("message[1]"), "{change}");
        assert!(change.contains("user"), "{change}");
        assert_eq!(observation.message_count, 2);
        assert_eq!(observation.hash_short.len(), 16);
    }

    #[test]
    fn cache_hit_ratio_handles_empty_and_mixed() {
        assert_eq!(cache_hit_ratio(0, 0), 0.0);
        assert_eq!(cache_hit_ratio(0, 100), 0.0);
        assert!((cache_hit_ratio(75, 25) - 75.0).abs() < f64::EPSILON);
    }

    /// P2-41：无图片的工具结果必须保留全部文本块，而不是只取第一段。
    #[test]
    fn tool_result_keeps_all_text_blocks() {
        let (mut config, mc) = test_config();
        config.system_prompt.clear();
        config.messages = vec![Message::ToolResult {
            tool_call_id: "call-1".to_string(),
            tool_name: "mcp".to_string(),
            content: vec![
                Content::Text {
                    text: String::new(),
                },
                Content::Text {
                    text: "first block".to_string(),
                },
                Content::Text {
                    text: String::new(),
                },
                Content::Text {
                    text: "second block".to_string(),
                },
            ],
            is_error: false,
            timestamp: 0,
        }];
        let body = build_request_body(&config, &mc, &deepseek_compat(), None, None);
        assert_eq!(
            body["messages"][0]["content"], "first block\nsecond block",
            "空文本块不能产生多余换行"
        );
    }

    #[test]
    fn body_preserves_tool_order() {
        let (mut config, mc) = test_config();
        config.tools = vec![
            ToolDefinition {
                name: "read".into(),
                description: "read files".into(),
                parameters: serde_json::json!({"type": "object"}),
            },
            ToolDefinition {
                name: "bash".into(),
                description: "run shell".into(),
                parameters: serde_json::json!({"type": "object"}),
            },
        ];
        let body = build_request_body(&config, &mc, &deepseek_compat(), None, None);
        assert_eq!(body["tools"][0]["function"]["name"], "read");
        assert_eq!(body["tools"][1]["function"]["name"], "bash");
    }

    fn recall_fixture() -> (tempfile::TempDir, tempfile::TempDir, MemoryRecall) {
        use crate::memory::{MemoryScope, MemoryStore, RecallConfig};
        let project = tempfile::tempdir().unwrap();
        let agent = tempfile::tempdir().unwrap();
        let store = MemoryStore::new(project.path(), agent.path());
        store
            .upsert_legacy_for_test(
                MemoryScope::Project,
                "project.deploy_region",
                "部署到 eu-central-1",
                false,
            )
            .unwrap();
        (
            project,
            agent,
            MemoryRecall::new(&store, RecallConfig::default()),
        )
    }

    #[test]
    fn memory_recall_new_at_uses_the_caller_snapshot() {
        use crate::memory::{MemoryMeta, MemoryScope, MemoryStore, RecallConfig};
        let project = tempfile::tempdir().unwrap();
        let agent = tempfile::tempdir().unwrap();
        let store = MemoryStore::new(project.path(), agent.path());
        let now = chrono::Local::now();
        store
            .upsert_with_meta_legacy_for_test(
                MemoryScope::Project,
                "project.expiring",
                "部署到 eu-central-1",
                false,
                MemoryMeta {
                    expires_at: Some((now + chrono::Duration::days(1)).to_rfc3339()),
                    volatility: None,
                },
            )
            .unwrap();
        let config = RecallConfig::default();
        assert_eq!(
            MemoryRecall::new_at(&store, config.clone(), now)
                .entries
                .len(),
            1
        );
        assert!(
            MemoryRecall::new_at(&store, config, now + chrono::Duration::days(2))
                .entries
                .is_empty()
        );
    }

    #[test]
    fn memory_recall_injects_into_last_user_message() {
        let (_project, _agent, recall) = recall_fixture();
        let mut messages = vec![Message::User {
            content: vec![Content::Text {
                text: "部署到哪个区域？".into(),
            }],
            timestamp: 0,
        }];
        let count = inject_memory_recall(&mut messages, &recall).expect("recall hit");
        assert_eq!(count, 1);
        let Message::User { content, .. } = &messages[0] else {
            panic!("expected user message");
        };
        let text = match &content[0] {
            Content::Text { text } => text.clone(),
            _ => panic!("expected text part"),
        };
        assert!(text.starts_with("<memory-recall"));
        assert!(text.contains("部署到 eu-central-1"));
        assert!(text.contains("部署到哪个区域？"), "原用户文本必须保留");
    }

    #[test]
    fn recall_replays_history_so_prefix_stays_stable() {
        let (_project, _agent, recall) = recall_fixture();
        let user = |text: &str| Message::User {
            content: vec![Content::Text {
                text: text.to_string(),
            }],
            timestamp: 0,
        };
        let text_after = |messages: &[Message], index: usize| -> String {
            let Message::User { content, .. } = &messages[index] else {
                panic!("expected user message");
            };
            match &content[0] {
                Content::Text { text } => text.clone(),
                _ => panic!("expected text part"),
            }
        };

        // 第 1 轮：只有 u1。
        let mut round1 = vec![user("部署到哪个区域？")];
        inject_memory_recall(&mut round1, &recall).expect("round 1 recall");
        let u1_round1 = text_after(&round1, 0);
        assert!(u1_round1.starts_with("<memory-recall"));

        // 第 2 轮：历史 u1 + 新的 u2；u1 必须与上一轮逐字节一致。
        let mut round2 = vec![user("部署到哪个区域？"), user("部署到哪个区域？再确认一下")];
        inject_memory_recall(&mut round2, &recall).expect("round 2 recall");
        let u1_round2 = text_after(&round2, 0);
        assert_eq!(u1_round1, u1_round2, "历史用户消息必须确定性重放");
        assert!(text_after(&round2, 1).starts_with("<memory-recall"));
    }

    #[test]
    fn recall_snapshot_ignores_mid_session_memory_changes() {
        use crate::memory::{MemoryScope, MemoryStore};
        let (project, agent, recall) = recall_fixture();
        let mut messages = vec![Message::User {
            content: vec![Content::Text {
                text: "部署到哪个区域？".into(),
            }],
            timestamp: 0,
        }];
        inject_memory_recall(&mut messages, &recall).expect("initial recall");
        let Message::User { content, .. } = &messages[0] else {
            panic!("expected user message");
        };
        let before = match &content[0] {
            Content::Text { text } => text.clone(),
            _ => panic!("expected text part"),
        };

        // 会话中途改写记忆：快照不应变化，否则旧消息前缀被重写。
        let store = MemoryStore::new(project.path(), agent.path());
        store
            .upsert_legacy_for_test(
                MemoryScope::Project,
                "project.deploy_region",
                "部署到 us-east-1",
                false,
            )
            .unwrap();

        let mut replay = vec![Message::User {
            content: vec![Content::Text {
                text: "部署到哪个区域？".into(),
            }],
            timestamp: 0,
        }];
        inject_memory_recall(&mut replay, &recall).expect("snapshot recall");
        let Message::User { content, .. } = &replay[0] else {
            panic!("expected user message");
        };
        let after = match &content[0] {
            Content::Text { text } => text.clone(),
            _ => panic!("expected text part"),
        };
        assert_eq!(before, after, "会话内召回必须使用固定快照");
        assert!(after.contains("eu-central-1"));
        assert!(!after.contains("us-east-1"));
    }

    #[test]
    fn memory_recall_without_match_keeps_messages_unchanged() {
        let (_project, _agent, recall) = recall_fixture();
        let mut messages = vec![Message::User {
            content: vec![Content::Text {
                text: "今天天气怎么样".into(),
            }],
            timestamp: 0,
        }];
        assert!(inject_memory_recall(&mut messages, &recall).is_none());
        let Message::User { content, .. } = &messages[0] else {
            panic!("expected user message");
        };
        assert!(matches!(&content[0], Content::Text { text } if text == "今天天气怎么样"));
    }

    #[test]
    fn tool_result_image_serializes_as_image_url_parts() {
        let content = vec![
            Content::Text {
                text: "已读取图片文件".into(),
            },
            Content::Image {
                data: "QUJD".into(),
                mime_type: "image/png".into(),
            },
        ];
        let value = content_to_openai(&content, &RabOpenAiCompat::default());
        let parts = value.as_array().expect("multimodal parts");
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0]["type"], "text");
        assert_eq!(parts[1]["type"], "image_url");
        assert_eq!(parts[1]["image_url"]["url"], "data:image/png;base64,QUJD");
    }

    #[test]
    fn lone_text_tool_result_stays_a_string() {
        let content = vec![Content::Text {
            text: "普通结果".into(),
        }];
        let value = content_to_openai(&content, &RabOpenAiCompat::default());
        assert_eq!(value, serde_json::json!("普通结果"));
    }

    /// P1-5：召回重放按快照时间判断过期，不随墙钟推进而改写历史。
    #[test]
    fn recall_uses_the_frozen_snapshot_time() {
        use crate::memory::{MemoryMeta, MemoryScope, MemoryStore, RecallConfig};
        let project = tempfile::tempdir().unwrap();
        let agent = tempfile::tempdir().unwrap();
        let store = MemoryStore::new(project.path(), agent.path());
        let now = chrono::Local::now();
        store
            .upsert_with_meta_legacy_for_test(
                MemoryScope::Project,
                "project.deploy_region",
                "部署到 eu-central-1",
                false,
                MemoryMeta {
                    expires_at: Some((now + chrono::Duration::days(1)).to_rfc3339()),
                    volatility: None,
                },
            )
            .unwrap();

        let mut recall = MemoryRecall::new(&store, RecallConfig::default());
        let mut messages = vec![Message::User {
            content: vec![Content::Text {
                text: "部署到哪个区域？".into(),
            }],
            timestamp: 0,
        }];

        // 快照时间在过期之后：不注入。
        recall.snapshot_at = now + chrono::Duration::days(2);
        assert!(inject_memory_recall(&mut messages, &recall).is_none());

        // 快照时间在过期之前：注入。
        recall.snapshot_at = now;
        assert!(inject_memory_recall(&mut messages, &recall).is_some());
    }

    /// D-7 手动基准：模拟大上下文（200 条 × 8KiB）下 PrefixGuard 的每轮开销。
    /// 运行：cargo test prefix_guard_large_context_benchmark -- --ignored --nocapture
    #[test]
    #[ignore = "manual benchmark for PrefixGuard overhead"]
    fn prefix_guard_large_context_benchmark() {
        let text = "x".repeat(8 * 1024);
        let messages: Vec<serde_json::Value> = (0..200)
            .map(|index| {
                serde_json::json!({
                    "role": "user",
                    "content": text,
                    "timestamp": index,
                })
            })
            .collect();
        let tools = serde_json::json!([]);
        let mut guard = PrefixGuard::default();
        let iterations = 50;
        let start = std::time::Instant::now();
        for _ in 0..iterations {
            let observation = std::hint::black_box(guard.observe_detailed(&messages, &tools));
            std::hint::black_box(observation);
        }
        let elapsed = start.elapsed();
        let retained = guard
            .last_messages
            .as_ref()
            .map(|messages| messages.len() * std::mem::size_of::<PrefixMessage>())
            .unwrap_or(0);
        eprintln!(
            "PrefixGuard benchmark: 200 msgs x 8KiB, {iterations} iters = {elapsed:?} ({:?}/op), retained fingerprints ~{retained} bytes",
            elapsed / iterations
        );
    }
}
