//! Script plugin loader — Rhai.
//!
//! Discovers scripts in `agent_dir/extensions/` and `cwd/.rab/extensions/`,
//! calls each plugin's `on_load()` and returns the individual `Extension` objects.

pub(crate) mod rhai;

use std::path::{Path, PathBuf};

use crate::extension::Extension;

// ═══════════════════════════════════════════════════════════════
// Plugin discovery — pi-compatible
// ═══════════════════════════════════════════════════════════════

struct PluginSource {
    _name: String,
    path: PathBuf,
}

fn discover_in_dir(dir: &Path) -> Vec<PluginSource> {
    if !dir.exists() {
        return Vec::new();
    }
    let mut sources = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() {
            if let Some(ext) = path.extension().and_then(|e| e.to_str())
                && ext == "rhai"
                && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
            {
                sources.push(PluginSource {
                    _name: stem.to_string(),
                    path,
                });
            }
            continue;
        }
        if path.is_dir() {
            let main = path.join("main.rhai");
            if !main.exists() {
                continue;
            }
            if let Some(name) = path.file_name().and_then(|s| s.to_str()) {
                sources.push(PluginSource {
                    _name: name.to_string(),
                    path: main,
                });
            }
        }
    }
    sources.sort_by(|a, b| a._name.cmp(&b._name));
    sources
}

fn discover_all(agent_dir: &Path, cwd: &Path) -> Vec<PluginSource> {
    let mut sources = Vec::new();
    for dir in &[
        agent_dir.join("extensions"),
        cwd.join(".rab").join("extensions"),
    ] {
        sources.extend(discover_in_dir(dir));
    }
    sources
}

// ═══════════════════════════════════════════════════════════════
// Script loader — loads extensions from script plugins
// ═══════════════════════════════════════════════════════════════

/// Load extensions from all Rhai script plugins.
///
/// Each plugin's `on_load()` returns a `Box<dyn Extension>`.
/// Returns all successfully loaded extensions.
pub fn load_script_extensions(agent_dir: &Path, cwd: &Path) -> Vec<Box<dyn Extension>> {
    let sources = discover_all(agent_dir, cwd);
    let mut extensions: Vec<Box<dyn Extension>> = Vec::new();

    for src in sources {
        match rhai::load_plugin(&src.path) {
            Ok(ext) => extensions.push(ext),
            Err(e) => eprintln!("Plugin error: {e}"),
        }
    }

    extensions
}

// ═══════════════════════════════════════════════════════════════
// JSON conversion (used by rhai.rs)
// ═══════════════════════════════════════════════════════════════

pub fn rhai_dynamic_to_json(value: &::rhai::Dynamic) -> serde_json::Value {
    if value.is_unit() {
        return serde_json::Value::Null;
    }
    if let Ok(s) = value.clone().into_string() {
        return serde_json::Value::String(s);
    }
    if let Ok(n) = value.as_int() {
        return serde_json::Value::Number(n.into());
    }
    if let Ok(f) = value.as_float() {
        if let Some(n) = serde_json::Number::from_f64(f) {
            return serde_json::Value::Number(n);
        }
        return serde_json::Value::String(f.to_string());
    }
    if let Ok(b) = value.as_bool() {
        return serde_json::Value::Bool(b);
    }
    if let Ok(arr) = value.as_array_ref() {
        let items: Vec<serde_json::Value> = arr.iter().map(rhai_dynamic_to_json).collect();
        return serde_json::Value::Array(items);
    }
    if let Ok(map) = value.as_map_ref() {
        let mut obj = serde_json::Map::new();
        for (k, v) in map.iter() {
            obj.insert(k.to_string(), rhai_dynamic_to_json(v));
        }
        return serde_json::Value::Object(obj);
    }
    serde_json::Value::Null
}

