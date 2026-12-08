//! Rhai script engine.
//!
//! Scripts export `fn on_load()` which constructs and returns an
//! `Extension` object. All extension features use real objects with
//! inline functions — no string-based handler references.
//!
//! ```rhai
//! fn on_load() {
//!     let ext = Extension("test-ext");
//!
//!     // Tool with inline execute
//!     let tool = Tool("greet", "Greets", #{name: "str"});
//!     tool.execute = |a| `Hi ${a.name}!`;
//!     ext.add_tool(tool);
//!
//!     // Command with inline execute
//!     let cmd = Command("hello", "Says hi");
//!     cmd.execute = |args| `Hello ${args}`;
//!     ext.add_command(cmd);
//!
//!     // Before-hook on a tool
//!     let hook = Hook("write");
//!     hook.before = |args| {
//!         if args.path == "/etc/passwd" {
//!             #{ block: true, reason: "nope" }
//!         } else {
//!             #{}
//!         }
//!     };
//!     ext.add_hook(hook);
//!
//!     // Stop 闸门：返回非空字符串则阻止回合结束，并把该字符串作为继续指令
//!     ext.add_stop_hook(|ctx| {
//!         if ctx.last_assistant_text.contains("TODO") {
//!             "继续完成剩余 TODO 后再结束"
//!         } else {
//!             ""
//!         }
//!     });
//!
//!     // Loop 上下文：字符串/字符串数组追加到本轮请求尾部，不落盘、不显示
//!     ext.add_loop_context_hook(|ctx| {
//!         if ctx.message_count > 0 { ["工作区：clean"] } else { () }
//!     });
//!
//!     // Turn 观察：只读，返回值忽略
//!     ext.add_turn_hook(|ctx| {
//!         if ctx.phase == "end" { debug(`stop: ${ctx.stop_reason}`); }
//!     });
//!
//!     // 可见 steering：仅在用户回合开始注入一条会展示并持久化的 user 消息
//!     ext.add_steer_hook(|ctx| {
//!         if ctx.prompt.contains("修复") {
//!             [#{ dedupe_key: "repair", text: "先跑测试再改代码。" }]
//!         } else {
//!             ()
//!         }
//!     });
//!
//!     // Skill (contributes to system prompt)
//!     let skill = Skill("my-skill", "Does something useful");
//!     ext.add_skill(skill);
//!
//!     ext
//! }
//! ```

use std::borrow::Cow;
use std::path::Path;
use std::sync::{Arc, Mutex};

use rhai::{AST, Dynamic, Engine, FnPtr, Scope};

use crate::extension::{
    AfterHook, AfterToolCallResult, BeforeHook, BeforeToolCallResult, CommandHandler,
    CommandResult, Extension, ExtensionDefault, HookRegistration, LoopContext,
    LoopContextHookRegistration, SessionEndContext, SessionEndHookRegistration, SteerContext,
    SteerHookRegistration, SteerMessage, StopContext, StopHookRegistration, ToolDefinition,
    TurnContext, TurnHookRegistration, UserPromptContext, UserPromptHookRegistration,
};
use yoagent::types::{AgentTool, Content, ToolContext, ToolError, ToolResult};

// ═══════════════════════════════════════════════════════════════
// Builder objects creatable from Rhai scripts
// ═══════════════════════════════════════════════════════════════

/// A tool built by the Rhai script via `Tool(name, desc, schema)`.
#[derive(Clone)]
pub struct RhaiToolDef {
    pub name: String,
    pub description: String,
    pub schema_json: serde_json::Value,
    pub execute: Option<FnPtr>,
}

/// A command built by the Rhai script via `Command(name, desc)`.
#[derive(Clone)]
pub struct RhaiCommandDef {
    pub name: String,
    pub description: String,
    pub execute: Option<FnPtr>,
}

/// A hook built by the Rhai script via `Hook(tool_name)`.
#[derive(Clone)]
pub struct RhaiHookDef {
    pub tool_name: String,
    pub before: Option<FnPtr>,
    pub after: Option<FnPtr>,
}

/// A skill built by the Rhai script via `Skill(name, desc)`.
#[derive(Clone)]
pub struct RhaiSkillDef {
    pub name: String,
    pub description: String,
}

// ═══════════════════════════════════════════════════════════════
// RhaiPluginExtension
// ═══════════════════════════════════════════════════════════════

#[derive(Clone)]
pub struct RhaiPluginExtension {
    name: String,
    tools_data: Vec<ToolEntry>,
    commands_data: Vec<CommandEntry>,
    hooks_data: Vec<HookEntry>,
    stop_hooks_data: Vec<FnPtr>,
    user_prompt_hooks_data: Vec<FnPtr>,
    session_end_hooks_data: Vec<FnPtr>,
    loop_context_hooks_data: Vec<FnPtr>,
    turn_hooks_data: Vec<FnPtr>,
    steer_hooks_data: Vec<FnPtr>,
    skills_data: Vec<SkillEntry>,
    inner: Option<Arc<EngineAst>>,
    /// Cached SkillSet built from skills_data during loading.
    cached_skills: Option<yoagent::skills::SkillSet>,
}

#[derive(Clone)]
struct ToolEntry {
    name: String,
    description: String,
    schema_json: serde_json::Value,
    execute: Option<FnPtr>,
}

#[derive(Clone)]
struct CommandEntry {
    name: String,
    description: String,
    execute: Option<FnPtr>,
}

#[derive(Clone)]
struct HookEntry {
    tool_name: String,
    before: Option<FnPtr>,
    after: Option<FnPtr>,
}

#[derive(Clone)]
struct SkillEntry {
    name: String,
    description: String,
}

/// Shared engine+AST for handler dispatch from spawned blocking threads.
pub(crate) struct EngineAst {
    pub engine: Engine,
    pub ast: AST,
}

