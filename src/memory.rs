//! 分层记忆：长期事实以 Markdown + frontmatter 存储，pinned 条目注入系统提示。
//!
//! 布局（与 Reasonix / Claude Code 的取舍一致）：
//! - 全局：`~/.rab/agent/memory/<slug>.md`
//! - 项目：`<repo>/.rab/memory/<slug>.md`（随仓库进入 git）
//!
//! 冲突规则：同一 `subject_key` 时项目覆盖全局；同层取 `updated_at` 最新。
//! 注入位置由 `SystemPromptBuilder` 决定，位于会话时间戳之前，保证缓存稳定。

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

/// 记忆作用域。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryScope {
    Global,
    Project,
}

impl MemoryScope {
    pub fn label(self) -> &'static str {
        match self {
            MemoryScope::Global => "全局",
            MemoryScope::Project => "项目",
        }
    }

    fn dir(self, store: &MemoryStore) -> &Path {
        match self {
            MemoryScope::Global => &store.global_dir,
            MemoryScope::Project => &store.project_dir,
        }
    }
}

/// 一条记忆。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryEntry {
    pub scope: MemoryScope,
    /// 文件 stem，同时作为默认显示名。
    pub name: String,
    /// 一行事实，注入提示词时使用。
    pub description: String,
    /// 冲突判定键（同键不同作用域时项目优先）。
    pub subject_key: String,
    /// 是否注入系统提示词。
    pub pinned: bool,
    /// 元数据，不注入提示词。
    pub updated_at: String,
    /// 可选正文，P1 不注入。
    pub body: String,
    pub path: PathBuf,
}

/// 全局 + 项目两个记忆目录。
#[derive(Debug, Clone)]
pub struct MemoryStore {
    global_dir: PathBuf,
    project_dir: PathBuf,
}

impl MemoryStore {
    pub fn new(project_root: &Path, agent_dir: &Path) -> Self {
        Self {
            global_dir: agent_dir.join("memory"),
            project_dir: project_root.join(".rab").join("memory"),
        }
    }

    pub fn global_dir(&self) -> &Path {
        &self.global_dir
    }

    pub fn project_dir(&self) -> &Path {
        &self.project_dir
    }

    /// 读取两个目录；解析失败的文件以告警返回，不中断。
    pub fn load_all(&self) -> (Vec<MemoryEntry>, Vec<String>) {
        let mut entries = Vec::new();
        let mut warnings = Vec::new();
        for scope in [MemoryScope::Global, MemoryScope::Project] {
            let dir = scope.dir(self);
            let Ok(read_dir) = fs::read_dir(dir) else {
                continue;
            };
            for item in read_dir.flatten() {
                let path = item.path();
                if path.extension().and_then(|e| e.to_str()) != Some("md") {
                    continue;
                }
                match parse_entry(&path, scope) {
                    Ok(entry) => entries.push(entry),
                    Err(err) => warnings.push(format!("{}: {err}", path.display())),
                }
            }
        }
        (entries, warnings)
    }

    /// 读取并按冲突规则解析后的有效记忆（确定性排序）。
    pub fn active(&self) -> Vec<MemoryEntry> {
        let (entries, _) = self.load_all();
        active_entries(&entries)
    }

    /// 按 subject_key 新增或更新（写入指定作用域）。
    pub fn upsert(
        &self,
        scope: MemoryScope,
        subject_key: &str,
        description: &str,
        pinned: bool,
    ) -> anyhow::Result<MemoryEntry> {
        let subject_key = subject_key.trim();
        let description = description.trim();
        if subject_key.is_empty() {
            anyhow::bail!("subject_key 不能为空");
        }
        if description.is_empty() {
            anyhow::bail!("描述不能为空");
        }

        let dir = scope.dir(self);
        fs::create_dir_all(dir)?;
        let (entries, _) = self.load_all();
        let existing = entries
            .iter()
            .find(|e| e.scope == scope && e.subject_key == subject_key);

        let (name, path) = match existing {
            Some(e) => (e.name.clone(), e.path.clone()),
            None => {
                let slug = unique_slug(dir, subject_key);
                (slug.clone(), dir.join(format!("{slug}.md")))
            }
        };
        let entry = MemoryEntry {
            scope,
            name,
            description: description.to_string(),
            subject_key: subject_key.to_string(),
            pinned,
            updated_at: chrono::Local::now().to_rfc3339(),
            body: existing.map(|e| e.body.clone()).unwrap_or_default(),
            path,
        };
        write_entry(&entry)?;
        Ok(entry)
    }

