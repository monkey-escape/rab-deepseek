use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::agent::compaction as compaction_mod;
pub use crate::agent::compaction::CompactionResult;
pub use crate::agent::compaction::CompactionSettings;
use crate::agent::session::MessageCost;
use crate::agent::session::Session;
use crate::agent::types::{message_error, message_text, user_message};
use crate::provider::ProviderRegistry;
use yoagent::types::{AgentMessage, Content, Message};

/// Accumulate summary-request usage across the one or two LLM calls of a
/// compaction (split turns issue a history and a prefix summary).
fn accumulate_usage(acc: &mut yoagent::types::Usage, usage: &yoagent::types::Usage) {
    acc.input += usage.input;
    acc.output += usage.output;
    acc.cache_read += usage.cache_read;
    acc.cache_write += usage.cache_write;
    acc.total_tokens += usage.total_tokens;
}

fn accumulate_cost(acc: &mut MessageCost, cost: &MessageCost) {
    acc.input += cost.input;
    acc.output += cost.output;
    acc.cache_read += cost.cache_read;
    acc.cache_write += cost.cache_write;
    acc.total += cost.total;
}

// ── Compaction types ───────────────────────────────────────────────

/// Reason for compaction.
#[derive(Debug, Clone, PartialEq)]
pub enum CompactionReason {
    Manual,
    Threshold,
    Overflow,
}

impl std::fmt::Display for CompactionReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}", self)
    }
}

/// Events emitted during the compaction lifecycle.
/// Matches pi's `compaction_start` / `compaction_end` event semantics.
#[derive(Debug, Clone)]
pub enum CompactionEvent {
    /// Compaction is actually going to run (emitted after all skip checks).
    Start { reason: CompactionReason },
    /// Compaction completed (successfully or aborted).
    /// `result` is `None` when the run failed before producing a summary.
    End {
        reason: CompactionReason,
        result: Option<CompactionResult>,
        aborted: bool,
        will_retry: bool,
        error_message: Option<String>,
    },
}

/// Callback for compaction lifecycle events.
pub type CompactionEventCallback = Box<dyn Fn(&CompactionEvent) + Send + Sync>;

/// Bridges the agent loop events and session persistence.
///
/// Handles:
/// - Event-driven message persistence (persist tool results as they arrive)
/// - Automatic model/thinking/tool change detection and persistence
pub struct AgentSession {
    /// The underlying yoagent-based session.
    inner: Session,
    /// Session directory for persistence (if available).
    session_dir: Option<PathBuf>,
    /// Last known model for change detection.
    last_model: Option<(String, String)>,
    /// Last known thinking level for change detection.
    last_thinking_level: String,
    /// Last known active tool names for change detection.
    last_active_tools: Option<Vec<String>>,
    /// Compaction settings (enabled, reserve_tokens, keep_recent_tokens).
    compaction_settings: CompactionSettings,
    /// Main agent loop budget (print mode reads this; TUI reads settings directly).
    loop_limits: crate::agent::loop_policy::LoopLimits,
    /// Model context window in tokens (for shouldCompact check).
    context_window: u64,
    /// Model name to use for compaction LLM calls.
    model_name: String,
    /// API key for compaction LLM calls.
    compaction_api_key: Option<String>,
    /// Model configuration for compaction LLM calls (base URL, compat flags, etc.).
    model_config: Option<yoagent::provider::model::ModelConfig>,
    /// Rab compat flags for compaction LLM calls.
    rab_compat: Option<crate::provider::compat::RabOpenAiCompat>,
    /// Model thinkingLevelMap for compaction LLM calls.
    thinking_map: Option<std::collections::HashMap<String, serde_json::Value>>,
    /// Estimated tokens for system prompt + tool definitions, counted
    /// toward the auto-compaction threshold alongside history messages.
    prompt_overhead_tokens: u64,
    /// 每条 user 消息可能注入的记忆召回块 token 上界；计入压缩阈值，
    /// 避免召回把请求推过上下文窗口。
    recall_overhead_per_user_tokens: u64,
    /// 每请求隐藏 loop context 的 token 上界；仅在有钩子注册时非 0。
    /// 显式字段而非查询全局注册表，保证并行测试下的阈值确定性。
    loop_context_overhead_tokens: u64,
    /// Lifecycle event listeners.
    event_listeners: Vec<CompactionEventCallback>,
    /// Whether overflow recovery has already been attempted (prevents loops).
    overflow_recovery_attempted: bool,
    /// Usage of the most recent successful summary request, waiting to be
    /// folded into a print-mode `--json` report.
    last_summary_usage: Option<yoagent::types::Usage>,
    /// Provider registry for resolving model cost configs per message (pi-style).
    registry: Option<Arc<ProviderRegistry>>,
}

impl AgentSession {
    /// Create a new AgentSession wrapping a Session.
    pub fn new(inner: Session, session_dir: Option<PathBuf>) -> Self {
        // Snapshot current metadata from the session context for change detection.
        let ctx = inner.build_context();

        // If the session has no thinking level change entries, set last_thinking_level
        // to empty so the first on_thinking_level_change always detects a change.
        let has_thinking_entries = !inner.find_entries("thinking_level_change").is_empty();
        let last_thinking_level = if has_thinking_entries {
            ctx.thinking_level
        } else {
            String::new()
        };

        Self {
            inner,
            session_dir,
            last_model: ctx.model,
            last_thinking_level,
            last_active_tools: ctx.active_tool_names,
            compaction_settings: CompactionSettings::default(),
            loop_limits: crate::agent::loop_policy::LoopLimits::default(),
            context_window: 200_000,
            model_name: String::new(),
            compaction_api_key: None,
            model_config: None,
            rab_compat: None,
            thinking_map: None,
            prompt_overhead_tokens: 0,
            recall_overhead_per_user_tokens: 0,
            loop_context_overhead_tokens: 0,
            event_listeners: Vec::new(),
            overflow_recovery_attempted: false,
            last_summary_usage: None,
            registry: None,
        }
    }