impl RhaiPluginExtension {
    pub fn new(name: String) -> Self {
        Self {
            name,
            tools_data: Vec::new(),
            commands_data: Vec::new(),
            hooks_data: Vec::new(),
            stop_hooks_data: Vec::new(),
            user_prompt_hooks_data: Vec::new(),
            session_end_hooks_data: Vec::new(),
            loop_context_hooks_data: Vec::new(),
            turn_hooks_data: Vec::new(),
            steer_hooks_data: Vec::new(),
            skills_data: Vec::new(),
            inner: None,
            cached_skills: None,
        }
    }

    pub fn add_tool(&mut self, tool: RhaiToolDef) {
        self.tools_data.push(ToolEntry {
            name: tool.name,
            description: tool.description,
            schema_json: tool.schema_json,
            execute: tool.execute,
        });
    }

    pub fn add_command(&mut self, cmd: RhaiCommandDef) {
        self.commands_data.push(CommandEntry {
            name: cmd.name,
            description: cmd.description,
            execute: cmd.execute,
        });
    }

    pub fn add_hook(&mut self, hook: RhaiHookDef) {
        self.hooks_data.push(HookEntry {
            tool_name: hook.tool_name,
            before: hook.before,
            after: hook.after,
        });
    }

    /// 注册一个回合结束闸门。处理函数收到 `StopContext`，返回非空字符串
    /// （或 `#{ block: true, reason: "…" }`）即阻止结束并继续。
    pub fn add_stop_hook(&mut self, handler: FnPtr) {
        self.stop_hooks_data.push(handler);
    }

    pub fn add_user_prompt_hook(&mut self, handler: FnPtr) {
        self.user_prompt_hooks_data.push(handler);
    }

    pub fn add_session_end_hook(&mut self, handler: FnPtr) {
        self.session_end_hooks_data.push(handler);
    }

    /// 注册一个每请求运行的 loop context 钩子。返回值可以是字符串、
    /// 字符串数组或 `()`；预算、去重与持久化语义由 native 层统一处理。
    pub fn add_loop_context_hook(&mut self, handler: FnPtr) {
        self.loop_context_hooks_data.push(handler);
    }

    /// 注册一个只读的 turn 观察钩子（Start/End），返回值被忽略。
    pub fn add_turn_hook(&mut self, handler: FnPtr) {
        self.turn_hooks_data.push(handler);
    }

    /// 注册用户回合开始时的可见 steering 钩子。返回值可以是字符串、
    /// 字符串数组、`#{ dedupe_key, text }` 或它们的数组；预算与去重
    /// 由 native 层统一执行。
    pub fn add_steer_hook(&mut self, handler: FnPtr) {
        self.steer_hooks_data.push(handler);
    }

    pub fn add_skill(&mut self, skill: RhaiSkillDef) {
        self.skills_data.push(SkillEntry {
            name: skill.name,
            description: skill.description,
        });
    }

    /// Build cached SkillSet from skills_data (called by Rust after loading).
    pub fn build_skills(&mut self) {
        if self.skills_data.is_empty() {
            return;
        }
        // Create a temp directory with SKILL.md files so we can load via
        // yoagent's SkillSet::load_dir() (the only public constructor).
        let tmp = std::env::temp_dir().join(format!("rab_skills_{}", self.name));
        std::fs::create_dir_all(&tmp).ok();
        for s in &self.skills_data {
            let skill_dir = tmp.join(&s.name);
            if std::fs::create_dir_all(&skill_dir).is_err() {
                continue;
            }
            let content = format!(
                "---\nname: {}\ndescription: {}\n---\n\n{}",
                s.name, s.description, s.description
            );
            let _ = std::fs::write(skill_dir.join("SKILL.md"), &content);
        }
        if let Ok(set) = yoagent::skills::SkillSet::load_dir(&tmp, &self.name) {
            self.cached_skills = Some(set);
        }
        // Clean up temp dir immediately — SkillSet holds data in memory.
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// Set the engine+ast after loading (called by Rust, not script).
    pub fn set_inner(&mut self, inner: Arc<EngineAst>) {
        self.inner = Some(inner);
    }
}

impl Extension for RhaiPluginExtension {
    fn name(&self) -> Cow<'static, str> {
        Cow::Owned(self.name.clone())
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn default_state(&self) -> ExtensionDefault {
        ExtensionDefault::Enabled
    }

    fn skills(&self) -> yoagent::skills::SkillSet {
        self.cached_skills.clone().unwrap_or_default()
    }

    fn tools(&self) -> Vec<ToolDefinition> {
        let inner = self.inner.clone().expect("inner not set");
        self.tools_data
            .iter()
            .map(|t| ToolDefinition {
                tool: Box::new(ScriptTool {
                    name: t.name.clone(),
                    description: t.description.clone(),
                    schema: t.schema_json.clone(),
                    execute: t.execute.clone(),
                    inner: inner.clone(),
                }),
                snippet: "",
                guidelines: &[],
                prepare_arguments: None,
                before_tool_call: None,
                after_tool_call: None,
                renderer: None,
            })
            .collect()
    }

    fn commands(&self) -> Vec<crate::extension::SlashCommand> {
        let inner = self.inner.clone().expect("inner not set");
        self.commands_data
            .iter()
            .map(|c| {
                let execute = c.execute.clone();
                crate::extension::SlashCommand {
                    name: c.name.clone(),
                    description: c.description.clone(),
                    handler: Box::new(ScriptCmdHandler {
                        execute,
                        inner: inner.clone(),
                    }),
                }
            })
            .collect()
    }

    fn tool_hooks(&self) -> Vec<HookRegistration> {
        let inner = self.inner.clone().expect("inner not set");
        self.hooks_data
            .iter()
            .map(|h| {
                let before: Option<BeforeHook> = h.before.clone().map(|fn_ptr| {
                    let fn_ptr = Arc::new(fn_ptr);
                    make_before_hook(
                        fn_ptr,
                        inner.clone(),
                        format!("{}.{}.before", self.name, h.tool_name),
                    )
                });

                let after: Option<AfterHook> = h.after.clone().map(|fn_ptr| {
                    let fn_ptr = Arc::new(fn_ptr);
                    make_after_hook(
                        fn_ptr,
                        inner.clone(),
                        format!("{}.{}.after", self.name, h.tool_name),
                    )
                });

                HookRegistration {
                    tool_name: Cow::Owned(h.tool_name.clone()),
                    before,
                    after,
                }
            })
            .collect()
    }