    /// 按文件名或 subject_key（可带 `global:`/`project:` 前缀）定位唯一记忆。
    pub fn find(&self, target: &str) -> anyhow::Result<MemoryEntry> {
        let (scope_filter, needle) = match target.trim().split_once(':') {
            Some(("global", rest)) => (Some(MemoryScope::Global), rest),
            Some(("project", rest)) => (Some(MemoryScope::Project), rest),
            _ => (None, target.trim()),
        };
        let needle_lower = needle.to_lowercase();
        let entries = self.active();
        let matches: Vec<&MemoryEntry> = entries
            .iter()
            .filter(|e| scope_filter.is_none_or(|s| e.scope == s))
            .filter(|e| {
                e.name.eq_ignore_ascii_case(needle) || e.subject_key.eq_ignore_ascii_case(needle)
            })
            .collect();
        match matches.as_slice() {
            [entry] => Ok((*entry).clone()),
            [] => {
                // 未命中的条目可能不在 active 集合中（被冲突覆盖），再查原始加载结果。
                let (all, _) = self.load_all();
                let raw: Vec<&MemoryEntry> = all
                    .iter()
                    .filter(|e| scope_filter.is_none_or(|s| e.scope == s))
                    .filter(|e| {
                        e.name.to_lowercase() == needle_lower
                            || e.subject_key.to_lowercase() == needle_lower
                    })
                    .collect();
                match raw.as_slice() {
                    [entry] => Ok((*entry).clone()),
                    [] => anyhow::bail!("未找到记忆：{target}"),
                    _ => anyhow::bail!("记忆名称有歧义：{target}"),
                }
            }
            _ => anyhow::bail!("记忆名称有歧义：{target}（使用 global:/project: 前缀区分）"),
        }
    }

    /// 固定或取消固定一条记忆。
    pub fn set_pinned(&self, target: &str, pinned: bool) -> anyhow::Result<MemoryEntry> {
        let mut entry = self.find(target)?;
        entry.pinned = pinned;
        entry.updated_at = chrono::Local::now().to_rfc3339();
        write_entry(&entry)?;
        Ok(entry)
    }

    /// 删除一条记忆，返回被删除的条目。
    pub fn remove(&self, target: &str) -> anyhow::Result<MemoryEntry> {
        let entry = self.find(target)?;
        fs::remove_file(&entry.path)?;
        Ok(entry)
    }
}

/// 按冲突规则挑选有效条目：项目覆盖全局，同层取最新，名称兜底排序。
pub fn active_entries(entries: &[MemoryEntry]) -> Vec<MemoryEntry> {
    let mut best: HashMap<&str, &MemoryEntry> = HashMap::new();
    for entry in entries {
        match best.get(entry.subject_key.as_str()) {
            None => {
                best.insert(entry.subject_key.as_str(), entry);
            }
            Some(current) => {
                let current_key = (current.scope == MemoryScope::Project, &current.updated_at);
                let new_key = (entry.scope == MemoryScope::Project, &entry.updated_at);
                if new_key > current_key {
                    best.insert(entry.subject_key.as_str(), entry);
                }
            }
        }
    }
    let mut out: Vec<MemoryEntry> = best.values().map(|e| (*e).clone()).collect();
    out.sort_by(|a, b| {
        a.subject_key
            .cmp(&b.subject_key)
            .then_with(|| a.name.cmp(&b.name))
    });
    out
}

/// 每轮召回的配置。
#[derive(Debug, Clone)]
pub struct RecallConfig {
    /// 最多注入的条目数；0 表示关闭召回。
    pub limit: usize,
    /// 注入内容的最大字符数；0 表示不限制。
    pub max_chars: usize,
}

impl Default for RecallConfig {
    fn default() -> Self {
        Self {
            limit: 4,
            max_chars: 2400,
        }
    }
}

