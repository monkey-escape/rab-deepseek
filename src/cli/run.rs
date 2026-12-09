//! CLI startup orchestration — builds sessions, extensions, tools, and dispatches
//! to interactive or print mode.
//!
//! These functions are called from `src/main.rs` and are placed here so they
//! live in the library crate and are testable.

use std::sync::Arc;

use crate::agent::ui;
use crate::builtin::{bash::BashToolOptions, extension::BuiltinExtension};
use crate::cli::session::resolve_session_arg;
use crate::extension::Extension;
use crate::settings::Settings;
use crate::tui::keybindings::Keybindings;
use yoagent::types::AgentTool as _;

// ── Flag validation ────────────────────────────────────────────

pub fn validate_flag_conflicts(args: &crate::cli::args::CliArgs) {
    let conflicting_flags: Vec<&str> = [
        (args.fork_source.is_some(), "--fork"),
        (args.continue_session, "--continue"),
        (args.resume_session, "--resume"),
        (args.no_session, "--no-session"),
    ]
    .into_iter()
    .filter_map(|(cond, name)| if cond { Some(name) } else { None })
    .collect();

    if args.fork_source.is_some() && conflicting_flags.len() > 1 {
        for f in &conflicting_flags[1..] {
            eprintln!("Error: --fork cannot be combined with {}", f);
        }
        std::process::exit(1);
    }

    if args.session_id.is_some() {
        let mut conflicting: Vec<&str> = Vec::new();
        if args.session_path.is_some() {
            conflicting.push("--session");
        }
        if args.continue_session {
            conflicting.push("--continue");
        }
        if args.resume_session {
            conflicting.push("--resume");
        }
        if args.no_session {
            conflicting.push("--no-session");
        }
        if !conflicting.is_empty() {
            eprintln!(
                "Error: --session-id cannot be combined with {}",
                conflicting.join(", ")
            );
            std::process::exit(1);
        }
    }
}

// ── Session building ───────────────────────────────────────────

pub fn build_session(
    args: &crate::cli::args::CliArgs,
    cwd: &std::path::Path,
    session_dir: Option<&std::path::Path>,
) -> crate::agent::AgentSession {
    // 相对 --session-dir 必须转绝对：--session 解析出的路径是绝对的，
    // 若目录保持相对，flush 里 existing.parent() 比较会失败并另建副本。
    let session_dir_owned: Option<std::path::PathBuf> = session_dir.map(|dir| {
        if dir.is_absolute() {
            dir.to_path_buf()
        } else {
            cwd.join(dir)
        }
    });
    let session_dir = session_dir_owned.as_deref();

    if let Some(ref fork_arg) = args.fork_source {
        let resolved = match resolve_session_arg(fork_arg, cwd, session_dir) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("Error: {}", e);
                std::process::exit(1);
            }
        };
        // --fork 的目标目录：显式 --session-dir > 默认目录。
        // 必须在这里解析出来，fork_from 不接受 None（否则 --fork 永远不可用）。
        let sessions_dir = session_dir
            .map(|d| d.to_path_buf())
            .unwrap_or_else(|| crate::agent::session::get_default_session_dir(cwd));
        if let Some(ref sid) = args.session_id {
            let sessions = crate::agent::session::list_sessions(&sessions_dir);
            if sessions.iter().any(|s| s.id == *sid) {
                eprintln!("Session already exists with id '{}'", sid);
                std::process::exit(1);
            }
        }
        match crate::agent::AgentSession::fork_from(
            resolved.path(),
            cwd,
            Some(sessions_dir.as_path()),
        ) {
            Ok(s) => {
                eprintln!("Forked session {}", s.session_id());
                s
            }
            Err(e) => {
                eprintln!("Error: fork failed: {}", e);
                std::process::exit(1);
            }
        }
    } else if args.no_session {
        crate::agent::AgentSession::in_memory(cwd)
    } else if let Some(ref path_or_id) = args.session_path {
        match resolve_session_arg(path_or_id, cwd, session_dir) {
            Ok(resolved) => {
                if let Some(session_cwd) = resolved.cwd() {
                    let resolved_cwd = std::path::Path::new(session_cwd);
                    if resolved_cwd != cwd {
                        eprintln!("Warning: session from different project: {}", session_cwd);
                        eprintln!("使用 --fork 将其 fork 到当前目录。");
                    }
                }
                let path = resolved.path().to_path_buf();
                // 未显式指定 --session-dir 时，会话文件所在目录即 session_dir，
                // 否则归档压缩会因 session_dir 缺失而静默退化。
                crate::agent::AgentSession::open(&path, session_dir.or(path.parent()), Some(cwd))
            }
            Err(e) => {
                eprintln!("Error: {}", e);
                std::process::exit(1);
            }
        }
    } else if args.resume_session || args.continue_session {
        crate::agent::AgentSession::continue_recent(cwd, session_dir)
    } else if let Some(ref sid) = args.session_id {
        let sessions_dir = session_dir
            .map(|d| d.to_path_buf())
            .unwrap_or_else(|| crate::agent::session::get_default_session_dir(cwd));
        let sessions = crate::agent::session::list_sessions(&sessions_dir);
        let existing = sessions.iter().find(|s| s.id == *sid);
        if let Some(s) = existing {
            // 传已解析的 sessions_dir，否则 archive 压缩会因为 session_dir
            // 缺失而静默退化为 LLM 摘要。
            crate::agent::AgentSession::open(&s.path, Some(sessions_dir.as_path()), Some(cwd))
        } else {
            crate::agent::AgentSession::create(cwd, Some(sessions_dir.as_path()))
        }
    } else {
        crate::agent::AgentSession::create(cwd, session_dir)
    }
}

