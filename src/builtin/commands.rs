use crate::builtin::export::{ExportCommand, ImportCommand};
use crate::extension::{AutocompleteItem, CommandHandler, CommandResult, SlashCommand};
use std::path::PathBuf;
use std::sync::Mutex;

/// Build all built-in slash commands.
pub(crate) fn make_commands(
    available_models: &Mutex<Vec<String>>,
    provider_models: &Mutex<Vec<(String, String)>>,
    cwd: &std::path::Path,
) -> Vec<SlashCommand> {
    // Snapshot the current model list so changes from /reload are visible.
    let models = available_models
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let provider_models_snap = provider_models
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();

    vec![
        SlashCommand {
            name: "settings".to_string(),
            description: "打开设置菜单".to_string(),
            handler: Box::new(SettingsCommand),
        },
        SlashCommand {
            name: "model".to_string(),
            description: "选择模型（打开选择器）".to_string(),
            handler: Box::new(ModelCommand {
                available_models: models.clone(),
                provider_models: provider_models_snap.clone(),
            }),
        },
        SlashCommand {
            name: "scoped-models".to_string(),
            description: "启用/禁用循环切换的模型".to_string(),
            handler: Box::new(ScopedModelsCommand {
                available_models: models,
            }),
        },
        SlashCommand {
            name: "export".to_string(),
            description: "导出会话（默认 HTML，或指定路径：.html/.jsonl）".to_string(),
            handler: Box::new(ExportCommand),
        },
        SlashCommand {
            name: "import".to_string(),
            description: "从 JSONL 文件导入并恢复会话".to_string(),
            handler: Box::new(ImportCommand),
        },
        SlashCommand {
            name: "copy".to_string(),
            description: "复制最后一条助手消息到剪贴板".to_string(),
            handler: Box::new(CopyCommand),
        },
        SlashCommand {
            name: "name".to_string(),
            description: "设置会话显示名称".to_string(),
            handler: Box::new(NameCommand),
        },
        SlashCommand {
            name: "session".to_string(),
            description: "显示会话信息与统计（prune-images 清理旧图片）".to_string(),
            handler: Box::new(SessionInfoCommand),
        },
        SlashCommand {
            name: "cache-stats".to_string(),
            description: "显示本会话的提示缓存命中统计".to_string(),
            handler: Box::new(CacheStatsCommand),
        },
        SlashCommand {
            name: "doctor".to_string(),
            description: "终端环境自检（颜色/键盘/剪贴板/Locale）".to_string(),
            handler: Box::new(DoctorCommand {
                cwd: cwd.to_path_buf(),
            }),
        },
        SlashCommand {
            name: "hotkeys".to_string(),
            description: "显示所有快捷键".to_string(),
            handler: Box::new(HotkeysCommand),
        },
        SlashCommand {
            name: "fork".to_string(),
            description: "从某条用户消息创建新 fork".to_string(),
            handler: Box::new(ForkCommand),
        },
        SlashCommand {
            name: "clone".to_string(),
            description: "复制当前会话到当前位置".to_string(),
            handler: Box::new(CloneCommand),
        },
        SlashCommand {
            name: "tree".to_string(),
            description: "浏览会话树（切换分支）".to_string(),
            handler: Box::new(TreeCommand),
        },
        SlashCommand {
            name: "new".to_string(),
            description: "新建会话".to_string(),
            handler: Box::new(NewCommand),
        },
        SlashCommand {
            name: "compact".to_string(),
            description: "手动压缩会话上下文".to_string(),
            handler: Box::new(CompactCommand),
        },
        SlashCommand {
            name: "resume".to_string(),
            description: "恢复其它会话".to_string(),
            handler: Box::new(ResumeCommand),
        },
        SlashCommand {
            name: "reload".to_string(),
            description: "重新加载快捷键、扩展、技能、提示模板与主题".to_string(),
            handler: Box::new(ReloadCommand),
        },
        SlashCommand {
            name: "quit".to_string(),
            description: "退出 rab".to_string(),
            handler: Box::new(QuitCommand),
        },
        SlashCommand {
            name: "stop".to_string(),
            description: "优雅停止：完成当前回合后停止，已排队消息会保留。".to_string(),
            handler: Box::new(StopCommand),
        },
        SlashCommand {
            name: "extensions".to_string(),
            description: "启用/禁用扩展".to_string(),
            handler: Box::new(ExtensionsCommand),
        },
        SlashCommand {
            name: "follow-up".to_string(),
            description: "排队一条追问：在助手回复后投递；空闲时直接提交。".to_string(),
            handler: Box::new(FollowUpCommand),
        },
        SlashCommand {
            name: "goal".to_string(),
            description: "有界自动推进目标（start/status/continue/stop）".to_string(),
            handler: Box::new(GoalCommand),
        },
    ]
}

