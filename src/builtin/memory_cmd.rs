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
    stale_after_days: u64,
}

impl MemoryCommand {
    pub(crate) fn new(cwd: PathBuf, agent_dir: PathBuf, stale_after_days: u64) -> Self {
        Self {
            cwd,
            agent_dir,
            stale_after_days,
        }
    }
}

fn usage() -> String {
    "用法：
  /memory                                   列出记忆
  /memory add [--global|--project] [--key <键>] [--expires <天数>] [--volatile] <描述>
  /memory pin <名称|键>                      固定（下次会话注入提示词）
  /memory unpin <名称|键>
  /memory show <名称|键>
  /memory verify <名称|键>                    标记已确认并刷新新鲜度
  /memory rm <名称|键>
  /memory history [名称|键] [--limit N]       查看修订记录
  /memory stale [--days N]                   列出过期条目（默认 90 天）
  /memory prune [--days N] [--include-pinned] [--dry-run]
                                             清理过期条目（先写入修订记录）
改动在下次会话生效；可用 global:/project: 前缀区分同名条目。"
        .to_string()
}

impl CommandHandler for MemoryCommand {
    fn execute(&self, args: &str) -> anyhow::Result<CommandResult> {
        let store = MemoryStore::new(&self.cwd, &self.agent_dir);
        let text = execute(&store, args, self.stale_after_days)?;
        Ok(CommandResult::Info(text))
    }
}