    fn stop_hooks(&self) -> Vec<StopHookRegistration> {
        let inner = self.inner.clone().expect("inner not set");
        self.stop_hooks_data
            .iter()
            .enumerate()
            .map(|(i, fn_ptr)| {
                let name = format!("{}.stop[{}]", self.name, i);
                StopHookRegistration {
                    name: Cow::Owned(name.clone()),
                    hook: make_stop_hook(Arc::new(fn_ptr.clone()), inner.clone(), name),
                }
            })
            .collect()
    }

    fn user_prompt_hooks(&self) -> Vec<UserPromptHookRegistration> {
        let inner = self.inner.clone().expect("inner not set");
        self.user_prompt_hooks_data
            .iter()
            .enumerate()
            .map(|(i, fn_ptr)| {
                let name = format!("{}.user_prompt[{}]", self.name, i);
                UserPromptHookRegistration {
                    name: Cow::Owned(name.clone()),
                    hook: make_user_prompt_hook(Arc::new(fn_ptr.clone()), inner.clone(), name),
                }
            })
            .collect()
    }

    fn session_end_hooks(&self) -> Vec<SessionEndHookRegistration> {
        let inner = self.inner.clone().expect("inner not set");
        self.session_end_hooks_data
            .iter()
            .enumerate()
            .map(|(i, fn_ptr)| {
                let name = format!("{}.session_end[{}]", self.name, i);
                SessionEndHookRegistration {
                    name: Cow::Owned(name.clone()),
                    hook: make_session_end_hook(Arc::new(fn_ptr.clone()), inner.clone(), name),
                }
            })
            .collect()
    }

    fn loop_context_hooks(&self) -> Vec<LoopContextHookRegistration> {
        let inner = self.inner.clone().expect("inner not set");
        self.loop_context_hooks_data
            .iter()
            .enumerate()
            .map(|(i, fn_ptr)| {
                let name = format!("{}.loop_context[{}]", self.name, i);
                LoopContextHookRegistration {
                    name: Cow::Owned(name.clone()),
                    hook: make_loop_context_hook(Arc::new(fn_ptr.clone()), inner.clone(), name),
                }
            })
            .collect()
    }

    fn turn_hooks(&self) -> Vec<TurnHookRegistration> {
        let inner = self.inner.clone().expect("inner not set");
        self.turn_hooks_data
            .iter()
            .enumerate()
            .map(|(i, fn_ptr)| {
                let name = format!("{}.turn[{}]", self.name, i);
                TurnHookRegistration {
                    name: Cow::Owned(name.clone()),
                    hook: make_turn_hook(Arc::new(fn_ptr.clone()), inner.clone(), name),
                }
            })
            .collect()
    }

    fn steer_hooks(&self) -> Vec<SteerHookRegistration> {
        let inner = self.inner.clone().expect("inner not set");
        self.steer_hooks_data
            .iter()
            .enumerate()
            .map(|(i, fn_ptr)| {
                let name = format!("{}.steer[{}]", self.name, i);
                SteerHookRegistration {
                    name: Cow::Owned(name.clone()),
                    hook: make_steer_hook(Arc::new(fn_ptr.clone()), inner.clone(), name),
                }
            })
            .collect()
    }
}

// ═══════════════════════════════════════════════════════════════
// RhaiHookFn — Send+Sync wrapper for hook closures
// ═══════════════════════════════════════════════════════════════
// RhaiHookFn — Send+Sync bridge for hook closures
// ═══════════════════════════════════════════════════════════════

/// Wraps a Rhai `FnPtr` and its `EngineAst` so hook closures can be
/// `Send + Sync`. With Rhai's `sync` feature, `FnPtr` is thread-safe,
/// but the compiler may not infer this for complex nested types.
///
/// 第三个字段是日志用标签（`<插件>.<工具>.before/after` 或 `<插件>.stop[i]`），
/// 脚本执行失败时用它定位具体 hook。
struct RhaiHookFn(Arc<FnPtr>, Arc<EngineAst>, String);

/// Loop/turn 钩子会在每个请求/回合运行；脚本错误或返回类型错误只告警一次，
/// 避免日志与状态栏被逐请求刷屏。按 hook label 去重，进程内共享。
static HOOK_WARNED_ONCE: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Rhai steering 数组最多扫描的元素数与有效消息数；native 每回合只保留
/// 2 条，这里的上限用于避免超大数组整体 clone，同时给空项/重复项留余量。
const MAX_RHAI_STEER_ELEMENTS: usize = 64;
const MAX_RHAI_STEER_MESSAGES: usize = 16;

fn warn_hook_once(label: &str, message: String) {
    let first = {
        let Ok(mut warned) = HOOK_WARNED_ONCE.lock() else {
            return;
        };
        if warned.iter().any(|seen| seen == label) {
            false
        } else {
            warned.push(label.to_string());
            true
        }
    };
    if first {
        tracing::warn!(hook = label, "{message}");
        eprintln!("{message}");
        crate::extension::record_hook_warning(message);
    }
}

// SAFETY: FnPtr is Send+Sync when Rhai's `sync` feature is enabled
// (all internal types: ImmutableString, Dynamic via Arc, etc. are Send+Sync).
// EngineAst (Engine + AST) is also Send+Sync with the `sync` feature.
unsafe impl Send for RhaiHookFn {}
unsafe impl Sync for RhaiHookFn {}

impl RhaiHookFn {
    /// 调用脚本里的 stop 闸门。返回非空字符串即「阻止结束 + 继续指令」；
    /// 也接受 `#{ block: true, reason: "…" }` 形式。
    fn call_stop(&self, ctx: &StopContext) -> Option<String> {
        let ctx_dynamic = match rhai::serde::to_dynamic(ctx) {
            Ok(value) => value,
            Err(err) => {
                tracing::warn!(hook = %self.2, error = %err, "Rhai stop hook 参数转换失败，已跳过");
                return None;
            }
        };
        let result: Dynamic =
            match self
                .0
                .call::<Dynamic>(&self.1.engine, &self.1.ast, (ctx_dynamic,))
            {
                Ok(value) => value,
                Err(err) => {
                    tracing::warn!(hook = %self.2, error = %err, "Rhai stop hook 执行失败，已跳过");
                    return None;
                }
            };
        if let Ok(text) = result.clone().into_string() {
            let text = text.trim().to_string();
            return (!text.is_empty()).then_some(text);
        }
        if let Ok(map) = result.as_map_ref() {
            let blocked = map
                .get("block")
                .and_then(|v| v.as_bool().ok())
                .unwrap_or(false);
            if blocked {
                let reason = map
                    .get("reason")
                    .and_then(|v| v.clone().into_string().ok())
                    .unwrap_or_default();
                return Some(reason);
            }
        }
        None
    }

