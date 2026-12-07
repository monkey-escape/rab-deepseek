//! Tree-sitter extension: pre-write/pre-edit syntax validation + semantic code analysis.
//!
//! Uses native Rust crate grammars (no WASM, no wasmtime).
//! All 20 supported languages are statically linked at compile time.
//! All operations are synchronous — the write/edit hooks validate content with
//! tree-sitter before it hits disk, and semantic tools use tree-sitter AST queries.

use std::sync::Arc;

use crate::extension::{
    BeforeHook, BeforeToolCallResult, Extension, ExtensionDefault, HookRegistration, ToolDefinition,
};

use self::grammar::GrammarManager;
use self::renderer::TreeSitterToolRenderer;

mod adapter;
mod adapters;
mod files;
mod grammar;
mod renderer;
pub(crate) mod tools;
mod validate;

/// Tree-sitter extension.
pub struct TreeSitterExtension {
    manager: Arc<GrammarManager>,
}

impl TreeSitterExtension {
    pub fn new() -> Self {
        Self {
            manager: Arc::new(GrammarManager::new()),
        }
    }
}

impl Default for TreeSitterExtension {
    fn default() -> Self {
        Self::new()
    }
}

impl Extension for TreeSitterExtension {
    fn name(&self) -> std::borrow::Cow<'static, str> {
        "tree-sitter".into()
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn default_state(&self) -> ExtensionDefault {
        ExtensionDefault::Enabled
    }

    fn tools(&self) -> Vec<ToolDefinition> {
        let manager = self.manager.clone();
        vec![
            ToolDefinition {
                tool: Box::new(tools::ListSymbolsTool::new(manager.clone())),
                snippet: "列出文件或项目中的符号（函数、类、方法）",
                guidelines: &["代码结构查询优先用 list_symbols，不要用 grep。"],
                prepare_arguments: None,
                before_tool_call: None,
                after_tool_call: None,
                renderer: Some(std::sync::Arc::new(TreeSitterToolRenderer::new(
                    "list_symbols",
                ))),
            },
            ToolDefinition {
                tool: Box::new(tools::FindDefinitionTool::new(manager.clone())),
                snippet: "查找符号在整个项目中的定义位置",
                guidelines: &["精确定位定义时用 find_definition（基于 AST）。"],
                prepare_arguments: None,
                before_tool_call: None,
                after_tool_call: None,
                renderer: Some(std::sync::Arc::new(TreeSitterToolRenderer::new(
                    "find_definition",
                ))),
            },
            ToolDefinition {
                tool: Box::new(tools::GetSymbolBodyTool::new(manager.clone())),
                snippet: "获取文件中指定符号的完整源码",
                guidelines: &["按 AST 字节范围提取符号源码时用 get_symbol_body。"],
                prepare_arguments: None,
                before_tool_call: None,
                after_tool_call: None,
                renderer: Some(std::sync::Arc::new(TreeSitterToolRenderer::new(
                    "get_symbol_body",
                ))),
            },
            ToolDefinition {
                tool: Box::new(tools::FindCallersTool::new(manager.clone())),
                snippet: "查找函数或方法的所有调用点",
                guidelines: &["调用方分析用 find_callers（基于 AST）。"],
                prepare_arguments: None,
                before_tool_call: None,
                after_tool_call: None,
                renderer: Some(std::sync::Arc::new(TreeSitterToolRenderer::new(
                    "find_callers",
                ))),
            },
            ToolDefinition {
                tool: Box::new(tools::FindCalleesTool::new(manager)),
                snippet: "查找函数/方法调用了什么",
                guidelines: &["被调用方分析用 find_callees（基于 AST）。"],
                prepare_arguments: None,
                before_tool_call: None,
                after_tool_call: None,
                renderer: Some(std::sync::Arc::new(TreeSitterToolRenderer::new(
                    "find_callees",
                ))),
            },
        ]
    }

    fn tool_hooks(&self) -> Vec<HookRegistration> {
        let manager = self.manager.clone();

        let write_manager = manager.clone();
        let write_hook: BeforeHook = Arc::new(move |args: &serde_json::Value| {
            let path = args.get("path").and_then(|v| v.as_str())?;
            let content = args.get("content").and_then(|v| v.as_str())?;
            validate_content(&write_manager, std::path::Path::new(path), content).map(|reason| {
                BeforeToolCallResult {
                    block: true,
                    reason,
                }
            })
        });

        let edit_manager = manager;
        let edit_hook: BeforeHook = Arc::new(move |args: &serde_json::Value| {
            let (path, content) = reconstruct_edited_content(args)?;
            validate_content(&edit_manager, &path, &content).map(|reason| BeforeToolCallResult {
                block: true,
                reason,
            })
        });

        vec![
            HookRegistration {
                tool_name: std::borrow::Cow::Borrowed("write"),
                before: Some(write_hook),
                after: None,
            },
            HookRegistration {
                tool_name: std::borrow::Cow::Borrowed("edit"),
                before: Some(edit_hook),
                after: None,
            },
        ]
    }
}