// ── Keybindings ────────────────────────────────────────────────

pub fn load_keybindings() -> Keybindings {
    let mut keybindings = Keybindings::with_defaults();
    if let Some(home) =
        directories::BaseDirs::new().map(|d| d.home_dir().join(".rab").join("keybindings.json"))
        && home.exists()
    {
        match Keybindings::load(&home) {
            Ok(custom) => keybindings.merge(custom),
            Err(e) => eprintln!("Warning: failed to load keybindings: {}", e),
        }
    }
    keybindings
}

// ── Extension building ─────────────────────────────────────────

pub fn build_builtin_extension(
    cwd: &std::path::Path,
    available_models: &[String],
    provider_models: &[(String, String)],
    settings: &Settings,
    supports_images: bool,
    session_dir: Option<&std::path::Path>,
) -> BuiltinExtension {
    let builtin_ext = BuiltinExtension::new(cwd.to_path_buf());
    builtin_ext.set_available_models(available_models.to_vec());
    builtin_ext.set_provider_models(provider_models.to_vec());

    let bash_options = BashToolOptions {
        command_prefix: settings.shell_command_prefix.clone(),
        shell_path: settings.shell_path.clone(),
        operations: None,
    };
    let builtin_ext = match session_dir {
        Some(dir) => builtin_ext.with_session_dir(dir),
        None => builtin_ext,
    };
    builtin_ext
        .with_bash_options(bash_options)
        .with_memory_proactive(settings.memory_proactive().to_string())
        .with_memory_stale_days(settings.memory_stale_after_days())
        .with_image_support(supports_images)
}

/// Build all non-builtin extensions (async, used at initial startup).
pub async fn build_extensions(
    cwd: &std::path::Path,
    agent_dir: &std::path::Path,
    settings: &Settings,
) -> Vec<Box<dyn Extension>> {
    let mut extensions: Vec<Box<dyn Extension>> = Vec::new();

    let file_search_ext =
        crate::extensions::file_search::FileSearchExtension::new(cwd.to_path_buf());
    extensions.push(Box::new(file_search_ext));

    match crate::extensions::web::WebExtension::new(settings) {
        Ok(web_ext) => extensions.push(Box::new(web_ext)),
        Err(err) => eprintln!("warning: web 工具未启用：{err}"),
    }

    let mcp_ext = crate::extensions::mcp::McpExtension::from_cwd(cwd);
    mcp_ext.restore_cache().await;
    mcp_ext.bootstrap_direct_tools().await;
    extensions.push(Box::new(mcp_ext));

    // Tree-sitter extension (native crate grammars, enabled by default).
    #[cfg(feature = "tree-sitter")]
    {
        let ts_ext = crate::extensions::tree_sitter::TreeSitterExtension::new();
        extensions.push(Box::new(ts_ext));
    }

    // Script extensions
    for ext in crate::extensions::script::load_script_extensions(agent_dir, cwd) {
        extensions.push(ext);
    }

    extensions
}

