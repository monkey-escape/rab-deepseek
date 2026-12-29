//! The `App` struct, `AppConfig`, constructor, and main event loop.
//!
//! This is the heart of the interactive UI: state, lifecycle, and rendering.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::agent::AgentSession;
use crate::agent::footer_data_provider::FooterDataProvider;
use crate::agent::ui::chat_editor::ChatEditor;
use crate::agent::ui::components::EditorComponent;
use crate::agent::ui::components::FooterComponent;
use crate::agent::ui::footer::Footer;
use crate::agent::ui::theme::RabTheme;
use crate::agent::ui::working::WorkingIndicator;
use crate::extension::{CommandResult, Extension};
use crate::provider;
use crate::provider::ProviderRegistry;
use crate::tui::Component;
use crate::tui::TUI;
use crate::tui::components::RcRefCellComponent;
use crate::tui::components::Spacer;
use crate::tui::terminal::{self, ProcessTerminal, TerminalTrait};
use crossterm::event::KeyEventKind;
use tokio::sync::mpsc;

use super::agent::handle_auto_compact;
use super::agent::handle_compact_command;
use super::agent::handle_overflow_recovery;
use super::agent::start_agent_loop;
use super::chat::chat_add;
use super::chat::rebuild_chat_from_messages;
use super::chat::show_status;
use super::events::handle_agent_event;
use super::handlers::compose_ui;
use super::handlers::handle_input;
use super::overlays::{
    apply_settings_change, open_extensions_selector, open_model_selector,
    open_scoped_models_selector, open_settings, open_tree_selector, show_help_overlay,
    show_summarization_prompt,
};
use super::types::{OverlayResult, PendingLabelChanges};
use crate::tui::components::Text;
use crate::tui::focusable::Focusable;

/// Configuration for the UI app.
pub struct AppConfig {
    pub model: String,
    pub provider: String,
    pub system_prompt: String,
    /// 构建 `system_prompt` 时使用的记忆快照时间；首次召回快照必须复用它，
    /// 否则初始会话的 pinned/index 与召回会在过期边界上分叉。
    pub memory_snapshot_at: chrono::DateTime<chrono::Local>,
    /// 启动时渲染的 `<terminology>` 块；只在启动、新会话和 `/reload` 时刷新，
    /// 扩展开关等其他提示重建点复用，避免词表变化在会话中途挪动缓存前缀。
    pub terminology_block: Option<String>,
    /// 上一次术语表刷新时的告警集合；重建时只上报相较上次新增的项，
    /// 避免 `/new`/`/reload` 重复塞满全局钩子告警队列。
    pub terminology_warnings: Vec<String>,
    pub extensions: Vec<Box<dyn Extension>>,
    pub cwd: PathBuf,
    pub thinking_level: Option<String>,
    pub available_models: Vec<String>,
    pub hide_thinking: bool,
    pub collapse_tool_output: bool,
    pub interactive: bool,
    pub settings: crate::settings::Settings,
    /// Context files (AGENTS.md / CLAUDE.md) loaded for the session.
    pub context_files: Vec<String>,

    /// Skills loaded for the session (used for /skill:name expansion).
    pub skills: Vec<yoagent::skills::Skill>,
    /// Skill directories to scan (for /reload support).
    pub skill_dirs: Vec<PathBuf>,
    /// Agent config directory (~/.rab/agent).
    pub agent_dir: PathBuf,
    /// Prompt templates loaded for the session (/name expansion).
    pub prompt_templates: Vec<crate::agent::prompt_templates::PromptTemplate>,
    /// Prompt template directories to scan (for /reload support).
    pub prompt_template_dirs: Vec<PathBuf>,
    /// API key for yoagent provider.
    pub api_key: String,
    /// Provider registry for model resolution and provider dispatch.
    pub registry: Arc<ProviderRegistry>,
    /// If true, open the session picker immediately on startup (for --resume CLI).
    pub open_session_picker: bool,
    /// Images queued from the CLI (`-i/--image`); attached to the first prompt.
    pub initial_images: Vec<PathBuf>,
}

/// Main application state.
pub struct App {
    pub cwd: PathBuf,
    pub model: String,
    pub current_provider: String,
    pub thinking_level: Option<String>,
    /// Shared explicit `reasoning_effort` for levels yoagent's enum cannot
    /// express (e.g. DeepSeek "max"); read by the provider on every request.
    /// Kept in sync by `start_agent_loop` when the thinking level changes.
    pub thinking_effort: std::sync::Arc<std::sync::Mutex<Option<String>>>,
    pub system_prompt: String,
    /// Frozen creation timestamp of the active session, embedded in the
    /// system prompt tail. Refreshed on session switch/new so resumed
    /// sessions keep a byte-stable prefix.
    pub prompt_started_at: String,
    pub theme: RabTheme,

    /// Slash commands from all extensions.
    pub commands: Vec<(String, String)>,

    /// Available models for the model selector.
    pub available_models: Vec<String>,
    /// Provider registry for model resolution and provider dispatch.
    pub registry: Arc<ProviderRegistry>,

    /// Component-based chat area - mirrors pi's `this.chatContainer`.
    /// Components are added here in handle_agent_event instead of pushing to messages.
    pub chat_container: Rc<RefCell<crate::tui::Container>>,

    // ── Section components for the UI layout (written by compose_ui) ──
    /// Status text section (transient, dim).
    pub status_section: Rc<RefCell<crate::tui::components::DynamicLines>>,
    /// Working indicator section.
    pub working_section: Rc<RefCell<crate::tui::components::DynamicLines>>,

    /// The chat editor (shared ownership - App mutates, TUI.root renders).
    pub editor: Rc<RefCell<ChatEditor>>,

    /// Agent event channel.
    pub event_tx: mpsc::UnboundedSender<yoagent::types::AgentEvent>,
    pub event_rx: mpsc::UnboundedReceiver<yoagent::types::AgentEvent>,

    /// Streaming state.
    pub is_streaming: bool,
    /// Pending agent submission (set by sync handle_input, consumed by async main loop).
    pub pending_submit: Option<String>,
    /// Images attached to the next regular submission (`/image <path>` or CLI).
    pub pending_images: Vec<PathBuf>,
    /// 暂存的草稿（Ctrl+S 暂存，编辑区为空时按 Ctrl+S 恢复）。
    pub draft_stash: Option<String>,
    /// Pre-loaded messages for the next agent turn (drained from steer/follow-up queues).
    pub pending_preloaded_msgs: Option<Vec<yoagent::types::AgentMessage>>,
    /// Per-user-turn empty-final/Length recovery budget.
    pub recovery: crate::agent::recovery::RecoveryState,
    /// 当前 pending_submit 是否是合成恢复消息（不持久化、不显示）。
    pub recovery_submission: bool,
    /// Pending manual compaction (carries optional custom instructions).
    pub pending_compact: Option<Option<String>>,
    /// Pending auto-compaction check after AgentEnd (pi-compatible).
    pub pending_auto_compact: bool,
    /// `/reload` 修改了系统提示/工具/召回快照：丢弃当前 Agent，下一回合重建。
    pub pending_agent_rebuild: bool,
    /// The reused Agent (accumulates messages across turns, supports mid-turn steering).
    pub agent: Option<yoagent::agent::Agent>,
    /// Handle for the forwarding task that relays events from the agent's event
    /// receiver to the UI channel. The Agent stays in `app.agent` during streaming.
    pub forward_handle: Option<tokio::task::JoinHandle<()>>,

    /// Display settings.
    pub hide_thinking: bool,
    pub collapse_tool_output: bool,
    /// Global toggle: expand all tool outputs (Ctrl+O). Inverted of collapse_tool_output.
    pub tools_expanded: bool,

    /// Timestamp of last Ctrl+C for double-press detection (pi-style).
    pub last_clear_time: std::time::Instant,

    /// Exit flag.
    pub should_quit: bool,

    /// Number of tool executions currently in-flight.
    pub pending_tool_executions: usize,

    /// Bash abort handle for bang (!) commands.
    pub bash_abort_handle: Option<tokio::task::AbortHandle>,

    /// Session persistence via AgentSession lifecycle layer.
    pub session: Option<AgentSession>,

    /// Footer (shared ownership - App mutates, TUI.root renders).
    pub footer: Rc<RefCell<Footer>>,

    /// Footer data provider (pull-based: git branch, extension statuses).
    pub footer_provider: Rc<RefCell<FooterDataProvider>>,