    fn call_user_prompt(&self, ctx: &UserPromptContext) -> Option<String> {
        let ctx_dynamic = match rhai::serde::to_dynamic(ctx) {
            Ok(value) => value,
            Err(err) => {
                tracing::warn!(hook = %self.2, error = %err, "Rhai user-prompt hook 参数转换失败，已跳过");
                let message = format!(
                    "警告：扩展钩子「{}」参数转换失败，已放行当前提示词：{err}",
                    self.2
                );
                eprintln!("{message}");
                crate::extension::record_hook_warning(message);
                return None;
            }
        };
        let result: Dynamic = match self.0.call::<Dynamic>(
            &self.1.engine,
            &self.1.ast,
            (ctx_dynamic,),
        ) {
            Ok(value) => value,
            Err(err) => {
                tracing::warn!(hook = %self.2, error = %err, "Rhai user-prompt hook 执行失败，已跳过");
                // 契约：user-prompt 脚本错误 fail-open（放行），但必须让用户看见。
                // RAB_LOG 未设时 tracing 无订阅者，因此直接写 stderr；TUI 另从
                // 告警队列取走并显示到状态栏（P3-40）。
                let message = format!(
                    "警告：扩展钩子「{}」执行失败，已放行当前提示词：{err}",
                    self.2
                );
                eprintln!("{message}");
                crate::extension::record_hook_warning(message);
                return None;
            }
        };
        if let Ok(text) = result.clone().into_string() {
            let text = text.trim().to_string();
            return (!text.is_empty()).then_some(text);
        }
        if let Ok(map) = result.as_map_ref() {
            let blocked = map
                .get("block")
                .and_then(|v| v.as_bool().ok())
                .unwrap_or(false);
            if blocked {
                let reason = map
                    .get("reason")
                    .and_then(|v| v.clone().into_string().ok())
                    .unwrap_or_default();
                return Some(reason);
            }
            // map 是契约内的返回类型：`#{ block: false }`/`#{}` 表示放行，
            // 不能落到下面的“无法识别”告警（OCR review）。
            return None;
        }
        // `()` 是正常的“放行”；其它无法识别的返回类型不能静默吞掉（P3-40）。
        if !result.is_unit() {
            tracing::warn!(hook = %self.2, "Rhai user-prompt hook 返回值无法识别，已放行");
            let message = format!(
                "警告：扩展钩子「{}」返回值无法识别（应为字符串或 #{{ block, reason }}），已放行当前提示词",
                self.2
            );
            eprintln!("{message}");
            crate::extension::record_hook_warning(message);
        }
        None
    }

    fn call_session_end(&self, ctx: &SessionEndContext) {
        let ctx_dynamic = match rhai::serde::to_dynamic(ctx) {
            Ok(value) => value,
            Err(err) => {
                tracing::warn!(hook = %self.2, error = %err, "Rhai session-end hook 参数转换失败，已跳过");
                return;
            }
        };
        if let Err(err) = self
            .0
            .call::<Dynamic>(&self.1.engine, &self.1.ast, (ctx_dynamic,))
        {
            tracing::warn!(hook = %self.2, error = %err, "Rhai session-end hook 执行失败，已跳过");
        }
    }

    /// 调用 loop context 钩子。返回值契约：`()`/空串 = 不注入；字符串 =
    /// 单段；字符串数组 = 多段。trim、去重与 8 段/4000 字符预算由 native
    /// `run_loop_context_hooks` 统一执行，这里不重复实现。
    fn call_loop_context(&self, ctx: &LoopContext<'_>) -> Vec<String> {
        let ctx_dynamic = rhai::Dynamic::from_map(
            std::iter::IntoIterator::into_iter([(
                "message_count".into(),
                rhai::Dynamic::from_int(ctx.messages.len() as i64),
            )])
            .collect(),
        );
        let result: Dynamic =
            match self
                .0
                .call::<Dynamic>(&self.1.engine, &self.1.ast, (ctx_dynamic,))
            {
                Ok(value) => value,
                Err(err) => {
                    warn_hook_once(
                        &self.2,
                        format!(
                            "警告：扩展钩子「{}」执行失败，本轮不注入 loop context：{err}",
                            self.2
                        ),
                    );
                    return Vec::new();
                }
            };
        if result.is_unit() {
            return Vec::new();
        }
        let mut fragments = Vec::new();
        if let Ok(text) = result.clone().into_string() {
            let text = text.trim();
            if !text.is_empty() {
                fragments.push(text.to_string());
            }
            return fragments;
        }
        if let Ok(array) = result.as_array_ref() {
            for value in array.iter() {
                match value.clone().into_string() {
                    Ok(text) => {
                        let text = text.trim();
                        if !text.is_empty() {
                            fragments.push(text.to_string());
                        }
                    }
                    Err(_) => warn_hook_once(
                        &self.2,
                        format!(
                            "警告：扩展钩子「{}」返回数组中包含非字符串元素，已忽略",
                            self.2
                        ),
                    ),
                }
            }
            return fragments;
        }
        warn_hook_once(
            &self.2,
            format!(
                "警告：扩展钩子「{}」返回值无法识别（应为字符串、字符串数组或 ()），本轮不注入 loop context",
                self.2
            ),
        );
        Vec::new()
    }