/// Rebuild all extensions synchronously for /reload.
///
/// Includes the builtin extension at position 0. Delegates to
/// [`build_extensions`] for all non-builtin extensions via `block_on`.
pub fn rebuild_extensions(
    cwd: &std::path::Path,
    agent_dir: &std::path::Path,
    settings: &Settings,
    available_models: &[String],
    provider_models: &[(String, String)],
    supports_images: bool,
    session_dir: Option<&std::path::Path>,
) -> Vec<Box<dyn Extension>> {
    let mut extensions: Vec<Box<dyn Extension>> = Vec::new();

    // Builtin extension (always at front)
    let builtin_ext = build_builtin_extension(
        cwd,
        available_models,
        provider_models,
        settings,
        supports_images,
        session_dir,
    );
    extensions.push(Box::new(builtin_ext));

    // Delegate to the async builder for all other extensions.
    let handle = tokio::runtime::Handle::current();
    for ext in handle.block_on(build_extensions(cwd, agent_dir, settings)) {
        extensions.push(ext);
    }

    extensions
}

// ── Tool assembly ──────────────────────────────────────────────

pub fn build_tools_and_snippets(
    extensions: &[Box<dyn Extension>],
    settings: &Settings,
) -> (
    Vec<crate::agent::ToolSnippet>,
    Vec<String>,
    Vec<Box<dyn yoagent::types::AgentTool>>,
) {
    let all_tools: Vec<crate::extension::ToolDefinition> = extensions
        .iter()
        .filter(|ext| crate::extension::is_extension_enabled(ext.as_ref(), settings))
        .flat_map(|ext| ext.tools())
        .collect();

    let tool_snippets: Vec<crate::agent::ToolSnippet> = all_tools
        .iter()
        .map(|twm| crate::agent::ToolSnippet {
            name: twm.name().to_string(),
            description: twm.snippet.to_string(),
        })
        .collect();

    let tool_guidelines: Vec<String> = all_tools
        .iter()
        .flat_map(|twm| twm.guidelines.iter().copied())
        .map(|s| s.to_string())
        .collect();

    let agent_tools: Vec<Box<dyn yoagent::types::AgentTool>> = all_tools
        .into_iter()
        .map(|twm| Box::new(twm) as Box<dyn yoagent::types::AgentTool>)
        .collect();

    (tool_snippets, tool_guidelines, agent_tools)
}

pub fn register_hooks(extensions: &[Box<dyn Extension>], settings: &Settings) {
    // 注册表是全局且累加的：统一入口会先清空再注册，避免 /reload 或重复调用
    // 让同一个钩子执行多次，也保证 stop/生命周期钩子与工具钩子同步重建。
    crate::extension::install_extension_hooks(
        extensions
            .iter()
            .filter(|ext| crate::extension::is_extension_enabled(ext.as_ref(), settings))
            .map(|ext| ext.as_ref()),
    );
}

// ── Skills loading ─────────────────────────────────────────────

/// Collect directories for a given subdirectory name, walking from agent_dir,
/// home `.agents`, and up the directory tree from cwd.
fn collect_subdirs(
    agent_dir: &std::path::Path,
    cwd: &std::path::Path,
    subdir: &str,
) -> Vec<std::path::PathBuf> {
    let mut dirs = Vec::new();
    dirs.push(agent_dir.join(subdir));
    if let Some(home) = directories::BaseDirs::new().map(|d| d.home_dir().to_path_buf()) {
        dirs.push(home.join(".agents").join(subdir));
    }
    let mut current = Some(cwd.to_path_buf());
    while let Some(dir) = current {
        dirs.push(dir.join(".rab").join(subdir));
        dirs.push(dir.join(".agents").join(subdir));
        current = dir.parent().filter(|p| *p != dir).map(|p| p.to_path_buf());
    }
    dirs
}