    /// Pending tool executions keyed by tool call ID.
    pub pending_tools:
        HashMap<String, Weak<RefCell<crate::agent::ui::components::ToolExecComponent>>>,

    /// Start times for pending tool calls, keyed by tool call ID.
    pub tool_call_start_times: HashMap<String, std::time::Instant>,

    /// Receivers for async invalidation notifications (edit tool preview).
    pub invalidate_rxs: Vec<tokio::sync::mpsc::UnboundedReceiver<()>>,

    /// Streaming assistant message component (pi's `streamingComponent`).
    pub streaming_component:
        Option<Weak<RefCell<crate::agent::ui::components::AssistantMessageComponent>>>,

    /// Working indicator.
    pub working: WorkingIndicator,

    /// Transient status text (pi-style: replaces previous status, not added to chat).
    pub status_text: Option<String>,

    /// Pending command result that needs TUI access (overlays etc.).
    pub pending_command_result: Option<CommandResult>,

    /// 后台剪贴板读取结果；结果到达后在主循环中登记为待发送图片。
    /// `TempImageFile` 的 Drop guard 负责丢弃 channel 缓冲时清理临时文件。
    pub pending_image_paste: Option<
        std::sync::mpsc::Receiver<Result<crate::util::clipboard_image::TempImageFile, String>>,
    >,

    /// TUI 在途 steer 的投递账本（L-9）。
    pub pending_steers: super::handlers::SteerLedger,

    /// Overlay result signal — set by overlay callbacks, checked by main loop.
    pub overlay_result_signal: Rc<RefCell<Option<OverlayResult>>>,

    /// Pending scoped model changes from ScopedModelsSelector (session-only, no close).
    pub pending_scoped_ids: Rc<RefCell<Option<Vec<String>>>>,

    /// Pending settings changes from SettingsSelector.
    pub pending_settings_change: Rc<RefCell<Option<(String, String)>>>,

    /// Extensions.
    pub extensions: Vec<Box<dyn Extension>>,
    /// Skills loaded for the session (/skill:name expansion).
    pub skills: Vec<yoagent::skills::Skill>,
    /// Skill directories to scan (for /reload support).
    pub skill_dirs: Vec<PathBuf>,
    /// Agent config directory (~/.rab/agent).
    pub agent_dir: PathBuf,
    /// Context file paths (AGENTS.md / CLAUDE.md) loaded for the session.
    pub context_files: Vec<String>,
    /// Prompt template directories to scan (for /reload support).
    pub prompt_template_dirs: Vec<PathBuf>,
    /// Prompt templates loaded for the session (/name expansion).
    pub prompt_templates: Vec<crate::agent::prompt_templates::PromptTemplate>,
    /// API key for yoagent provider.
    pub api_key: String,
    /// Provider that owns `api_key`; only this provider may use it as a fallback.
    pub api_key_provider: String,

    /// Auto-compact toggle state.
    pub auto_compact: bool,

    /// 有界 goal supervisor（v1 仅内存态，不跨会话/进程持久化）。
    pub goal: Option<crate::agent::goal::GoalSupervisor>,
    /// Goal 验证任务的结果接收端（后台执行，避免冻结 TUI）。
    pub goal_verify_rx: Option<tokio::sync::oneshot::Receiver<crate::agent::goal::VerifyResult>>,
    /// 验证任务的句柄：暂停/停止/切换会话时 abort，连带杀掉进程组。
    pub goal_verify_handle: Option<tokio::task::JoinHandle<()>>,
    /// 下一次 `pending_submit` 是否来自 goal 续跑。
    pub goal_submission: bool,
    /// `AgentEnd` 记录的本轮回合结果；主循环确认无其它续跑后交给 goal。
    pub pending_goal_outcome: Option<crate::agent::goal::TurnOutcome>,

    /// Settings reference for persisting toggle changes.
    pub settings: crate::settings::Settings,

    /// 会话级记忆召回快照：切换会话时重建，agent 重建（模型/上下文变化）
    /// 时复用，保证同一会话的历史召回重放逐字节稳定。
    pub memory_recall: Option<crate::provider::openai_compat::MemoryRecall>,

    /// 会话级记忆快照时间：即使 `memoryRecallLimit = 0`（无召回块）也保留，
    /// 供 pinned/索引在扩展开关重渲时使用，避免回退墙钟挪动前缀（P3-38）。
    pub memory_snapshot_at: chrono::DateTime<chrono::Local>,

    /// 当前会话的术语块；与系统提示一起在启动/新会话/`/reload` 时重建。
    pub terminology_block: Option<String>,

    /// 上一次刷新看到的术语表告警；只用于计算“新增项”，不是永久已上报集合。
    pub terminology_warnings: Vec<String>,

    /// Header component (welcome/onboarding).
    pub header: Rc<RefCell<crate::agent::ui::components::HeaderComponent>>,

    /// Scoped model IDs for cycling (null = all enabled).
    pub scoped_model_ids: Option<Vec<String>>,

    /// Session picker state (Some = picker is active).
    pub session_picker: Option<crate::agent::ui::components::SessionPicker>,

    /// Pending messages section (pi-style: shows queued steer/follow-up messages).
    pub pending_section: Rc<RefCell<crate::tui::components::DynamicLines>>,

    /// Tracks the number of children in `chat_container` after the last
    /// status message was added.
    pub last_status_len: Option<usize>,
    /// Pending label changes from the tree selector (accumulated, flushed each frame).
    pub pending_label_changes: PendingLabelChanges,
    /// Stop-requested flag shared with agent's before_turn callback.
    pub stop_requested: Arc<AtomicBool>,
    /// Consecutive identical read-only tool-call guard (P3-64).
    pub stationarity: crate::agent::loop_policy::StationarityGuard,
    /// Soft coding-turn state: read/edited files and verification (L-1/L-2).
    pub coding_state: crate::agent::loop_policy::CodingTurnState,
    /// Messages saved from steer/follow-up queues when stop was requested.
    pub saved_queued_msgs: Vec<yoagent::types::AgentMessage>,
    /// Stop 闸门要求继续时暂存的原因，由主循环在压缩检查后提交。
    pub pending_stop_gate: Option<String>,
    /// 本用户回合内 stop 闸门已续跑次数。
    pub stop_gate_retries: u32,
    /// 当前 `pending_submit` 是否来自 stop 闸门（避免误重置计数）。
    pub stop_gate_submission: bool,
    /// 用户主动停止（/stop、Ctrl+C）时置位，抑制本轮 stop 闸门。
    pub suppress_stop_gate: bool,
    /// 本轮因上下文溢出失败，主循环待执行“压缩 + 重发”。
    pub pending_overflow_compact: bool,
    /// 本用户回合已执行的溢出恢复次数（与 `overflowRetryLimit` 比较）。
    pub overflow_recoveries: u32,
    /// 当前 `pending_submit` 是否来自溢出恢复（避免误重置恢复计数）。
    pub overflow_retry_submission: bool,
}