// ═══════════════════════════════════════════════════════════════
// Tests
// ═══════════════════════════════════════════════════════════════

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn td(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rab_script_{}", name));
        fs::create_dir_all(&d).ok();
        d
    }

    #[test]
    fn test_discover_empty_dir() {
        assert!(discover_in_dir(Path::new("/nonexistent")).is_empty());
    }

    #[test]
    fn test_discover_rhai_file() {
        let d = td("disc_file");
        fs::write(d.join("a.rhai"), "//").unwrap();
        assert_eq!(discover_in_dir(&d).len(), 1);
        fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn test_discover_rhai_subdir() {
        let d = td("disc_sub");
        let sub = d.join("myns");
        fs::create_dir_all(&sub).unwrap();
        fs::write(sub.join("main.rhai"), "//").unwrap();
        let s = discover_in_dir(&d);
        assert_eq!(s.len(), 1);
        assert!(s[0].path.exists());
        fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn test_rhai_via_load_plugin() {
        let d = td("load");
        let p = d.join("t.rhai");
        fs::write(
            &p,
            r#"
                fn on_load() {
                    let ext = Extension("test-ext");
                    let tool = Tool("greet", "Greets", #{});
                    tool.execute = |a| `Hi ${a.name}!`;
                    ext.add_tool(tool);
                    let cmd = Command("hello", "Says hi");
                    cmd.execute = |a| `Hello ${a}`;
                    ext.add_command(cmd);
                    ext
                }
            "#,
        )
        .unwrap();

        let ext = rhai::load_plugin(&p).unwrap();
        assert_eq!(ext.name(), "test-ext");
        assert_eq!(ext.tools().len(), 1);
        assert_eq!(ext.commands().len(), 1);

        fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn test_rhai_lifecycle_hooks() {
        use crate::extension::{SessionEndContext, UserPromptContext};

        let d = td("lifecycle");
        let p = d.join("hooks.rhai");
        fs::write(
            &p,
            r#"
                fn on_load() {
                    let ext = Extension("hooks-ext");
                    ext.add_user_prompt_hook(|ctx| {
                        if ctx.prompt == "blocked" { "missing ticket" } else { () }
                    });
                    ext.add_session_end_hook(|ctx| {
                        if ctx.reason == "quit" { () } else { () }
                    });
                    ext
                }
            "#,
        )
        .unwrap();

        let ext = rhai::load_plugin(&p).unwrap();
        let prompt_hooks = ext.user_prompt_hooks();
        assert_eq!(prompt_hooks.len(), 1);
        let blocked = (prompt_hooks[0].hook)(&UserPromptContext {
            prompt: "blocked".to_string(),
        });
        assert_eq!(blocked.as_deref(), Some("missing ticket"));
        let allowed = (prompt_hooks[0].hook)(&UserPromptContext {
            prompt: "allowed".to_string(),
        });
        assert!(allowed.is_none());

        let end_hooks = ext.session_end_hooks();
        assert_eq!(end_hooks.len(), 1);
        (end_hooks[0].hook)(&SessionEndContext {
            reason: "quit".to_string(),
            session_id: "s1".to_string(),
        });

        fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn test_rhai_loop_context_and_turn_hooks() {
        use crate::extension::{LoopContext, TurnContext};

        let d = td("loop-hooks");
        let p = d.join("loop.rhai");
        fs::write(
            &p,
            r#"
                fn loop_facts(ctx) {
                    if ctx.message_count > 0 {
                        let facts = ["alpha", " beta ", ""];
                        facts
                    } else {
                        ()
                    }
                }

                fn on_load() {
                    let ext = Extension("loop-ext");
                    ext.add_loop_context_hook(loop_facts);
                    ext.add_turn_hook(|_ctx| ());
                    ext
                }
            "#,
        )
        .unwrap();

        let ext = rhai::load_plugin(&p).unwrap();
        let hooks = ext.loop_context_hooks();
        assert_eq!(hooks.len(), 1);
        let empty: Vec<yoagent::types::Message> = Vec::new();
        assert!(
            (hooks[0].hook)(&LoopContext { messages: &empty }).is_empty(),
            "message_count 为 0 时应返回空片段"
        );
        let messages = vec![yoagent::types::Message::User {
            content: vec![yoagent::types::Content::Text {
                text: "hello".to_string(),
            }],
            timestamp: 0,
        }];
        assert_eq!(
            (hooks[0].hook)(&LoopContext {
                messages: &messages
            }),
            vec!["alpha".to_string(), "beta".to_string()],
            "字符串数组应按顺序返回，空白片段被过滤"
        );

        let turn_hooks = ext.turn_hooks();
        assert_eq!(turn_hooks.len(), 1);
        (turn_hooks[0].hook)(&TurnContext {
            phase: "end".to_string(),
            last_assistant_text: "done".to_string(),
            stop_reason: "Stop".to_string(),
        });

        fs::remove_dir_all(&d).ok();
    }

    /// L-7：Rhai 可以注册可见 steering 钩子，返回字符串或带 key 的 map。
    #[test]
    fn test_rhai_steer_hooks() {
        use crate::extension::SteerContext;

        let d = td("steer-hooks");
        let p = d.join("steer.rhai");
        fs::write(
            &p,
            r#"
                fn steer_facts(ctx) {
                    if ctx.prompt == "fix" {
                        [#{ dedupe_key: "alpha", text: "first" }, "second"]
                    } else {
                        ()
                    }
                }

                fn on_load() {
                    let ext = Extension("steer-ext");
                    ext.add_steer_hook(steer_facts);
                    ext
                }
            "#,
        )
        .unwrap();

        let ext = rhai::load_plugin(&p).unwrap();
        let hooks = ext.steer_hooks();
        assert_eq!(hooks.len(), 1);
        let out = (hooks[0].hook)(&SteerContext {
            prompt: "fix",
            message_count: 3,
        });
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].dedupe_key, "alpha");
        assert_eq!(out[0].text, "first");
        assert_eq!(out[1].text, "second");
        assert!(
            (hooks[0].hook)(&SteerContext {
                prompt: "other",
                message_count: 0,
            })
            .is_empty(),
            "() 表示不注入"
        );

        fs::remove_dir_all(&d).ok();
    }

    /// PASS17：Rhai 侧按“有效条目”计数，空串/重复项不能挤掉后面的有效消息。
    #[test]
    fn test_rhai_steer_valid_entries_survive_empty_prefix() {
        use crate::extension::SteerContext;

        let d = td("steer-valid-count");
        let p = d.join("steer_valid.rhai");
        fs::write(
            &p,
            r#"
                fn steer_items(_ctx) {
                    let out = [];
                    for i in 0..40 {
                        out.push("");
                    }
                    out.push(#{ dedupe_key: "dup", text: "dup" });
                    out.push(#{ dedupe_key: "dup", text: "dup" });
                    out.push("valid");
                    out
                }

                fn on_load() {
                    let ext = Extension("steer-valid");
                    ext.add_steer_hook(steer_items);
                    ext
                }
            "#,
        )
        .unwrap();

        let ext = rhai::load_plugin(&p).unwrap();
        let hooks = ext.steer_hooks();
        assert_eq!(hooks.len(), 1);
        let out = (hooks[0].hook)(&SteerContext {
            prompt: "fix",
            message_count: 0,
        });
        assert_eq!(
            out.iter().map(|m| m.text.as_str()).collect::<Vec<_>>(),
            vec!["dup", "valid"],
            "空串应跳过，同 key 只保留一条"
        );

        fs::remove_dir_all(&d).ok();
    }

    /// L-6：loop context 钩子返回无法识别的类型时 fail-open（不注入），
    /// 但必须写一次可见告警。
    #[test]
    fn test_rhai_loop_context_unrecognized_return_warns() {
        use crate::extension::LoopContext;

        let d = td("loop-bad-return");
        let p = d.join("bad_loop.rhai");
        fs::write(
            &p,
            r#"
                fn on_load() {
                    let ext = Extension("bad-loop-ext");
                    ext.add_loop_context_hook(|_ctx| 42);
                    ext
                }
            "#,
        )
        .unwrap();

        let ext = rhai::load_plugin(&p).unwrap();
        let hooks = ext.loop_context_hooks();
        assert_eq!(hooks.len(), 1);
        let _ = crate::extension::take_hook_warnings();
        let empty: Vec<yoagent::types::Message> = Vec::new();
        assert!((hooks[0].hook)(&LoopContext { messages: &empty }).is_empty());
        let warnings = crate::extension::take_hook_warnings();
        assert!(
            warnings.iter().any(|warning| warning.contains("无法识别")),
            "警告应进入 TUI 队列：{warnings:?}"
        );

        fs::remove_dir_all(&d).ok();
    }

    /// P3-40：user-prompt 钩子返回无法识别的类型时不能静默放行，错误要进
    /// TUI 读取的告警队列（同时写 stderr）。
    #[test]
    fn test_rhai_user_prompt_unrecognized_return_warns() {
        use crate::extension::UserPromptContext;

        let d = td("prompt-bad-return");
        let p = d.join("bad_return.rhai");
        fs::write(
            &p,
            r#"
                fn on_load() {
                    let ext = Extension("bad-return-ext");
                    ext.add_user_prompt_hook(|_ctx| 42);
                    ext
                }
            "#,
        )
        .unwrap();

        let ext = rhai::load_plugin(&p).unwrap();
        let hooks = ext.user_prompt_hooks();
        assert_eq!(hooks.len(), 1);
        let _ = crate::extension::take_hook_warnings();
        assert!(
            (hooks[0].hook)(&UserPromptContext {
                prompt: "hello".to_string(),
            })
            .is_none()
        );
        let warnings = crate::extension::take_hook_warnings();
        assert!(
            warnings.iter().any(|warning| warning.contains("无法识别")),
            "警告应进入 TUI 队列：{warnings:?}"
        );

        fs::remove_dir_all(&d).ok();
    }

    /// map 形式的放行返回（`#{}` / `#{ block: false }`）属于契约内类型，
    /// 不能触发“返回值无法识别”告警（OCR review）。
    #[test]
    fn test_rhai_user_prompt_pass_map_does_not_warn() {
        use crate::extension::UserPromptContext;

        let d = td("prompt-pass-map");
        let p = d.join("pass_map.rhai");
        fs::write(
            &p,
            r#"
                fn on_load() {
                    let ext = Extension("pass-map-ext");
                    ext.add_user_prompt_hook(|_ctx| #{ block: false });
                    ext
                }
            "#,
        )
        .unwrap();

        let ext = rhai::load_plugin(&p).unwrap();
        let hooks = ext.user_prompt_hooks();
        assert_eq!(hooks.len(), 1);
        let _ = crate::extension::take_hook_warnings();
        assert!(
            (hooks[0].hook)(&UserPromptContext {
                prompt: "hello".to_string(),
            })
            .is_none()
        );
        let warnings = crate::extension::take_hook_warnings();
        assert!(
            !warnings.iter().any(|warning| warning.contains("无法识别")),
            "放行 map 不应产生告警：{warnings:?}"
        );

        fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn test_load_script_empty() {
        let d = td("empty");
        fs::create_dir_all(d.join(".rab").join("extensions")).unwrap();
        let exts = load_script_extensions(&d, &d);
        assert!(exts.is_empty());
        fs::remove_dir_all(&d).ok();
    }
}