// ── /quit ─────────────────────────────────────────────────────────

struct QuitCommand;

impl CommandHandler for QuitCommand {
    fn execute(&self, _args: &str) -> anyhow::Result<CommandResult> {
        Ok(CommandResult::Quit)
    }
}

// ── /stop ────────────────────────────────────────────────────────

struct StopCommand;

impl CommandHandler for StopCommand {
    fn execute(&self, _args: &str) -> anyhow::Result<CommandResult> {
        Ok(CommandResult::Stop)
    }
}

// ── /follow-up ───────────────────────────────────────────────────

struct FollowUpCommand;

impl CommandHandler for FollowUpCommand {
    fn execute(&self, args: &str) -> anyhow::Result<CommandResult> {
        let text = args.trim().to_string();
        Ok(CommandResult::FollowUp { text })
    }
}

// ── /goal ────────────────────────────────────────────────────────

const GOAL_USAGE: &str = "用法：/goal start --verify \"<命令>\" [--max-iterations 28] [--checkpoint-every 1] [--max-cost USD] [--max-duration 秒] [--verify-timeout 秒] <目标>；/goal status；/goal continue；/goal stop";

struct GoalCommand;

impl CommandHandler for GoalCommand {
    fn execute(&self, args: &str) -> anyhow::Result<CommandResult> {
        let tokens = match tokenize_goal_args(args) {
            Ok(tokens) => tokens,
            Err(err) => return Ok(CommandResult::Info(format!("{err}\n{GOAL_USAGE}"))),
        };
        let Some(sub) = tokens.first() else {
            return Ok(CommandResult::Info(GOAL_USAGE.to_string()));
        };
        match sub.as_str() {
            "start" => match parse_goal_start(&tokens[1..]) {
                Ok(result) => Ok(result),
                Err(err) => Ok(CommandResult::Info(format!("{err}\n{GOAL_USAGE}"))),
            },
            "status" if tokens.len() == 1 => Ok(CommandResult::GoalStatus),
            "continue" if tokens.len() == 1 => Ok(CommandResult::GoalContinue),
            "stop" if tokens.len() == 1 => Ok(CommandResult::GoalStop),
            "status" | "continue" | "stop" => Ok(CommandResult::Info(format!(
                "该子命令不接受参数。\n{GOAL_USAGE}"
            ))),
            other => Ok(CommandResult::Info(format!(
                "未知子命令：{other}\n{GOAL_USAGE}"
            ))),
        }
    }
}