impl App {
    pub fn new(config: AppConfig, session: AgentSession) -> Self {
        let prompt_started_at = session.session().created_at().to_string();
        let mut agent_session = session;
        let resolved = config
            .registry
            .resolve(&config.model, Some(&config.provider))
            .ok();
        let model_config = resolved
            .as_ref()
            .map(|r| r.model_config.clone())
            .unwrap_or_else(|| crate::agent::base_model_config(&config.model));
        // `config.api_key` belongs to the provider in `model_config` (the
        // default DeepSeek endpoint when resolution failed). Never let a
        // later model switch borrow it for a different provider.
        let api_key_provider = model_config.provider.clone();
        let context_window = model_config.context_window;
        let rab_compat = resolved.as_ref().map(|r| r.rab_compat.clone());
        let thinking_map = resolved.as_ref().and_then(|r| r.thinking_map.clone());
        // Shared explicit-effort cell: levels like DeepSeek "max" are not
        // expressible as a yoagent ThinkingLevel, so the provider reads the
        // effort from this cell on each request. Refreshed per turn.
        let thinking_effort = std::sync::Arc::new(std::sync::Mutex::new(
            crate::agent::types::effort_override_for(
                config.thinking_level.as_deref(),
                thinking_map.as_ref(),
            ),
        ));
        agent_session.set_compaction_config(
            config.api_key.clone(),
            &config.model,
            context_window as u64,
            Some(model_config),
            rab_compat,
            thinking_map,
        );
        agent_session.set_registry(config.registry.clone());
        {
            use yoagent::types::AgentTool as _;
            let tool_texts: Vec<String> = config
                .extensions
                .iter()
                .filter(|ext| {
                    crate::extension::is_extension_enabled(ext.as_ref(), &config.settings)
                })
                .flat_map(|ext| ext.tools())
                .map(|twm| {
                    format!(
                        "{} {} {}",
                        twm.name(),
                        twm.description(),
                        twm.parameters_schema()
                    )
                })
                .collect();
            let overhead = crate::agent::AgentSession::estimate_prompt_overhead(
                &config.system_prompt,
                &tool_texts,
            );
            agent_session.set_prompt_overhead_tokens(overhead);
        }
        agent_session.set_auto_compact(config.settings.get_auto_compact());
        if let Some(ref cc) = config.settings.compaction {
            agent_session.apply_compaction_config(cc);
        }

        // 会话级召回快照：agent 重建（模型/上下文变化）时复用；切换会话时
        // 由 `refresh_session_prefix` 重建。快照时间冻结过期/新鲜度计算。
        let recall_config = crate::memory::RecallConfig {
            limit: config.settings.memory_recall_limit(),
            max_chars: config.settings.memory_recall_max_chars(),
            context_window_tokens: context_window as usize,
        };
        agent_session.set_recall_overhead_per_user_tokens(recall_config.overhead_tokens_per_user());
        agent_session
            .set_loop_context_overhead_tokens(crate::extension::loop_context_overhead_tokens());
        let memory_recall = if recall_config.limit == 0 {
            None
        } else {
            let store = crate::memory::MemoryStore::new(
                std::path::Path::new(agent_session.session().cwd()),
                &config.agent_dir,
            );
            Some(crate::provider::openai_compat::MemoryRecall::new_at(
                &store,
                recall_config,
                config.memory_snapshot_at,
            ))
        };

        let (tx, rx) = mpsc::unbounded_channel();
        use crate::agent::ui::theme::current_theme;
        let theme = current_theme().clone();

        let mut editor = ChatEditor::new(&theme, config.cwd.clone());
        editor
            .editor
            .set_padding_x(config.settings.editor_padding_x.unwrap_or(0).clamp(0, 3) as usize);
        editor.editor.set_autocomplete_max_visible(
            config
                .settings
                .autocomplete_max_visible
                .unwrap_or(5)
                .clamp(3, 20) as usize,
        );

        // Collect slash commands with argument completion callbacks
        use crate::tui::autocomplete::AutocompleteItem as AutoAutocompleteItem;
        use crate::tui::autocomplete::SlashCommand as AutoSlashCommand;
        let mut auto_commands: Vec<AutoSlashCommand> = config
            .extensions
            .iter()
            .flat_map(|e| e.commands())
            .map(|cmd| {
                let handler = cmd.handler;
                AutoSlashCommand {
                    name: cmd.name,
                    description: Some(cmd.description),
                    argument_hint: None,
                    argument_completions: None,
                    get_argument_completions: Some(std::sync::Arc::new(
                        move |prefix: &str| -> Vec<AutoAutocompleteItem> {
                            handler
                                .argument_completions(prefix)
                                .into_iter()
                                .map(|item| AutoAutocompleteItem {
                                    value: item.value,
                                    label: item.label,
                                    description: item.description,
                                })
                                .collect()
                        },
                    )),
                }
            })
            .collect();

        // Register the built-in /image command (attachment queue).
        auto_commands.push(AutoSlashCommand {
            name: "image".to_string(),
            description: Some("附加图片到下一轮消息".to_string()),
            argument_hint: Some("<path>|clear".to_string()),
            argument_completions: None,
            get_argument_completions: None,
        });

        // Register the built-in /undo command (file checkpoints).
        auto_commands.push(AutoSlashCommand {
            name: "undo".to_string(),
            description: Some("撤销上一回合 write/edit 对文件的改动".to_string()),
            argument_hint: Some("[--dry-run] [--force]".to_string()),
            argument_completions: None,
            get_argument_completions: None,
        });

        // Register /skill:name commands for autocomplete (pi-compatible)
        for skill in &config.skills {
            let cmd_name = format!("skill:{}", skill.name);
            auto_commands.push(AutoSlashCommand {
                name: cmd_name,
                description: Some(skill.description.clone()),
                argument_hint: None,
                argument_completions: None,
                get_argument_completions: None,
            });
        }

        // Register prompt template commands for autocomplete (pi-compatible)
        for template in &config.prompt_templates {
            auto_commands.push(AutoSlashCommand {
                name: template.name.clone(),
                description: Some(template.description.clone()),
                argument_hint: template.argument_hint.clone(),
                argument_completions: None,
                get_argument_completions: None,
            });
        }
        editor.set_slash_commands(auto_commands);

        // Keep commands list for help overlay and unknown-command display.
        let mut commands: Vec<(String, String)> = config
            .extensions
            .iter()
            .flat_map(|e| e.commands())
            .map(|c| (c.name, c.description))
            .collect();

        // Built-in /image (not owned by an extension).
        commands.push((
            "image".to_string(),
            "附加图片到下一轮消息：/image <path> | clear".to_string(),
        ));

        // Built-in /undo (not owned by an extension).
        commands.push((
            "undo".to_string(),
            "撤销上一回合 write/edit 对文件的改动：/undo [--dry-run] [--force]".to_string(),
        ));

        // Add skill commands (pi-compatible: /skill:name is an implicit command)
        for skill in &config.skills {
            commands.push((format!("skill:{}", skill.name), skill.description.clone()));
        }

        // Add prompt template commands (pi-compatible: /name is an implicit command)
        for template in &config.prompt_templates {
            commands.push((template.name.clone(), template.description.clone()));
        }

        let editor = Rc::new(RefCell::new(editor));

        let footer_provider = Rc::new(RefCell::new(FooterDataProvider::new(config.cwd.clone())));

        let mut footer = Footer::new(
            config.cwd.to_string_lossy().to_string(),
            footer_provider.clone(),
        );
        footer.set_context_window(context_window as u64);
        // model/thinking 是运行时状态；footer 不再从会话历史推断（P3-62）。
        footer.set_active_model(config.provider.clone(), config.model.clone());
        footer.set_thinking_level(config.thinking_level.clone());

        // Set available provider count for footer display
        footer_provider
            .borrow_mut()
            .set_available_provider_count(config.registry.count_providers());

        // Record initial model/thinking in session if not already present
        {
            let has_model_entry = !agent_session
                .session()
                .find_entries("model_change")
                .is_empty();
            if !has_model_entry {
                agent_session.on_model_change(&config.provider, &config.model);
            }
            let has_thinking_entry = !agent_session
                .session()
                .find_entries("thinking_level_change")
                .is_empty();
            if !has_thinking_entry && let Some(ref level) = config.thinking_level {
                agent_session.on_thinking_level_change(level);
            }
        }

        let footer = Rc::new(RefCell::new(footer));

        // Load session messages
        let context = agent_session.session().build_context();
        let history_messages = context.messages.clone();

        // Build chat_container from AgentMessages directly.
        let cwd_string = config.cwd.to_string_lossy().to_string();

        // Context file paths already formatted by format_context_path in main.rs.
        let context_file_paths: Vec<String> = config.context_files.clone();
        let skill_names: Vec<String> = config.skills.iter().map(|s| s.name.clone()).collect();
        let template_names: Vec<String> = config
            .prompt_templates
            .iter()
            .map(|t| t.name.clone())
            .collect();
        let extension_names: Vec<(String, bool)> = config
            .extensions
            .iter()
            .map(|e| {
                let enabled = crate::extension::is_extension_enabled(e.as_ref(), &config.settings);
                (e.name().to_string(), enabled)
            })
            .collect();
        let theme_names: Vec<String> = crate::agent::ui::theme::get_available_themes()
            .into_iter()
            .filter(|n| n != "dark" && n != "light")
            .collect();

        let chat_container = Rc::new(RefCell::new(crate::tui::Container::new()));
        {
            let mut chat = chat_container.borrow_mut();
            rebuild_chat_from_messages(
                &mut chat,
                &history_messages,
                &cwd_string,
                config.hide_thinking,
                config.collapse_tool_output,
                &config.extensions,
            );
        }

        let verbose = config.settings.verbose.unwrap_or(false);
        let auto_compact = config.settings.get_auto_compact();

        let mut result = Self {
            cwd: config.cwd,
            model: config.model,
            current_provider: config.provider,
            thinking_level: config.thinking_level,
            thinking_effort,
            system_prompt: config.system_prompt,
            prompt_started_at,
            theme,
            commands,
            available_models: config.available_models,
            registry: config.registry.clone(),
            chat_container,
            pending_tools: HashMap::new(),
            tool_call_start_times: HashMap::new(),
            invalidate_rxs: Vec::new(),
            streaming_component: None,

            pending_section: Rc::new(RefCell::new(crate::tui::components::DynamicLines::new())),
            status_section: Rc::new(RefCell::new(crate::tui::components::DynamicLines::new())),
            working_section: Rc::new(RefCell::new(crate::tui::components::DynamicLines::new())),
            editor,
            event_tx: tx,
            event_rx: rx,
            is_streaming: false,
            pending_submit: None,
            pending_images: config.initial_images,
            draft_stash: None,
            pending_preloaded_msgs: None,
            recovery: crate::agent::recovery::RecoveryState::default(),
            recovery_submission: false,
            pending_compact: None,
            pending_auto_compact: false,
            pending_agent_rebuild: false,
            agent: None,
            forward_handle: None,
            pending_command_result: if config.open_session_picker {
                Some(CommandResult::OpenSessionSelector)
            } else {
                None
            },
            pending_image_paste: None,
            pending_steers: super::handlers::SteerLedger::default(),
            overlay_result_signal: Rc::new(RefCell::new(None)),
            pending_scoped_ids: Rc::new(RefCell::new(None)),
            pending_settings_change: Rc::new(RefCell::new(None)),
            hide_thinking: config.hide_thinking,
            collapse_tool_output: config.collapse_tool_output,
            tools_expanded: !config.collapse_tool_output,
            last_clear_time: std::time::Instant::now(),

            should_quit: false,
            pending_tool_executions: 0,
            bash_abort_handle: None,
            session: Some(agent_session),
            footer,
            footer_provider,
            working: WorkingIndicator::new(),
            extensions: config.extensions,

            skills: config.skills,
            skill_dirs: config.skill_dirs,
            agent_dir: config.agent_dir,
            prompt_template_dirs: config.prompt_template_dirs,
            prompt_templates: config.prompt_templates,
            api_key: config.api_key,
            api_key_provider,
            scoped_model_ids: config.settings.enabled_models.clone(),
            settings: config.settings,
            memory_recall,
            memory_snapshot_at: config.memory_snapshot_at,
            terminology_block: config.terminology_block,
            terminology_warnings: config.terminology_warnings,
            auto_compact,
            goal: None,
            goal_verify_rx: None,
            goal_verify_handle: None,
            goal_submission: false,
            pending_goal_outcome: None,
            status_text: None,
            context_files: context_file_paths.clone(),
            header: Rc::new(RefCell::new(
                crate::agent::ui::components::HeaderComponent::new_with_expanded(
                    !config.collapse_tool_output || verbose,
                ),
            )),
            session_picker: None,
            last_status_len: None,
            pending_label_changes: Rc::new(RefCell::new(Vec::new())),
            stop_requested: Arc::new(AtomicBool::new(false)),
            stationarity: crate::agent::loop_policy::StationarityGuard::new(),
            coding_state: crate::agent::loop_policy::CodingTurnState::default(),
            saved_queued_msgs: Vec::new(),
            pending_stop_gate: None,
            stop_gate_retries: 0,
            stop_gate_submission: false,
            suppress_stop_gate: false,
            pending_overflow_compact: false,
            overflow_recoveries: 0,
            overflow_retry_submission: false,
        };

        result.footer.borrow_mut().set_auto_compact(auto_compact);

        // Set resource data on header (pi-style loaded resources display)
        {
            let mut hdr = result.header.borrow_mut();
            hdr.set_resource_data(
                context_file_paths,
                skill_names,
                template_names,
                extension_names,
                theme_names,
            );
        }

        // Initialize footer stats and session name from session
        if let Some(ref mut s) = result.session {
            result.footer.borrow_mut().refresh_from_session(s.session());
        }

        // Populate editor history from session user messages so Up-arrow
        // recalls previous prompts on session resume.
        result.populate_editor_history_from_messages(&history_messages);

        result
    }