    // ── Static factory methods ─────────────────────────────────

    /// Create a new persisted session.
    /// Defaults to get_default_session_dir(cwd) when session_dir is None,
    /// matching the behaviour of continue_recent.
    pub fn create(cwd: &Path, session_dir: Option<&Path>) -> Self {
        let sd = session_dir.map(|p| p.to_path_buf());
        let default_sd = crate::agent::session::get_default_session_dir(cwd);
        let (dir, effective_sd) = match sd.as_ref() {
            Some(dir) => (dir.as_path(), sd.clone()),
            None => (default_sd.as_path(), Some(default_sd.clone())),
        };
        let inner = Session::create(cwd, dir).unwrap_or_else(|e| {
            eprintln!("Warning: failed to create session file: {}", e);
            Session::new(cwd)
        });
        Self::new(inner, effective_sd)
    }

    /// Open a specific session file.
    pub fn open(path: &Path, session_dir: Option<&Path>, cwd_override: Option<&Path>) -> Self {
        let sd = session_dir.map(|p| p.to_path_buf());
        let inner = Session::open(path, cwd_override);
        Self::new(inner, sd)
    }

    /// Create an in-memory session (no persistence).
    pub fn in_memory(cwd: &Path) -> Self {
        Self::new(Session::in_memory(cwd), None)
    }

    /// Continue most recent session or create new.
    pub fn continue_recent(cwd: &Path, session_dir: Option<&Path>) -> Self {
        let sd = session_dir.map(|p| p.to_path_buf());
        let default_sd = crate::agent::session::get_default_session_dir(cwd);
        let (dir, effective_sd) = match sd.as_ref() {
            Some(dir) => (dir.as_path(), sd.clone()),
            None => (default_sd.as_path(), Some(default_sd.clone())),
        };
        let inner = Session::continue_recent(cwd, dir).unwrap_or_else(|e| {
            eprintln!("Warning: failed to continue recent session: {}", e);
            Session::new(cwd)
        });
        Self::new(inner, effective_sd)
    }

