//! `/memory` 命令：管理分层记忆（全局 / 项目）。
//!
//! 记忆改动只影响下次会话的系统提示；当前会话继续使用启动时注入的内容，
//! 这样 pinned 块保持字节稳定，不破坏 DeepSeek 前缀缓存。

use crate::extension::{CommandHandler, CommandResult};
use crate::memory::{MemoryScope, MemoryStore};
use std::path::PathBuf;

pub(crate) struct MemoryCommand {
    cwd: PathBuf,
    agent_dir: PathBuf,
}

impl MemoryCommand {
    pub(crate) fn new(cwd: PathBuf, agent_dir: PathBuf) -> Self {
        Self { cwd, agent_dir }
    }
}

fn usage() -> String {
    "用法：
  /memory                                   列出记忆
  /memory add [--global|--project] [--key <键>] <描述>
  /memory pin <名称|键>                      固定（下次会话注入提示词）
  /memory unpin <名称|键>
  /memory show <名称|键>
  /memory rm <名称|键>
改动在下次会话生效；可用 global:/project: 前缀区分同名条目。"
        .to_string()
}

impl CommandHandler for MemoryCommand {
    fn execute(&self, args: &str) -> anyhow::Result<CommandResult> {
        let store = MemoryStore::new(&self.cwd, &self.agent_dir);
        let text = execute(&store, args)?;
        Ok(CommandResult::Info(text))
    }
}

/// 执行 `/memory` 子命令；TUI 命令与 print 模式共用。
pub(crate) fn execute(store: &MemoryStore, args: &str) -> anyhow::Result<String> {
    let mut parts = args.split_whitespace();
    let Some(command) = parts.next() else {
        return Ok(crate::memory::format_list(&store.active()));
    };

    match command {
        "list" | "ls" => Ok(crate::memory::format_list(&store.active())),
        "add" => {
            let mut scope = MemoryScope::Project;
            let mut key: Option<String> = None;
            let mut words: Vec<&str> = Vec::new();
            let mut rest = parts.peekable();
            while let Some(word) = rest.next() {
                match word {
                    "--global" => scope = MemoryScope::Global,
                    "--project" => scope = MemoryScope::Project,
                    "--key" | "-k" => key = rest.next().map(str::to_string),
                    other => words.push(other),
                }
            }
            let description = words.join(" ");
            if description.trim().is_empty() {
                return Ok(usage());
            }
            let key = key.unwrap_or_else(|| crate::memory::default_subject_key(&description));
            let entry = store.upsert(scope, &key, &description, false)?;
            Ok(format!(
                "已记录 [{}] {}（{}）\n默认不注入提示词；固定后才会进入系统提示：/memory pin {}",
                entry.scope.label(),
                entry.description,
                entry.subject_key,
                entry.name
            ))
        }
        "pin" => {
            let Some(target) = parts.next() else {
                return Ok(usage());
            };
            let entry = store.set_pinned(target, true)?;
            Ok(format!(
                "已固定 [{}] {}（下次会话注入提示词）",
                entry.scope.label(),
                entry.description
            ))
        }
        "unpin" => {
            let Some(target) = parts.next() else {
                return Ok(usage());
            };
            let entry = store.set_pinned(target, false)?;
            Ok(format!(
                "已取消固定 [{}] {}（不再注入提示词）",
                entry.scope.label(),
                entry.description
            ))
        }
        "show" => {
            let Some(target) = parts.next() else {
                return Ok(usage());
            };
            let entry = store.find(target)?;
            Ok(format!(
                "名称：{}\n作用域：{}\n键：{}\n已固定：{}\n更新时间：{}\n文件：{}\n说明：{}",
                entry.name,
                entry.scope.label(),
                entry.subject_key,
                if entry.pinned { "是" } else { "否" },
                if entry.updated_at.is_empty() {
                    "-"
                } else {
                    &entry.updated_at
                },
                entry.path.display(),
                entry.description
            ))
        }
        "rm" | "remove" => {
            let Some(target) = parts.next() else {
                return Ok(usage());
            };
            let entry = store.remove(target)?;
            Ok(format!(
                "已删除 [{}] {}（{}）",
                entry.scope.label(),
                entry.description,
                entry.path.display()
            ))
        }
        _ => Ok(usage()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, tempfile::TempDir, MemoryStore) {
        let root = tempfile::tempdir().unwrap();
        let agent = tempfile::tempdir().unwrap();
        let store = MemoryStore::new(root.path(), agent.path());
        (root, agent, store)
    }

    #[test]
    fn add_pin_list_remove_cycle() {
        let (_root, _agent, store) = store();
        let added = execute(&store, "add --key project.deploy 部署到 eu-central-1").unwrap();
        assert!(added.contains("已记录"));
        assert!(crate::memory::render_pinned(&store.active(), 0).is_none());

        let pinned = execute(&store, "pin project.deploy").unwrap();
        assert!(pinned.contains("已固定"));
        let block = crate::memory::render_pinned(&store.active(), 0).unwrap();
        assert!(block.contains("部署到 eu-central-1"));

        let listed = execute(&store, "list").unwrap();
        assert!(listed.contains("已固定"));

        let removed = execute(&store, "rm project.deploy").unwrap();
        assert!(removed.contains("已删除"));
        assert!(store.active().is_empty());
    }

    #[test]
    fn add_requires_description() {
        let (_root, _agent, store) = store();
        let text = execute(&store, "add").unwrap();
        assert!(text.contains("用法"));
    }

    #[test]
    fn global_scope_flag_works() {
        let (_root, _agent, store) = store();
        execute(&store, "add --global --key pref.pkg 统一使用 pnpm").unwrap();
        let entries = store.active();
        assert_eq!(entries[0].scope, MemoryScope::Global);
    }
}