fn parse_goal_start(tokens: &[String]) -> Result<CommandResult, String> {
    let mut verify: Option<String> = None;
    let mut max_iterations: Option<u32> = None;
    let mut checkpoint_every: Option<u32> = None;
    let mut max_cost_usd: Option<f64> = None;
    let mut max_duration_seconds: Option<u64> = None;
    let mut verify_timeout_seconds: Option<u64> = None;
    let mut objective = Vec::new();

    let mut index = 0;
    while index < tokens.len() {
        match tokens[index].as_str() {
            "--verify" => {
                let value = tokens
                    .get(index + 1)
                    .ok_or_else(|| "参数 --verify 缺少取值".to_string())?;
                if value.starts_with("--") {
                    return Err(
                        "参数 --verify 缺少取值（下一个参数以 -- 开头）；请检查是否漏写验证命令或调整参数顺序"
                            .to_string(),
                    );
                }
                verify = Some(value.clone());
                index += 2;
            }
            "--max-iterations" => {
                let value = tokens
                    .get(index + 1)
                    .ok_or_else(|| "参数 --max-iterations 缺少取值".to_string())?;
                max_iterations = Some(parse_goal_u32(value, "--max-iterations")?);
                index += 2;
            }
            "--checkpoint-every" => {
                let value = tokens
                    .get(index + 1)
                    .ok_or_else(|| "参数 --checkpoint-every 缺少取值".to_string())?;
                checkpoint_every = Some(parse_goal_u32(value, "--checkpoint-every")?);
                index += 2;
            }
            "--max-cost" => {
                let value = tokens
                    .get(index + 1)
                    .ok_or_else(|| "参数 --max-cost 缺少取值".to_string())?;
                let parsed = value
                    .parse::<f64>()
                    .map_err(|_| format!("参数 --max-cost 需要数字，收到：{value}"))?;
                if !parsed.is_finite() || parsed < 0.0 {
                    return Err(format!("参数 --max-cost 需要非负有限数字，收到：{value}"));
                }
                max_cost_usd = (parsed > 0.0).then_some(parsed);
                index += 2;
            }
            "--max-duration" => {
                let value = tokens
                    .get(index + 1)
                    .ok_or_else(|| "参数 --max-duration 缺少取值".to_string())?;
                max_duration_seconds = Some(parse_goal_u64(value, "--max-duration")?);
                index += 2;
            }
            "--verify-timeout" => {
                let value = tokens
                    .get(index + 1)
                    .ok_or_else(|| "参数 --verify-timeout 缺少取值".to_string())?;
                verify_timeout_seconds = Some(parse_goal_u64(value, "--verify-timeout")?);
                index += 2;
            }
            "--" => {
                // 终止符：其后的 token 全部归入目标，允许目标包含 --flag 字面量。
                objective.extend(tokens[index + 1..].iter().cloned());
                break;
            }
            flag if flag.starts_with("--") => {
                return Err(format!("未知参数：{flag}"));
            }
            word => {
                objective.push(word.to_string());
                index += 1;
            }
        }
    }

    let verify_command = verify
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "缺少 --verify \"<命令>\"".to_string())?;
    let objective = objective.join(" ").trim().to_string();
    if objective.is_empty() {
        return Err("缺少目标描述".to_string());
    }

    Ok(CommandResult::GoalStart {
        objective,
        verify_command,
        max_iterations,
        checkpoint_every,
        max_cost_usd,
        max_duration_seconds,
        verify_timeout_seconds,
    })
}

fn parse_goal_u32(value: &str, flag: &str) -> Result<u32, String> {
    value
        .parse::<u32>()
        .map_err(|_| format!("参数 {flag} 需要非负整数，收到：{value}"))
}

fn parse_goal_u64(value: &str, flag: &str) -> Result<u64, String> {
    value
        .parse::<u64>()
        .map_err(|_| format!("参数 {flag} 需要非负整数，收到：{value}"))
}

/// 按空白切分，支持双引号包裹带空格的参数，以及 `--verify` 值上的单引号。
/// 双引号内仅 `\"` 与 `\\` 是转义，其余反斜杠原样保留（验证命令常含
/// `\.`、`\n` 等正则/printf 序列）；单引号只在 `--verify` 的值位置生效，
/// 目标文本里的撇号（`don't`、`'90s`）一律按字面保留。
fn tokenize_goal_args(input: &str) -> Result<Vec<String>, String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut expect_verify_value = false;
    let mut verify_seen = false;
    let mut after_double_dash = false;
    let mut chars = input.chars();
    while let Some(c) = chars.next() {
        match c {
            // 单引号仅在 --verify 的值位置开启引号；目标文本中的撇号保持字面。
            '\'' if quote.is_none() && (!expect_verify_value || after_double_dash) => {
                current.push('\'');
            }
            '"' | '\'' => match quote {
                None => quote = Some(c),
                Some(active) if active == c => quote = None,
                Some(_) => current.push(c),
            },
            '\\' if quote == Some('"') => match chars.next() {
                Some('"') => current.push('"'),
                Some('\\') => current.push('\\'),
                Some(other) => {
                    current.push('\\');
                    current.push(other);
                }
                None => current.push('\\'),
            },
            c if c.is_whitespace() && quote.is_none() => {
                if !current.is_empty() {
                    let token = std::mem::take(&mut current);
                    if !after_double_dash && token == "--verify" && !verify_seen {
                        verify_seen = true;
                        expect_verify_value = true;
                    } else {
                        if expect_verify_value {
                            expect_verify_value = false;
                        }
                        if token == "--" {
                            after_double_dash = true;
                        }
                    }
                    tokens.push(token);
                }
            }
            c => current.push(c),
        }
    }
    if let Some(active) = quote {
        return Err(format!("引号未闭合（{active}）"));
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    Ok(tokens)
}

// ── /extensions ────────────────────────────────────────────────────

struct ExtensionsCommand;

impl CommandHandler for ExtensionsCommand {
    fn execute(&self, _args: &str) -> anyhow::Result<CommandResult> {
        Ok(CommandResult::OpenExtensions)
    }
}

// ── /resume ──────────────────────────────────────────────────────