    /// Fork a session from another project directory.
    pub fn fork_from(
        source_path: &Path,
        target_cwd: &Path,
        session_dir: Option<&Path>,
    ) -> std::io::Result<Self> {
        let sd = session_dir.map(|p| p.to_path_buf());
        let dir = sd.as_deref().ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "session_dir is required for fork_from",
            )
        })?;
        let inner = Session::fork_from(source_path, target_cwd, dir)?;
        Ok(Self::new(inner, sd))
    }

    /// Configure compaction with API key, model, context window, and model config.
    pub fn set_compaction_config(
        &mut self,
        api_key: String,
        model_name: &str,
        context_window: u64,
        model_config: Option<yoagent::provider::model::ModelConfig>,
        rab_compat: Option<crate::provider::compat::RabOpenAiCompat>,
        thinking_map: Option<std::collections::HashMap<String, serde_json::Value>>,
    ) {
        self.compaction_api_key = Some(api_key);
        self.model_name = model_name.to_string();
        // Prefer model_config.context_window when available (more accurate)
        self.context_window = model_config
            .as_ref()
            .map_or(context_window, |mc| mc.context_window as u64);
        self.model_config = model_config;
        self.rab_compat = rab_compat;
        self.thinking_map = thinking_map;
    }

    /// Set the main agent loop budget used by print mode.
    pub fn set_loop_limits(&mut self, limits: crate::agent::loop_policy::LoopLimits) {
        self.loop_limits = limits;
    }

    pub fn loop_limits(&self) -> crate::agent::loop_policy::LoopLimits {
        self.loop_limits
    }

    /// Apply compaction settings from the user's settings config.
    pub fn apply_compaction_config(&mut self, config: &crate::settings::CompactionConfig) {
        if let Some(enabled) = config.enabled {
            self.compaction_settings.enabled = enabled;
        }
        if let Some(reserve) = config.reserve_tokens {
            self.compaction_settings.reserve_tokens = reserve;
        }
        if let Some(keep) = config.keep_recent_tokens {
            self.compaction_settings.keep_recent_tokens = keep;
        }
        if let Some(ref mode) = config.mode
            && let Some(parsed) = compaction_mod::CompactionMode::parse(mode)
        {
            self.compaction_settings.mode = parsed;
        }
        if let Some(ratio) = config.min_reduction_ratio {
            self.compaction_settings.min_reduction_ratio = ratio.clamp(0.0, 1.0);
        }
        if let Some(enabled) = config.overflow_recovery {
            self.compaction_settings.overflow_recovery = enabled;
        }
        if let Some(limit) = config.overflow_retry_limit {
            self.compaction_settings.overflow_retry_limit = limit;
        }
    }

    /// Enable or disable auto-compaction.
    pub fn set_auto_compact(&mut self, enabled: bool) {
        self.compaction_settings.enabled = enabled;
    }

    /// Set the provider registry for per-message cost computation (pi-style).
    pub fn set_registry(&mut self, registry: Arc<ProviderRegistry>) {
        self.registry = Some(registry);
    }

    /// Set the estimated token overhead of the system prompt plus tool
    /// definitions. Counted toward the auto-compaction threshold so the
    /// trigger reflects the full request size, not just history.
    /// 设置每条 user 消息的召回开销上界（token），用于压缩阈值估算。
    /// 关闭召回时传 0。
    pub fn set_recall_overhead_per_user_tokens(&mut self, tokens: u64) {
        self.recall_overhead_per_user_tokens = tokens;
    }

    /// 设置每请求隐藏 loop context 的 token 上界（无钩子时传 0）。
    pub fn set_loop_context_overhead_tokens(&mut self, tokens: u64) {
        self.loop_context_overhead_tokens = tokens;
    }

    pub fn set_prompt_overhead_tokens(&mut self, tokens: u64) {
        self.prompt_overhead_tokens = tokens;
    }

    /// Estimate token overhead for a system prompt plus tool texts using
    /// yoagent's message estimator (the same heuristic used for history).
    pub fn estimate_prompt_overhead(system_prompt: &str, tool_texts: &[String]) -> u64 {
        let mut text = String::with_capacity(system_prompt.len());
        text.push_str(system_prompt);
        for t in tool_texts {
            text.push('\n');
            text.push_str(t);
        }
        yoagent::context::message_tokens(&AgentMessage::Llm(Message::User {
            content: vec![Content::Text { text }],
            timestamp: 0,
        })) as u64
    }

    /// Get the current compaction settings (mutable, for modification).
    pub fn compaction_settings_mut(&mut self) -> &mut CompactionSettings {
        &mut self.compaction_settings
    }

    /// Get the current compaction settings.
    pub fn compaction_settings(&self) -> &CompactionSettings {
        &self.compaction_settings
    }

    /// Register a compaction lifecycle event listener.
    ///
    /// 目前没有内置消费者：这是给扩展/UI 预留的接入点。回调是同步 `Fn`，
    /// 且在压缩任务内触发，不要在其中做阻塞或 UI 操作；需要更新界面时
    /// 只往 `mpsc` 发消息。`Start` 与 `End` 保证成对出现。
    pub fn on_compaction_event(&mut self, callback: CompactionEventCallback) {
        self.event_listeners.push(callback);
    }

    /// Emit a compaction event to all registered listeners.
    fn emit_compaction_event(&self, event: &CompactionEvent) {
        for listener in &self.event_listeners {
            listener(event);
        }
    }

    /// 压缩中途失败时补发 End（Start 已发过），保持事件配对。
    fn emit_compaction_abort(&self, reason: &CompactionReason, will_retry: bool, error: &str) {
        self.emit_compaction_event(&CompactionEvent::End {
            reason: reason.clone(),
            result: None,
            aborted: true,
            will_retry,
            error_message: Some(error.to_string()),
        });
    }

    /// Reset overflow recovery state (called when starting a new turn).
    /// Pi-compatible: reset overflow recovery when a user message arrives
    /// (matches pi's _overflowRecoveryAttempted reset in message_start for user role).
    pub fn reset_overflow_recovery(&mut self) {
        self.overflow_recovery_attempted = false;
    }

    /// Take the usage of the most recent successful summary request.
    /// Print mode folds it into the `--json` usage report (the summary request
    /// has no assistant message of its own).
    pub fn take_last_summary_usage(&mut self) -> Option<yoagent::types::Usage> {
        self.last_summary_usage.take()
    }

    /// Check if a provider error indicates context overflow.
    /// Matches pi's context overflow detection patterns.
    ///
    /// provider 的错误文本存放在 assistant 消息的 `error_message` 字段里，
    /// 不一定出现在 `content` 中，两者必须一起检查。
    pub fn is_context_overflow_error(msg: &AgentMessage) -> bool {
        let mut text = message_text(msg);
        if let Some(err) = message_error(msg) {
            text.push('\n');
            text.push_str(err);
        }
        let lower = text.to_lowercase();
        lower.contains("413")
            || lower.contains("request_too_large")
            || lower.contains("prompt too long")
            || lower.contains("context_length_exceeded")
            || lower.contains("context overflow")
            || lower.contains("max context length")
            || lower.contains("exceeded max tokens")
            || lower.contains("maximum context length")
    }

    // ── Accessors ─────────────────────────────────────────────────

    /// Borrow the underlying Session.
    pub fn session(&self) -> &Session {
        &self.inner
    }

    /// Mutably borrow the underlying Session.
    pub fn session_mut(&mut self) -> &mut Session {
        &mut self.inner
    }

    /// Consume and return the inner Session.
    pub fn into_session(self) -> Session {
        self.inner
    }

    /// 当前请求上下文中的图片数量（压缩后按摘要边界计算）。
    pub fn context_image_count(&self) -> usize {
        self.inner
            .build_context()
            .messages
            .iter()
            .map(|msg| match msg {
                AgentMessage::Llm(
                    Message::User { content, .. } | Message::ToolResult { content, .. },
                ) => crate::util::image::count_images(content),
                _ => 0,
            })
            .sum()
    }

    /// Flush is handled automatically by `Session` on every `append_message`.
    /// Call this to force an early flush (e.g. before saving state externally).
    pub fn ensure_flushed(&mut self) {
        self.inner.ensure_flushed(self.session_dir.as_deref());
    }

    // ── App-level accessors ────────────────────────────────────

    pub fn cwd(&self) -> &Path {
        Path::new(self.inner.cwd())
    }

    pub fn session_dir(&self) -> &Path {
        self.session_dir.as_deref().unwrap_or_else(|| Path::new(""))
    }

    pub fn is_persisted(&self) -> bool {
        self.inner.is_persisted()
    }

    pub fn session_id(&self) -> String {
        self.inner.session_id().to_string()
    }

    pub fn session_file(&self) -> Option<PathBuf> {
        self.inner.session_file().map(|p| p.to_path_buf())
    }

    pub fn session_name(&self) -> Option<String> {
        self.inner.session_name().map(|s| s.to_string())
    }

    // ── Model / thinking / tool change tracking ─────────────────

    /// Persist a model change if it differs from the last known model.
    /// Pi-compatible: writes immediately to the session.
    pub fn on_model_change(&mut self, provider: &str, model_id: &str) -> bool {
        let new = (provider.to_string(), model_id.to_string());
        if self.last_model.as_ref() != Some(&new) {
            self.inner.append_model_change(provider, model_id);
            self.last_model = Some(new);
            true
        } else {
            false
        }
    }

    /// Persist a thinking level change if it differs from the last known level.
    /// Pi-compatible: writes immediately to the session.
    pub fn on_thinking_level_change(&mut self, level: &str) -> bool {
        if self.last_thinking_level != level {
            self.inner.append_thinking_level_change(level);
            self.last_thinking_level = level.to_string();
            true
        } else {
            false
        }
    }

    /// Persist an active tools change if it differs from the last known set.
    /// Pi-compatible: writes immediately to the session.
    pub fn on_active_tools_change(&mut self, tools: &[String]) -> bool {
        let tools_vec = tools.to_vec();
        if self.last_active_tools.as_ref() != Some(&tools_vec) {
            self.inner.append_active_tools_change(&tools_vec);
            self.last_active_tools = Some(tools_vec);
            true
        } else {
            false
        }
    }

    // ── User message submission ───────────────────────────────────

    /// Reset the session (creates a new empty session) and clear
    /// all tracked state so the new session starts fresh.
    pub fn new_session(&mut self) {
        self.inner = Session::new(Path::new(self.inner.cwd()));
        self.last_model = None;
        self.last_thinking_level = String::new();
        self.last_active_tools = None;
    }

    /// Append a user message to the session (pi-compatible: persists immediately).
    /// Returns the entry id.
    pub fn send_user_message(&mut self, content: &str) -> String {
        let msg = user_message(content);
        let id = self.inner.append_message(msg);
        self.ensure_flushed();
        id
    }

    /// Append a user message (pre-constructed) to the session.
    /// Returns the entry id.
    pub fn send_user_message_obj(&mut self, msg: &AgentMessage) -> String {
        let id = self.inner.append_message(msg.clone());
        self.ensure_flushed();
        id
    }

    // ── Event-driven persistence ──────────────────────────────────

    /// Process an agent event for automatic persistence (pi-compatible).
    ///
    /// Pi persists every message (user, assistant, tool result, custom) immediately
    /// on `message_end`, not deferred to `agent_end`. Extension messages use
    /// `custom_message` entries (excluded from LLM context); all others use regular
    /// `message` entries.
    ///
    /// Cost is computed per-message at creation time using the model's cost config
    /// from the provider registry (pi-style: `calculateCost` in models.ts).
    ///
    /// Call this from your agent event handler.
    pub fn on_agent_event(&mut self, event: &yoagent::types::AgentEvent) {
        if let yoagent::types::AgentEvent::MessageEnd { message } = event {
            // 合成恢复消息只存在于当前请求上下文，不进入会话/历史。
            if crate::agent::recovery::is_recovery_message(message) {
                return;
            }
            if crate::agent::types::message_is_user(message) {
                self.reset_overflow_recovery();
            }
            // Pi-compatible: reset overflow recovery on successful assistant response
            if let AgentMessage::Llm(Message::Assistant { stop_reason, .. }) = message
                && *stop_reason != yoagent::types::StopReason::Error
                && *stop_reason != yoagent::types::StopReason::Aborted
            {
                self.overflow_recovery_attempted = false;
            }
            if crate::agent::types::message_is_extension(message) {
                self.persist_extension_message(message);
            } else {
                let cost = self.compute_message_cost(message);
                self.inner.append_message_with_cost(message.clone(), cost);
            }
            self.ensure_flushed();
        }
    }

    /// Compute the USD cost of a message using the provider registry.
    fn compute_message_cost(&self, message: &AgentMessage) -> MessageCost {
        let (provider, model_id, usage) = match message {
            AgentMessage::Llm(Message::Assistant {
                provider,
                model,
                usage,
                ..
            }) => (provider.as_str(), model.as_str(), usage),
            _ => return MessageCost::ZERO,
        };

        let Some(ref registry) = self.registry else {
            return MessageCost::ZERO;
        };

        let Ok(resolved) = registry.resolve(model_id, Some(provider)) else {
            return MessageCost::ZERO;
        };

        let cost_config = &resolved.model_config.cost;
        let (input, output, cache_read, cache_write, _total) =
            crate::provider::calculate_cost(cost_config, usage);
        MessageCost::new(input, output, cache_read, cache_write)
    }

    // ── Compaction ────────────────────────────────────────────────

    /// Check if compaction should run and execute it if needed.
    /// Should be called after the agent finishes a turn (after on_agent_end).
    /// Returns `true` if compaction was performed.
    pub async fn check_auto_compact(&mut self) -> Result<bool, String> {
        Ok(self
            ._run_compaction(CompactionReason::Threshold, None, false)
            .await?
            .is_some())
    }

    /// Run compaction after a context overflow error.
    /// If `will_retry` is true, the agent turn will be retried after compaction.
    /// Returns `Ok(true)` if compaction was performed, `Ok(false)` if recovery already attempted.
    pub async fn check_overflow_compact(&mut self, will_retry: bool) -> Result<bool, String> {
        if self.overflow_recovery_attempted {
            return Ok(false);
        }
        self.overflow_recovery_attempted = true;
        Ok(self
            ._run_compaction(CompactionReason::Overflow, None, will_retry)
            .await?
            .is_some())
    }

    /// Run compaction manually (ignores auto-compact setting).
    /// Returns the compaction summary text, or an error message.
    pub async fn run_manual_compact(
        &mut self,
        custom_instructions: Option<&str>,
    ) -> Result<String, String> {
        let result = self
            ._run_compaction(CompactionReason::Manual, custom_instructions, false)
            .await?;
        Ok(result.map(|r| r.summary).unwrap_or_default())
    }

    /// Call the LLM provider to generate a summary.
    /// Returns (summary_text, usage, cost). Cost is priced with the resolved
    /// summary model (which may be the flash fallback), so callers can record
    /// it in the session instead of dropping it.
    async fn call_provider_for_summary(
        &self,
        system_prompt: &str,
        prompt: &str,
    ) -> Result<(String, yoagent::types::Usage, MessageCost), String> {
        use yoagent::provider::model::ApiProtocol;
        use yoagent::types::*;

        let mut api_key = self
            .compaction_api_key
            .as_ref()
            .ok_or("No API key")?
            .clone();
        let model_name = &self.model_name;

        let mut mc = self.model_config.clone().unwrap_or_else(|| {
            let mut mc = crate::agent::base_model_config(model_name);
            mc.context_window = 200_000;
            mc
        });

        let mut rab_compat = self.rab_compat.clone().unwrap_or_default();
        let mut thinking_map = self.thinking_map.clone();

        // Summaries don't need the pro tier: when the session model is a
        // pro model, prefer the flash model of the same provider for
        // compaction calls (falls back silently to the session model).
        let model_lower = model_name.to_lowercase();
        if model_lower.contains("pro")
            && !model_lower.contains("flash")
            && let Some(ref registry) = self.registry
            && let Ok(resolved) = registry.resolve("deepseek-flash", Some(&mc.provider))
        {
            if !resolved.api_key.is_empty() {
                api_key = resolved.api_key;
            }
            rab_compat = resolved.rab_compat;
            thinking_map = resolved.thinking_map;
            mc = resolved.model_config;
        }

        let agent = match mc.api {
            ApiProtocol::OpenAiCompletions => yoagent::agent::Agent::from_provider(
                crate::provider::openai_compat::RabOpenAiCompatProvider::new(rab_compat)
                    .with_thinking_map(thinking_map),
                mc.clone(),
            ),
            _ => yoagent::agent::Agent::from_config(mc.clone()),
        };

        let mut agent = agent
            .with_api_key(api_key)
            .with_system_prompt(system_prompt)
            // Summaries deliberately run without thinking: cheaper,
            // deterministic, and the 4096-token budget is for the summary.
            .with_thinking(yoagent::types::ThinkingLevel::Off)
            .with_execution_limits(yoagent::context::ExecutionLimits {
                max_total_tokens: 4096,
                max_turns: 1,
                max_duration: std::time::Duration::from_secs(60),
            });

        // Drive the agent loop for real: seeding messages without prompting
        // (the previous implementation) never produced a summary.
        let mut rx = agent.prompt(prompt).await;
        let mut summary_text = String::new();
        let mut summary_usage = yoagent::types::Usage::default();
        while let Some(event) = rx.recv().await {
            if let yoagent::types::AgentEvent::MessageEnd { message } = &event
                && let AgentMessage::Llm(Message::Assistant { content, usage, .. }) = message
            {
                let text: String = content
                    .iter()
                    .filter_map(|c| {
                        if let Content::Text { text } = c {
                            Some(text.as_str())
                        } else {
                            None
                        }
                    })
                    .collect();
                if !text.is_empty() {
                    summary_text = text;
                    summary_usage = usage.clone();
                }
            }
        }

        if summary_text.is_empty() {
            Err("No summary generated by provider".to_string())
        } else {
            let (input, output, cache_read, cache_write, _total) =
                crate::provider::calculate_cost(&mc.cost, &summary_usage);
            Ok((
                summary_text,
                summary_usage,
                MessageCost::new(input, output, cache_read, cache_write),
            ))
        }
    }

    /// 把已产生的摘要请求成本落盘。分段摘要中途失败时也要调用，保证已计费的
    /// 第一段不会从会话成本与 print `--json` usage 中消失（P3-42）。
    fn record_summary_cost(&mut self, usage: &yoagent::types::Usage, cost: MessageCost) {
        if usage.total_tokens == 0 && cost.total == 0.0 {
            return;
        }
        self.inner.append_summary_cost(usage, cost);
        self.last_summary_usage = Some(usage.clone());
        self.ensure_flushed();
    }

    /// 压缩/摘要的输入：当前 root→head 分支，不包含其它分支。
    fn compaction_entries(&self) -> Vec<&yoagent::session::SessionEntry> {
        self.inner.get_branch(None)
    }

    /// Internal: run compaction with the given reason, emitting lifecycle events.
    /// Returns the CompactionResult if compaction was performed, or None if skipped.
    async fn _run_compaction(
        &mut self,
        reason: CompactionReason,
        custom_instructions: Option<&str>,
        will_retry: bool,
    ) -> Result<Option<CompactionResult>, String> {
        if reason == CompactionReason::Threshold && !self.compaction_settings.enabled {
            return Ok(None);
        }

        // 失败/取消的尾部回合不能进入摘要：自动/手动压缩前先裁剪孤儿 user。
        // 溢出恢复的调用方已经裁剪过，这里是空操作（P2-40）。
        if self.inner.prune_orphan_user_message() {
            self.ensure_flushed();
        }

        // 归档模式不需要 LLM；仅在有会话文件可检索时启用。
        let archive_mode = self.compaction_settings.mode == compaction_mod::CompactionMode::Archive
            && self.session_dir.is_some();
        if !archive_mode && (self.compaction_api_key.is_none() || self.model_name.is_empty()) {
            return Ok(None);
        }

        // 压缩只看当前 root→head 分支：其它分支的条目不属于本轮上下文，
        // 更不能进入摘要或成为 firstKeptEntryId（P1-28）。
        let entries = self.compaction_entries();

        // 召回块与系统提示不写入持久化消息，但占用请求预算；阈值、
        // 二次折叠收益比和事后估算都必须使用同一口径。
        let context_msgs = self.inner.build_context().messages;
        let history_tokens = context_msgs.iter().fold(0u64, |total, message| {
            total.saturating_add(yoagent::context::message_tokens(message) as u64)
        });
        let user_messages = context_msgs
            .iter()
            .filter(|message| matches!(message, AgentMessage::Llm(Message::User { .. })))
            .count() as u64;
        let recall_tokens = user_messages.saturating_mul(self.recall_overhead_per_user_tokens);
        // 隐藏 loop context 是每请求固定的尾部开销，压缩后仍存在，按上限预留。
        let loop_context_tokens = self.loop_context_overhead_tokens;
        let fixed_overhead = self
            .prompt_overhead_tokens
            .saturating_add(recall_tokens)
            .saturating_add(loop_context_tokens);

        // Check threshold
        if reason == CompactionReason::Threshold {
            let context_tokens = history_tokens.saturating_add(fixed_overhead);
            if !compaction_mod::should_compact(
                context_tokens,
                self.context_window,
                &self.compaction_settings,
            ) {
                return Ok(None);
            }
        }

        let Some(prep) = compaction_mod::prepare_compaction(
            &entries,
            &self.compaction_settings,
            self.recall_overhead_per_user_tokens,
        ) else {
            return Ok(None);
        };

        // 二次压缩只在收益足够时执行，避免反复摘要/重写前缀。
        // 分母与回收量都必须包含召回块，否则固定开销会让收益比被高估/低估。
        if reason == CompactionReason::Threshold
            && !compaction_mod::second_fold_reclaims_enough(
                &prep,
                self.compaction_settings.min_reduction_ratio,
                fixed_overhead,
                self.recall_overhead_per_user_tokens,
            )
        {
            tracing::debug!("compaction skipped: reclaimed context below minimum ratio");
            return Ok(None);
        }

        // 所有跳过检查都已完成：此后才会真正压缩，因此在这里发 Start，
        // 保证每个 Start 必有配对的 End（不会“开始但永不结束”）。
        self.emit_compaction_event(&CompactionEvent::Start {
            reason: reason.clone(),
        });

        // Generate summary text — archive mode skips the LLM entirely.
        // Summary usage/cost is aggregated because these requests have no
        // assistant message to attach a per-message cost entry to.
        let mut summary_usage = yoagent::types::Usage::default();
        let mut summary_cost = MessageCost::ZERO;
        let archived_messages = prep.messages_to_summarize.len() + prep.turn_prefix_messages.len();
        let mut archive_path: Option<String> = None;
        if archive_mode {
            // 先落盘会话，确保能定位会话文件并建立归档目录。
            self.ensure_flushed();
        }
        let summary_text = if archive_mode {
            let mut archived = prep.messages_to_summarize.clone();
            archived.extend(prep.turn_prefix_messages.iter().cloned());
            let body = compaction_mod::serialize_conversation_verbatim(&archived);
            let written = self
                .inner
                .session_file()
                .and_then(|path| path.parent())
                .and_then(|parent| {
                    let dir = parent.join("outputs");
                    std::fs::create_dir_all(&dir).ok()?;
                    let path = dir.join(compaction_mod::archive_fold_name(&body));
                    std::fs::write(&path, &body).ok()?;
                    Some(path)
                });
            match written {
                Some(path) => {
                    let pointer = compaction_mod::archive_file_pointer(&path, archived_messages);
                    archive_path = Some(path.display().to_string());
                    pointer
                }
                None => compaction_mod::archive_pointer(
                    &self.session_id(),
                    &prep.first_kept_entry_id,
                    archived_messages,
                ),
            }
        } else if prep.is_split_turn && !prep.turn_prefix_messages.is_empty() {
            // History summary
            let history_prompt = compaction_mod::build_summarization_prompt(
                &prep.messages_to_summarize,
                prep.previous_summary.as_deref(),
                custom_instructions,
            );
            let (history_text, history_usage, history_cost) = match self
                .call_provider_for_summary(
                    compaction_mod::SUMMARIZATION_SYSTEM_PROMPT,
                    &history_prompt,
                )
                .await
            {
                Ok(value) => value,
                Err(err) => {
                    self.emit_compaction_abort(&reason, will_retry, &err);
                    return Err(err);
                }
            };
            accumulate_usage(&mut summary_usage, &history_usage);
            accumulate_cost(&mut summary_cost, &history_cost);

            // Turn prefix summary
            let prefix_conversation =
                compaction_mod::serialize_conversation(&prep.turn_prefix_messages);
            let prefix_prompt = format!(
                "<conversation>\n{}\n</conversation>\n\n{}",
                prefix_conversation,
                "以下是一个过大而无法完整保留的轮次的 PREFIX（前缀部分）。SUFFIX（最近的工作）会被保留。\n\n\
                 请摘要该前缀，为保留的后缀部分提供上下文：\n\n\
                 ## 原始请求\n\
                 [用户在本轮要求了什么？]\n\n\
                 ## 早期进展\n\
                 - [前缀中的关键决策和已完成的工作]\n\n\
                 ## 后缀所需的上下文\n\
                 - [理解保留的最近工作所需的信息]\n\n\
                 保持简洁。聚焦于理解保留的后缀所必需的内容。"
            );
            let (prefix_text, prefix_usage, prefix_cost) = match self
                .call_provider_for_summary(
                    compaction_mod::SUMMARIZATION_SYSTEM_PROMPT,
                    &prefix_prompt,
                )
                .await
            {
                Ok(value) => value,
                Err(err) => {
                    // 第一段 history 摘要已成功并计费；第二段失败也必须先入账。
                    self.record_summary_cost(&summary_usage, summary_cost);
                    self.emit_compaction_abort(&reason, will_retry, &err);
                    return Err(err);
                }
            };
            accumulate_usage(&mut summary_usage, &prefix_usage);
            accumulate_cost(&mut summary_cost, &prefix_cost);

            format!(
                "{}\n\n---\n\n**轮次上下文（拆分轮次）：**\n\n{}",
                history_text, prefix_text
            )
        } else {
            let prompt = compaction_mod::build_summarization_prompt(
                &prep.messages_to_summarize,
                prep.previous_summary.as_deref(),
                custom_instructions,
            );
            let (text, usage, cost) = match self
                .call_provider_for_summary(compaction_mod::SUMMARIZATION_SYSTEM_PROMPT, &prompt)
                .await
            {
                Ok(value) => value,
                Err(err) => {
                    self.emit_compaction_abort(&reason, will_retry, &err);
                    return Err(err);
                }
            };
            accumulate_usage(&mut summary_usage, &usage);
            accumulate_cost(&mut summary_cost, &cost);
            text
        };

        // Shared post-processing: compute file ops, build CompactionResult, persist, emit events
        let (read_files, modified_files) = compaction_mod::compute_file_lists(&prep.file_ops);
        let summary_with_files = format!(
            "{}{}",
            summary_text,
            compaction_mod::format_file_operations(&read_files, &modified_files)
        );

        let mut details = serde_json::to_value(compaction_mod::CompactionDetails {
            read_files,
            modified_files,
        })
        .unwrap_or(serde_json::Value::Null);
        if let serde_json::Value::Object(ref mut map) = details {
            map.insert(
                "mode".to_string(),
                serde_json::json!(self.compaction_settings.mode.as_str()),
            );
            if archive_mode {
                map.insert(
                    "sessionId".to_string(),
                    serde_json::json!(self.session_id()),
                );
                map.insert(
                    "archivedMessages".to_string(),
                    serde_json::json!(archived_messages),
                );
                if let Some(ref path) = archive_path {
                    map.insert("archivePath".to_string(), serde_json::json!(path));
                }
            }
        }

        let result = CompactionResult {
            summary: summary_with_files,
            first_kept_entry_id: prep.first_kept_entry_id.clone(),
            tokens_before: prep.tokens_before,
            estimated_tokens_after: None,
            details: Some(details),
        };

        // Append the compaction entry to the session and flush immediately:
        // in print mode the process exits right after compaction, and
        // without this the entry would never reach disk.
        self.inner.append_compaction(
            &result.summary,
            &result.first_kept_entry_id,
            result.tokens_before,
            result.details.clone(),
        );
        // 摘要请求的真实成本（0 成本的自定义模型只跳过条目，不丢数据）。
        self.record_summary_cost(&summary_usage, summary_cost);

        // Compute estimated tokens after compaction
        // 与压缩前的阈值口径保持一致：历史 + 系统提示 + 保留 user 的召回块。
        let context_after = self.inner.build_context().messages;
        let kept_user_messages = context_after
            .iter()
            .filter(|message| matches!(message, AgentMessage::Llm(Message::User { .. })))
            .count() as u64;
        let history_tokens_after = context_after.iter().fold(0u64, |total, message| {
            total.saturating_add(yoagent::context::message_tokens(message) as u64)
        });
        let recall_tokens_after =
            kept_user_messages.saturating_mul(self.recall_overhead_per_user_tokens);
        let estimated_tokens_after = history_tokens_after
            .saturating_add(self.prompt_overhead_tokens)
            .saturating_add(recall_tokens_after)
            .saturating_add(loop_context_tokens);

        let final_result = CompactionResult {
            estimated_tokens_after: Some(estimated_tokens_after),
            ..result
        };

        self.emit_compaction_event(&CompactionEvent::End {
            reason,
            result: Some(final_result.clone()),
            aborted: false,
            will_retry,
            error_message: None,
        });

        Ok(Some(final_result))
    }

    // ── Branch summarization ───────────────────────────────────────

    /// Summarise the abandoned branch when navigating to a different node.
    pub async fn summarize_branch_navigation(
        &mut self,
        old_leaf_id: Option<&str>,
        target_id: &str,
        _custom_instructions: Option<&str>,
    ) -> Result<String, String> {
        if self.compaction_api_key.is_none() || self.model_name.is_empty() {
            return Err("No provider configured for summarization".to_string());
        }

        let lookup =
            |id: &str| -> Option<&yoagent::session::SessionEntry> { self.inner.get_entry(id) };

        let (entries, _common_ancestor) =
            compaction_mod::collect_entries_for_branch_summary(&lookup, old_leaf_id, target_id);

        if entries.is_empty() {
            return Err("No abandoned entries to summarize".to_string());
        }

        let Some((prompt, read_files, modified_files)) =
            compaction_mod::build_branch_summary_text(&entries)
        else {
            return Err("No content to summarize".to_string());
        };

        let (summary_text, usage, cost) = self
            .call_provider_for_summary(compaction_mod::SUMMARIZATION_SYSTEM_PROMPT, &prompt)
            .await?;

        // 分支摘要同样是真实请求：记入会话成本，供 /session 与 footer 汇总。
        if usage.total_tokens > 0 || cost.total > 0.0 {
            self.inner.append_summary_cost(&usage, cost);
            self.last_summary_usage = Some(usage);
            self.ensure_flushed();
        }

        const BRANCH_SUMMARY_PREAMBLE: &str = "用户此前探索过另一个对话分支，现已返回当前分支。\n\
             以下为该分支探索的摘要：\n\n";

        let mut full_summary = format!("{}{}", BRANCH_SUMMARY_PREAMBLE, summary_text);
        full_summary += &compaction_mod::format_file_operations(&read_files, &modified_files);

        Ok(full_summary)
    }

    /// Move the leaf pointer to an earlier entry (starts a new branch).
    pub async fn set_branch(
        &mut self,
        branch_from_id: &str,
        custom_instructions: Option<&str>,
    ) -> Result<Option<String>, String> {
        let old_leaf = self.inner.get_leaf_id();

        let summary = if self.compaction_api_key.is_some()
            && !self.model_name.is_empty()
            && let Some(ref old) = old_leaf
            && old != branch_from_id
        {
            match self
                .summarize_branch_navigation(Some(old), branch_from_id, custom_instructions)
                .await
            {
                Ok(s) => Some(s),
                Err(e) => {
                    eprintln!("Warning: branch summarization failed: {}", e);
                    None
                }
            }
        } else {
            None
        };

        self.inner
            .set_leaf_id(branch_from_id)
            .map_err(|e| format!("Failed to set branch: {}", e))?;

        // 摘要必须落到新分支上，才能被 build_context 作为上下文重放；
        // 只在 seek 成功后追加，避免切换失败时把摘要挂到错误分支（P2-39）。
        if let Some(ref summary) = summary {
            let from_id = old_leaf.as_deref().unwrap_or(branch_from_id);
            self.inner.append_branch_summary(from_id, summary, None);
            self.ensure_flushed();
        }

        Ok(summary)
    }

    /// Persist a tool result message (public so the agent loop can persist crash-safely).
    pub fn persist_extension_message(&mut self, msg: &AgentMessage) {
        let Some(kind) = crate::agent::types::message_extension_kind(msg) else {
            return;
        };
        let text = crate::agent::types::message_extension_text(msg)
            .unwrap_or_else(|| crate::agent::types::message_text(msg));
        let content = serde_json::json!({"text": text});
        self.inner.append_custom_message_entry(kind, content);
    }

    /// Set the session_dir after construction (for cases where it wasn't known initially).
    pub fn set_session_dir(&mut self, session_dir: PathBuf) {
        self.session_dir = Some(session_dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yoagent::types::Usage;

    fn assistant_error(message: &str) -> AgentMessage {
        AgentMessage::Llm(
            Message::assistant(
                vec![],
                yoagent::types::StopReason::Error,
                "deepseek-flash",
                "deepseek",
                Usage::default(),
            )
            .with_error_message(message),
        )
    }

    /// provider 的错误文本在 `error_message` 里，不在 `content` 中。
    #[test]
    fn detects_overflow_from_error_message() {
        assert!(AgentSession::is_context_overflow_error(&assistant_error(
            "HTTP 413: request_too_large"
        )));
        assert!(AgentSession::is_context_overflow_error(&assistant_error(
            "prompt too long: maximum context length is 1048576 tokens"
        )));
        assert!(!AgentSession::is_context_overflow_error(&assistant_error(
            "HTTP 401: unauthorized"
        )));
    }

    /// P1-28：压缩输入只包含当前 root→head 分支，不包含已放弃分支。
    #[test]
    fn compaction_entries_stay_on_the_current_branch() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut session = AgentSession::in_memory(tmp.path());
        {
            let s = session.session_mut();
            let m1 = s.append_message(AgentMessage::Llm(Message::user("m1")));
            let a1 = s.append_message(AgentMessage::Llm(Message::assistant(
                vec![Content::Text {
                    text: "a1".to_string(),
                }],
                yoagent::types::StopReason::Stop,
                "deepseek-flash",
                "deepseek",
                Usage::default(),
            )));
            s.set_leaf_id(&m1).unwrap();
            s.append_message(AgentMessage::Llm(Message::user("OFF-BRANCH")));
            s.append_message(AgentMessage::Llm(Message::assistant(
                vec![Content::Text {
                    text: "off".to_string(),
                }],
                yoagent::types::StopReason::Stop,
                "deepseek-flash",
                "deepseek",
                Usage::default(),
            )));
            s.set_leaf_id(&a1).unwrap();
            s.append_message(AgentMessage::Llm(Message::user("m3")));
        }

        let texts: Vec<String> = session
            .compaction_entries()
            .iter()
            .map(|entry| message_text(&entry.message))
            .collect();
        assert!(
            !texts.iter().any(|text| text.contains("OFF-BRANCH")),
            "compaction must not see abandoned branches: {texts:?}"
        );
        assert!(texts.iter().any(|text| text == "m3"));
    }

    /// P2-40：任何实际尝试的压缩都先裁剪失败回合，避免摘要/compaction 掩盖它。
    #[tokio::test]
    async fn compaction_prunes_the_failed_turn_first() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut session = AgentSession::in_memory(tmp.path());
        session
            .session_mut()
            .append_message(AgentMessage::Llm(Message::user("failed")));
        session
            .session_mut()
            .append_message(assistant_error("boom"));

        let result = session
            ._run_compaction(CompactionReason::Manual, None, false)
            .await;
        assert!(result.is_ok(), "{result:?}");
        assert!(session.session().get_entries().is_empty());
    }

    /// 合成恢复消息只进入当前请求上下文，不写入会话历史。
    #[test]
    fn recovery_message_is_not_persisted() {
        let mut session = AgentSession::in_memory(Path::new("/tmp"));
        let message = crate::agent::recovery::recovery_message(
            crate::agent::recovery::RecoveryKind::EmptyFinal,
        );
        session.on_agent_event(&yoagent::types::AgentEvent::MessageEnd { message });
        assert!(session.session().get_entries().is_empty());
    }

    /// 溢出恢复的开关与次数来自设置（默认开启、最多 1 次）。
    #[test]
    fn applies_overflow_recovery_config() {
        let mut session = AgentSession::in_memory(Path::new("/tmp"));
        assert!(session.compaction_settings().overflow_recovery);
        assert_eq!(session.compaction_settings().overflow_retry_limit, 1);

        session.apply_compaction_config(&crate::settings::CompactionConfig {
            overflow_recovery: Some(false),
            overflow_retry_limit: Some(3),
            ..Default::default()
        });
        assert!(!session.compaction_settings().overflow_recovery);
        assert_eq!(session.compaction_settings().overflow_retry_limit, 3);
    }
}