/// 从有效记忆中召回与查询相关的非 pinned 条目。
///
/// DeepSeek 不提供 embeddings 接口，这里使用轻量关键词评分：
/// ASCII 词（长度 ≥ 2）与中文二字组；同分时较新条目优先。
pub fn recall(entries: &[MemoryEntry], query: &str, config: &RecallConfig) -> Vec<MemoryEntry> {
    if config.limit == 0 {
        return Vec::new();
    }
    let query_tokens = dedup_tokens(tokenize(query));
    if query_tokens.is_empty() {
        return Vec::new();
    }

    let mut scored: Vec<(usize, &MemoryEntry)> = entries
        .iter()
        .filter(|entry| !entry.pinned && !entry.description.is_empty())
        .map(|entry| (score_entry(entry, &query_tokens), entry))
        .filter(|(score, _)| *score > 0)
        .collect();
    scored.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.updated_at.cmp(&a.1.updated_at))
            .then_with(|| a.1.subject_key.cmp(&b.1.subject_key))
    });

    let mut picked = Vec::new();
    let mut used = 0usize;
    for (_, entry) in scored {
        if picked.len() >= config.limit {
            break;
        }
        let cost = entry.description.chars().count() + 16;
        if config.max_chars > 0 && used + cost > config.max_chars {
            continue;
        }
        used += cost;
        picked.push(entry.clone());
    }
    picked
}

/// 渲染每轮召回的注入块；返回（文本, 条目数），无命中返回 None。
pub fn recall_block(
    entries: &[MemoryEntry],
    query: &str,
    config: &RecallConfig,
) -> Option<(String, usize)> {
    let picked = recall(entries, query, config);
    if picked.is_empty() {
        return None;
    }
    let mut block = String::from(
        "<memory-recall note=\"自动召回，可能不完整；与仓库现状冲突时以仓库现状为准\">\n",
    );
    for entry in &picked {
        block.push_str(&format!(
            "- [{}] {}\n",
            entry.scope.label(),
            entry.description
        ));
    }
    block.push_str("</memory-recall>");
    Some((block, picked.len()))
}

fn score_entry(entry: &MemoryEntry, query_tokens: &[String]) -> usize {
    let haystack = format!(
        "{} {} {} {}",
        entry.description, entry.subject_key, entry.name, entry.body
    )
    .to_lowercase();
    let hay_tokens = dedup_tokens(tokenize(&haystack));
    query_tokens
        .iter()
        .filter(|token| hay_tokens.contains(*token))
        .count()
}

/// 分词：ASCII 词（字母/数字/下划线/连字符，长度 ≥ 2）+ 中文二字组。
fn tokenize(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut ascii = String::new();
    let mut cjk: Vec<char> = Vec::new();

    fn flush_ascii(buffer: &mut String, tokens: &mut Vec<String>) {
        if buffer.len() >= 2 {
            tokens.push(buffer.to_lowercase());
        }
        buffer.clear();
    }
    fn flush_cjk(chars: &mut Vec<char>, tokens: &mut Vec<String>) {
        if chars.len() == 1 {
            tokens.push(chars[0].to_string());
        } else {
            for window in chars.windows(2) {
                tokens.push(format!("{}{}", window[0], window[1]));
            }
        }
        chars.clear();
    }

    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            flush_cjk(&mut cjk, &mut tokens);
            ascii.push(ch);
        } else if is_cjk(ch) {
            flush_ascii(&mut ascii, &mut tokens);
            cjk.push(ch);
        } else {
            flush_ascii(&mut ascii, &mut tokens);
            flush_cjk(&mut cjk, &mut tokens);
        }
    }
    flush_ascii(&mut ascii, &mut tokens);
    flush_cjk(&mut cjk, &mut tokens);
    tokens
}

fn is_cjk(ch: char) -> bool {
    matches!(ch as u32, 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF)
}

fn dedup_tokens(tokens: Vec<String>) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    tokens
        .into_iter()
        .filter(|token| seen.insert(token.clone()))
        .collect()
}

/// 渲染 pinned 记忆块；无条目返回 None。`budget_chars` 为 0 表示不限制。
///
/// 输出只依赖条目内容与顺序（不含时间戳），保证同一记忆集合的字节稳定，
/// 便于 DeepSeek 前缀缓存命中。
pub fn render_pinned(entries: &[MemoryEntry], budget_chars: usize) -> Option<String> {
    let pinned: Vec<&MemoryEntry> = entries
        .iter()
        .filter(|e| e.pinned && !e.description.is_empty())
        .collect();
    if pinned.is_empty() {
        return None;
    }

    let mut lines: Vec<String> = Vec::new();
    let mut used = 0usize;
    let mut skipped = 0usize;
    for entry in &pinned {
        let line = format!("- [{}] {}", entry.scope.label(), entry.description);
        let cost = line.chars().count() + 1;
        if budget_chars > 0 && used + cost > budget_chars {
            skipped += 1;
            continue;
        }
        used += cost;
        lines.push(line);
    }

    let mut block = String::from(
        "<memory>\n以下为已确认的长期事实，仅作参考；与仓库现状冲突时，以仓库现状为准。\n",
    );
    for line in &lines {
        block.push_str(line);
        block.push('\n');
    }
    if skipped > 0 {
        block.push_str(&format!("（另有 {skipped} 条已固定记忆因预算省略）\n"));
    }
    block.push_str("</memory>");
    Some(block)
}