pub fn load_skills(
    agent_dir: &std::path::Path,
    cwd: &std::path::Path,
    extensions: &[Box<dyn Extension>],
    settings: &Settings,
) -> (
    Vec<std::path::PathBuf>,
    yoagent::skills::SkillSet,
    Vec<yoagent::skills::Skill>,
) {
    let skill_dirs = collect_subdirs(agent_dir, cwd, "skills");

    let mut skill_set = yoagent::skills::SkillSet::load(&skill_dirs).unwrap_or_default();
    for ext in extensions
        .iter()
        .filter(|ext| crate::extension::is_extension_enabled(ext.as_ref(), settings))
    {
        skill_set.merge(ext.skills());
    }
    let skills = skill_set.skills().to_vec();

    (skill_dirs, skill_set, skills)
}

// ── Prompt templates loading ───────────────────────────────────

pub fn load_prompt_templates(
    agent_dir: &std::path::Path,
    cwd: &std::path::Path,
) -> (
    Vec<std::path::PathBuf>,
    Vec<crate::agent::prompt_templates::PromptTemplate>,
) {
    let prompt_template_dirs = collect_subdirs(agent_dir, cwd, "prompts");
    let templates = crate::agent::prompt_templates::load_prompt_templates(&prompt_template_dirs);
    (prompt_template_dirs, templates)
}

// ── Interactive mode dispatch ──────────────────────────────────

/// 只有 DeepSeek provider（或 resolved 缺失时的默认 DeepSeek 端点）才能
/// 使用 DeepSeek 凭据；不能把 DeepSeek key 发给其它 provider 的 base_url。
fn uses_deepseek_key(resolved: Option<&crate::provider::ResolvedModel>) -> bool {
    resolved.is_none_or(|resolved| resolved.model_config.provider == "deepseek")
}

/// 统一解析 DeepSeek key：ResolvedModel → auth.json → 环境变量。
///
/// 完整兜底仅在 DeepSeek provider（或 resolved 缺失时的默认端点）下生效；
/// 其它 provider 只返回 `ResolvedModel` 里的 key，不做 auth/env 回退。
/// `ResolvedModel` 通常已经包含 auth/env 合并结果；这里再兜底一次，
/// 并统一 trim，避免空字符串或纯空白 key 绕过启动预检。
fn effective_api_key(
    resolved: Option<&crate::provider::ResolvedModel>,
    auth: &crate::provider::auth::AuthStorage,
) -> String {
    let resolved_key =
        crate::provider::auth::normalize_api_key(resolved.map(|resolved| resolved.api_key.clone()));
    if !uses_deepseek_key(resolved) {
        return resolved_key.unwrap_or_default();
    }
    resolved_key
        .or_else(|| auth.api_key("deepseek"))
        .or_else(|| {
            crate::provider::auth::normalize_api_key(std::env::var("DEEPSEEK_API_KEY").ok())
        })
        .unwrap_or_default()
}