struct ResumeCommand;

impl CommandHandler for ResumeCommand {
    fn execute(&self, _args: &str) -> anyhow::Result<CommandResult> {
        Ok(CommandResult::OpenSessionSelector)
    }
}

// ── /model ────────────────────────────────────────────────────────

struct ModelCommand {
    available_models: Vec<String>,
    provider_models: Vec<(String, String)>,
}

impl CommandHandler for ModelCommand {
    fn execute(&self, args: &str) -> anyhow::Result<CommandResult> {
        let input = args.trim();
        if input.is_empty() {
            Ok(CommandResult::OpenModelSelector)
        } else if let Some((provider, model_id)) = input.split_once('/') {
            let provider = provider.trim();
            let model_id = model_id.trim();
            if self
                .provider_models
                .iter()
                .any(|(p, m)| p == provider && m == model_id)
            {
                Ok(CommandResult::ModelChanged(format!(
                    "{}/{}",
                    provider, model_id
                )))
            } else {
                Ok(CommandResult::Info(format!(
                    "Unknown provider/model: {}. Use 'provider/model' format or just model name",
                    input
                )))
            }
        } else if self.available_models.iter().any(|m| m == input) {
            Ok(CommandResult::ModelChanged(input.to_string()))
        } else {
            Ok(CommandResult::Info(format!(
                "Unknown model: {}. Available: {}",
                input,
                self.available_models.join(", ")
            )))
        }
    }

    fn argument_completions(&self, prefix: &str) -> Vec<AutocompleteItem> {
        let lower = prefix.to_lowercase();
        let has_slash = prefix.contains('/');

        if has_slash {
            self.provider_models
                .iter()
                .map(|(p, m)| format!("{}/{}", p, m))
                .filter(|full_id| full_id.to_lowercase().contains(&lower))
                .map(|full_id| AutocompleteItem {
                    value: full_id.clone(),
                    label: full_id,
                    description: None,
                })
                .collect()
        } else {
            let mut items: Vec<AutocompleteItem> = self
                .available_models
                .iter()
                .filter(|m| m.to_lowercase().contains(&lower))
                .map(|m| AutocompleteItem {
                    value: m.clone(),
                    label: m.clone(),
                    description: None,
                })
                .collect();
            let providers: std::collections::HashSet<String> = self
                .provider_models
                .iter()
                .map(|(p, _)| p.clone())
                .collect();
            for provider in &providers {
                if provider.to_lowercase().contains(&lower) {
                    items.push(AutocompleteItem {
                        value: format!("{}/", provider),
                        label: format!("{}/", provider),
                        description: None,
                    });
                }
            }
            items
        }
    }
}

// ── /settings ─────────────────────────────────────────────────────

struct SettingsCommand;

impl CommandHandler for SettingsCommand {
    fn execute(&self, _args: &str) -> anyhow::Result<CommandResult> {
        Ok(CommandResult::OpenSettings)
    }
}

// ── /scoped-models ────────────────────────────────────────────────

struct ScopedModelsCommand {
    available_models: Vec<String>,
}

impl CommandHandler for ScopedModelsCommand {
    fn execute(&self, _args: &str) -> anyhow::Result<CommandResult> {
        Ok(CommandResult::ScopedModels)
    }

    fn argument_completions(&self, prefix: &str) -> Vec<AutocompleteItem> {
        let lower = prefix.to_lowercase();
        self.available_models
            .iter()
            .filter(|m| m.to_lowercase().contains(&lower))
            .map(|m| AutocompleteItem {
                value: m.clone(),
                label: m.clone(),
                description: None,
            })
            .collect()
    }
}

// ── /reload ───────────────────────────────────────────────────────

struct ReloadCommand;

impl CommandHandler for ReloadCommand {
    fn execute(&self, _args: &str) -> anyhow::Result<CommandResult> {
        Ok(CommandResult::Reloaded)
    }
}

// ── /new ──────────────────────────────────────────────────────────

struct NewCommand;

impl CommandHandler for NewCommand {
    fn execute(&self, _args: &str) -> anyhow::Result<CommandResult> {
        Ok(CommandResult::NewSession)
    }
}

// ── /session ──────────────────────────────────────────────────────

/// Returns a sentinel CommandResult::SessionInfo with empty fields.
/// The actual data is filled in by app.rs from the live Session.
struct SessionInfoCommand;

