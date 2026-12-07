//! Recovery policy for turns that end without a usable final answer.
//!
//! Two DeepSeek-specific failure modes are handled here:
//! - the model returns only `reasoning_content` (empty visible answer);
//! - the model stops because of the output-token limit (`StopReason::Length`).
//!
//! Recovery messages are synthetic, in-memory user messages. They are marked
//! with [`RECOVERY_PREFIX`] so the session/UI layers can skip persisting and
//! displaying them. They are append-only for the provider request; history is
//! never rewritten and compaction remains the only reset point.

use crate::agent::types::{message_is_user, message_text, user_message};
use yoagent::types::{AgentMessage, Content, Message, StopReason};

/// Marker placed at the start of every synthetic recovery prompt.
pub const RECOVERY_PREFIX: &str = "[rab-recovery]";

/// Maximum retries after an empty final answer (in addition to the first try).
pub const MAX_EMPTY_RECOVERY: u8 = 2;

/// Maximum continuations after a length-truncated answer.
pub const MAX_LENGTH_RECOVERY: u8 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryKind {
    EmptyFinal,
    Length,
}

impl RecoveryKind {
    fn max_attempts(self) -> u8 {
        match self {
            Self::EmptyFinal => MAX_EMPTY_RECOVERY,
            Self::Length => MAX_LENGTH_RECOVERY,
        }
    }

    /// Synthetic user prompt appended before re-entering the loop.
    pub fn prompt(self) -> &'static str {
        match self {
            Self::EmptyFinal => {
                "[rab-recovery] 上一次回复没有产生用户可见的最终答复。请基于当前上下文给出简洁、可见的最终回答；不要只输出思考过程。"
            }
            Self::Length => {
                "[rab-recovery] 上一条回复因长度限制被截断。请从中断处继续完成剩余内容；不要重复已经给出的部分。"
            }
        }
    }

    /// Short status shown while the recovery turn is running.
    pub fn status(self) -> &'static str {
        match self {
            Self::EmptyFinal => "模型未给出可见答复，正在请求最终回答…",
            Self::Length => "模型输出被截断，正在续写…",
        }
    }

    /// Error shown once the recovery budget is exhausted.
    pub fn exhausted(self) -> &'static str {
        match self {
            Self::EmptyFinal => "模型连续未返回可见答复，已停止。",
            Self::Length => "模型输出连续被截断，已停止。",
        }
    }
}

/// Per-user-turn recovery budget.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct RecoveryState {
    empty_attempts: u8,
    length_attempts: u8,
}

impl RecoveryState {
    pub fn attempts(self, kind: RecoveryKind) -> u8 {
        match kind {
            RecoveryKind::EmptyFinal => self.empty_attempts,
            RecoveryKind::Length => self.length_attempts,
        }
    }

    pub fn can_retry(self, kind: RecoveryKind) -> bool {
        self.attempts(kind) < kind.max_attempts()
    }

    pub fn record(&mut self, kind: RecoveryKind) {
        let slot = match kind {
            RecoveryKind::EmptyFinal => &mut self.empty_attempts,
            RecoveryKind::Length => &mut self.length_attempts,
        };
        *slot = slot.saturating_add(1);
    }
}

/// Inspect the last assistant message and classify a recoverable finish.
///
/// Provider errors, aborts and tool-use turns are not recoverable here.
pub fn detect_final_issue(messages: &[AgentMessage]) -> Option<RecoveryKind> {
    let (content, stop_reason, error_message) =
        messages.iter().rev().find_map(|message| match message {
            AgentMessage::Llm(Message::Assistant {
                content,
                stop_reason,
                error_message,
                ..
            }) => Some((content, stop_reason, error_message)),
            _ => None,
        })?;

    if error_message.is_some()
        || matches!(
            stop_reason,
            StopReason::Error | StopReason::Aborted | StopReason::ToolUse
        )
    {
        return None;
    }

    let has_tool_call = content
        .iter()
        .any(|content| matches!(content, Content::ToolCall { .. }));
    if has_tool_call {
        return None;
    }

    let has_visible_text = content.iter().any(|content| match content {
        Content::Text { text } => !text.trim().is_empty(),
        _ => false,
    });

    if !has_visible_text {
        return Some(RecoveryKind::EmptyFinal);
    }
    if *stop_reason == StopReason::Length {
        return Some(RecoveryKind::Length);
    }
    None
}