    /// 调用只读 turn 观察钩子；返回值忽略，脚本错误只告警一次。
    fn call_turn(&self, ctx: &TurnContext) {
        let ctx_dynamic = match rhai::serde::to_dynamic(ctx) {
            Ok(value) => value,
            Err(err) => {
                warn_hook_once(
                    &self.2,
                    format!(
                        "警告：扩展钩子「{}」参数转换失败，已跳过本次 turn 观察：{err}",
                        self.2
                    ),
                );
                return;
            }
        };
        if let Err(err) = self
            .0
            .call::<Dynamic>(&self.1.engine, &self.1.ast, (ctx_dynamic,))
        {
            warn_hook_once(
                &self.2,
                format!(
                    "警告：扩展钩子「{}」执行失败，已跳过本次 turn 观察：{err}",
                    self.2
                ),
            );
        }
    }

    /// 调用可见 steering 钩子。返回契约：`()` = 无消息；字符串 = 单条；
    /// 数组 = 字符串或 `#{ dedupe_key, text }` 混合；预算与去重由 native
    /// `run_steer_hooks` 统一执行。
    fn call_steer(&self, ctx: &SteerContext<'_>) -> Vec<SteerMessage> {
        let ctx_dynamic = rhai::Dynamic::from_map(
            std::iter::IntoIterator::into_iter([
                ("prompt".into(), rhai::Dynamic::from(ctx.prompt.to_string())),
                (
                    "message_count".into(),
                    rhai::Dynamic::from_int(ctx.message_count as i64),
                ),
            ])
            .collect(),
        );
        let result: Dynamic =
            match self
                .0
                .call::<Dynamic>(&self.1.engine, &self.1.ast, (ctx_dynamic,))
            {
                Ok(value) => value,
                Err(err) => {
                    warn_hook_once(
                        &self.2,
                        format!(
                            "警告：扩展钩子「{}」执行失败，本回合不注入 steering：{err}",
                            self.2
                        ),
                    );
                    return Vec::new();
                }
            };
        if result.is_unit() {
            return Vec::new();
        }
        if let Ok(text) = result.clone().into_string() {
            return vec![SteerMessage {
                dedupe_key: String::new(),
                text,
            }];
        }
        if let Ok(map) = result.as_map_ref() {
            let message = steer_message_from_map(&map);
            if message.is_none() {
                warn_hook_once(
                    &self.2,
                    format!(
                        "警告：扩展钩子「{}」返回的 map 缺少非空 text，本回合不注入该条 steering",
                        self.2
                    ),
                );
            }
            return message.into_iter().collect();
        }
        if let Ok(array) = result.as_array_ref() {
            let mut messages = Vec::new();
            let mut keys: Vec<String> = Vec::new();
            if array.len() > MAX_RHAI_STEER_ELEMENTS {
                warn_hook_once(
                    &self.2,
                    format!(
                        "警告：扩展钩子「{}」返回数组包含 {} 个元素，仅扫描前 {} 个",
                        self.2,
                        array.len(),
                        MAX_RHAI_STEER_ELEMENTS
                    ),
                );
            }
            for value in array.iter().take(MAX_RHAI_STEER_ELEMENTS) {
                let message = if let Ok(text) = value.clone().into_string() {
                    let text = text.trim();
                    if text.is_empty() {
                        continue;
                    }
                    SteerMessage {
                        dedupe_key: String::new(),
                        text: text.to_string(),
                    }
                } else if let Ok(map) = value.as_map_ref() {
                    match steer_message_from_map(&map) {
                        Some(message) => message,
                        None => {
                            warn_hook_once(
                                &self.2,
                                format!(
                                    "警告：扩展钩子「{}」返回的 map 缺少非空 text，已忽略该条 steering",
                                    self.2
                                ),
                            );
                            continue;
                        }
                    }
                } else {
                    warn_hook_once(
                        &self.2,
                        format!(
                            "警告：扩展钩子「{}」返回数组中包含无法识别的元素（应为字符串或 #{{ dedupe_key, text }}），已忽略",
                            self.2
                        ),
                    );
                    continue;
                };
                let key = {
                    let key = message.dedupe_key.trim();
                    if key.is_empty() {
                        message.text.clone()
                    } else {
                        key.to_string()
                    }
                };
                if keys.iter().any(|existing| existing == &key) {
                    continue;
                }
                keys.push(key);
                messages.push(message);
                if messages.len() >= MAX_RHAI_STEER_MESSAGES {
                    break;
                }
            }
            return messages;
        }
        warn_hook_once(
            &self.2,
            format!(
                "警告：扩展钩子「{}」返回值无法识别（应为字符串、数组、#{{ dedupe_key, text }} 或 ()），本回合不注入 steering",
                self.2
            ),
        );
        Vec::new()
    }

    fn call_before(&self, args: &serde_json::Value) -> Option<BeforeToolCallResult> {
        let args_dynamic = match rhai::serde::to_dynamic(args) {
            Ok(value) => value,
            Err(err) => {
                tracing::warn!(hook = %self.2, error = %err, "Rhai before hook 参数转换失败，已跳过");
                return None;
            }
        };
        let result: Dynamic = match self.0.call::<Dynamic>(
            &self.1.engine,
            &self.1.ast,
            (args_dynamic,),
        ) {
            Ok(value) => value,
            Err(err) => {
                tracing::warn!(hook = %self.2, error = %err, "Rhai before hook 执行失败，已跳过");
                return None;
            }
        };
        let map = result.as_map_ref().ok()?;
        let blocked = map
            .get("block")
            .and_then(|v| v.as_bool().ok())
            .unwrap_or(false);
        if blocked {
            let reason = map
                .get("reason")
                .and_then(|v| v.clone().into_string().ok())
                .unwrap_or_default();
            Some(BeforeToolCallResult {
                block: true,
                reason,
            })
        } else {
            None
        }
    }