    /// Refresh git branch for footer display.
    pub fn refresh_git_branch(&self) {
        self.footer_provider.borrow_mut().refresh_git_branch();
    }

    /// 重建会话级稳定前缀：记忆召回快照与 `<terminology>` 块。
    ///
    /// 只在新会话、切换会话和 `/reload` 这些显式边界调用；agent 重建
    /// （模型/扩展开关）不调用，保证同一会话内历史召回与术语前缀稳定。
    pub fn refresh_session_prefix(&mut self) {
        let recall_config = crate::memory::RecallConfig {
            limit: self.settings.memory_recall_limit(),
            max_chars: self.settings.memory_recall_max_chars(),
            context_window_tokens: self.current_context_window_tokens(),
        };
        if let Some(ref mut session) = self.session {
            session.set_recall_overhead_per_user_tokens(recall_config.overhead_tokens_per_user());
            session
                .set_loop_context_overhead_tokens(crate::extension::loop_context_overhead_tokens());
        }
        // 新会话快照时间：pinned/索引与召回共用；召回关闭时也保留，供
        // 扩展开关重渲系统提示时使用（P3-38）。
        let snapshot_at = chrono::Local::now();
        self.memory_snapshot_at = snapshot_at;
        self.memory_recall = if recall_config.limit == 0 {
            None
        } else {
            let store = crate::memory::MemoryStore::new(&self.project_cwd(), &self.agent_dir);
            Some(crate::provider::openai_compat::MemoryRecall::new_at(
                &store,
                recall_config,
                snapshot_at,
            ))
        };

        // 术语块与记忆快照同属会话级稳定前缀：只在启动、新会话与 `/reload`
        // 时重读；扩展开关等提示重建点复用当前块，避免中途挪动缓存前缀。
        let (terminology_block, warnings) = crate::glossary::load_and_render(
            &self.project_cwd(),
            &self.agent_dir,
            self.settings.glossary_budget(),
        );
        // 同一份损坏文件会在每次 /new、会话切换、/reload 时产生相同告警；
        // 用 HashSet 同时去重跨次刷新与单次加载内的重复文本，避免挤占
        // 全局钩子告警队列。
        let mut seen: std::collections::HashSet<String> =
            self.terminology_warnings.iter().cloned().collect();
        for warning in &warnings {
            if seen.insert(warning.clone()) {
                let message = format!("术语表警告：{warning}");
                tracing::warn!("{message}");
                crate::extension::record_hook_warning(message);
            }
        }
        self.terminology_warnings = warnings;
        self.terminology_block = terminology_block;
    }

    /// 当前模型上下文窗口（token）；解析失败时退回内置配置。
    fn current_context_window_tokens(&self) -> usize {
        self.registry
            .resolve(&self.model, Some(&self.current_provider))
            .map(|r| r.model_config.context_window as usize)
            .unwrap_or_else(|_| {
                crate::agent::base_model_config(&self.model).context_window as usize
            })
    }

    /// 模型切换后刷新召回开销上界（只影响压缩阈值；快照条目/时间保持冻结，
    /// 避免历史召回重放被改写）。
    pub fn refresh_recall_overhead(&mut self) {
        let window = self.current_context_window_tokens();
        let overhead = self
            .memory_recall
            .as_mut()
            .map(|recall| update_recall_window(recall, window))
            .unwrap_or(0);
        if let Some(ref mut session) = self.session {
            session.set_recall_overhead_per_user_tokens(overhead);
            session
                .set_loop_context_overhead_tokens(crate::extension::loop_context_overhead_tokens());
        }
    }

    /// 通知 `SessionEnd` 扩展钩子（退出、新会话或切换会话时）。
    pub fn notify_session_end(&self, reason: &str) {
        let session_id = self
            .session
            .as_ref()
            .map(|session| session.session_id())
            .unwrap_or_default();
        crate::extension::run_session_end_hooks(&crate::extension::SessionEndContext {
            reason: reason.to_string(),
            session_id,
        });
    }

    /// 会话所属项目的 cwd：记忆 recall / 记忆命令 / MCP 配置等项目作用域使用。
    /// 文件工具仍使用启动工作区 [`App::cwd`]（与 print 模式一致）。
    pub fn project_cwd(&self) -> std::path::PathBuf {
        session_project_cwd(self.session.as_ref(), &self.cwd)
    }