#[allow(clippy::too_many_arguments)]
pub async fn run_interactive(
    args: crate::cli::args::CliArgs,
    model: String,
    settings: Settings,
    system_prompt: String,
    extensions: Vec<Box<dyn Extension>>,
    cwd: std::path::PathBuf,
    thinking_level_str: Option<&str>,
    available_models: Vec<String>,
    context_file_names: Vec<String>,
    skills: Vec<yoagent::skills::Skill>,
    skill_dirs: Vec<std::path::PathBuf>,
    agent_dir: std::path::PathBuf,
    prompt_templates: Vec<crate::agent::prompt_templates::PromptTemplate>,
    prompt_template_dirs: Vec<std::path::PathBuf>,
    resolved: Option<crate::provider::ResolvedModel>,
    auth: crate::provider::auth::AuthStorage,
    registry: Arc<crate::provider::ProviderRegistry>,
    session: crate::agent::AgentSession,
    memory_snapshot_at: chrono::DateTime<chrono::Local>,
    terminology_block: Option<String>,
    terminology_warnings: Vec<String>,
) -> anyhow::Result<()> {
    let api_key = effective_api_key(resolved.as_ref(), &auth);
    let provider = resolved
        .as_ref()
        .map(|r| r.model_config.provider.clone())
        .unwrap_or_default();
    if uses_deepseek_key(resolved.as_ref()) {
        crate::provider::auth::require_deepseek_api_key(&api_key)?;
    }

    let config = ui::AppConfig {
        model,
        provider,
        system_prompt,
        memory_snapshot_at,
        terminology_block,
        terminology_warnings,
        extensions,
        cwd,
        thinking_level: thinking_level_str.map(|s| s.to_string()),
        available_models,
        hide_thinking: settings.hide_thinking.unwrap_or(true),
        collapse_tool_output: settings.collapse_tool_output.unwrap_or(true),
        interactive: true,
        settings,
        context_files: context_file_names,
        skills,
        skill_dirs,
        agent_dir,
        prompt_templates,
        prompt_template_dirs,
        api_key,
        registry,
        open_session_picker: args.resume_session,
        initial_images: args.images.iter().map(std::path::PathBuf::from).collect(),
    };
    ui::run(config, session).await
}

// ── Print mode dispatch ────────────────────────────────────────