    fn call_after(
        &self,
        result: &yoagent::types::ToolResult,
        is_error: bool,
    ) -> Option<AfterToolCallResult> {
        let result_text: String = result
            .content
            .iter()
            .filter_map(|c| {
                if let yoagent::types::Content::Text { text } = c {
                    Some(text.as_str())
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        let result_dynamic = rhai::Dynamic::from_map(
            std::iter::IntoIterator::into_iter([("text".into(), rhai::Dynamic::from(result_text))])
                .collect(),
        );
        let args = (result_dynamic, rhai::Dynamic::from_bool(is_error));
        let response: Dynamic = match self.0.call::<Dynamic>(&self.1.engine, &self.1.ast, args) {
            Ok(value) => value,
            Err(err) => {
                tracing::warn!(hook = %self.2, error = %err, "Rhai after hook 执行失败，已跳过");
                return None;
            }
        };
        let map = response.as_map_ref().ok()?;
        let mut out = AfterToolCallResult {
            content: None,
            details: None,
            is_error: None,
        };
        if let Some(content_val) = map.get("content")
            && let Ok(text) = content_val.clone().into_string()
        {
            out.content = Some(vec![yoagent::types::Content::Text { text }]);
        }
        if let Some(err) = map.get("is_error").and_then(|v| v.as_bool().ok()) {
            out.is_error = Some(err);
        }
        Some(out)
    }
}

/// 把 Rhai 的 `#{ dedupe_key, text }` 转换成 `SteerMessage`。
fn steer_message_from_map(map: &rhai::Map) -> Option<SteerMessage> {
    let text = map
        .get("text")
        .and_then(|value| value.clone().into_string().ok())?
        .trim()
        .to_string();
    if text.is_empty() {
        return None;
    }
    let dedupe_key = map
        .get("dedupe_key")
        .and_then(|value| value.clone().into_string().ok())
        .unwrap_or_default();
    Some(SteerMessage { dedupe_key, text })
}

/// Create a `BeforeHook` from a Rhai `FnPtr` and engine.
fn make_before_hook(fn_ptr: Arc<FnPtr>, inner: Arc<EngineAst>, label: String) -> BeforeHook {
    Arc::new(
        move |args: &serde_json::Value| -> Option<BeforeToolCallResult> {
            let handler = RhaiHookFn(fn_ptr.clone(), inner.clone(), label.clone());
            handler.call_before(args)
        },
    )
}

/// Create a stop-gate hook from a Rhai `FnPtr` and engine.
fn make_stop_hook(
    fn_ptr: Arc<FnPtr>,
    inner: Arc<EngineAst>,
    label: String,
) -> crate::extension::StopHook {
    Arc::new(move |ctx: &StopContext| -> Option<String> {
        let handler = RhaiHookFn(fn_ptr.clone(), inner.clone(), label.clone());
        handler.call_stop(ctx)
    })
}

/// Create an `AfterHook` from a Rhai `FnPtr` and engine.
fn make_user_prompt_hook(
    fn_ptr: Arc<FnPtr>,
    inner: Arc<EngineAst>,
    label: String,
) -> crate::extension::UserPromptHook {
    Arc::new(move |ctx: &UserPromptContext| -> Option<String> {
        let handler = RhaiHookFn(fn_ptr.clone(), inner.clone(), label.clone());
        handler.call_user_prompt(ctx)
    })
}

fn make_session_end_hook(
    fn_ptr: Arc<FnPtr>,
    inner: Arc<EngineAst>,
    label: String,
) -> crate::extension::SessionEndHook {
    Arc::new(move |ctx: &SessionEndContext| {
        let handler = RhaiHookFn(fn_ptr.clone(), inner.clone(), label.clone());
        handler.call_session_end(ctx);
    })
}

fn make_loop_context_hook(
    fn_ptr: Arc<FnPtr>,
    inner: Arc<EngineAst>,
    label: String,
) -> crate::extension::LoopContextHook {
    Arc::new(move |ctx: &LoopContext<'_>| -> Vec<String> {
        let handler = RhaiHookFn(fn_ptr.clone(), inner.clone(), label.clone());
        handler.call_loop_context(ctx)
    })
}

fn make_turn_hook(
    fn_ptr: Arc<FnPtr>,
    inner: Arc<EngineAst>,
    label: String,
) -> crate::extension::TurnHook {
    Arc::new(move |ctx: &TurnContext| {
        let handler = RhaiHookFn(fn_ptr.clone(), inner.clone(), label.clone());
        handler.call_turn(ctx);
    })
}

fn make_steer_hook(
    fn_ptr: Arc<FnPtr>,
    inner: Arc<EngineAst>,
    label: String,
) -> crate::extension::SteerHook {
    Arc::new(move |ctx: &SteerContext<'_>| {
        let handler = RhaiHookFn(fn_ptr.clone(), inner.clone(), label.clone());
        handler.call_steer(ctx)
    })
}

/// Create an `AfterHook` from a Rhai `FnPtr` and engine.
fn make_after_hook(fn_ptr: Arc<FnPtr>, inner: Arc<EngineAst>, label: String) -> AfterHook {
    Arc::new(
        move |result: &yoagent::types::ToolResult, is_error: bool| -> Option<AfterToolCallResult> {
            let handler = RhaiHookFn(fn_ptr.clone(), inner.clone(), label.clone());
            handler.call_after(result, is_error)
        },
    )
}

// ═══════════════════════════════════════════════════════════════
// ScriptTool
// ═══════════════════════════════════════════════════════════════

struct ScriptTool {
    name: String,
    description: String,
    schema: serde_json::Value,
    execute: Option<FnPtr>,
    inner: Arc<EngineAst>,
}

#[async_trait::async_trait]
impl AgentTool for ScriptTool {
    fn name(&self) -> &str {
        &self.name
    }
    fn label(&self) -> &str {
        &self.name
    }
    fn description(&self) -> &str {
        &self.description
    }
    fn parameters_schema(&self) -> serde_json::Value {
        self.schema.clone()
    }