    /// Populate the editor history from session user messages.
    /// Extracts user message texts (excluding system stop notifications)
    /// and adds them in chronological order so Up-arrow recalls previous prompts.
    fn populate_editor_history_from_messages(&mut self, messages: &[yoagent::types::AgentMessage]) {
        for msg in messages {
            if crate::agent::types::message_is_user(msg)
                && !crate::agent::types::message_is_system_stop(msg)
            {
                let text = crate::agent::types::message_text(msg);
                self.editor.borrow_mut().editor.add_to_history(&text);
            }
        }
    }

    /// Clear all transient session state when switching to a new session.
    pub fn clear_session_state(&mut self) {
        self.chat_container.borrow_mut().clear();
        self.pending_section.borrow_mut().set_lines(vec![]);
        self.streaming_component = None;
        self.pending_tools.clear();
        self.tool_call_start_times.clear();
        self.pending_submit = None;
        self.pending_preloaded_msgs = None;
        // 丢弃后台剪贴板读取；channel 缓冲中的 TempImageFile 会自行清理。
        self.pending_image_paste = None;
        // 跨会话不保留未投递的 steer。
        self.pending_steers.drain();
        self.recovery = crate::agent::recovery::RecoveryState::default();
        self.recovery_submission = false;
        self.saved_queued_msgs.clear();
        self.pending_overflow_compact = false;
        self.pending_agent_rebuild = false;
        self.overflow_recoveries = 0;
        self.overflow_retry_submission = false;
        self.stop_requested.store(false, Ordering::Relaxed);
        self.stationarity.reset();
        self.coding_state.reset();
        // 检查点属于被替换掉的会话，不能跨会话撤销。
        crate::builtin::checkpoint::clear();
        // goal 状态不跨会话：v1 只保留在当前会话的内存中。
        crate::agent::ui::app::goal::clear_goal(self);
    }

    /// Rebuild chat and agent messages from the current session context.
    pub fn rebuild_from_session_context(&mut self) {
        if let Some(ref agent_session) = self.session {
            let context = agent_session.session().build_context();
            {
                let mut chat = self.chat_container.borrow_mut();
                rebuild_chat_from_messages(
                    &mut chat,
                    &context.messages,
                    &self.cwd.to_string_lossy(),
                    self.hide_thinking,
                    self.collapse_tool_output,
                    &self.extensions,
                );
            }
            if let Some(ref mut agent) = self.agent {
                agent.replace_messages(context.messages.clone());
            }
            // Refresh editor history from the new branch's user messages.
            self.populate_editor_history_from_messages(&context.messages);
        }
    }

    /// Record a model change in the session and update the footer's active model.
    pub fn record_model_change(&mut self, model: &str) {
        if let Some(ref mut agent_session) = self.session {
            agent_session.on_model_change(&self.current_provider, model);
        }
        self.footer
            .borrow_mut()
            .set_active_model(self.current_provider.clone(), model);
    }

    /// Reload the provider registry from disk.
    pub fn refresh_registry(&mut self) {
        match provider::ProviderRegistry::load(&provider::get_agent_dir()) {
            Ok(new_reg) => self.registry = Arc::new(new_reg),
            Err(e) => {
                self.status_text = Some(format!("刷新模型注册表失败：{}", e));
            }
        }
    }

    /// Whether the current model accepts image input; unknown models are
    /// treated as supporting it so a missing catalog entry never blocks work.
    pub fn model_supports_images(&self) -> bool {
        self.registry
            .resolve(&self.model, Some(&self.current_provider))
            .map(|r| {
                r.input_modalities
                    .iter()
                    .any(|m| m.eq_ignore_ascii_case("image"))
            })
            .unwrap_or(true)
    }

    /// Propagate `hide_thinking` to all chat container children and the streaming component.
    pub fn propagate_hide_thinking(&mut self) {
        let hide = self.hide_thinking;
        {
            let mut chat = self.chat_container.borrow_mut();
            for child in chat.children_mut().iter_mut() {
                child.set_hide_thinking(hide);
            }
        }
        if let Some(weak) = self.streaming_component.as_ref().and_then(|w| w.upgrade()) {
            weak.borrow_mut().set_hide_thinking(hide);
        }
    }

    /// Switch to a different session: open the file, clear state, rebuild chat.
    pub fn switch_to_session(&mut self, new_session: AgentSession) {
        self.notify_session_end("switch");
        let old_project_cwd = self.project_cwd();
        let started_at = new_session.session().created_at().to_string();
        let ctx = new_session.session().build_context();
        self.clear_session_state();
        rebuild_chat_from_messages(
            &mut self.chat_container.borrow_mut(),
            &ctx.messages,
            &self.cwd.to_string_lossy(),
            self.hide_thinking,
            self.collapse_tool_output,
            &self.extensions,
        );
        self.footer
            .borrow_mut()
            .refresh_from_session(new_session.session());

        // Populate editor history from the new session's user messages.
        self.populate_editor_history_from_messages(&ctx.messages);

        self.session = Some(new_session);
        self.agent = None;
        // 切换会话后同步扩展持有的 session_dir 与项目 cwd：/history、
        // session_search、记忆工具与 MCP 配置都必须跟随新会话。
        let session_dir = self
            .session
            .as_ref()
            .map(|s| s.session_dir().to_path_buf())
            .filter(|dir| !dir.as_os_str().is_empty());
        let project_cwd = self.project_cwd();
        for ext in &mut self.extensions {
            ext.set_cwd(&project_cwd);
            if let Some(ref dir) = session_dir {
                ext.set_session_dir(dir);
            }
        }
        if project_cwd != old_project_cwd {
            // 跨项目切换：让 MCP 等扩展重新读取新项目的配置。
            for ext in &self.extensions {
                ext.on_session_start("reload");
            }
        }
        // 新会话需要新的记忆快照与术语块（条目不跨会话复用）。
        self.refresh_session_prefix();
        // Refresh the frozen prompt timestamp (and prompt) for this session.
        self.prompt_started_at = started_at;
        super::overlays::refresh_agent_config(self);
    }
}

/// `/reload` 后是否应在当前循环丢弃旧 Agent：必须已标记且没有流式回合。
fn should_rebuild_agent(pending: bool, is_streaming: bool) -> bool {
    pending && !is_streaming
}

/// 把新模型的上下文窗口写回召回快照配置并返回新的单条开销上界。
/// 条目与 `snapshot_at` 不动；模型切换本身已经会重建 Agent。
fn update_recall_window(
    recall: &mut crate::provider::openai_compat::MemoryRecall,
    window_tokens: usize,
) -> u64 {
    recall.config.context_window_tokens = window_tokens;
    recall.config.overhead_tokens_per_user()
}

/// 从会话记录解析项目 cwd；没有会话或 cwd 为空时回退到启动工作区。
fn session_project_cwd(
    session: Option<&AgentSession>,
    fallback: &std::path::Path,
) -> std::path::PathBuf {
    session
        .map(|s| std::path::PathBuf::from(s.session().cwd()))
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| fallback.to_path_buf())
}

/// 睡眠 `ms` 毫秒，被信号打断时按剩余时间重试。
///
/// 用 POSIX `poll`（`nfds = 0` 时等价于一次纯超时等待）而不是 `nanosleep`：
/// `poll` 在 Linux 和 macOS 上都可用，不受 `libc::ppoll`（仅 Linux）限制，
/// 而且不修改信号掩码——原实现用 `sigfillset` 在整个睡眠期间屏蔽了
/// SIGWINCH/SIGTERM，反而把窗口变化与退出信号挡在循环之外。
fn sleep_ms(ms: u64) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(ms);
    loop {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            return;
        }
        // poll 的 timeout 是 c_int 毫秒；至少取 1ms，避免剩余不足 1ms 时
        // as_millis() 截断成 0 而变成忙等。
        let timeout_ms = (remaining.as_millis().max(1)).min(i32::MAX as u128) as i32;
        let ready = unsafe {
            // SAFETY: nfds = 0 且 fds 为 NULL 时 poll 只等待超时，
            // 不解引用任何指针。
            libc::poll(std::ptr::null_mut(), 0, timeout_ms)
        };
        if ready >= 0 {
            return;
        }
        // 只剩 EINTR 需要重试；其它错误也直接返回，避免死循环。
        if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return;
        }
    }
}