/// Build the synthetic user message for a recovery attempt.
pub fn recovery_message(kind: RecoveryKind) -> AgentMessage {
    user_message(kind.prompt())
}

/// Whether this message is a synthetic recovery prompt rather than user input.
pub fn is_recovery_message(message: &AgentMessage) -> bool {
    message_is_user(message) && message_text(message).starts_with(RECOVERY_PREFIX)
}

/// Stop-gate policy shared by TUI and print mode.
///
/// A recovery turn owns the next action; running extension stop hooks at the
/// same time would let a verification hook continue from an unusable answer.
pub fn stop_gate_allowed(recovery_requested: bool, suppressed: bool, had_error: bool) -> bool {
    !recovery_requested && !suppressed && !had_error
}

#[cfg(test)]
mod tests {
    use super::*;
    use yoagent::types::{StopReason, Usage};

    fn assistant(content: Vec<Content>, stop_reason: StopReason) -> AgentMessage {
        AgentMessage::Llm(Message::assistant(
            content,
            stop_reason,
            "test-model",
            "test-provider",
            Usage::default(),
        ))
    }

    fn text(value: &str) -> Content {
        Content::Text {
            text: value.to_string(),
        }
    }

    #[test]
    fn empty_final_is_recoverable() {
        let messages = vec![
            user_message("hello"),
            assistant(Vec::new(), StopReason::Stop),
        ];
        assert_eq!(
            detect_final_issue(&messages),
            Some(RecoveryKind::EmptyFinal)
        );
    }

    #[test]
    fn reasoning_only_is_empty_final() {
        let messages = vec![assistant(
            vec![Content::thinking("I should answer")],
            StopReason::Stop,
        )];
        assert_eq!(
            detect_final_issue(&messages),
            Some(RecoveryKind::EmptyFinal)
        );
    }

    #[test]
    fn length_with_visible_text_is_recoverable() {
        let messages = vec![assistant(vec![text("partial")], StopReason::Length)];
        assert_eq!(detect_final_issue(&messages), Some(RecoveryKind::Length));
    }

    #[test]
    fn normal_stop_is_not_recoverable() {
        let messages = vec![assistant(vec![text("done")], StopReason::Stop)];
        assert_eq!(detect_final_issue(&messages), None);
    }

    #[test]
    fn tool_use_and_errors_are_not_recoverable() {
        let tool_call = Content::tool_call(
            "call-1".to_string(),
            "read".to_string(),
            serde_json::json!({"path": "x"}),
        );
        let messages = vec![assistant(vec![tool_call], StopReason::ToolUse)];
        assert_eq!(detect_final_issue(&messages), None);

        let mut error = assistant(vec![text("partial")], StopReason::Error);
        if let AgentMessage::Llm(Message::Assistant { error_message, .. }) = &mut error {
            *error_message = Some("boom".to_string());
        }
        assert_eq!(detect_final_issue(&[error]), None);
    }

    #[test]
    fn recovery_state_has_separate_budgets() {
        let mut state = RecoveryState::default();
        assert!(state.can_retry(RecoveryKind::EmptyFinal));
        state.record(RecoveryKind::EmptyFinal);
        state.record(RecoveryKind::EmptyFinal);
        assert!(!state.can_retry(RecoveryKind::EmptyFinal));
        assert!(state.can_retry(RecoveryKind::Length));
        state.record(RecoveryKind::Length);
        assert!(state.can_retry(RecoveryKind::Length));
        state.record(RecoveryKind::Length);
        assert!(!state.can_retry(RecoveryKind::Length));
    }

    #[test]
    fn recovery_message_is_marked_and_hidden_from_history() {
        let message = recovery_message(RecoveryKind::EmptyFinal);
        assert!(is_recovery_message(&message));
        assert!(!is_recovery_message(&user_message("normal")));
    }

    #[test]
    fn recovery_suppresses_stop_gate() {
        assert!(stop_gate_allowed(false, false, false));
        assert!(!stop_gate_allowed(true, false, false));
        assert!(!stop_gate_allowed(false, true, false));
        assert!(!stop_gate_allowed(false, false, true));
    }
}