    async fn execute(
        &self,
        params: serde_json::Value,
        _ctx: ToolContext,
    ) -> Result<ToolResult, ToolError> {
        let inner = self.inner.clone();
        let execute = self.execute.clone();

        let result = tokio::task::spawn_blocking(move || {
            let args_dynamic =
                rhai::serde::to_dynamic(&params).map_err(|e| format!("arg conversion: {e}"))?;

            let fn_ptr = execute.as_ref().ok_or("tool has no execute function")?;
            let result = fn_ptr
                .call::<Dynamic>(&inner.engine, &inner.ast, (args_dynamic,))
                .map_err(|e| format!("plugin error: {e}"))?;

            result.into_string().map_err(|_| "not a string".into())
        })
        .await
        .map_err(|e| ToolError::Failed(format!("脚本插件异常退出：{e}")))?
        .map_err(ToolError::Failed)?;

        Ok(ToolResult {
            content: vec![Content::Text { text: result }],
            details: serde_json::Value::Null,
        })
    }
}

// ═══════════════════════════════════════════════════════════════
// ScriptCmdHandler
// ═══════════════════════════════════════════════════════════════

struct ScriptCmdHandler {
    execute: Option<FnPtr>,
    inner: Arc<EngineAst>,
}

impl CommandHandler for ScriptCmdHandler {
    fn execute(&self, args: &str) -> anyhow::Result<CommandResult> {
        let fn_ptr = self
            .execute
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("no execute function"))?;
        let result = fn_ptr
            .call::<Dynamic>(&self.inner.engine, &self.inner.ast, (args.to_string(),))
            .map_err(|e| anyhow::anyhow!("plugin error: {e}"))?;
        Ok(CommandResult::Info(
            result.into_string().unwrap_or_default(),
        ))
    }
}

// ═══════════════════════════════════════════════════════════════
// Plugin loading
// ═══════════════════════════════════════════════════════════════

/// Compile and run multiple Rhai plugin files in the same engine, call
/// on_load() from the first (index) file, return the Extension.
///
/// Compile and run a Rhai plugin file, call on_load(), return the Extension.
pub fn load_plugin(path: &Path) -> Result<Box<dyn Extension>, String> {
    let source = std::fs::read_to_string(path).map_err(|e| format!("read failed: {e}"))?;

    let mut engine = Engine::new();
    // Rhai 默认 print/debug 写 stdout，会污染 print 模式的唯一 JSON 对象并
    // 打乱 TUI 画面；统一重定向到 stderr。
    engine.on_print(|text| eprintln!("{text}"));
    engine.on_debug(|text, source, position| {
        let location = source
            .map(|source| format!("{source}:{position}"))
            .unwrap_or_else(|| position.to_string());
        eprintln!("[debug] {location}: {text}");
    });
    register_api(&mut engine);

    let plugin_ast = engine
        .compile(&source)
        .map_err(|e| format!("compile error in {}: {}", path.display(), e))?;
    engine
        .run_ast(&plugin_ast)
        .map_err(|e| format!("runtime error in {}: {}", path.display(), e))?;

    let result: Dynamic = engine
        .call_fn(&mut Scope::new(), &plugin_ast, "on_load", ())
        .map_err(|e| format!("on_load() error in {}: {}", path.display(), e))?;

    let mut ext: RhaiPluginExtension = result.try_cast().ok_or_else(|| {
        format!(
            "on_load() must return an Extension object in {}",
            path.display()
        )
    })?;

    // Build cached SkillSet from script-defined skills.
    ext.build_skills();

    ext.set_inner(Arc::new(EngineAst {
        engine,
        ast: plugin_ast,
    }));

    Ok(Box::new(ext))
}

// ═══════════════════════════════════════════════════════════════
// Rhai API registration
// ═══════════════════════════════════════════════════════════════

fn register_api(engine: &mut Engine) {
    engine.register_type::<RhaiPluginExtension>();
    engine.register_type::<RhaiToolDef>();
    engine.register_type::<RhaiCommandDef>();
    engine.register_type::<RhaiHookDef>();
    engine.register_type::<RhaiSkillDef>();

    // --- Extension ---
    engine.register_fn("Extension", RhaiPluginExtension::new);
    engine.register_fn("add_tool", RhaiPluginExtension::add_tool);
    engine.register_fn("add_command", RhaiPluginExtension::add_command);
    engine.register_fn("add_hook", RhaiPluginExtension::add_hook);
    engine.register_fn("add_stop_hook", RhaiPluginExtension::add_stop_hook);
    engine.register_fn(
        "add_user_prompt_hook",
        RhaiPluginExtension::add_user_prompt_hook,
    );
    engine.register_fn(
        "add_session_end_hook",
        RhaiPluginExtension::add_session_end_hook,
    );
    engine.register_fn(
        "add_loop_context_hook",
        RhaiPluginExtension::add_loop_context_hook,
    );
    engine.register_fn("add_turn_hook", RhaiPluginExtension::add_turn_hook);
    engine.register_fn("add_steer_hook", RhaiPluginExtension::add_steer_hook);
    engine.register_fn("add_skill", RhaiPluginExtension::add_skill);

    // --- Tool ---
    engine.register_fn(
        "Tool",
        |name: &str, desc: &str, schema: Dynamic| -> RhaiToolDef {
            let schema_json = crate::extensions::script::rhai_dynamic_to_json(&schema);
            RhaiToolDef {
                name: name.to_string(),
                description: desc.to_string(),
                schema_json,
                execute: None,
            }
        },
    );
    engine.register_set("execute", |tool: &mut RhaiToolDef, handler: Dynamic| {
        if let Some(fn_ptr) = handler.try_cast::<FnPtr>() {
            tool.execute = Some(fn_ptr);
        }
    });

    // --- Command ---
    engine.register_fn("Command", |name: &str, desc: &str| -> RhaiCommandDef {
        RhaiCommandDef {
            name: name.to_string(),
            description: desc.to_string(),
            execute: None,
        }
    });
    // Reuse "execute" setter — Rhai resolves by type (&mut RhaiCommandDef vs &mut RhaiToolDef)
    engine.register_set("execute", |cmd: &mut RhaiCommandDef, handler: Dynamic| {
        if let Some(fn_ptr) = handler.try_cast::<FnPtr>() {
            cmd.execute = Some(fn_ptr);
        }
    });

    // --- Hook ---
    engine.register_fn("Hook", |tool_name: &str| -> RhaiHookDef {
        RhaiHookDef {
            tool_name: tool_name.to_string(),
            before: None,
            after: None,
        }
    });
    engine.register_set("before", |hook: &mut RhaiHookDef, handler: Dynamic| {
        if let Some(fn_ptr) = handler.try_cast::<FnPtr>() {
            hook.before = Some(fn_ptr);
        }
    });
    engine.register_set("after", |hook: &mut RhaiHookDef, handler: Dynamic| {
        if let Some(fn_ptr) = handler.try_cast::<FnPtr>() {
            hook.after = Some(fn_ptr);
        }
    });

    // --- Skill ---
    engine.register_fn("Skill", |name: &str, desc: &str| -> RhaiSkillDef {
        RhaiSkillDef {
            name: name.to_string(),
            description: desc.to_string(),
        }
    });
}

// ═══════════════════════════════════════════════════════════════
// Tests
// ═══════════════════════════════════════════════════════════════

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn test_tool_constructor_with_inline_fn() {
        let d = std::env::temp_dir().join("rab_rhai_tool");
        fs::create_dir_all(&d).ok();
        let p = d.join("tool.rhai");
        fs::write(
            &p,
            r#"
                fn on_load() {
                    let ext = Extension("test-ext");
                    let tool = Tool("greet", "Greets", #{name: "str"});
                    tool.execute = |a| `Hi ${a.name}!`;
                    ext.add_tool(tool);
                    ext
                }
            "#,
        )
        .unwrap();

        let ext = load_plugin(&p).unwrap();
        assert_eq!(ext.name(), "test-ext");
        assert_eq!(ext.tools().len(), 1);
        assert_eq!(ext.tools()[0].name(), "greet");
        assert_eq!(ext.tools()[0].description(), "Greets");

        fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn test_command_constructor_with_inline_fn() {
        let d = std::env::temp_dir().join("rab_rhai_cmd");
        fs::create_dir_all(&d).ok();
        let p = d.join("cmd.rhai");
        fs::write(
            &p,
            r#"
                fn on_load() {
                    let ext = Extension("test-ext");
                    let cmd = Command("hello", "Says hi");
                    cmd.execute = |args| `Hello ${args}`;
                    ext.add_command(cmd);
                    ext
                }
            "#,
        )
        .unwrap();

        let ext = load_plugin(&p).unwrap();
        assert_eq!(ext.name(), "test-ext");
        assert_eq!(ext.commands().len(), 1);
        assert_eq!(ext.commands()[0].name, "hello");

        fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn test_hook_constructor_with_inline_fn() {
        let d = std::env::temp_dir().join("rab_rhai_hook");
        fs::create_dir_all(&d).ok();
        let p = d.join("hook.rhai");
        fs::write(
            &p,
            r#"
                fn on_load() {
                    let ext = Extension("test-ext");
                    let hook = Hook("write");
                    hook.before = |args| {
                        if args.path == "/etc/passwd" {
                            #{ block: true, reason: "nope" }
                        } else {
                            #{}
                        }
                    };
                    ext.add_hook(hook);
                    ext
                }
            "#,
        )
        .unwrap();

        let ext = load_plugin(&p).unwrap();
        assert_eq!(ext.name(), "test-ext");
        let hooks = ext.tool_hooks();
        assert_eq!(hooks.len(), 1);
        assert_eq!(hooks[0].tool_name, "write");
        assert!(hooks[0].before.is_some());

        fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn test_skill_constructor() {
        let d = std::env::temp_dir().join("rab_rhai_skill");
        fs::create_dir_all(&d).ok();
        let p = d.join("skill.rhai");
        fs::write(
            &p,
            r#"
                fn on_load() {
                    let ext = Extension("skill-ext");
                    let skill = Skill("my-skill", "Does something useful");
                    ext.add_skill(skill);
                    ext
                }
            "#,
        )
        .unwrap();

        let ext = load_plugin(&p).unwrap();
        assert_eq!(ext.name(), "skill-ext");
        let skills = ext.skills();
        assert_eq!(skills.len(), 1);

        fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn test_all_objects_together() {
        let d = std::env::temp_dir().join("rab_rhai_all");
        fs::create_dir_all(&d).ok();
        let p = d.join("all.rhai");
        fs::write(
            &p,
            r#"
                fn on_load() {
                    let ext = Extension("full-ext");

                    let tool = Tool("greet", "Greets", #{name: "str"});
                    tool.execute = |a| `Hi ${a.name}!`;
                    ext.add_tool(tool);

                    let cmd = Command("hello", "Says hi");
                    cmd.execute = |args| `Hello ${args}`;
                    ext.add_command(cmd);

                    let hook = Hook("write");
                    hook.before = |args| #{
                        block: args.path == "/etc/passwd",
                        reason: "nope"
                    };
                    ext.add_hook(hook);

                    let skill = Skill("my-skill", "Does something useful");
                    ext.add_skill(skill);

                    ext
                }
            "#,
        )
        .unwrap();

        let ext = load_plugin(&p).unwrap();
        assert_eq!(ext.name(), "full-ext");
        assert_eq!(ext.tools().len(), 1);
        assert_eq!(ext.tools()[0].name(), "greet");
        assert_eq!(ext.commands().len(), 1);
        assert_eq!(ext.commands()[0].name, "hello");
        assert_eq!(ext.tool_hooks().len(), 1);
        assert_eq!(ext.tool_hooks()[0].tool_name, "write");
        assert_eq!(ext.skills().len(), 1);

        fs::remove_dir_all(&d).ok();
    }
}