/// Run the interactive UI.
pub async fn run(config: AppConfig, session: AgentSession) -> anyhow::Result<()> {
    // Initialize theme system from saved settings (falls back to dark).
    crate::agent::ui::theme::init_theme(config.settings.theme.as_deref(), false);

    let mut term = ProcessTerminal::new();
    let mut stdout = std::io::stdout();

    term.start(&mut stdout)?;
    term.hide_cursor(&mut stdout)?;
    term.set_color_scheme_notifications(&mut stdout, true)?;
    crate::tui::terminal::start_stdin_reader();

    let mut tui = TUI::new();
    tui.set_clear_on_shrink(false);
    let mut app = App::new(config, session);

    // Focus the editor so it emits the cursor marker for Screen tracking
    {
        let editor_rc = app.editor.clone();
        tui.register_editor_focus(Box::new(move |focused| {
            editor_rc.borrow_mut().editor.set_focused(focused);
        }));
    }
    tui.register_cursor_callback(Box::new(move |visible| {
        use std::io::Write;
        if visible {
            let _ = write!(std::io::stdout(), "\x1b[?25h");
        } else {
            let _ = write!(std::io::stdout(), "\x1b[?25l");
        }
        let _ = std::io::stdout().flush();
    }));
    tui.set_focus(crate::tui::FocusTarget::Editor);

    // Set up the component tree in TUI.root
    tui.add_child(std::boxed::Box::new(Spacer::new(1)));
    tui.add_child(std::boxed::Box::new(RcRefCellComponent(
        app.header.clone() as Rc<RefCell<dyn Component>>
    )));
    tui.add_child(std::boxed::Box::new(Spacer::new(1)));
    tui.add_child(std::boxed::Box::new(RcRefCellComponent(
        app.chat_container.clone() as Rc<RefCell<dyn crate::tui::Component>>,
    )));
    tui.add_child(std::boxed::Box::new(RcRefCellComponent(
        app.pending_section.clone() as Rc<RefCell<dyn crate::tui::Component>>,
    )));
    tui.add_child(std::boxed::Box::new(RcRefCellComponent(
        app.status_section.clone() as Rc<RefCell<dyn crate::tui::Component>>,
    )));
    tui.add_child(std::boxed::Box::new(RcRefCellComponent(
        app.working_section.clone() as Rc<RefCell<dyn crate::tui::Component>>,
    )));
    tui.add_child(std::boxed::Box::new(Spacer::new(1)));
    tui.add_child(std::boxed::Box::new(EditorComponent(app.editor.clone())));
    tui.add_child(std::boxed::Box::new(FooterComponent(app.footer.clone())));

    // Initialize editor border color
    app.editor.borrow_mut().update_border_color(
        app.thinking_level.as_deref(),
        &app.theme as &dyn crate::tui::Theme,
    );

    let mut cols: u16 = 80;
    let mut rows: u16 = 24;
    let mut dirty = true;

    loop {
        // Drain agent events FIRST
        let mut had_event = false;
        while let Ok(event) = app.event_rx.try_recv() {
            handle_agent_event(&mut app, event);
            had_event = true;
        }
        if had_event {
            dirty = true;
        }

        // Drain terminal events
        loop {
            match terminal::try_recv_terminal_event() {
                Some(terminal::TerminalEvent::Key(key)) => {
                    if key.kind == KeyEventKind::Release {
                        continue;
                    }
                    if !tui.route_input(&key) {
                        handle_input(&mut app, &mut tui, &mut term, &key);
                    }
                }
                Some(terminal::TerminalEvent::Paste(content)) => {
                    if !tui.route_paste(&content) {
                        app.editor.borrow_mut().editor.handle_paste(&content);
                    }
                }
                Some(terminal::TerminalEvent::Resize(w, h)) => {
                    app.editor.borrow_mut().editor.set_terminal_rows(h as usize);
                    tui.set_dimensions(w as usize, h as usize);
                }
                None => break,
            }
            dirty = true;
        }

        // Check pending scoped model changes
        if let Some(ids) = app.pending_scoped_ids.borrow_mut().take() {
            let auth_count = app.registry.list_authenticated_model_ids().len();
            if ids.is_empty() || ids.len() >= auth_count {
                app.scoped_model_ids = None;
            } else {
                app.scoped_model_ids = Some(ids);
            }
            dirty = true;
        }

        // Check pending settings changes from SettingsSelector
        {
            let change = app.pending_settings_change.borrow_mut().take();
            if let Some((id, new_value)) = change {
                apply_settings_change(&mut app, &id, &new_value);
                dirty = true;
            }
        }

        // Flush pending label changes from tree selector to session
        if tui.has_overlays() {
            let changes = app
                .pending_label_changes
                .borrow_mut()
                .drain(..)
                .collect::<Vec<_>>();
            for (entry_id, label) in changes {
                if let Some(ref mut session) = app.session {
                    let _ = session
                        .session_mut()
                        .append_label_change(&entry_id, label.as_deref());
                }
            }
            // label 只改内存条目：立即落盘，避免打完标注就退出时丢失。
            if let Some(ref mut session) = app.session {
                session.ensure_flushed();
            }
        }

        // Check overlay result signal
        if tui.has_overlays() {
            let result = app.overlay_result_signal.borrow_mut().take();
            if let Some(result) = result {
                tui.pop_overlay();
                match result {
                    OverlayResult::ModelSelected(full_id) => {
                        if !full_id.is_empty() {
                            let (provider, model_id) = full_id
                                .split_once('/')
                                .map(|(p, m)| (p.to_string(), m.to_string()))
                                .unwrap_or_else(|| (String::new(), full_id.clone()));
                            // 统一入口：同步设置、压缩配置、页脚、工具能力并重建 Agent。
                            crate::agent::ui::app::handlers::switch_model(
                                &mut app, &provider, &model_id,
                            );
                            // 新模型提供了多个思考档位时，让用户选择。
                            if crate::agent::ui::app::handlers::available_thinking_levels(&app)
                                .len()
                                > 1
                            {
                                crate::agent::ui::app::overlays::open_thinking_selector(
                                    &mut app, &mut tui,
                                );
                            }
                        }
                    }
                    OverlayResult::ThinkingLevelSelected(level) => {
                        app.thinking_level = Some(level.clone());
                        app.editor.borrow_mut().update_border_color(
                            Some(level.as_str()),
                            &app.theme as &dyn crate::tui::Theme,
                        );
                        app.footer
                            .borrow_mut()
                            .set_thinking_level(Some(level.clone()));
                        app.settings.set_default_thinking_level(Some(level.clone()));
                        if let Err(e) = app.settings.save() {
                            app.status_text = Some(format!("保存思考档位失败：{}", e));
                        } else {
                            app.status_text = Some(format!("思考档位：{}", level));
                        }
                        if let Some(ref mut session) = app.session {
                            session.on_thinking_level_change(&level);
                        }
                    }
                    OverlayResult::ScopedModelsAccepted(ids) => match ids {
                        Some(ids)
                            if !ids.is_empty()
                                && ids.len()
                                    < app.registry.list_authenticated_model_ids().len() =>
                        {
                            app.scoped_model_ids = Some(ids.clone());
                            app.settings.set_enabled_models(Some(ids));
                            if let Err(e) = app.settings.save() {
                                app.status_text =
                                    Some(format!("Failed to save model scope: {}", e));
                            } else {
                                app.status_text = Some("模型范围已保存到设置".into());
                            }
                        }
                        _ => {
                            app.scoped_model_ids = None;
                            app.settings.set_enabled_models(None);
                            if let Err(e) = app.settings.save() {
                                app.status_text =
                                    Some(format!("Failed to save model scope: {}", e));
                            } else if ids.is_some() {
                                app.status_text = Some("模型范围已保存到设置".into());
                            }
                        }
                    },
                    OverlayResult::ScopedModelsCancelled => {}
                    OverlayResult::ImportConfirmed(path) => {
                        let result = (|| -> Result<PathBuf, String> {
                            let resolved = crate::builtin::resolve_path(&path, &app.cwd);
                            if !resolved.exists() {
                                return Err(format!("File not found: {}", resolved.display()));
                            }
                            let session_dir = app
                                .session
                                .as_ref()
                                .map(|s| s.session_dir().to_path_buf())
                                .unwrap_or_else(|| {
                                    crate::agent::session::get_default_session_dir(&app.cwd)
                                });
                            std::fs::create_dir_all(&session_dir)
                                .map_err(|e| format!("Failed to create session dir: {}", e))?;
                            let dest = session_dir.join(
                                resolved
                                    .file_name()
                                    .unwrap_or_else(|| std::ffi::OsStr::new("session.jsonl")),
                            );
                            if dest != resolved {
                                std::fs::copy(&resolved, &dest)
                                    .map_err(|e| format!("Failed to copy session file: {}", e))?;
                            }
                            let agent_session = crate::agent::AgentSession::open(
                                &dest,
                                Some(&session_dir),
                                Some(&app.cwd),
                            );
                            app.working.stop();
                            app.status_text = None;
                            app.switch_to_session(agent_session);
                            Ok(dest)
                        })();

                        match result {
                            Ok(path) => {
                                show_status(
                                    &mut app,
                                    format!(
                                        "✓ Imported and switched to session: {}",
                                        crate::builtin::shorten_path(&path.to_string_lossy())
                                    ),
                                );
                            }
                            Err(msg) => {
                                show_status(&mut app, format!("✗ {}", msg));
                            }
                        }
                    }
                    OverlayResult::ImportCancelled => {
                        show_status(&mut app, "已取消导入。");
                    }
                    OverlayResult::ForkMessageSelected(entry_id) => {
                        let source_path = app
                            .session
                            .as_ref()
                            .and_then(|s| s.session().session_file());
                        let session_dir =
                            app.session.as_ref().map(|s| s.session_dir().to_path_buf());
                        let cwd = app.cwd.clone();

                        match (source_path, session_dir) {
                            (Some(source), Some(ref target_dir)) => {
                                match crate::agent::session::fork_session(
                                    source,
                                    target_dir,
                                    &cwd,
                                    Some(&entry_id),
                                    None,
                                ) {
                                    Ok(new_id) => {
                                        let dir_entries = std::fs::read_dir(target_dir).ok();
                                        let new_path = dir_entries.and_then(|entries| {
                                            entries
                                                .flatten()
                                                .find(|e| {
                                                    let filename = e.file_name();
                                                    filename.to_string_lossy().contains(&new_id)
                                                })
                                                .map(|e| e.path())
                                        });

                                        match new_path {
                                            Some(ref path) => {
                                                let new_session = crate::agent::AgentSession::open(
                                                    path,
                                                    Some(target_dir.as_path()),
                                                    Some(&cwd),
                                                );
                                                app.switch_to_session(new_session);

                                                let styled = app.theme.fg(
                                                    "accent",
                                                    &format!(
                                                        "✓ Forked session: {}",
                                                        path.display()
                                                    ),
                                                );
                                                chat_add(
                                                    &mut app,
                                                    std::boxed::Box::new(Text::new(
                                                        styled, 1, 1, None,
                                                    )),
                                                );
                                            }
                                            None => {
                                                let msg = format!(
                                                    "Fork created but new file not found: {}",
                                                    new_id
                                                );
                                                show_status(&mut app, msg);
                                            }
                                        }
                                    }
                                    Err(e) => {
                                        let msg = format!("Fork failed: {}", e);
                                        show_status(&mut app, msg.clone());
                                    }
                                }
                            }
                            _ => {
                                let msg = "当前没有可创建分支的会话".to_string();
                                show_status(&mut app, msg.clone());
                            }
                        }
                    }
                    OverlayResult::ForkCancelled => {}
                    OverlayResult::Dismiss => {}
                    OverlayResult::TreeNavigateTo(entry_id) => {
                        let current_leaf =
                            app.session.as_ref().and_then(|s| s.session().get_leaf_id());
                        if current_leaf.as_deref() == Some(&entry_id) {
                            app.status_text = Some("已在该位置".to_string());
                        } else {
                            show_summarization_prompt(&mut app, &mut tui, &entry_id);
                        }
                    }
                    OverlayResult::TreeCancelled => {}
                    OverlayResult::TreeSummarizeChoice {
                        entry_id,
                        summarize,
                        custom_instructions,
                    } => {
                        if summarize {
                            if let Some(ref mut session) = app.session {
                                match session
                                    .set_branch(&entry_id, custom_instructions.as_deref())
                                    .await
                                {
                                    Ok(_) => {
                                        app.status_text = Some("已跳转到所选位置".to_string());
                                        app.rebuild_from_session_context();
                                    }
                                    Err(e) => {
                                        app.status_text = Some(format!("导航错误：{}", e));
                                    }
                                }
                            }
                        } else {
                            if let Some(ref mut session) = app.session {
                                match session.session_mut().set_leaf_id(&entry_id) {
                                    Ok(_) => {
                                        app.status_text =
                                            Some("已导航到所选位置（无摘要）".to_string());
                                        app.rebuild_from_session_context();
                                    }
                                    Err(e) => {
                                        app.status_text = Some(format!("导航错误：{}", e));
                                    }
                                }
                            }
                        }
                    }
                    OverlayResult::TreeReopen(_entry_id) => {
                        open_tree_selector(&mut app, &mut tui);
                    }
                }
                dirty = true;
            }
        }

        // Re-drain agent events that arrived during terminal event processing
        while let Ok(event) = app.event_rx.try_recv() {
            handle_agent_event(&mut app, event);
            dirty = true;
        }

        // Recover Agent state BEFORE submitting any new prompt or running auto-compact
        if app.forward_handle.as_ref().is_some_and(|h| h.is_finished()) {
            app.forward_handle.take();
            if let Some(ref mut agent) = app.agent {
                agent.finish().await;
            }
        }

        // `/reload` 后旧 Agent 仍持有旧系统提示/工具/召回快照；空闲时丢弃，
        // 下一次提交会按当前配置重建。
        if should_rebuild_agent(app.pending_agent_rebuild, app.is_streaming) {
            // 丢弃旧 Agent 前保留已入队的 steer/follow-up 消息，下一回合重发。
            super::handlers::reconcile_pending_steers(&mut app);
            if let Some(ref agent) = app.agent {
                app.saved_queued_msgs.extend(agent.take_steering_queue());
                app.saved_queued_msgs.extend(agent.take_follow_up_queue());
            }
            app.agent = None;
            app.pending_agent_rebuild = false;
        }

        // Handle pending agent submission (async)
        if !app.is_streaming
            && let Some(text) = app.pending_submit.take()
        {
            let preloaded = app.pending_preloaded_msgs.take();
            start_agent_loop(&mut app, text, preloaded).await;
            dirty = true;
        }

        // Handle pending manual compaction (async)
        if let Some(custom_instructions) = app.pending_compact.take() {
            handle_compact_command(&mut app, custom_instructions).await;
            dirty = true;
        }

        // 上下文溢出：先压缩再重发本轮，而不是把错误直接展示给用户。
        if app.pending_overflow_compact {
            app.pending_overflow_compact = false;
            handle_overflow_recovery(&mut app).await;
            dirty = true;
        }

        // Pi-compatible: auto-compaction check after agent ends
        if app.pending_auto_compact {
            app.pending_auto_compact = false;
            handle_auto_compact(&mut app).await;
            dirty = true;
        }

        // Stop 闸门续跑：放在压缩之后，避免压缩与新回合交错。
        if !app.is_streaming
            && let Some(reason) = app.pending_stop_gate.take()
        {
            app.stop_gate_submission = true;
            app.pending_submit = Some(reason);
            dirty = true;
        }

        // Goal supervisor：所有其它续跑/压缩都处理完之后，验证或提交下一轮。
        if super::goal::handle_goal_step(&mut app) {
            dirty = true;
        }

        // 后台剪贴板读取结果（不阻塞主循环）。
        if let Some(paste_result) = app.pending_image_paste.as_ref().map(|rx| rx.try_recv()) {
            match paste_result {
                Ok(result) => {
                    app.pending_image_paste = None;
                    super::command_handlers::finish_clipboard_paste(&mut app, result);
                    dirty = true;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    app.pending_image_paste = None;
                    show_status(&mut app, "剪贴板读取线程异常退出。".to_string());
                    dirty = true;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }

        // Handle pending command results that need TUI access
        if let Some(result) = app.pending_command_result.take() {
            match result {
                CommandResult::ShowHelp => {
                    show_help_overlay(&mut app, &mut tui);
                }
                CommandResult::OpenSessionSelector => {
                    let mut picker = crate::agent::ui::components::SessionPicker::new();
                    let session_dir = app.session.as_ref().map(|s| s.session_dir().to_path_buf());
                    picker.load_sessions_with_cwd(Some(&app.cwd), session_dir.as_deref());
                    app.session_picker = Some(picker);
                    app.status_text = None;
                }
                CommandResult::OpenModelSelector => {
                    open_model_selector(&mut app, &mut tui);
                }
                CommandResult::OpenSettings => {
                    open_settings(&mut app, &mut tui);
                }
                CommandResult::OpenExtensions => {
                    open_extensions_selector(&mut app, &mut tui);
                }
                CommandResult::ScopedModels => {
                    open_scoped_models_selector(&mut app, &mut tui);
                }
                CommandResult::ImportSession { path } => {
                    let resolved = crate::builtin::resolve_path(&path, &app.cwd);
                    if !resolved.exists() {
                        show_status(
                            &mut app,
                            format!("✗ File not found: {}", resolved.display()),
                        );
                    } else {
                        let display_path = resolved.display().to_string();
                        let signal = app.overlay_result_signal.clone();
                        let path_for_confirm = path.clone();
                        let mut confirm =
                            Box::new(crate::agent::ui::components::ConfirmOverlay::new(
                                "导入会话",
                                format!("Replace current session with {}?", display_path),
                            ));
                        confirm.on_confirm({
                            let signal = signal.clone();
                            move || {
                                *signal.borrow_mut() =
                                    Some(OverlayResult::ImportConfirmed(path_for_confirm));
                            }
                        });
                        confirm.on_cancel({
                            let signal = signal.clone();
                            move || {
                                *signal.borrow_mut() = Some(OverlayResult::ImportCancelled);
                            }
                        });
                        tui.show_overlay(confirm, Default::default());
                    }
                }
                CommandResult::SessionTree => {
                    open_tree_selector(&mut app, &mut tui);
                }
                CommandResult::ForkSession { message_id: None } => {
                    let user_messages: Vec<
                        crate::agent::ui::components::fork_selector::UserMessageItem,
                    > = app
                        .session
                        .as_ref()
                        .map(|s| {
                            s.session()
                                .get_entries()
                                .iter()
                                .filter_map(|entry| {
                                    if let Some(llm_msg) = entry.message.as_llm() {
                                        if llm_msg.role() == "user" {
                                            Some((
                                                entry.id.clone(),
                                                yoagent::types::AgentMessage::Llm(llm_msg.clone()),
                                            ))
                                        } else {
                                            None
                                        }
                                    } else {
                                        None
                                    }
                                })
                                .enumerate()
                                .map(|(i, (id, msg))| {
                                    crate::agent::ui::components::fork_selector::UserMessageItem {
                                        id,
                                        text: crate::agent::types::message_text(&msg),
                                        index: i,
                                        total: 0,
                                    }
                                })
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default();

                    let total = user_messages.len();
                    let user_messages: Vec<_> = user_messages
                        .into_iter()
                        .map(|mut m| {
                            m.total = total;
                            m
                        })
                        .collect();

                    if user_messages.is_empty() {
                        show_status(&mut app, "没有可供 fork 的消息".to_string());
                    } else {
                        let signal_select = app.overlay_result_signal.clone();
                        let signal_cancel = app.overlay_result_signal.clone();
                        let mut selector =
                            crate::agent::ui::components::fork_selector::ForkSelector::new(
                                user_messages,
                            );
                        selector.on_select = Some(Box::new(move |entry_id| {
                            *signal_select.borrow_mut() =
                                Some(OverlayResult::ForkMessageSelected(entry_id));
                        }));
                        selector.on_cancel = Some(Box::new(move || {
                            *signal_cancel.borrow_mut() = Some(OverlayResult::ForkCancelled);
                        }));
                        tui.show_positioned_overlay(
                            Box::new(selector),
                            crate::tui::OverlayPosition::Bottom,
                        );
                    }
                }
                CommandResult::SessionSwitched { path } => {
                    // Derive session_dir from the session file's parent directory
                    // so that subsequent /resume calls find sessions in the right place.
                    let session_dir = path.parent().map(|p| p.to_path_buf());
                    let new_session = crate::agent::AgentSession::open(
                        &path,
                        session_dir.as_deref(),
                        Some(&app.cwd),
                    );
                    app.switch_to_session(new_session);
                    show_status(&mut app, format!("已切换到会话：{}", path.display()));
                }
                _ => {}
            }
            dirty = true;
        }

        // Poll async invalidation receivers (edit tool preview, etc.)
        app.invalidate_rxs.retain_mut(|rx| {
            if rx.try_recv().is_ok() {
                dirty = true;
                true
            } else {
                !rx.is_closed()
            }
        });

        // Check terminal size only when we're about to render
        if dirty && let Ok((w, h)) = term.size() {
            app.editor.borrow_mut().editor.set_terminal_rows(h as usize);
            cols = w;
            rows = h;
        }

        // Tick the working indicator
        if app.working.tick() {
            dirty = true;
        }

        // Tick active tool timers (bash elapsed display)
        let mut tools_to_remove: Vec<String> = Vec::new();
        for (id, weak) in app.pending_tools.iter() {
            if let Some(comp) = weak.upgrade() {
                if comp.borrow_mut().tick_timer() {
                    dirty = true;
                }
            } else {
                tools_to_remove.push(id.clone());
            }
        }
        for id in tools_to_remove {
            app.pending_tools.remove(&id);
        }

        // Compose and render only when state has changed.
        // On render error, quit gracefully instead of early-returning
        // (which skips terminal cleanup and leaves it in raw mode).
        if dirty {
            compose_ui(&mut app, cols as usize);
            tui.set_dimensions(cols as usize, rows as usize);
            if let Err(e) = tui.render(cols as usize, rows as usize, &mut stdout) {
                eprintln!("render error: {e}");
                app.should_quit = true;
            }
            dirty = false;
        }

        // Loop pacing: bounded wait, retried on signals so the cadence holds.
        let ms = if dirty || app.is_streaming || app.working.active {
            16
        } else {
            50
        };
        sleep_ms(ms);

        app.status_text = None;

        if app.should_quit {
            break;
        }
    }

    // 退出前清理后台任务，避免留下孤儿进程组。
    crate::builtin::tasks::kill_all();
    app.notify_session_end("quit");

    tui.finalize(&mut stdout)?;
    term.set_color_scheme_notifications(&mut stdout, false)?;
    term.show_cursor(&mut stdout)?;
    term.stop(&mut stdout)?;

    // 会话结束钩子/记忆加载的告警在终端恢复后输出，避免被最后一次
    // 重绘或 raw mode 吞掉（OCR review）。
    if let Some(warnings) = super::agent::pending_hook_warnings() {
        eprintln!("{warnings}");
    }

    Ok(())
}

#[cfg(test)]
mod project_cwd_tests {
    use super::{session_project_cwd, should_rebuild_agent, sleep_ms, update_recall_window};

    /// macOS 移植回归：循环节拍必须走 POSIX `poll`，不能被 `ppoll`（Linux 专属）
    /// 卡住编译，也不能在零时长时空转。
    #[test]
    fn sleep_ms_waits_and_handles_zero() {
        let start = std::time::Instant::now();
        sleep_ms(0);
        assert!(
            start.elapsed() < std::time::Duration::from_millis(50),
            "零时长必须立即返回"
        );

        let start = std::time::Instant::now();
        sleep_ms(60);
        let elapsed = start.elapsed();
        assert!(
            elapsed >= std::time::Duration::from_millis(55),
            "睡眠时长不足：{elapsed:?}"
        );
        assert!(
            elapsed < std::time::Duration::from_millis(400),
            "睡眠明显超出预期（可能被信号反复打断）：{elapsed:?}"
        );
    }

    /// P2-13：项目作用域必须取会话记录的 cwd，而不是启动工作区。
    #[test]
    fn project_cwd_prefers_the_session_cwd() {
        let launch = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let session = crate::agent::AgentSession::in_memory(project.path());

        assert_eq!(
            session_project_cwd(Some(&session), launch.path()),
            project.path()
        );
        assert_eq!(session_project_cwd(None, launch.path()), launch.path());
    }

    /// P1-26：/reload 标记只有在非流式回合才会丢弃旧 Agent。
    #[test]
    fn reload_rebuild_waits_for_idle() {
        assert!(!should_rebuild_agent(false, false));
        assert!(!should_rebuild_agent(false, true));
        assert!(!should_rebuild_agent(true, true));
        assert!(should_rebuild_agent(true, false));
    }

    /// P3-35：模型切换写回窗口，开销与快照配置保持一致。
    #[test]
    fn model_switch_writes_back_recall_window() {
        let mut recall = crate::provider::openai_compat::MemoryRecall {
            entries: Vec::new(),
            config: crate::memory::RecallConfig {
                limit: 4,
                max_chars: 0,
                context_window_tokens: 0,
            },
            snapshot_at: chrono::Local::now(),
        };
        let overhead = update_recall_window(&mut recall, 128_000);
        assert_eq!(recall.config.context_window_tokens, 128_000);
        assert_eq!(recall.config.effective_max_chars(), 25_600);
        assert_eq!(overhead, recall.config.overhead_tokens_per_user());
    }
}