/// 执行 `/memory` 子命令；TUI 命令与 print 模式共用。
pub(crate) fn execute(
    store: &MemoryStore,
    args: &str,
    stale_after_days: u64,
) -> anyhow::Result<String> {
    let mut parts = args.split_whitespace();
    let Some(command) = parts.next() else {
        return Ok(crate::memory::format_list(&store.active()));
    };

    match command {
        "list" | "ls" => Ok(crate::memory::format_list(&store.active())),
        "add" => {
            let mut scope = MemoryScope::Project;
            let mut key: Option<String> = None;
            let mut expires_days: Option<u64> = None;
            let mut volatile = false;
            let mut words: Vec<&str> = Vec::new();
            let mut rest = parts.peekable();
            while let Some(word) = rest.next() {
                match word {
                    "--global" => scope = MemoryScope::Global,
                    "--project" => scope = MemoryScope::Project,
                    "--key" | "-k" => key = rest.next().map(str::to_string),
                    "--expires" => {
                        expires_days = rest.next().and_then(|value| value.parse().ok());
                        if expires_days.is_none() {
                            return Ok(usage());
                        }
                    }
                    "--volatile" => volatile = true,
                    other => words.push(other),
                }
            }
            let description = words.join(" ");
            if description.trim().is_empty() {
                return Ok(usage());
            }
            if expires_days == Some(0) {
                return Ok("--expires 天数必须大于 0".to_string());
            }
            let key = key.unwrap_or_else(|| crate::memory::default_subject_key(&description));
            let meta = crate::memory::MemoryMeta {
                expires_at: expires_days.map(|days| {
                    (chrono::Local::now() + chrono::Duration::days(days as i64)).to_rfc3339()
                }),
                volatility: volatile.then(|| "volatile".to_string()),
            };
            let entry = store.upsert_with_meta(scope, &key, &description, false, meta)?;
            let mut extra = String::new();
            if let Some(ref expires_at) = entry.expires_at {
                extra.push_str(&format!("\n过期时间：{expires_at}"));
            }
            if let Some(ref volatility) = entry.volatility {
                extra.push_str(&format!("\n稳定性：{volatility}"));
            }
            Ok(format!(
                "已记录 [{}] {}（{}）{extra}\n默认不注入提示词；固定后才会进入系统提示：/memory pin {}",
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
            let expiry = entry
                .expires_at
                .as_deref()
                .map(|value| {
                    if entry.is_expired() {
                        format!("{value}（已过期）")
                    } else {
                        value.to_string()
                    }
                })
                .unwrap_or_else(|| "-".to_string());
            Ok(format!(
                "名称：{}\n作用域：{}\n键：{}\n已固定：{}\n新鲜度：{}\n更新时间：{}\n最后确认：{}\n过期时间：{}\n稳定性：{}\n文件：{}\n说明：{}",
                entry.name,
                entry.scope.label(),
                entry.subject_key,
                if entry.pinned { "是" } else { "否" },
                entry.freshness().label(),
                if entry.updated_at.is_empty() {
                    "-"
                } else {
                    &entry.updated_at
                },
                entry.last_verified_at.as_deref().unwrap_or("-"),
                expiry,
                entry.volatility.as_deref().unwrap_or("stable"),
                entry.path.display(),
                entry.description
            ))
        }
        "verify" => {
            let Some(target) = parts.next() else {
                return Ok(usage());
            };
            let entry = store.verify(target)?;
            Ok(format!(
                "已确认 [{}] {}（新鲜度：{}）",
                entry.scope.label(),
                entry.description,
                entry.freshness().label()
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
        "history" => {
            let mut limit = 20usize;
            let mut target: Option<String> = None;
            while let Some(word) = parts.next() {
                match word {
                    "--limit" | "-n" => {
                        if let Some(value) = parts.next() {
                            limit = value.parse().unwrap_or(20);
                        }
                    }
                    other => target = Some(other.to_string()),
                }
            }
            let revisions = store.revisions(target.as_deref(), limit)?;
            Ok(format_revisions(&revisions))
        }
        "stale" => {
            let days = parse_days(&mut parts).unwrap_or(stale_after_days).min(3650);
            let (all, _) = store.load_all();
            let stale = store.stale_entries(days, &all);
            Ok(format_stale(&stale, days))
        }
        "prune" => {
            let mut days = stale_after_days;
            let mut include_pinned = false;
            let mut dry_run = false;
            let mut rest = parts.peekable();
            while let Some(word) = rest.next() {
                match word {
                    "--days" | "-d" => {
                        if let Some(value) = rest.next()
                            && let Ok(parsed) = value.parse()
                        {
                            days = parsed;
                        }
                    }
                    "--include-pinned" => include_pinned = true,
                    "--dry-run" => dry_run = true,
                    _ => {}
                }
            }
            let days = days.min(3650);
            let (all, _) = store.load_all();
            let stale = store.stale_entries(days, &all);
            let mut candidates: Vec<_> = stale
                .into_iter()
                .filter(|entry| include_pinned || !entry.pinned)
                .collect();
            candidates.sort_by(|a, b| {
                a.scope
                    .label()
                    .cmp(b.scope.label())
                    .then_with(|| a.subject_key.cmp(&b.subject_key))
            });
            if candidates.is_empty() {
                return Ok(if days == 0 {
                    "没有可清理的过期记忆。".to_string()
                } else {
                    format!("没有超过 {days} 天且可清理的记忆。")
                });
            }

            let mut lines = Vec::new();
            for entry in &candidates {
                let reason = freshness_reason(entry);
                if dry_run {
                    lines.push(format!(
                        "将删除 [{}] {}（{}，{}）",
                        entry.scope.label(),
                        entry.description,
                        entry.subject_key,
                        reason
                    ));
                } else {
                    store.remove_entry_with_op(entry, "prune")?;
                    lines.push(format!(
                        "已清理 [{}] {}（{}，{}）",
                        entry.scope.label(),
                        entry.description,
                        entry.subject_key,
                        reason
                    ));
                }
            }
            let verb = if dry_run { "将清理" } else { "已清理" };
            let reason = if days == 0 {
                "过期或陈旧".to_string()
            } else {
                format!("超过 {days} 天或已过期")
            };
            Ok(format!(
                "{verb} {} 条{reason}的记忆：\n{}",
                candidates.len(),
                lines.join("\n")
            ))
        }
        _ => Ok(usage()),
    }
}

fn parse_days(parts: &mut std::str::SplitWhitespace<'_>) -> Option<u64> {
    while let Some(word) = parts.next() {
        if matches!(word, "--days" | "-d") {
            return parts.next().and_then(|value| value.parse().ok());
        }
    }
    None
}

fn op_label(op: &str) -> &'static str {
    match op {
        "create" => "新增",
        "update" => "更新",
        "pin" => "固定",
        "unpin" => "取消固定",
        "remove" => "删除",
        "prune" => "清理",
        "verify" => "确认",
        _ => "修订",
    }
}

fn scope_label(scope: &str) -> &'static str {
    match scope {
        "global" => "全局",
        _ => "项目",
    }
}

fn format_revisions(revisions: &[crate::memory::MemoryRevision]) -> String {
    if revisions.is_empty() {
        return "没有修订记录。".to_string();
    }
    let mut lines = vec![format!("最近 {} 条修订：", revisions.len())];
    for revision in revisions {
        lines.push(format!(
            "{} · {} [{}] {}（{}）",
            revision.at,
            op_label(&revision.op),
            scope_label(&revision.scope),
            revision.name,
            revision.subject_key
        ));
        match (&revision.before, &revision.after) {
            (None, Some(after)) => lines.push(format!("  描述：{}", after.description)),
            (Some(before), Some(after)) if before.description != after.description => {
                lines.push(format!(
                    "  旧：{}\n  新：{}",
                    before.description, after.description
                ));
            }
            (Some(before), Some(after)) if before.pinned != after.pinned => {
                lines.push(format!(
                    "  固定：{} → {}",
                    if before.pinned { "是" } else { "否" },
                    if after.pinned { "是" } else { "否" }
                ));
            }
            (Some(before), None) => lines.push(format!("  删除：{}", before.description)),
            _ => {}
        }
    }
    lines.join("\n")
}

fn freshness_reason(entry: &crate::memory::MemoryEntry) -> String {
    let age = crate::memory::age_days(entry)
        .map(|days| format!("{days} 天前"))
        .unwrap_or_else(|| "时间未知".to_string());
    format!("{}，{age}", entry.freshness().label())
}

fn format_stale(entries: &[crate::memory::MemoryEntry], days: u64) -> String {
    if entries.is_empty() {
        return if days == 0 {
            "没有已过期的记忆。".to_string()
        } else {
            format!("没有超过 {days} 天未更新或已过期的记忆。")
        };
    }
    let mut lines = if days == 0 {
        vec![format!("已过期的记忆（{} 条）：", entries.len())]
    } else {
        vec![format!(
            "超过 {days} 天未更新或已过期的记忆（{} 条）：",
            entries.len()
        )]
    };
    for entry in entries {
        let reason = freshness_reason(entry);
        lines.push(format!(
            "- [{}] {}（{}，{}）{}",
            entry.scope.label(),
            entry.description,
            entry.subject_key,
            reason,
            if entry.pinned { " · 已固定" } else { "" }
        ));
    }
    lines.join("\n")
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

    fn run(store: &MemoryStore, args: &str) -> String {
        execute(store, args, crate::memory::DEFAULT_STALE_AFTER_DAYS).unwrap()
    }

    fn write_aged_entry(store: &MemoryStore, key: &str, pinned: bool, days_old: i64) {
        let dir = store.project_dir();
        std::fs::create_dir_all(dir).unwrap();
        let updated = (chrono::Local::now() - chrono::Duration::days(days_old)).to_rfc3339();
        let content = format!(
            "---\nname: {key}\ndescription: {key} 的旧描述\nsubject_key: {key}\npinned: {pinned}\nupdated_at: {updated}\n---\n"
        );
        std::fs::write(dir.join(format!("{key}.md")), content).unwrap();
    }

    #[test]
    fn add_pin_list_remove_cycle() {
        let (_root, _agent, store) = store();
        let added = run(&store, "add --key project.deploy 部署到 eu-central-1");
        assert!(added.contains("已记录"));
        assert!(crate::memory::render_pinned(&store.active(), 0).is_none());

        let pinned = run(&store, "pin project.deploy");
        assert!(pinned.contains("已固定"));
        let block = crate::memory::render_pinned(&store.active(), 0).unwrap();
        assert!(block.contains("部署到 eu-central-1"));

        let listed = run(&store, "list");
        assert!(listed.contains("已固定"));

        let removed = run(&store, "rm project.deploy");
        assert!(removed.contains("已删除"));
        assert!(store.active().is_empty());
    }

    #[test]
    fn add_requires_description() {
        let (_root, _agent, store) = store();
        let text = run(&store, "add");
        assert!(text.contains("用法"));
    }

    #[test]
    fn global_scope_flag_works() {
        let (_root, _agent, store) = store();
        run(&store, "add --global --key pref.pkg 统一使用 pnpm");
        let entries = store.active();
        assert_eq!(entries[0].scope, MemoryScope::Global);
    }

    #[test]
    fn history_records_create_update_pin_remove() {
        let (_root, _agent, store) = store();
        run(&store, "add --key project.deploy 第一版");
        run(&store, "add --key project.deploy 第二版");
        run(&store, "pin project.deploy");
        run(&store, "rm project.deploy");

        let history = run(&store, "history project.deploy");
        assert!(history.contains("新增"), "{history}");
        assert!(history.contains("更新"), "{history}");
        assert!(history.contains("固定"), "{history}");
        assert!(history.contains("删除"), "{history}");
        assert!(history.contains("第二版"), "{history}");
    }

    #[test]
    fn stale_lists_old_entries_only() {
        let (_root, _agent, store) = store();
        write_aged_entry(&store, "old.key", false, 100);
        run(&store, "add --key fresh.key 新记录");

        let stale = run(&store, "stale --days 90");
        assert!(stale.contains("old.key"), "{stale}");
        assert!(!stale.contains("fresh.key"), "{stale}");
    }

    #[test]
    fn add_with_freshness_flags_and_show() {
        let (_root, _agent, store) = store();
        let text = run(
            &store,
            "add --key temp.fact --expires 7 --volatile 临时事实",
        );
        assert!(text.contains("过期时间"), "{text}");
        assert!(text.contains("volatile"), "{text}");

        let shown = run(&store, "show temp.fact");
        assert!(shown.contains("稳定性：volatile"), "{shown}");
        assert!(shown.contains("过期时间："), "{shown}");
    }

    #[test]
    fn verify_refreshes_freshness() {
        let (_root, _agent, store) = store();
        write_aged_entry(&store, "old.key", false, 400);
        let before = run(&store, "show old.key");
        assert!(before.contains("陈旧"), "{before}");
        let verified = run(&store, "verify old.key");
        assert!(verified.contains("已确认"), "{verified}");
        let after = run(&store, "show old.key");
        assert!(after.contains("新鲜度：新鲜"), "{after}");
        let history = run(&store, "history old.key");
        assert!(history.contains("确认"), "{history}");
    }

    #[test]
    fn prune_removes_expired_even_with_zero_days() {
        let (_root, _agent, store) = store();
        let past = (chrono::Local::now() - chrono::Duration::days(1)).to_rfc3339();
        store
            .upsert_with_meta(
                MemoryScope::Project,
                "temp.fact",
                "过期事实",
                false,
                crate::memory::MemoryMeta {
                    expires_at: Some(past),
                    ..Default::default()
                },
            )
            .unwrap();

        let stale = run(&store, "stale --days 0");
        assert!(stale.contains("已过期"), "{stale}");
        let pruned = run(&store, "prune --days 0");
        assert!(pruned.contains("已清理"), "{pruned}");
        assert!(store.find("temp.fact").is_err());
    }

    #[test]
    fn prune_dry_run_keeps_files() {
        let (_root, _agent, store) = store();
        write_aged_entry(&store, "old.key", false, 100);
        let text = run(&store, "prune --days 90 --dry-run");
        assert!(text.contains("将删除"), "{text}");
        assert!(store.find("old.key").is_ok());
    }

    #[test]
    fn prune_removes_old_but_keeps_pinned_by_default() {
        let (_root, _agent, store) = store();
        write_aged_entry(&store, "old.key", false, 100);
        write_aged_entry(&store, "pinned.key", true, 100);

        let text = run(&store, "prune --days 90");
        assert!(text.contains("已清理 1 条"), "{text}");
        assert!(store.find("old.key").is_err());
        assert!(store.find("pinned.key").is_ok());
        let history = run(&store, "history old.key");
        assert!(history.contains("清理"), "{history}");

        run(&store, "prune --days 90 --include-pinned");
        assert!(store.find("pinned.key").is_err());
    }
}