#[allow(clippy::too_many_arguments)]
pub async fn run_print(
    message: String,
    model: String,
    settings: Settings,
    system_prompt: String,
    agent_tools: Vec<Box<dyn yoagent::types::AgentTool>>,
    resolved: Option<crate::provider::ResolvedModel>,
    auth: crate::provider::auth::AuthStorage,
    registry: Arc<crate::provider::ProviderRegistry>,
    mut agent_session: crate::agent::AgentSession,
    thinking_level: Option<&str>,
    json_output: bool,
    image_paths: Vec<String>,
    memory_snapshot_at: chrono::DateTime<chrono::Local>,
    goal: Option<crate::agent::goal::GoalSpec>,
) -> anyhow::Result<()> {
    let provider = resolved
        .as_ref()
        .map(|r| r.model_config.provider.as_str())
        .unwrap_or("");

    // 图片在启动阶段统一处理；任何一张失败都直接报错，避免发半套附件。
    // --json 模式下仍需先在 stdout 输出标准错误对象，再以非零码退出。
    let images = match crate::util::image::load_image_attachments(&image_paths) {
        Ok(images) => images,
        Err(err) => {
            if json_output {
                crate::cli::print_mode::emit_local_json_error(&model, provider, &err.to_string())?;
            }
            return Err(err);
        }
    };
    for image in &images {
        for hint in &image.hints {
            eprintln!("note: {}: {}", image.path.display(), hint);
        }
    }
    // 会话级召回快照：避免中途记忆变更改写历史消息前缀。
    let recall_config = crate::memory::RecallConfig {
        limit: settings.memory_recall_limit(),
        max_chars: settings.memory_recall_max_chars(),
        context_window_tokens: resolved
            .as_ref()
            .map(|r| r.model_config.context_window as usize)
            .unwrap_or(0),
    };
    // 召回块不写历史，按每条 user 的上界计入压缩阈值。
    agent_session.set_recall_overhead_per_user_tokens(recall_config.overhead_tokens_per_user());
    // 隐藏 loop context 是每请求固定尾部，按上限计入压缩预算。
    agent_session
        .set_loop_context_overhead_tokens(crate::extension::loop_context_overhead_tokens());
    let memory_recall = if recall_config.limit == 0 {
        None
    } else {
        let store = crate::memory::MemoryStore::new(
            agent_session.cwd(),
            &crate::cli::args::get_agent_dir(),
        );
        Some(crate::provider::openai_compat::MemoryRecall::new_at(
            &store,
            recall_config,
            memory_snapshot_at,
        ))
    };

    let api_key = effective_api_key(resolved.as_ref(), &auth);

    let mc = resolved
        .as_ref()
        .map(|r| r.model_config.clone())
        .unwrap_or_else(|| crate::agent::base_model_config(&model));
    let rab_compat = resolved
        .as_ref()
        .map(|r| r.rab_compat.clone())
        .unwrap_or_default();
    let thinking_map = resolved.as_ref().and_then(|r| r.thinking_map.clone());

    // Print-mode equivalents of the TUI info commands (no LLM call).
    let trimmed_message = message.trim();
    let mut local_command: Option<String> = None;
    let mut local_error: Option<String> = None;
    if trimmed_message == "/cache-stats" {
        local_command = Some(crate::agent::session::format_cache_stats(
            agent_session.session(),
            Some(&registry),
        ));
    } else if trimmed_message == "/doctor" {
        local_command = Some(crate::builtin::doctor::format_report(agent_session.cwd()));
    } else if trimmed_message == "/session" || trimmed_message.starts_with("/session ") {
        let sub = trimmed_message
            .strip_prefix("/session")
            .unwrap_or("")
            .trim();
        if sub.is_empty() {
            local_command = Some(crate::agent::session::format_session_info(
                agent_session.session(),
            ));
        } else if let Some(rest) = sub.strip_prefix("prune-images")
            && (rest.is_empty() || rest.chars().next().is_some_and(char::is_whitespace))
        {
            match crate::builtin::session_cmd::parse_prune_images(rest) {
                Ok(parsed) => {
                    match crate::builtin::session_cmd::prune(
                        &mut agent_session,
                        parsed.keep,
                        parsed.dry_run,
                    ) {
                        Ok(report) => {
                            local_command =
                                Some(crate::builtin::session_cmd::format_prune_report(&report));
                        }
                        Err(e) => local_error = Some(e.to_string()),
                    }
                }
                Err(e) => {
                    local_error = Some(format!(
                        "{e}\n用法：/session prune-images [--keep N] [--dry-run]"
                    ));
                }
            }
        } else {
            local_command =
                Some("用法：/session [prune-images [--keep N] [--dry-run]]".to_string());
        }
    } else if trimmed_message == "/history" || trimmed_message.starts_with("/history ") {
        // `--no-session` 没有会话目录，退回当前项目的默认目录。
        let configured = agent_session.session_dir();
        let dir = if configured.as_os_str().is_empty() {
            crate::agent::session::get_default_session_dir(agent_session.cwd())
        } else {
            configured.to_path_buf()
        };
        let args = trimmed_message
            .strip_prefix("/history")
            .unwrap_or("")
            .trim();
        match crate::builtin::session_search::history_command(&dir, args) {
            Ok(output) => local_command = Some(output),
            Err(e) => local_error = Some(e.to_string()),
        }
    } else if trimmed_message == "/memory" || trimmed_message.starts_with("/memory ") {
        // 与会话绑定：--session 打开其它项目的会话时，项目记忆应属该会话而非进程 cwd。
        let store = crate::memory::MemoryStore::new(
            agent_session.cwd(),
            &crate::cli::args::get_agent_dir(),
        );
        let args = trimmed_message.strip_prefix("/memory").unwrap_or("").trim();
        match crate::builtin::memory_cmd::execute(&store, args, settings.memory_stale_after_days())
        {
            Ok(output) => local_command = Some(output),
            Err(e) => local_error = Some(e.to_string()),
        }
    }

    let is_local = local_command.is_some() || local_error.is_some();
    if is_local && !images.is_empty() {
        let msg = "本地命令不接受 --image；请把图片附加给模型消息。";
        if json_output {
            crate::cli::print_mode::emit_local_json_error(&model, provider, msg)?;
        }
        anyhow::bail!(msg);
    }
    if let Some(err) = local_error {
        if json_output {
            crate::cli::print_mode::emit_local_json_error(&model, provider, &err)?;
        }
        return Err(anyhow::anyhow!(err));
    }
    if let Some(output) = local_command {
        if json_output {
            // Keep the `--json` contract: one object in the standard shape.
            crate::cli::print_mode::emit_local_json_result(&model, provider, &output)?;
        } else {
            println!("{}", output);
        }
        return Ok(());
    }

    // 本地 print 命令已经返回；进入模型回合前只对 DeepSeek 做本地 key 预检。
    if uses_deepseek_key(resolved.as_ref())
        && let Err(err) = crate::provider::auth::require_deepseek_api_key(&api_key)
    {
        let msg = err.to_string();
        if json_output {
            crate::cli::print_mode::emit_local_json_error(&model, provider, &msg)?;
        }
        return Err(anyhow::anyhow!(msg));
    }

    agent_session.set_registry(registry);
    // 图片保留策略：压缩后的上下文只保留有限图片，避免每轮重复发送超大 base64。
    if !images.is_empty() {
        let existing = agent_session.context_image_count();
        if let Err(msg) = crate::util::image::check_image_budget(existing, images.len()) {
            if json_output {
                crate::cli::print_mode::emit_local_json_error(&model, provider, &msg)?;
            }
            anyhow::bail!(msg);
        }
    }
    let tool_texts: Vec<String> = agent_tools
        .iter()
        .map(|t| format!("{} {} {}", t.name(), t.description(), t.parameters_schema()))
        .collect();
    agent_session.set_prompt_overhead_tokens(crate::agent::AgentSession::estimate_prompt_overhead(
        &system_prompt,
        &tool_texts,
    ));
    agent_session.set_compaction_config(
        api_key.clone(),
        &model,
        mc.context_window as u64,
        Some(mc.clone()),
        Some(rab_compat.clone()),
        thinking_map.clone(),
    );
    if let Some(ref cc) = settings.compaction {
        agent_session.apply_compaction_config(cc);
    }
    agent_session.set_loop_limits(crate::agent::loop_policy::LoopLimits::from_settings(
        &settings,
    ));

    // Replay continued-session history (error-filtered, compaction-aware)
    // so `-c` print runs see prior turns, matching interactive mode.
    let messages = agent_session.session().build_context().messages;

    crate::cli::print_mode::run_print_mode(
        message,
        api_key,
        mc,
        rab_compat,
        thinking_map,
        system_prompt,
        agent_tools,
        messages,
        &mut agent_session,
        thinking_level,
        json_output,
        memory_recall,
        images,
        goal,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::ResolvedModel;
    use crate::provider::auth::AuthStorage;
    use crate::provider::compat::RabOpenAiCompat;
    use yoagent::provider::model::{ApiProtocol, ModelConfig};

    fn resolved(provider: &str, api_key: &str) -> ResolvedModel {
        let model_config = ModelConfig::custom(
            ApiProtocol::OpenAiCompletions,
            provider.to_string(),
            "https://test.invalid/v1".to_string(),
            "test-model".to_string(),
            "Test Model".to_string(),
        );
        ResolvedModel {
            model_config,
            api_key: api_key.to_string(),
            rab_compat: RabOpenAiCompat::default(),
            thinking_map: None,
            input_modalities: Vec::new(),
        }
    }

    #[test]
    fn non_deepseek_provider_never_receives_deepseek_key() {
        let auth =
            AuthStorage::in_memory_with(r#"{"deepseek":{"type":"api_key","key":"sk-deepseek"}}"#);
        let other = resolved("other-provider", "");
        assert!(effective_api_key(Some(&other), &auth).is_empty());
        assert!(!uses_deepseek_key(Some(&other)));
    }

    #[test]
    fn unresolved_default_endpoint_uses_deepseek_key() {
        let auth = AuthStorage::in_memory_with(
            r#"{"deepseek":{"type":"api_key","key":"  sk-deepseek  \r\n"}}"#,
        );
        assert_eq!(effective_api_key(None, &auth), "sk-deepseek");
        assert!(uses_deepseek_key(None));
    }
}