impl CommandHandler for SessionInfoCommand {
    fn execute(&self, args: &str) -> anyhow::Result<CommandResult> {
        let args = args.trim();
        if let Some(rest) = args.strip_prefix("prune-images")
            && (rest.is_empty() || rest.chars().next().is_some_and(char::is_whitespace))
        {
            return match crate::builtin::session_cmd::parse_prune_images(rest) {
                Ok(parsed) => Ok(CommandResult::SessionPruneImages {
                    keep: parsed.keep,
                    dry_run: parsed.dry_run,
                }),
                Err(e) => Ok(CommandResult::Info(format!(
                    "{e}\n用法：/session prune-images [--keep N] [--dry-run]"
                ))),
            };
        }
        if !args.is_empty() {
            return Ok(CommandResult::Info(
                "用法：/session [prune-images [--keep N] [--dry-run]]".to_string(),
            ));
        }
        Ok(CommandResult::SessionInfo {
            session_id: String::new(),
            file_path: None,
            name: None,
            message_count: 0,
            user_messages: 0,
            assistant_messages: 0,
            tool_calls: 0,
            tool_results: 0,
            total_tokens: 0,
            input_tokens: 0,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            cost: 0.0,
        })
    }
}

// ── /doctor ───────────────────────────────────────────────────────

struct DoctorCommand {
    cwd: PathBuf,
}

impl CommandHandler for DoctorCommand {
    fn execute(&self, _args: &str) -> anyhow::Result<CommandResult> {
        Ok(CommandResult::Info(crate::builtin::doctor::format_report(
            &self.cwd,
        )))
    }
}

// ── /cache-stats ──────────────────────────────────────────────────

/// Sentinel result; the app fills in per-model cache stats from the
/// live session (see `format_cache_stats`).
struct CacheStatsCommand;

impl CommandHandler for CacheStatsCommand {
    fn execute(&self, _args: &str) -> anyhow::Result<CommandResult> {
        Ok(CommandResult::CacheStats)
    }
}

// ── /copy ────────────────────────────────────────────────────────

struct CopyCommand;

impl CommandHandler for CopyCommand {
    fn execute(&self, _args: &str) -> anyhow::Result<CommandResult> {
        Ok(CommandResult::CopyLastMessage)
    }
}

// ── /name ─────────────────────────────────────────────────────────

struct NameCommand;

impl CommandHandler for NameCommand {
    fn execute(&self, args: &str) -> anyhow::Result<CommandResult> {
        let name = args.trim();
        if name.is_empty() {
            Ok(CommandResult::Info("Usage: /name <name>".to_string()))
        } else {
            Ok(CommandResult::SessionNamed {
                name: name.to_string(),
            })
        }
    }
}

// ── /clone ────────────────────────────────────────────────────────

struct CloneCommand;

impl CommandHandler for CloneCommand {
    fn execute(&self, _args: &str) -> anyhow::Result<CommandResult> {
        Ok(CommandResult::CloneSession)
    }
}

// ── /hotkeys ──────────────────────────────────────────────────────

struct HotkeysCommand;

impl CommandHandler for HotkeysCommand {
    fn execute(&self, _args: &str) -> anyhow::Result<CommandResult> {
        Ok(CommandResult::ShowHelp)
    }
}

// ── /fork ─────────────────────────────────────────────────────────

struct ForkCommand;

impl CommandHandler for ForkCommand {
    fn execute(&self, args: &str) -> anyhow::Result<CommandResult> {
        let msg_id = args.trim();
        if msg_id.is_empty() {
            Ok(CommandResult::ForkSession { message_id: None })
        } else {
            Ok(CommandResult::ForkSession {
                message_id: Some(msg_id.to_string()),
            })
        }
    }
}

// ── /tree ────────────────────────────────────────────────────────

struct TreeCommand;

impl CommandHandler for TreeCommand {
    fn execute(&self, _args: &str) -> anyhow::Result<CommandResult> {
        Ok(CommandResult::SessionTree)
    }
}

// ── /compact ──────────────────────────────────────────────────────

struct CompactCommand;

impl CommandHandler for CompactCommand {
    fn execute(&self, args: &str) -> anyhow::Result<CommandResult> {
        let custom_instructions = if args.trim().is_empty() {
            None
        } else {
            Some(args.trim().to_string())
        };
        Ok(CommandResult::CompactSession(custom_instructions))
    }
}

#[cfg(test)]
mod goal_command_tests {
    use super::*;

    fn parse(args: &str) -> CommandResult {
        GoalCommand.execute(args).unwrap()
    }

