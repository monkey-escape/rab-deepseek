//! Helper functions for common operations on yoagent types.
//!
//! All message types are used directly from `yoagent::types`.

pub use yoagent::types::{AgentMessage, Content, Message};

// ── Helper functions for working with yoagent types ─────────────────

/// Construct a user message with optional text and image attachments.
///
/// Images follow the text so instructions read first; an image-only message
/// is valid (used by the TUI when the user sends attachments without text).
pub fn user_message_with_images(
    text: &str,
    images: &[crate::util::image::ImageAttachment],
) -> Message {
    let mut content = Vec::with_capacity(images.len() + 1);
    if !text.is_empty() {
        content.push(Content::Text {
            text: text.to_string(),
        });
    }
    content.extend(
        images
            .iter()
            .map(crate::util::image::ImageAttachment::content),
    );
    if content.is_empty() {
        content.push(Content::Text {
            text: String::new(),
        });
    }
    Message::User {
        content,
        timestamp: yoagent::types::now_ms(),
    }
}

/// Extract all text content from a `Vec<Content>` as a single string.
pub(crate) fn content_text(content: &[Content]) -> String {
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

/// Count image blocks in message content.
pub fn content_image_count(content: &[Content]) -> usize {
    content
        .iter()
        .filter(|c| matches!(c, Content::Image { .. }))
        .count()
}

/// Count image blocks in an agent message (0 for extension/non-user messages).
pub fn message_image_count(message: &AgentMessage) -> usize {
    match message {
        AgentMessage::Llm(Message::User { content, .. }) => content_image_count(content),
        _ => 0,
    }
}

/// Extract all tool calls from a `Vec<Content>`.
pub fn content_tool_calls(content: &[Content]) -> Vec<(String, String, serde_json::Value)> {
    content
        .iter()
        .filter_map(|c| {
            if let Content::ToolCall {
                id,
                name,
                arguments,
                ..
            } = c
            {
                Some((id.clone(), name.clone(), arguments.clone()))
            } else {
                None
            }
        })
        .collect()
}

/// Get the text content of an AgentMessage (all text parts joined).
pub fn message_text(msg: &AgentMessage) -> String {
    match msg {
        AgentMessage::Llm(m) => match m {
            Message::User { content, .. }
            | Message::Assistant { content, .. }
            | Message::ToolResult { content, .. } => content_text(content),
        },
        AgentMessage::Extension(ext) => ext.data.to_string(),
    }
}

/// Compute a dedup key for a message, distinguishing messages that
/// `message_text()` alone would conflate (e.g. two assistant messages
/// with empty text but different tool calls).
pub fn message_dedup_key(msg: &AgentMessage) -> String {
    match msg {
        AgentMessage::Llm(m) => match m {
            Message::User { content, .. } => {
                format!("user:{}", content_text(content))
            }
            Message::Assistant {
                content,
                stop_reason,
                ..
            } => {
                // Include tool call IDs and stop_reason so two assistant
                // messages with empty text but different tool calls get
                // distinct keys.
                let tc_ids: Vec<&str> = content
                    .iter()
                    .filter_map(|c| {
                        if let Content::ToolCall { id, .. } = c {
                            Some(id.as_str())
                        } else {
                            None
                        }
                    })
                    .collect();
                format!(
                    "assistant:{}:{:?}:{:?}",
                    content_text(content),
                    tc_ids,
                    stop_reason
                )
            }
            Message::ToolResult {
                tool_call_id,
                content,
                is_error,
                ..
            } => {
                format!(
                    "tool:{}:{}:{}",
                    tool_call_id,
                    content_text(content),
                    is_error
                )
            }
        },
        AgentMessage::Extension(ext) => {
            format!("ext:{}:{}", ext.kind, ext.data)
        }
    }
}

/// Check if an AgentMessage is a tool result with an error.
pub fn message_is_error(msg: &AgentMessage) -> bool {
    matches!(
        msg,
        AgentMessage::Llm(Message::ToolResult { is_error: true, .. })
    )
}

/// Get the tool_call_id from a ToolResult message.
pub fn message_tool_call_id(msg: &AgentMessage) -> Option<&str> {
    match msg {
        AgentMessage::Llm(Message::ToolResult { tool_call_id, .. }) => Some(tool_call_id.as_str()),
        _ => None,
    }
}

/// Get the usage from an Assistant message.
pub fn message_usage(msg: &AgentMessage) -> Option<yoagent::types::Usage> {
    match msg {
        AgentMessage::Llm(Message::Assistant { usage, .. }) => Some(usage.clone()),
        _ => None,
    }
}

/// Check if an AgentMessage is a system-generated stop notification
/// (e.g. execution limit reached, max tokens exceeded).
/// The agent loop injects these as user messages starting with `[Agent stopped:`.
pub fn message_is_system_stop(msg: &AgentMessage) -> bool {
    if !message_is_user(msg) {
        return false;
    }
    let text = message_text(msg);
    text.trim_start().starts_with("[Agent stopped:")
}

/// Humanize yoagent's `RateLimited` display leak. The upstream
/// `#[error("Rate limited, retry after {retry_after_ms:?}ms")]` prints the
/// `Option` Debug form, e.g. `retry after Some(49089000)ms` or
/// `retry after Nonems`. Rewrite those into a readable duration; the
/// retry logic itself is unaffected (it uses the typed variant).
pub fn humanize_provider_error(text: &str) -> String {
    if let Some(idx) = text.find("retry after Some(") {
        let rest = &text[idx + "retry after Some(".len()..];
        if let Some(end) = rest.find(")ms")
            && let Ok(ms) = rest[..end].parse::<u64>()
        {
            let hours = ms as f64 / 3_600_000.0;
            return format!(
                "{}retry after {}ms（约{hours:.1}小时）{}",
                &text[..idx],
                ms,
                &rest[end + 3..]
            );
        }
    }
    if text.contains("retry after Nonems") {
        return text.replace("retry after Nonems", "retry after 未知时长");
    }
    text.to_string()
}

/// Extract the error_message from an Assistant message, if present.
pub fn message_error(msg: &AgentMessage) -> Option<&str> {
    match msg {
        AgentMessage::Llm(Message::Assistant {
            error_message: Some(e),
            ..
        }) => Some(e.as_str()),
        _ => None,
    }
}

/// Check if an AgentMessage is a User message.
pub fn message_is_user(msg: &AgentMessage) -> bool {
    matches!(msg, AgentMessage::Llm(Message::User { .. }))
}

/// Check if an AgentMessage is an Assistant message.
pub fn message_is_assistant(msg: &AgentMessage) -> bool {
    matches!(msg, AgentMessage::Llm(Message::Assistant { .. }))
}

/// Check if an AgentMessage is a ToolResult message.
pub fn message_is_tool_result(msg: &AgentMessage) -> bool {
    matches!(msg, AgentMessage::Llm(Message::ToolResult { .. }))
}

/// Create a simple User AgentMessage with text content.
pub fn user_message(text: impl Into<String>) -> AgentMessage {
    AgentMessage::Llm(Message::User {
        content: vec![Content::Text { text: text.into() }],
        timestamp: yoagent::types::now_ms(),
    })
}

/// Create a simple Assistant AgentMessage with text content.
pub fn assistant_message(text: impl Into<String>) -> AgentMessage {
    AgentMessage::Llm(
        Message::assistant(
            vec![Content::Text { text: text.into() }],
            yoagent::types::StopReason::Stop,
            String::new(),
            String::new(),
            yoagent::types::Usage::default(),
        )
        .with_timestamp(yoagent::types::now_ms()),
    )
}

/// Count how many tool calls are in an AgentMessage.
pub fn message_tool_call_count(msg: &AgentMessage) -> usize {
    match msg {
        AgentMessage::Llm(Message::Assistant { content, .. }) => content
            .iter()
            .filter(|c| matches!(c, Content::ToolCall { .. }))
            .count(),
        AgentMessage::Llm(_) => 0,
        _ => 0,
    }
}

// ── Extension message helpers (pi-compatible custom_message) ────────

/// Check if an AgentMessage is an Extension message.
pub fn message_is_extension(msg: &AgentMessage) -> bool {
    matches!(msg, AgentMessage::Extension(_))
}

/// Get the kind/customType from an Extension message.
pub fn message_extension_kind(msg: &AgentMessage) -> Option<&str> {
    match msg {
        AgentMessage::Extension(ext) => Some(ext.kind.as_str()),
        _ => None,
    }
}

/// Get the text content from an Extension message's data field.
pub fn message_extension_text(msg: &AgentMessage) -> Option<String> {
    match msg {
        AgentMessage::Extension(ext) => ext
            .data
            .get("text")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        _ => None,
    }
}

/// Create an Extension message (pi-compatible custom_message).
/// `kind` identifies the type ("info", "error", "system_stop", etc.).
pub fn extension_message(
    kind: impl Into<String>,
    text: impl Into<String>,
    display: bool,
) -> AgentMessage {
    AgentMessage::Extension(yoagent::types::ExtensionMessage::new(
        kind,
        serde_json::json!({
            "text": text.into(),
            "display": display,
        }),
    ))
}

// ── Thinking levels ─────────────────────────────────────────────────

/// Thinking level names rab understands, strongest first.
///
/// yoagent's `ThinkingLevel` enum only has Off/Minimal/Low/Medium/High; the
/// stronger DeepSeek `max` effort is carried separately as an explicit
/// `reasoning_effort` override (see [`effort_override_for`]).
pub const THINKING_LEVELS: &[&str] = &["max", "high", "medium", "low", "off"];

/// Parse a thinking level name into yoagent's enum.
///
/// Unknown names (including DeepSeek `max`) fall back to `High`: thinking is
/// still enabled and the exact effort arrives via [`effort_override_for`].
pub fn parse_thinking_level(level: Option<&str>) -> yoagent::types::ThinkingLevel {
    use yoagent::types::ThinkingLevel;
    match level {
        Some("off") => ThinkingLevel::Off,
        Some("minimal") => ThinkingLevel::Minimal,
        Some("low") => ThinkingLevel::Low,
        Some("medium") => ThinkingLevel::Medium,
        _ => ThinkingLevel::High,
    }
}

/// Explicit `reasoning_effort` for levels the yoagent enum cannot express.
///
/// Standard levels (`off`/`low`/`medium`/`high`) are already mapped by the
/// provider through the model's `thinkingLevelMap`; only non-standard names
/// (currently `max`) need an override. Returns the effort string declared by
/// the model map, or `None` when the model does not support that level.
pub fn effort_override_for(
    level: Option<&str>,
    thinking_map: Option<&std::collections::HashMap<String, serde_json::Value>>,
) -> Option<String> {
    let level = level?;
    const STANDARD: &[&str] = &["off", "minimal", "low", "medium", "high"];
    if STANDARD.contains(&level) {
        return None;
    }
    thinking_map?
        .get(level)
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Full ordering used when clamping a level after a model switch,
/// strongest first (includes `minimal`, which is not in the UI cycle).
const THINKING_LEVEL_ORDER: &[&str] = &["max", "high", "medium", "low", "minimal", "off"];

/// Pick the supported level closest to `current` in strength order.
///
/// Used when a model switch invalidates the current level: the nearest
/// supported neighbour is chosen (ties prefer the stronger level because the
/// order list is scanned strongest first). Returns `None` when no level is
/// supported at all; returns `current` itself when it is supported.
pub fn nearest_supported_level(supported: &[&'static str], current: &str) -> Option<&'static str> {
    let Some(ci) = THINKING_LEVEL_ORDER.iter().position(|l| *l == current) else {
        // Unknown level name: fall back to the weakest supported level.
        return supported.last().copied();
    };
    supported.iter().copied().min_by_key(|s| {
        THINKING_LEVEL_ORDER
            .iter()
            .position(|l| l == s)
            .map(|si| si.abs_diff(ci))
            .unwrap_or(usize::MAX)
    })
}

/// Thinking levels supported by a model, strongest first.
///
/// Mirrors pi's `getSupportedThinkingLevels`: a level mapped to `null` is
/// unsupported, and `max` additionally requires an explicit map entry.
/// Models without a map advertise every level.
pub fn supported_thinking_levels(
    thinking_map: Option<&std::collections::HashMap<String, serde_json::Value>>,
) -> Vec<&'static str> {
    let Some(map) = thinking_map else {
        return THINKING_LEVELS.to_vec();
    };
    THINKING_LEVELS
        .iter()
        .copied()
        .filter(|level| {
            let mapped = map.get(*level);
            if matches!(mapped, Some(v) if v.is_null()) {
                return false;
            }
            *level != "max" || mapped.is_some()
        })
        .collect()
}

/// Create a base ModelConfig for the direct DeepSeek provider.
/// Sets the standard context_window (1M) and max_tokens (393216)
/// for DeepSeek v4 models. Callers override if needed.
pub fn base_model_config(model: &str) -> yoagent::provider::model::ModelConfig {
    let mut mc = yoagent::provider::model::ModelConfig::openai_compat(
        "https://api.deepseek.com/v1",
        model,
        "deepseek",
        yoagent::provider::model::OpenAiCompat::deepseek(),
    );
    mc.context_window = 1_000_000;
    mc.max_tokens = 393_216;
    mc
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn humanize_rate_limit_some_ms() {
        let out = humanize_provider_error("Rate limited, retry after Some(49089000)ms");
        assert_eq!(out, "Rate limited, retry after 49089000ms（约13.6小时）");
    }

    #[test]
    fn humanize_rate_limit_none_and_passthrough() {
        assert_eq!(
            humanize_provider_error("Rate limited, retry after Nonems"),
            "Rate limited, retry after 未知时长"
        );
        assert_eq!(
            humanize_provider_error("API error: boom"),
            "API error: boom"
        );
    }

    /// DeepSeek's official level map: low/high/max supported, medium/minimal
    /// unsupported (null).
    fn deepseek_map() -> HashMap<String, serde_json::Value> {
        [
            ("max", serde_json::json!("max")),
            ("high", serde_json::json!("high")),
            ("low", serde_json::json!("low")),
            ("medium", serde_json::Value::Null),
            ("minimal", serde_json::Value::Null),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect()
    }

    #[test]
    fn parse_thinking_level_maps_known_names() {
        use yoagent::types::ThinkingLevel;
        assert_eq!(parse_thinking_level(Some("off")), ThinkingLevel::Off);
        assert_eq!(parse_thinking_level(Some("low")), ThinkingLevel::Low);
        assert_eq!(parse_thinking_level(Some("medium")), ThinkingLevel::Medium);
        assert_eq!(parse_thinking_level(Some("high")), ThinkingLevel::High);
        // "max" is not expressible; it runs at High with an effort override.
        assert_eq!(parse_thinking_level(Some("max")), ThinkingLevel::High);
        assert_eq!(parse_thinking_level(None), ThinkingLevel::High);
    }

    #[test]
    fn effort_override_only_for_non_standard_levels() {
        let map = deepseek_map();
        assert_eq!(
            effort_override_for(Some("max"), Some(&map)),
            Some("max".to_string())
        );
        // Standard levels are already covered by the map-based enum mapping.
        assert_eq!(effort_override_for(Some("high"), Some(&map)), None);
        assert_eq!(effort_override_for(Some("low"), Some(&map)), None);
        assert_eq!(effort_override_for(Some("off"), Some(&map)), None);
        assert_eq!(effort_override_for(None, Some(&map)), None);
        // No map entry for the level means the model cannot express it.
        assert_eq!(effort_override_for(Some("max"), None), None);
    }

    #[test]
    fn supported_levels_filter_null_and_require_max_entry() {
        let map = deepseek_map();
        assert_eq!(
            supported_thinking_levels(Some(&map)),
            vec!["max", "high", "low", "off"]
        );
        assert_eq!(supported_thinking_levels(None), THINKING_LEVELS.to_vec());
    }

    #[test]
    fn nearest_supported_level_clamps_to_closest() {
        // DeepSeek after clamping: max/high/low/off supported.
        let supported = ["max", "high", "low", "off"];
        // Already supported -> unchanged.
        assert_eq!(nearest_supported_level(&supported, "high"), Some("high"));
        // Unsupported middle level -> closer to high than to max/low.
        assert_eq!(nearest_supported_level(&supported, "medium"), Some("high"));
        // Unsupported strongest -> next supported weaker.
        assert_eq!(
            nearest_supported_level(&["high", "low", "off"], "max"),
            Some("high")
        );
        // Unknown name -> weakest supported.
        assert_eq!(nearest_supported_level(&supported, "bogus"), Some("off"));
        // Nothing supported -> None.
        assert_eq!(nearest_supported_level(&[], "high"), None);
    }

    #[test]
    fn user_message_with_images_orders_text_first() {
        let image = crate::util::image::ImageAttachment {
            path: std::path::PathBuf::from("shot.png"),
            data_base64: "abc".into(),
            mime_type: "image/png".into(),
            hints: Vec::new(),
        };
        let message = user_message_with_images("看看这个", std::slice::from_ref(&image));
        let Message::User { content, .. } = &message else {
            panic!("expected user message");
        };
        assert_eq!(content_image_count(content), 1);
        assert!(matches!(&content[0], Content::Text { text } if text == "看看这个"));
        assert!(
            matches!(&content[1], Content::Image { mime_type, .. } if mime_type == "image/png")
        );

        let agent = AgentMessage::Llm(message);
        assert_eq!(message_image_count(&agent), 1);
    }

    #[test]
    fn user_message_with_images_allows_image_only() {
        let image = crate::util::image::ImageAttachment {
            path: std::path::PathBuf::from("shot.jpg"),
            data_base64: "abc".into(),
            mime_type: "image/jpeg".into(),
            hints: Vec::new(),
        };
        let message = user_message_with_images("", std::slice::from_ref(&image));
        let Message::User { content, .. } = &message else {
            panic!("expected user message");
        };
        assert_eq!(content.len(), 1);
        assert!(matches!(&content[0], Content::Image { .. }));
    }

    #[test]
    fn supported_levels_hide_max_without_entry() {
        let map: HashMap<String, serde_json::Value> = [
            ("high", serde_json::json!("high")),
            ("medium", serde_json::json!("medium")),
            ("low", serde_json::json!("low")),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
        assert_eq!(
            supported_thinking_levels(Some(&map)),
            vec!["high", "medium", "low", "off"]
        );
    }
}
