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
use std::sync::Mutex;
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

/// Tracks request prefixes (`messages` + `tools`) across calls on one
/// provider instance and classifies each new prefix. Comparison is
/// structural (whole message values, in order) rather than string-prefix
/// based: appending a message changes the serialized array's closing
/// bracket, so a naive `starts_with` on JSON text would misfire on every
/// tool-loop step. A changed earlier message, changed tools, or a shrunk
/// never-seen history is a `Rewrite`. Seen-hash set is bounded (cleared
/// wholesale at 64 entries) to cap memory.
#[derive(Debug, Default)]
struct PrefixGuard {
    last_messages: Option<Vec<serde_json::Value>>,
    last_tools: Option<String>,
    seen_hashes: HashSet<[u8; 32]>,
}

impl PrefixGuard {
    fn observe(
        &mut self,
        messages: &[serde_json::Value],
        tools: &serde_json::Value,
    ) -> PrefixOutcome {
        let tools_canon = serde_json::to_string(tools).unwrap_or_default();
        let mut hasher = Sha256::new();
        hasher.update(tools_canon.as_bytes());
        hasher.update(b"\n");
        hasher.update(
            serde_json::to_string(messages)
                .unwrap_or_default()
                .as_bytes(),
        );
        let hash: [u8; 32] = hasher.finalize().into();

        let tools_unchanged = self.last_tools.as_deref() == Some(tools_canon.as_str());
        let outcome = match &self.last_messages {
            None => PrefixOutcome::First,
            Some(last) if tools_unchanged && messages == last.as_slice() => PrefixOutcome::Same,
            Some(last)
                if tools_unchanged
                    && messages.len() > last.len()
                    && messages[..last.len()] == last[..] =>
            {
                PrefixOutcome::Append
            }
            _ if self.seen_hashes.contains(&hash) => PrefixOutcome::Return,
            _ => PrefixOutcome::Rewrite,
        };
        if self.seen_hashes.len() >= 64 {
            self.seen_hashes.clear();
        }
        self.seen_hashes.insert(hash);
        self.last_messages = Some(messages.to_vec());
        self.last_tools = Some(tools_canon);
        outcome
    }
}

/// Our custom OpenAI-compatible streaming provider.
///
/// Rich compat is passed directly via the `compat` field (no longer read
/// from `ModelConfig::headers`). Falls back to yoagent's `OpenAiCompat`
/// if absent.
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
    /// Tracks the canonical request prefix across calls on this provider
    /// instance so non-append rewrites (which bust prefix caches) can be
    /// diagnosed. See [`PrefixGuard`].
    prefix_guard: Mutex<PrefixGuard>,
}

/// 自动召回配置：记忆存储 + 预算。
#[derive(Debug, Clone)]
pub struct MemoryRecall {
    pub store: crate::memory::MemoryStore,
    pub config: crate::memory::RecallConfig,
}

impl RabOpenAiCompatProvider {
    pub fn new(compat: RabOpenAiCompat) -> Self {
        Self {
            compat,
            thinking_map: None,
            effort_override: None,
            memory_recall: None,
            prefix_guard: Mutex::new(PrefixGuard::default()),
        }
    }

    /// 附加每轮记忆召回配置（None 表示关闭）。
    pub fn with_memory_recall(mut self, memory_recall: Option<MemoryRecall>) -> Self {
        self.memory_recall = memory_recall;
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
        // 每轮尾部召回：只改请求体最后一条用户消息，不写入会话历史。
        if let Some(ref recall) = self.memory_recall
            && let Some(count) = inject_memory_recall(&mut config.messages, recall)
        {
            debug!("memory recall: injected {count} entries");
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
        let messages_arr = body["messages"].as_array().cloned().unwrap_or_default();
        let tools_val = body
            .get("tools")
            .cloned()
            .unwrap_or_else(|| serde_json::json!([]));
        {
            let mut guard = self.prefix_guard.lock().unwrap_or_else(|e| e.into_inner());
            let outcome = guard.observe(&messages_arr, &tools_val);
            debug!("cache prefix: {:?}", outcome);
            if outcome == PrefixOutcome::Rewrite {
                warn!(
                    "cache prefix rewritten in place (system/tools/history changed); \
                     expect a prefix-cache miss this turn"
                );
            }
        }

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

/// 把召回块合并到请求体最后一条用户消息的文本中。
///
/// 只修改本次请求的副本：会话历史、磁盘会话文件都保持原样，
/// 已经缓存的前缀不变（变化只发生在最后一条用户消息）。
fn inject_memory_recall(messages: &mut [Message], recall: &MemoryRecall) -> Option<usize> {
    let index = messages
        .iter()
        .rposition(|message| matches!(message, Message::User { .. }))?;
    let Message::User { content, .. } = &mut messages[index] else {
        return None;
    };
    let query = crate::agent::types::content_text(content);
    if query.trim().is_empty() {
        return None;
    }
    let (block, count) =
        crate::memory::recall_block(&recall.store.active(), &query, &recall.config)?;
    // 合并到第一条文本部分，保持单文本 content（DeepSeek 对字符串 content 最稳定）。
    if let Some(Content::Text { text }) = content
        .iter_mut()
        .find(|part| matches!(part, Content::Text { .. }))
    {
        *text = format!("{block}\n\n{text}");
    } else {
        content.insert(0, Content::Text { text: block });
    }
    Some(count)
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
                    let text = content
                        .iter()
                        .find_map(|c| match c {
                            Content::Text { text } => Some(text.clone()),
                            _ => None,
                        })
                        .unwrap_or_default();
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
            .upsert(
                MemoryScope::Project,
                "project.deploy_region",
                "部署到 eu-central-1",
                false,
            )
            .unwrap();
        (
            project,
            agent,
            MemoryRecall {
                store,
                config: RecallConfig::default(),
            },
        )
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
}