    #[test]
    fn parses_quoted_verify_and_objective() {
        let CommandResult::GoalStart {
            objective,
            verify_command,
            max_iterations,
            checkpoint_every,
            max_cost_usd,
            max_duration_seconds,
            verify_timeout_seconds,
        } = parse(
            r#"start --verify "cargo test --workspace" --max-iterations 5 --checkpoint-every 0 --max-cost 2.5 --max-duration 600 --verify-timeout 120 修复 测试"#,
        )
        else {
            panic!("expected GoalStart");
        };
        assert_eq!(verify_command, "cargo test --workspace");
        assert_eq!(objective, "修复 测试");
        assert_eq!(max_iterations, Some(5));
        assert_eq!(checkpoint_every, Some(0));
        assert_eq!(max_cost_usd, Some(2.5));
        assert_eq!(max_duration_seconds, Some(600));
        assert_eq!(verify_timeout_seconds, Some(120));
    }

    #[test]
    fn missing_verify_reports_usage() {
        let CommandResult::Info(text) = parse("start 修好它") else {
            panic!("expected usage info");
        };
        assert!(text.contains("--verify"));
        assert!(text.contains("/goal start"));
    }

    #[test]
    fn unknown_flag_and_unclosed_quote_are_rejected() {
        let CommandResult::Info(text) = parse("start --nope x") else {
            panic!("expected usage info");
        };
        assert!(text.contains("未知参数"));

        let CommandResult::Info(text) = parse(r#"start --verify "cargo test 修好"#) else {
            panic!("expected usage info");
        };
        assert!(text.contains("引号未闭合"));
    }

    #[test]
    fn status_continue_stop_parse() {
        assert!(matches!(parse("status"), CommandResult::GoalStatus));
        assert!(matches!(parse("continue"), CommandResult::GoalContinue));
        assert!(matches!(parse("stop"), CommandResult::GoalStop));
        assert!(matches!(parse("status extra"), CommandResult::Info(_)));
    }

    #[test]
    fn verify_value_starting_with_flag_is_rejected() {
        let CommandResult::Info(text) =
            parse("start --max-iterations 3 --verify --max-duration 60 修好")
        else {
            panic!("expected usage info");
        };
        assert!(text.contains("--verify"));
        assert!(text.contains("下一个参数以 -- 开头"));
    }

    #[test]
    fn double_dash_terminator_allows_flag_like_objective() {
        let CommandResult::GoalStart {
            objective,
            verify_command,
            ..
        } = parse(r#"start --verify "true" -- 修复 --help 输出"#)
        else {
            panic!("expected GoalStart");
        };
        assert_eq!(verify_command, "true");
        assert_eq!(objective, "修复 --help 输出");
    }

    #[test]
    fn single_quoted_verify_is_supported() {
        let CommandResult::GoalStart {
            objective,
            verify_command,
            ..
        } = parse("start --verify 'cargo test --workspace' 修复")
        else {
            panic!("expected GoalStart");
        };
        assert_eq!(verify_command, "cargo test --workspace");
        assert_eq!(objective, "修复");
    }

    #[test]
    fn apostrophes_inside_objective_are_literal() {
        let CommandResult::GoalStart {
            objective,
            verify_command,
            ..
        } = parse("start --verify \"cargo test\" fix the runner's module")
        else {
            panic!("expected GoalStart");
        };
        assert_eq!(verify_command, "cargo test");
        assert_eq!(objective, "fix the runner's module");
    }

    #[test]
    fn leading_apostrophes_in_objective_are_literal() {
        for objective in ["修复 the '90s 兼容性", "fix the '90s and it's fine"] {
            let input = format!("start --verify \"cargo test\" {objective}");
            let CommandResult::GoalStart {
                objective: parsed,
                verify_command,
                ..
            } = parse(&input)
            else {
                panic!("expected GoalStart for {input}");
            };
            assert_eq!(verify_command, "cargo test");
            assert_eq!(parsed, objective);
        }
    }

    #[test]
    fn backslashes_in_verify_are_preserved() {
        let CommandResult::GoalStart { verify_command, .. } =
            parse(r#"start --verify "printf 'a\nb' && grep -o 'foo\.bar' x" 目标"#)
        else {
            panic!("expected GoalStart");
        };
        assert!(
            verify_command.contains(r"a\nb"),
            "printf 的 \\n 不能被吞掉：{verify_command}"
        );
        assert!(
            verify_command.contains(r"foo\.bar"),
            "正则的 \\. 不能被吞掉：{verify_command}"
        );
    }
}