/// Validate one file's content with delimiter balance + tree-sitter.
///
/// Returns a block reason when the content is syntactically invalid, or
/// `None` when it is valid or the extension/grammar cannot be checked.
fn validate_content(
    manager: &GrammarManager,
    path: &std::path::Path,
    content: &str,
) -> Option<String> {
    // 1. Try delimiter-balance check first (no grammar needed)
    if let Some(msg) = validate::check_delimiter_balance(path, content) {
        return Some(msg);
    }

    // 2. Try full tree-sitter validation (grammars are statically linked).
    let ext = format!(".{}", path.extension().and_then(|e| e.to_str())?);

    let tree = match manager.parse(&ext, content) {
        Ok(Some(t)) => t,
        _ => return None,
    };

    let errors = validate::collect_errors(&tree, content);
    if errors.is_empty() {
        return None;
    }

    Some(validate::format_errors(path, content, &errors))
}

/// Reconstruct the post-edit content for the exact-match path only.
///
/// The edit tool applies every `oldText` against the original file and also
/// supports fuzzy matching. Reconstructing fuzzy results would duplicate that
/// logic, so this hook only validates when every edit is an exact, unique,
/// non-overlapping match; otherwise it returns `None` and the tool reports
/// its own matching errors.
fn reconstruct_edited_content(args: &serde_json::Value) -> Option<(std::path::PathBuf, String)> {
    let path = args.get("path")?.as_str()?;
    let edits = args.get("edits")?.as_array()?;
    if edits.is_empty() {
        return None;
    }

    let raw = std::fs::read_to_string(path).ok()?;
    // Match the edit tool: strip BOM and normalize the file to LF.
    let raw = raw.strip_prefix('\u{FEFF}').unwrap_or(&raw);
    let original = normalize_to_lf(raw);

    let mut replacements: Vec<(usize, usize, String)> = Vec::with_capacity(edits.len());
    for edit in edits {
        let old = edit.get("oldText")?.as_str()?;
        let new = edit.get("newText")?.as_str()?;
        let old = normalize_to_lf(old);
        if old.is_empty() || original.matches(&old).count() != 1 {
            return None;
        }
        let start = original.find(&old)?;
        replacements.push((start, start + old.len(), normalize_to_lf(new)));
    }

    replacements.sort_by_key(|(start, _, _)| *start);
    // Overlaps are rejected by the edit tool; don't second-guess the result.
    for pair in replacements.windows(2) {
        if pair[0].1 > pair[1].0 {
            return None;
        }
    }

    let mut content = original;
    for (start, end, new) in replacements.iter().rev() {
        content.replace_range(*start..*end, new);
    }
    Some((std::path::PathBuf::from(path), content))
}

fn normalize_to_lf(text: &str) -> String {
    text.replace("\r\n", "\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit_hook() -> BeforeHook {
        TreeSitterExtension::new()
            .tool_hooks()
            .into_iter()
            .find(|reg| reg.tool_name == "edit")
            .and_then(|reg| reg.before)
            .expect("edit before hook")
    }

    fn temp_source(name: &str, content: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("rab_ts_edit_{}_{}", std::process::id(), name));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sample.rs");
        std::fs::write(&path, content).unwrap();
        (dir, path)
    }

    #[test]
    fn edit_hook_blocks_invalid_replacement_content() {
        let (dir, path) = temp_source("invalid", "fn main() {\n    let x = 1;\n}\n");
        let args = serde_json::json!({
            "path": path.to_str().unwrap(),
            "edits": [{"oldText": "let x = 1;", "newText": "let x = { 1;"}],
        });
        let blocked = edit_hook()(&args).expect("unbalanced replacement must be blocked");
        assert!(blocked.block);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn edit_hook_allows_valid_replacement_content() {
        let (dir, path) = temp_source("valid", "fn main() {\n    let x = 1;\n}\n");
        let args = serde_json::json!({
            "path": path.to_str().unwrap(),
            "edits": [{"oldText": "let x = 1;", "newText": "let x = 2;"}],
        });
        assert!(edit_hook()(&args).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn edit_hook_skips_unmatched_edits() {
        let (dir, path) = temp_source("unmatched", "fn main() {\n    let x = 1;\n}\n");
        let args = serde_json::json!({
            "path": path.to_str().unwrap(),
            "edits": [{"oldText": "missing text", "newText": "let y = ;"}],
        });
        // Fuzzy matching is the edit tool's job; the hook must not block.
        assert!(edit_hook()(&args).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn edit_hook_validates_the_reconstructed_content() {
        let (dir, path) = temp_source("combined", "fn main() {\n    let x = 1;\n}\n");
        // Each replacement alone is unbalanced; together they are valid, so
        // validation must run on the final reconstructed content.
        let args = serde_json::json!({
            "path": path.to_str().unwrap(),
            "edits": [
                {"oldText": "let x = 1;", "newText": "let x = 1;\n    if true {"},
                {"oldText": "}\n", "newText": "}\n    }\n"}
            ],
        });
        assert!(edit_hook()(&args).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