/// 由描述生成默认 subject_key（机器可读的稳定键）。
pub fn default_subject_key(description: &str) -> String {
    let slug = sanitize_slug(description);
    if slug.is_empty() {
        "memory.note".to_string()
    } else {
        format!("memory.{slug}")
    }
}

/// 供 `/memory` 与 print 模式共用的列表文本。
pub fn format_list(entries: &[MemoryEntry]) -> String {
    if entries.is_empty() {
        return "暂无记忆。使用 /memory add [--global] [--key <键>] <描述> 添加。".to_string();
    }
    let pinned = entries.iter().filter(|e| e.pinned).count();
    let mut text = format!("记忆共 {} 条（已固定 {pinned} 条）：\n", entries.len());
    for entry in entries {
        let scope = entry.scope.label();
        let pin = if entry.pinned { " [已固定]" } else { "" };
        text.push_str(&format!(
            "- [{scope}] {}{pin}\n  键：{}\n  说明：{}\n",
            entry.name, entry.subject_key, entry.description
        ));
    }
    text.trim_end().to_string()
}

// ── 文件解析与写入 ─────────────────────────────────────────────────

fn parse_entry(path: &Path, scope: MemoryScope) -> Result<MemoryEntry, String> {
    let text = fs::read_to_string(path).map_err(|e| e.to_string())?;
    let (frontmatter, body) = split_frontmatter(&text).ok_or("缺少 frontmatter")?;

    let mut name: Option<String> = None;
    let mut description: Option<String> = None;
    let mut subject_key: Option<String> = None;
    let mut pinned = false;
    let mut updated_at: Option<String> = None;

    for line in frontmatter.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = unquote(value.trim());
        match key.trim() {
            "name" => name = Some(value),
            "description" => description = Some(value),
            "subject_key" => subject_key = Some(value),
            "pinned" => pinned = matches!(value.as_str(), "true" | "yes" | "1"),
            "updated_at" => updated_at = Some(value),
            _ => {}
        }
    }

    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "memory".into());
    let description = description
        .filter(|d| !d.trim().is_empty())
        .ok_or("缺少 description")?;
    let subject_key = subject_key
        .filter(|k| !k.trim().is_empty())
        .unwrap_or_else(|| format!("memory.{stem}"));

    Ok(MemoryEntry {
        scope,
        name: name.filter(|n| !n.trim().is_empty()).unwrap_or(stem),
        description,
        subject_key,
        pinned,
        updated_at: updated_at.unwrap_or_default(),
        body: body.trim().to_string(),
        path: path.to_path_buf(),
    })
}

/// 拆分 `---` 包裹的 frontmatter 与正文。
fn split_frontmatter(text: &str) -> Option<(&str, &str)> {
    let rest = text.strip_prefix("---")?;
    let rest = rest
        .strip_prefix("\r\n")
        .or_else(|| rest.strip_prefix('\n'))?;
    let mut offset = 0usize;
    for line in rest.split_inclusive('\n') {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed == "---" {
            let frontmatter = &rest[..offset];
            let body = &rest[offset + line.len()..];
            return Some((frontmatter, body));
        }
        offset += line.len();
    }
    None
}

fn unquote(value: &str) -> String {
    let bytes = value.as_bytes();
    if bytes.len() >= 2 {
        let first = bytes[0];
        let last = bytes[bytes.len() - 1];
        if (first == b'"' && last == b'"') || (first == b'\'' && last == b'\'') {
            return value[1..value.len() - 1].to_string();
        }
    }
    value.to_string()
}

