//! rab — a lightweight, extensible, Rust-based coding agent.
//!
//! Thin entry point. Parses CLI arguments, orchestrates startup via
//! `rab::cli::run`, and dispatches to interactive or print mode.

use rab::cli::args::{get_agent_dir, load_append_system_md, load_system_md};
use rab::cli::run;
use rab::settings::Settings;
use rab::tui::keybindings::init_keybindings;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // panic 时先复位终端（kitty 协议 / bracketed paste / raw mode / 光标），
    // 否则一次 panic 会让 shell 的按键与粘贴行为异常。
    rab::tui::terminal::install_panic_hook();

    // Opt-in logging: set RAB_LOG=debug|info|warn|rab=debug to enable.
    // Silent by default; diagnostics (e.g. cache-prefix rewrites) go to stderr.
    if let Ok(filter) = std::env::var("RAB_LOG") {
        let filter = if filter.is_empty() {
            "info".to_string()
        } else {
            filter
        };
        let env_filter = tracing_subscriber::EnvFilter::try_new(filter)
            .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
        let _ = tracing_subscriber::fmt()
            .with_env_filter(env_filter)
            .with_writer(std::io::stderr)
            .try_init();
    }

    let raw_args: Vec<String> = std::env::args().collect();

    // Subcommand: rab generate-models
    if raw_args.get(1).map(|s| s.as_str()) == Some("generate-models") {
        return rab::provider::generate_models::run_generate_models().await;
    }

    // Subcommand: rab sync-models
    if raw_args.get(1).map(|s| s.as_str()) == Some("sync-models") {
        let mut opts = rab::provider::sync_models::SyncOptions::default();
        let mut i = 2;
        while i < raw_args.len() {
            match raw_args[i].as_str() {
                "--provider" => {
                    i += 1;
                    if i < raw_args.len() {
                        opts.provider = Some(raw_args[i].clone());
                    } else {
                        eprintln!("error: 参数 --provider 缺少取值");
                        std::process::exit(2);
                    }
                }
                "--path" => {
                    i += 1;
                    if i < raw_args.len() {
                        opts.path = Some(raw_args[i].clone());
                    } else {
                        eprintln!("error: 参数 --path 缺少取值");
                        std::process::exit(2);
                    }
                }
                "--add-new" => opts.add_new = true,
                "--dry-run" => opts.dry_run = true,
                other => {
                    eprintln!("error: sync-models 未知参数：{other}");
                    eprintln!("运行 `rab sync-models --dry-run` 或查看 README 了解可用参数。");
                    std::process::exit(2);
                }
            }
            i += 1;
        }
        return rab::provider::sync_models::run_sync_models(opts).await;
    }

    // Parse CLI arguments
    let mut args = rab::cli::args::parse_args(&raw_args[1..]);

    if !args.cli_errors.is_empty() {
        for err in &args.cli_errors {
            eprintln!("error: {err}");
        }
        eprintln!("运行 `rab --help` 查看可用参数。");
        std::process::exit(2);
    }

    // `rab <path>` / `-C <dir>`：先切换工作区，之后 settings、session 目录、
    // 上下文文件与 memory 项目作用域都以新目录为准。
    let pre_cwd = std::env::current_dir()?;
    match rab::cli::workspace::resolve(&args, &pre_cwd) {
        Ok(Some(target)) => {
            std::env::set_current_dir(&target.path).map_err(|e| {
                anyhow::anyhow!("无法切换到工作目录 {}：{e}", target.path.display())
            })?;
            // 裸路径只消费自己，其余参数继续作为提示词；`-C` 不消费任何参数。
            if target.consume_argument {
                args.message_parts.remove(0);
            }
        }
        Ok(None) => {}
        Err(err) => {
            eprintln!("error: {err}");
            std::process::exit(2);
        }
    }

    let cwd = std::env::current_dir()?;

    // Validate flag conflicts
    run::validate_flag_conflicts(&args);

    if args.json_output && args.message_parts.is_empty() {
        anyhow::bail!("--json requires a message (it only applies to print mode)");
    }
    if args.goal && args.message_parts.is_empty() {
        anyhow::bail!("--goal 需要一条目标消息（打印模式）；TUI 请使用 /goal start");
    }

    // Load settings and auth
    let settings = Settings::load(&cwd)?;
    let model = args
        .model_override
        .clone()
        .unwrap_or_else(|| settings.model().to_string());
    // goal 子参数在 TUI/print 两种模式下都必须配合 --goal。
    if let Some(msg) = rab::cli::args::goal_parent_error(&args) {
        if args.json_output {
            rab::cli::print_mode::emit_local_json_error(&model, settings.provider(), &msg)?;
        }
        anyhow::bail!(msg);
    }
    let auth = rab::provider::auth::AuthStorage::create()?;

    // Load provider registry
    let agent_dir = get_agent_dir();
    let registry = std::sync::Arc::new(rab::provider::ProviderRegistry::load(&agent_dir)?);
    // Explicit `--model` values must resolve: fail fast instead of silently
    // sending an unknown model name to the DeepSeek default endpoint. The
    // settings default keeps the base_model_config fallback for resilience.
    let resolved = match registry.resolve(&model, Some(settings.provider())) {
        Ok(resolved) => Some(resolved),
        Err(err) if args.model_override.is_some() => return Err(err),
        Err(err) => {
            eprintln!("warning: {err}");
            eprintln!("warning: falling back to the default DeepSeek endpoint.");
            None
        }
    };

    // Available models from registry
    let available_models: Vec<String> = registry.list_models();
    let provider_models: Vec<(String, String)> = registry
        .list_model_provider_tuples()
        .into_iter()
        .map(|(p, m, _)| (p, m))
        .collect();

    // Load custom keybindings
    init_keybindings(run::load_keybindings());

    let session_dir = args
        .session_dir_override
        .as_ref()
        .map(std::path::PathBuf::from);

    // Build session
    let mut session = run::build_session(&args, &cwd, session_dir.as_deref());

    // Handle --export: write the (possibly resumed) session and exit.
    // `.jsonl` 导出为线性 JSONL，其余按 HTML 处理。
    if let Some(ref export_target) = args.export_path {
        let result = if export_target.to_ascii_lowercase().ends_with(".jsonl") {
            rab::builtin::export::export_to_jsonl(session.session(), &cwd, Some(export_target))
        } else {
            rab::builtin::export::export_to_html(
                session.session(),
                None,
                &cwd,
                Some(export_target),
                None,
            )
        };
        match result {
            Ok(path) => {
                let display = path.display().to_string();
                if args.json_output {
                    rab::cli::print_mode::emit_local_json_result(
                        &model,
                        settings.provider(),
                        &display,
                    )?;
                } else {
                    println!("{display}");
                }
                return Ok(());
            }
            Err(err) => anyhow::bail!("导出失败：{err}"),
        }
    }

    // 有效会话目录：`--session <其它目录的文件>` 时以会话文件所在目录为准，
    // 否则 builtin 扩展里的 session_search / /history 会搜错目录。
    let effective_session_dir: Option<std::path::PathBuf> = {
        let dir = session.session_dir();
        if dir.as_os_str().is_empty() {
            session_dir.clone()
        } else {
            Some(dir.to_path_buf())
        }
    };

    // 项目作用域以会话 cwd 为准（记忆索引、MCP 配置）。跨项目 `--session`
    // 时它是会话记录里的项目；文件工具仍使用启动工作区 `cwd`。
    let project_cwd = std::path::PathBuf::from(session.session().cwd());

    // Set session name if provided
    if let Some(ref name) = args.session_name
        && !name.trim().is_empty()
    {
        session.session_mut().append_session_info(name);
    }

    // Build extensions and tools
    let context = session.session().build_context();
    // 图片能力由 catalog 的 input 模态决定；未声明时按支持处理（不阻塞）。
    let supports_images = resolved
        .as_ref()
        .map(|r| {
            r.input_modalities
                .iter()
                .any(|m| m.eq_ignore_ascii_case("image"))
        })
        .unwrap_or(true);
    // 图片能力必须匹配：text-only 模型直接拒绝，避免把 base64 发给不支持的模型。
    if !args.images.is_empty() && !supports_images {
        let msg = format!(
            "模型 '{}' 不支持图片输入（catalog 的 input 模态不含 image）。\
             请改用支持图片的模型（如 deepseek-flash），或移除 --image。",
            model
        );
        // --json 模式下早期失败也要输出标准错误对象，保持 stdout 契约。
        if args.json_output {
            let provider = resolved
                .as_ref()
                .map(|r| r.model_config.provider.as_str())
                .unwrap_or(settings.provider());
            rab::cli::print_mode::emit_local_json_error(&model, provider, &msg)?;
        }
        anyhow::bail!(msg);
    }
    let builtin_ext = run::build_builtin_extension(
        &cwd,
        &available_models,
        &provider_models,
        &settings,
        supports_images,
        effective_session_dir.as_deref(),
    );
    let mut extensions = run::build_extensions(&cwd, &agent_dir, &settings).await;
    extensions.insert(0, Box::new(builtin_ext));

    // 记忆与 MCP 配置跟随会话 cwd；跨项目会话需要重新读取该项目的
    // `.rab/mcp.json`（构造时用的是启动目录）。
    for ext in &mut extensions {
        ext.set_cwd(&project_cwd);
    }
    if project_cwd != cwd {
        for ext in &extensions {
            ext.on_session_start("reload");
        }
    }

    // Load context files
    let context_files = if args.no_context_files {
        Vec::new()
    } else {
        rab::agent::load_context_files(&cwd, &agent_dir)
    };

    // Load SYSTEM.md / APPEND_SYSTEM.md
    let custom_system_md = args
        .system_prompt_override
        .clone()
        .or_else(|| load_system_md(&cwd, &agent_dir));
    let append_system_md = args
        .append_system_prompt_override
        .clone()
        .or_else(|| load_append_system_md(&cwd, &agent_dir));

    // Collect context file display names
    let context_file_names: Vec<String> = context_files
        .iter()
        .map(|cf| rab::cli::args::format_context_path(&cf.path, &cwd))
        .collect();

    // Collect tools, hooks, snippets from enabled extensions
    let (tool_snippets, tool_guidelines, agent_tools) =
        run::build_tools_and_snippets(&extensions, &settings);

    // Register hooks from enabled extensions
    run::register_hooks(&extensions, &settings);

    // Load skills
    let (skill_dirs, skill_set, skills) =
        run::load_skills(&agent_dir, &cwd, &extensions, &settings);

    // Load prompt templates
    let (prompt_template_dirs, prompt_templates) = run::load_prompt_templates(&agent_dir, &cwd);

    // 分层记忆：pinned 条目进入系统提示的稳定前缀（时间戳之前），保证缓存命中。
    let memory_store = rab::memory::MemoryStore::new(&project_cwd, &agent_dir);
    let (memory_entries, memory_warnings) = memory_store.load_all();
    for warning in &memory_warnings {
        let message = rab::extension::sanitize_hook_warning(warning);
        eprintln!("warning: memory: {message}");
    }
    // 升级后旧条目会因缺少 category 退出注入；启动时明确提示迁移路径，
    // 避免用户以为记忆丢了。
    let legacy_memory = memory_entries
        .iter()
        .filter(|entry| !entry.is_coding_allowed())
        .count();
    if legacy_memory > 0 {
        let message = format!(
            "{legacy_memory} 条旧记忆缺少或使用非法 category，未注入提示词；用 /memory legacy 查看，/memory reclassify <名称|键> <类别> 迁移。"
        );
        let message = rab::extension::sanitize_hook_warning(&message);
        eprintln!("warning: memory: {message}");
        // 与术语告警一致：TUI 接管终端后 stderr 会被重绘覆盖，必须入队。
        rab::extension::record_hook_warning(message);
    }
    // pinned/index 使用同一个快照时间，避免同一会话内两个视图按不同墙钟过滤。
    let memory_now = chrono::Local::now();
    let active_memory = rab::memory::active_entries_at(&memory_entries, memory_now);
    let memory_block =
        rab::memory::render_pinned_at(&active_memory, settings.memory_pinned_budget(), memory_now);
    let memory_index =
        rab::memory::render_index_at(&active_memory, settings.memory_index_budget(), memory_now);

    // 术语注册表：与记忆一样进入时间戳之前的稳定前缀。术语文件只在
    // 启动、新会话或 /reload 时重新读取，避免每轮请求改写缓存前缀。
    let (terminology_block, glossary_warnings) =
        rab::glossary::load_and_render(&project_cwd, &agent_dir, settings.glossary_budget());
    for warning in &glossary_warnings {
        let message = rab::extension::sanitize_hook_warning(&format!("术语表警告：{warning}"));
        eprintln!("warning: glossary: {message}");
        // TUI 接管屏幕后会覆盖 stderr；启动告警同时入队，App 的
        // terminology_warnings 会阻止首次刷新重复上报同一条。
        rab::extension::record_hook_warning(message);
    }

    // Build system prompt. Freeze the session creation timestamp verbatim
    // so resumed sessions keep a byte-stable prefix.
    let prompt_started_at = Some(session.session().created_at().to_string());
    let has_read_tool = tool_snippets.iter().any(|t| t.name == "read");
    let system_prompt = rab::agent::SystemPromptBuilder::new()
        .started_at(prompt_started_at)
        .tool_snippets(tool_snippets)
        .guidelines(tool_guidelines)
        .context_files(context_files)
        .custom_prompt(custom_system_md)
        .append_prompt(append_system_md)
        .skills(skill_set.clone())
        .has_read_tool(has_read_tool)
        .terminology(terminology_block.clone())
        .memory(memory_block)
        .memory_index(memory_index)
        .cwd(&cwd)
        .build();

    // Determine initial thinking level. Priority: --thinking > session record
    // > settings > model default (DeepSeek's official default is "high").
    let has_thinking_entries = !session
        .session()
        .find_entries("thinking_level_change")
        .is_empty();
    let thinking_level = args
        .thinking_override
        .clone()
        .or_else(|| has_thinking_entries.then(|| context.thinking_level.clone()))
        .or_else(|| settings.default_thinking_level.clone())
        .unwrap_or_else(|| "high".to_string());

    // Validate an explicit --thinking against the target model's levels.
    if args.thinking_override.is_some() {
        let supported = rab::agent::types::supported_thinking_levels(
            resolved.as_ref().and_then(|r| r.thinking_map.as_ref()),
        );
        if !supported.contains(&thinking_level.as_str()) {
            anyhow::bail!(
                "Thinking level '{}' is not supported by model '{}'. Supported: {}",
                thinking_level,
                model,
                supported.join(", ")
            );
        }
    }
    let thinking_level_str = Some(thinking_level.as_str());

    // Dispatch to interactive or print mode
    if args.message_parts.is_empty() {
        run::run_interactive(
            args,
            model,
            settings,
            system_prompt,
            extensions,
            cwd,
            thinking_level_str,
            available_models,
            context_file_names,
            skills,
            skill_dirs,
            agent_dir,
            prompt_templates,
            prompt_template_dirs,
            resolved,
            auth,
            registry,
            session,
            memory_now,
            terminology_block,
            glossary_warnings,
        )
        .await
    } else {
        let message = args.message_parts.join(" ");
        let provider = settings.provider().to_string();
        let session_id = session.session_id();
        // `UserPromptSubmit`：斜杠命令是本地命令，不经过模型回合，不触发钩子。
        if !message.trim_start().starts_with('/')
            && let Some((hook, reason)) = rab::extension::run_user_prompt_hooks(&message)
        {
            let detail = if reason.trim().is_empty() {
                "扩展未说明原因"
            } else {
                reason.trim()
            };
            let msg = format!("提示词被扩展「{hook}」拒绝：{detail}");
            if args.json_output {
                rab::cli::print_mode::emit_local_json_error(&model, &provider, &msg)?;
            }
            // 拒绝也是 print 模式的一种结束：与其他退出路径一样通知 SessionEnd，
            // 避免钩子只能观察到“成功结束”的会话（HANDOVER_REVIEW P2-32）。
            rab::extension::run_session_end_hooks(&rab::extension::SessionEndContext {
                reason: "print".to_string(),
                session_id,
            });
            anyhow::bail!(msg);
        }
        let goal = if args.goal {
            if message.trim_start().starts_with('/') {
                let msg = "--goal 不能与斜杠命令一起使用。".to_string();
                if args.json_output {
                    rab::cli::print_mode::emit_local_json_error(&model, &provider, &msg)?;
                }
                anyhow::bail!(msg);
            }
            let verify = args.goal_verify.as_deref().unwrap_or("").trim().to_string();
            if verify.is_empty() {
                let msg = "--goal 需要 --goal-verify \"<命令>\"。".to_string();
                if args.json_output {
                    rab::cli::print_mode::emit_local_json_error(&model, &provider, &msg)?;
                }
                anyhow::bail!(msg);
            }
            let mut limits = rab::agent::goal::GoalLimits::from_settings(&settings);
            if let Some(value) = args.goal_max_iterations {
                limits.max_iterations = value;
            }
            if let Some(value) = args.goal_max_duration_seconds {
                limits.max_duration_seconds = value;
            }
            if let Some(value) = args.goal_verify_timeout_seconds {
                limits.verify_timeout_seconds = value;
            }
            if let Some(value) = args.goal_max_cost_usd {
                if !value.is_finite() || value < 0.0 {
                    let msg = format!("--goal-max-cost 需要非负有限数字，收到：{value}");
                    if args.json_output {
                        rab::cli::print_mode::emit_local_json_error(&model, &provider, &msg)?;
                    }
                    anyhow::bail!(msg);
                }
                limits.max_cost_usd = (value > 0.0).then_some(value);
            }
            if args.goal_checkpoint_every.is_some_and(|value| value != 0) {
                eprintln!("提示：打印模式忽略 --goal-checkpoint-every（无交互 checkpoint）。");
            }
            Some(
                rab::agent::goal::GoalSpec::from_limits(message.clone(), verify, limits)
                    .with_shell_path(settings.shell_path.clone()),
            )
        } else {
            None
        };
        let result = run::run_print(
            message,
            model,
            settings,
            system_prompt,
            agent_tools,
            resolved,
            auth,
            registry.clone(),
            session,
            thinking_level_str,
            args.json_output,
            args.images,
            memory_now,
            goal,
        )
        .await;
        rab::extension::run_session_end_hooks(&rab::extension::SessionEndContext {
            reason: "print".to_string(),
            session_id,
        });
        result
    }
}