fn write_entry(entry: &MemoryEntry) -> anyhow::Result<()> {
    if let Some(parent) = entry.path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut content = String::new();
    content.push_str("---\n");
    content.push_str(&format!("name: {}\n", entry.name));
    content.push_str(&format!("description: {}\n", entry.description));
    content.push_str(&format!("subject_key: {}\n", entry.subject_key));
    content.push_str(&format!("pinned: {}\n", entry.pinned));
    content.push_str(&format!("updated_at: {}\n", entry.updated_at));
    content.push_str("---\n");
    if !entry.body.is_empty() {
        content.push('\n');
        content.push_str(&entry.body);
        content.push('\n');
    }
    fs::write(&entry.path, content)?;
    Ok(())
}

/// 仅保留文件名安全字符的 slug。
fn sanitize_slug(text: &str) -> String {
    text.chars()
        .take(48)
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect::<String>()
        .trim_matches('-')
        .trim_matches('.')
        .to_string()
}

/// 由 subject_key 生成文件名，冲突时追加序号。
fn unique_slug(dir: &Path, subject_key: &str) -> String {
    let base = sanitize_slug(subject_key);
    let base = if base.is_empty() {
        "memory".to_string()
    } else {
        base
    };
    let mut slug = base.clone();
    let mut n = 2;
    while dir.join(format!("{slug}.md")).exists() {
        slug = format!("{base}-{n}");
        n += 1;
    }
    slug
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
    fn write_and_parse_roundtrip() {
        let (_root, _agent, store) = store();
        let entry = store
            .upsert(
                MemoryScope::Project,
                "project.deploy_region",
                "本项目部署到 eu-central-1",
                true,
            )
            .unwrap();
        assert_eq!(entry.scope, MemoryScope::Project);
        assert_eq!(entry.subject_key, "project.deploy_region");
        assert!(entry.pinned);

        let (entries, warnings) = store.load_all();
        assert!(warnings.is_empty(), "warnings: {warnings:?}");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].description, "本项目部署到 eu-central-1");
        assert!(entries[0].pinned);
    }

    #[test]
    fn project_scope_overrides_global_for_same_subject_key() {
        let (_root, _agent, store) = store();
        store
            .upsert(
                MemoryScope::Global,
                "project.deploy_region",
                "us-east-1",
                true,
            )
            .unwrap();
        store
            .upsert(
                MemoryScope::Project,
                "project.deploy_region",
                "eu-central-1",
                true,
            )
            .unwrap();

        let active = store.active();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].scope, MemoryScope::Project);
        assert_eq!(active[0].description, "eu-central-1");
    }

    #[test]
    fn same_scope_latest_update_wins() {
        let (_root, _agent, store) = store();
        let old = store
            .upsert(MemoryScope::Project, "build.tool", "使用 npm", true)
            .unwrap();
        // 稍后写入同键内容，updated_at 应更新并胜出。
        std::thread::sleep(std::time::Duration::from_millis(5));
        store
            .upsert(MemoryScope::Project, "build.tool", "使用 pnpm", true)
            .unwrap();

        let active = store.active();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].description, "使用 pnpm");
        // 更新写回同一文件。
        assert_eq!(active[0].path, old.path);
    }

    #[test]
    fn render_is_deterministic_and_respects_budget() {
        let (_root, _agent, store) = store();
        store
            .upsert(MemoryScope::Global, "a.first", "全局事实", true)
            .unwrap();
        store
            .upsert(MemoryScope::Project, "b.second", "项目事实", true)
            .unwrap();

        let block = render_pinned(&store.active(), 0).unwrap();
        assert!(block.starts_with("<memory>"));
        assert!(block.contains("- [全局] 全局事实"));
        assert!(block.contains("- [项目] 项目事实"));
        // 顺序确定性：subject_key 升序 → a.first 在 b.second 前。
        let first = block.find("a.first").unwrap_or(0);
        let _ = first;
        assert!(block.find("全局事实").unwrap() < block.find("项目事实").unwrap());

        // 预算极小：只保留一条并提示省略。
        let tiny = render_pinned(&store.active(), 10).unwrap();
        assert!(tiny.contains("因预算省略"));
    }

    #[test]
    fn unpinned_entries_are_not_injected() {
        let (_root, _agent, store) = store();
        store
            .upsert(MemoryScope::Project, "note.wip", "临时想法", false)
            .unwrap();
        assert!(render_pinned(&store.active(), 0).is_none());
    }

    #[test]
    fn find_by_name_or_subject_key_and_scope_prefix() {
        let (_root, _agent, store) = store();
        store
            .upsert(
                MemoryScope::Global,
                "project.deploy_region",
                "us-east-1",
                true,
            )
            .unwrap();
        store
            .upsert(
                MemoryScope::Project,
                "project.deploy_region",
                "eu-central-1",
                true,
            )
            .unwrap();

        let project = store.find("project:project.deploy_region").unwrap();
        assert_eq!(project.description, "eu-central-1");
        // 全局条目不在 active 集合中（被项目覆盖），仍可按作用域定位。
        let global = store.find("global:project.deploy_region").unwrap();
        assert_eq!(global.description, "us-east-1");
    }

    #[test]
    fn cjk_roundtrip_and_slug() {
        let (_root, _agent, store) = store();
        let entry = store
            .upsert(
                MemoryScope::Project,
                "项目.部署区域",
                "部署到 ap-east-1",
                true,
            )
            .unwrap();
        // 中文 subject_key 生成的文件名只能是安全字符。
        let file = entry
            .path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .to_string();
        assert!(file.ends_with(".md"));
        assert!(!file.contains('/'));
        let active = store.active();
        assert_eq!(active[0].description, "部署到 ap-east-1");
    }

    #[test]
    fn malformed_file_is_reported_not_fatal() {
        let (root, _agent, store) = store();
        let dir = root.path().join(".rab").join("memory");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("broken.md"), "not a frontmatter file").unwrap();

        let (entries, warnings) = store.load_all();
        assert!(entries.is_empty());
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("broken.md"));
    }

    #[test]
    fn recall_matches_cjk_terms_and_skips_unrelated() {
        let (_root, _agent, store) = store();
        store
            .upsert(
                MemoryScope::Project,
                "project.deploy_region",
                "部署到 eu-central-1",
                false,
            )
            .unwrap();
        store
            .upsert(MemoryScope::Project, "ui.color", "主色是绿色", false)
            .unwrap();

        let entries = store.active();
        let config = RecallConfig::default();
        let hits = recall(&entries, "本项目部署到哪个区域？", &config);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].subject_key, "project.deploy_region");

        let none = recall(&entries, "今天天气怎么样", &config);
        assert!(none.is_empty());
    }

    #[test]
    fn recall_matches_ascii_terms() {
        let (_root, _agent, store) = store();
        store
            .upsert(
                MemoryScope::Project,
                "build.tool",
                "统一使用 pnpm 安装依赖",
                false,
            )
            .unwrap();
        let entries = store.active();
        let hits = recall(&entries, "pnpm install fails", &RecallConfig::default());
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].description, "统一使用 pnpm 安装依赖");
    }

    #[test]
    fn recall_excludes_pinned_entries() {
        let (_root, _agent, store) = store();
        store
            .upsert(
                MemoryScope::Project,
                "project.deploy_region",
                "部署到 eu-central-1",
                true,
            )
            .unwrap();
        let hits = recall(&store.active(), "部署区域", &RecallConfig::default());
        assert!(hits.is_empty(), "pinned 条目已在系统提示中，不应重复召回");
    }

    #[test]
    fn recall_respects_limit_and_budget() {
        let (_root, _agent, store) = store();
        for index in 0..5 {
            store
                .upsert(
                    MemoryScope::Project,
                    &format!("deploy.region.{index}"),
                    "部署区域说明",
                    false,
                )
                .unwrap();
        }
        let entries = store.active();
        let hits = recall(
            &entries,
            "部署区域",
            &RecallConfig {
                limit: 2,
                max_chars: 0,
            },
        );
        assert_eq!(hits.len(), 2);

        let tiny = recall(
            &entries,
            "部署区域",
            &RecallConfig {
                limit: 4,
                max_chars: 20,
            },
        );
        assert!(tiny.len() <= 1, "预算过小时应只保留少量条目");
    }

    #[test]
    fn recall_block_wraps_hits() {
        let (_root, _agent, store) = store();
        store
            .upsert(
                MemoryScope::Project,
                "project.deploy_region",
                "部署到 eu-central-1",
                false,
            )
            .unwrap();
        let (block, count) =
            recall_block(&store.active(), "部署到哪个区域", &RecallConfig::default()).unwrap();
        assert_eq!(count, 1);
        assert!(block.starts_with("<memory-recall"));
        assert!(block.contains("[项目] 部署到 eu-central-1"));
        assert!(block.ends_with("</memory-recall>"));
    }
}
