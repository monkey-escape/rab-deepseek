//! 术语注册表：内置默认 + 全局/项目 `glossary.json`，渲染为稳定的 `<terminology>` 块。
//!
//! 加载规则（确定性）：
//! - 内置默认 < 全局 `~/.rab/agent/glossary.json` < 项目 `<repo>/.rab/glossary.json`
//! - 同一 canonical（大小写不敏感）高层覆盖低层；同层后出现者覆盖并告警
//! - 别名大小写不敏感；与 canonical 或其他条目的别名冲突时，自动丢弃低优先级
//!   别名并告警。这里只修复内存视图，不重写用户文件。
//! - 最终按 canonical 排序，保证同一输入生成字节稳定的提示块。

use serde::Deserialize;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::Path;

/// 术语文件格式版本；未知版本跳过该文件并告警。
pub const GLOSSARY_VERSION: u32 = 1;

/// 术语块默认字符预算。
pub const DEFAULT_GLOSSARY_BUDGET_CHARS: usize = 4000;

/// 术语块预算上限，避免异常配置让系统提示无界膨胀。
pub const MAX_GLOSSARY_BUDGET_CHARS: usize = 100_000;

/// 一条术语定义。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct GlossaryEntry {
    /// 规范名称；同一 canonical 在合并时去重。
    #[serde(default)]
    pub canonical: String,
    /// 别名；大小写不敏感参与冲突检测。
    #[serde(default)]
    pub aliases: Vec<String>,
    /// 一句话说明。
    #[serde(default)]
    pub summary: String,
    /// 明确排除的歧义（例如“不是 Alibaba OCR”）。
    #[serde(default)]
    pub not: Option<String>,
    /// 使用方式（例如命令）。
    #[serde(default)]
    pub usage: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GlossaryFile {
    // 缺失时落为 0，让版本检查给出“版本不受支持”而不是笼统的 JSON 无效。
    #[serde(default)]
    version: u32,
    #[serde(default)]
    entries: Vec<GlossaryEntry>,
}

/// 一次性加载并渲染，保证启动路径和会话刷新路径使用同一套预算/告警语义。
///
/// 返回（渲染块, 告警）；调用方负责决定如何展示告警。
pub fn load_and_render(
    project_root: &Path,
    agent_dir: &Path,
    budget_chars: usize,
) -> (Option<String>, Vec<String>) {
    let glossary = Glossary::load(project_root, agent_dir);
    glossary.render_with_warnings(budget_chars)
}

/// 合并后的术语表与加载告警。
#[derive(Debug, Clone, Default)]
pub struct Glossary {
    entries: Vec<GlossaryEntry>,
    pub warnings: Vec<String>,
}

impl Glossary {
    /// 从内置默认、全局文件与项目文件加载并合并。
    ///
    /// 文件缺失是正常情况；无效 JSON、未知版本会跳过该文件并写入告警。
    pub fn load(project_root: &Path, agent_dir: &Path) -> Self {
        let mut warnings = Vec::new();
        let mut merged: BTreeMap<String, (u8, GlossaryEntry)> = BTreeMap::new();

        for entry in default_entries() {
            insert_entry(&mut merged, 0, entry, &mut warnings);
        }

        let global_path = agent_dir.join("glossary.json");
        if let Some(entries) = read_layer(&global_path, &mut warnings) {
            for entry in entries {
                insert_entry(&mut merged, 1, entry, &mut warnings);
            }
        }

        let project_path = project_root.join(".rab").join("glossary.json");
        if let Some(entries) = read_layer(&project_path, &mut warnings) {
            for entry in entries {
                insert_entry(&mut merged, 2, entry, &mut warnings);
            }
        }

        let mut ranked: Vec<(u8, GlossaryEntry)> = merged.into_values().collect();
        ranked.sort_by(|a, b| {
            a.1.canonical
                .to_ascii_lowercase()
                .cmp(&b.1.canonical.to_ascii_lowercase())
                .then_with(|| a.1.canonical.cmp(&b.1.canonical))
        });
        repair_aliases(&mut ranked, &mut warnings);

        Self {
            entries: ranked.into_iter().map(|(_, entry)| entry).collect(),
            warnings,
        }
    }

    /// 合并后的条目（已按 canonical 稳定排序）。
    pub fn entries(&self) -> &[GlossaryEntry] {
        &self.entries
    }

    /// 是否没有可渲染的条目。
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 渲染块并一并交出加载告警，避免调用方重复实现预算/告警顺序。
    pub fn render_with_warnings(&self, budget_chars: usize) -> (Option<String>, Vec<String>) {
        (self.render(budget_chars), self.warnings.clone())
    }

    /// 渲染 `<terminology>` 块；`budget_chars = 0` 关闭。
    ///
    /// 预算包含标签、说明和省略提示本身；超出的条目按稳定顺序省略，
    /// 并追加“因预算省略”提示。
    pub fn render(&self, budget_chars: usize) -> Option<String> {
        if budget_chars == 0 || self.entries.is_empty() {
            return None;
        }
        const HEADER: &str =
            "<terminology note=\"术语表；与仓库现状或本地 --help 冲突时以本地为准\">\n";
        const FOOTER: &str = "</terminology>";
        // 为“（另有 N 条术语因预算省略）”预留固定空间。
        const NOTE_RESERVE: usize = 64;

        let header_len = HEADER.chars().count();
        let footer_len = FOOTER.chars().count();
        if budget_chars <= header_len + footer_len + NOTE_RESERVE {
            return None;
        }
        let body_budget = budget_chars - header_len - footer_len - NOTE_RESERVE;

        let mut body = String::new();
        let mut used = 0usize;
        let mut skipped = 0usize;
        for entry in &self.entries {
            let text = render_entry(entry);
            let cost = text.chars().count();
            if used + cost > body_budget {
                skipped += 1;
                continue;
            }
            used += cost;
            body.push_str(&text);
        }

        let mut block = String::with_capacity(budget_chars.min(16 * 1024));
        block.push_str(HEADER);
        block.push_str(&body);
        if skipped > 0 {
            block.push_str(&format!("（另有 {skipped} 条术语因预算省略）\n"));
        }
        block.push_str(FOOTER);
        Some(block)
    }
}

fn default_entries() -> Vec<GlossaryEntry> {
    vec![
        GlossaryEntry {
            canonical: "open-code-review".to_string(),
            // 大小写不敏感匹配已覆盖 `ocr`，渲染时只保留一种写法。
            aliases: vec!["OCR".to_string()],
            summary: "代码审查 CLI，用于审查本地代码改动。".to_string(),
            not: Some(
                "不是 Alibaba OCR，也不是光学字符识别（optical character recognition）。"
                    .to_string(),
            ),
            usage: Some("`ocr review` 运行代码审查。".to_string()),
        },
        GlossaryEntry {
            canonical: "coder".to_string(),
            aliases: Vec::new(),
            summary: "rab 的内置编码代理身份。".to_string(),
            not: Some("不是独立产品，也不是 Coder.com。".to_string()),
            usage: Some("系统提示中的“你是 coder”指 rab 内置代理。".to_string()),
        },
        GlossaryEntry {
            canonical: "web_fetch".to_string(),
            aliases: Vec::new(),
            summary: "rab 的网页正文抓取工具。".to_string(),
            not: Some("不是通用搜索；不自动把抓取内容写回术语表或记忆。".to_string()),
            usage: Some("仅当本地资料不足且需要外部事实时使用。".to_string()),
        },
    ]
}

fn read_layer(path: &Path, warnings: &mut Vec<String>) -> Option<Vec<GlossaryEntry>> {
    // 不用 `exists()` 预判：权限错误/损坏符号链接也会返回 false，会把真正的
    // 读取失败伪装成“文件缺失”。只有 NotFound 视为正常缺席。
    let content = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return None,
        Err(err) => {
            warnings.push(format!("无法读取术语表 {}：{err}", path.display()));
            return None;
        }
    };
    let file: GlossaryFile = match serde_json::from_str(&content) {
        Ok(file) => file,
        Err(err) => {
            warnings.push(format!(
                "术语表 JSON 无效，已跳过 {}：{err}",
                path.display()
            ));
            return None;
        }
    };
    if file.version != GLOSSARY_VERSION {
        warnings.push(format!(
            "术语表版本不受支持，已跳过 {}：version={}（支持 {}）",
            path.display(),
            file.version,
            GLOSSARY_VERSION
        ));
        return None;
    }

    let mut entries = Vec::new();
    for entry in file.entries {
        if let Some(entry) = normalize_entry(entry, path, warnings) {
            entries.push(entry);
        }
    }
    Some(entries)
}

fn normalize_entry(
    mut entry: GlossaryEntry,
    path: &Path,
    warnings: &mut Vec<String>,
) -> Option<GlossaryEntry> {
    entry.canonical = entry.canonical.trim().to_string();
    if entry.canonical.is_empty() {
        warnings.push(format!(
            "术语表 {} 中有条目缺少 canonical，已跳过",
            path.display()
        ));
        return None;
    }
    if entry.canonical.chars().any(char::is_whitespace) {
        warnings.push(format!(
            "术语表 {} 的 canonical“{}”包含空白，已跳过",
            path.display(),
            entry.canonical
        ));
        return None;
    }

    entry.summary = one_line(&entry.summary);
    if entry.summary.is_empty() {
        warnings.push(format!(
            "术语“{}”缺少 summary，已跳过（{}）",
            entry.canonical,
            path.display()
        ));
        return None;
    }
    let mut seen_aliases = HashSet::new();
    entry.aliases = entry
        .aliases
        .into_iter()
        // 别名同样折叠为单行，避免换行破坏 <terminology> 块布局。
        .map(|alias| one_line(&alias))
        .filter(|alias| !alias.is_empty() && seen_aliases.insert(alias.to_ascii_lowercase()))
        .collect();
    entry.not = normalize_optional(entry.not);
    entry.usage = normalize_optional(entry.usage);
    Some(entry)
}

fn normalize_optional(value: Option<String>) -> Option<String> {
    value
        .map(|value| one_line(&value))
        .filter(|value| !value.is_empty())
}

fn one_line(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn insert_entry(
    merged: &mut BTreeMap<String, (u8, GlossaryEntry)>,
    rank: u8,
    entry: GlossaryEntry,
    warnings: &mut Vec<String>,
) {
    let key = entry.canonical.to_ascii_lowercase();
    if let Some((previous_rank, _)) = merged.get(&key) {
        if *previous_rank == rank {
            warnings.push(format!(
                "术语表 canonical“{}”重复，已采用后出现的定义",
                entry.canonical
            ));
        } else if *previous_rank > rank {
            // 按优先级升序加载时不应发生；保守跳过低优先级定义。
            return;
        }
    }
    merged.insert(key, (rank, entry));
}

fn repair_aliases(entries: &mut [(u8, GlossaryEntry)], warnings: &mut Vec<String>) {
    let canonical_set: HashSet<String> = entries
        .iter()
        .map(|(_, entry)| entry.canonical.to_ascii_lowercase())
        .collect();

    // 高优先级条目先占用别名，保证同级别名冲突时项目覆盖全局。
    let mut order: Vec<usize> = (0..entries.len()).collect();
    order.sort_by(|&a, &b| {
        entries[b].0.cmp(&entries[a].0).then_with(|| {
            entries[a]
                .1
                .canonical
                .to_ascii_lowercase()
                .cmp(&entries[b].1.canonical.to_ascii_lowercase())
        })
    });

    let mut alias_owner: HashMap<String, String> = HashMap::new();
    for index in order {
        let (_, entry) = &mut entries[index];
        let own = entry.canonical.to_ascii_lowercase();
        let mut kept = Vec::with_capacity(entry.aliases.len());
        let mut seen = HashSet::new();
        for alias in entry.aliases.drain(..) {
            let key = alias.to_ascii_lowercase();
            // 同一 entry 内的重复别名（大小写不敏感）只保留首次出现。
            if !seen.insert(key.clone()) {
                continue;
            }
            if key == own {
                kept.push(alias);
                continue;
            }
            if canonical_set.contains(&key) {
                warnings.push(format!(
                    "术语“{}”的别名“{}”与另一条术语的 canonical 冲突，已忽略该别名",
                    entry.canonical, alias
                ));
                continue;
            }
            match alias_owner.get(&key) {
                Some(owner) if owner.to_ascii_lowercase() != own => {
                    warnings.push(format!(
                        "术语“{}”的别名“{}”已属于术语“{}”，已忽略该别名",
                        entry.canonical, alias, owner
                    ));
                    continue;
                }
                _ => {
                    alias_owner.insert(key, entry.canonical.clone());
                    kept.push(alias);
                }
            }
        }
        entry.aliases = kept;
    }
}

fn render_entry(entry: &GlossaryEntry) -> String {
    let mut text = String::new();
    text.push_str("- ");
    text.push_str(&sanitize_block_markers(&entry.canonical));
    if !entry.aliases.is_empty() {
        text.push_str("（别名：");
        text.push_str(&sanitize_block_markers(&entry.aliases.join("、")));
        text.push('）');
    }
    text.push('\n');
    text.push_str("  说明：");
    text.push_str(&sanitize_block_markers(&entry.summary));
    text.push('\n');
    if let Some(ref not) = entry.not {
        text.push_str("  不是：");
        text.push_str(&sanitize_block_markers(not));
        text.push('\n');
    }
    if let Some(ref usage) = entry.usage {
        text.push_str("  用法：");
        text.push_str(&sanitize_block_markers(usage));
        text.push('\n');
    }
    text
}

/// 把字段里可能提前闭合/重开 `<terminology>` 的 `<` 替换为 `[`。
///
/// 只处理紧跟 `terminology` 或 `/terminology` 的尖括号，保留 `Vec<T>` 等
/// 正常代码写法；换行已由 `one_line` 折叠。
fn sanitize_block_markers(value: &str) -> String {
    let lower = value.to_ascii_lowercase();
    let mut out = String::with_capacity(value.len());
    let mut last = 0;
    for (index, ch) in value.char_indices() {
        if ch != '<' {
            continue;
        }
        let rest = &lower[index + 1..];
        let rest = rest.strip_prefix('/').unwrap_or(rest);
        if rest.starts_with("terminology") {
            out.push_str(&value[last..index]);
            out.push('[');
            last = index + 1;
        }
    }
    out.push_str(&value[last..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn write_glossary(dir: &Path, name: &str, value: serde_json::Value) -> std::path::PathBuf {
        let path = dir.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, serde_json::to_string_pretty(&value).unwrap()).unwrap();
        path
    }

    fn glossary_json(entries: serde_json::Value) -> serde_json::Value {
        serde_json::json!({ "version": GLOSSARY_VERSION, "entries": entries })
    }

    #[test]
    fn defaults_cover_required_terms_and_render_sorted() {
        let project = TempDir::new().unwrap();
        let agent = TempDir::new().unwrap();
        let glossary = Glossary::load(project.path(), agent.path());
        assert!(glossary.warnings.is_empty(), "{:?}", glossary.warnings);
        let canonicals: Vec<&str> = glossary
            .entries()
            .iter()
            .map(|entry| entry.canonical.as_str())
            .collect();
        assert_eq!(canonicals, vec!["coder", "open-code-review", "web_fetch"]);

        let block = glossary.render(DEFAULT_GLOSSARY_BUDGET_CHARS).unwrap();
        assert!(block.starts_with("<terminology"));
        assert!(block.contains("open-code-review"));
        assert!(block.contains("OCR"));
        assert!(!block.contains("OCR、ocr"), "别名应大小写不敏感去重");
        assert!(block.contains("不是 Alibaba OCR"));
        assert!(block.contains("`ocr review`"));
        assert!(block.contains("Coder.com"));
        assert!(block.contains("web_fetch"));
        assert!(block.ends_with("</terminology>"));
    }

    #[test]
    fn project_overrides_global_canonical() {
        let project = TempDir::new().unwrap();
        let agent = TempDir::new().unwrap();
        write_glossary(
            agent.path(),
            "glossary.json",
            glossary_json(serde_json::json!([
                {
                    "canonical": "coder",
                    "aliases": ["global-coder"],
                    "summary": "全局定义"
                }
            ])),
        );
        write_glossary(
            project.path(),
            ".rab/glossary.json",
            glossary_json(serde_json::json!([
                {
                    "canonical": "CODER",
                    "aliases": ["project-coder"],
                    "summary": "项目定义"
                }
            ])),
        );

        let glossary = Glossary::load(project.path(), agent.path());
        let coder = glossary
            .entries()
            .iter()
            .find(|entry| entry.canonical.eq_ignore_ascii_case("coder"))
            .unwrap();
        assert_eq!(coder.summary, "项目定义");
        assert_eq!(coder.aliases, vec!["project-coder"]);
        assert!(
            !glossary
                .entries()
                .iter()
                .any(|entry| entry.aliases.iter().any(|alias| alias == "global-coder")),
            "被覆盖的低优先级定义不应留下别名"
        );
    }

    #[test]
    fn duplicate_and_multiline_aliases_are_normalized() {
        let project = TempDir::new().unwrap();
        let agent = TempDir::new().unwrap();
        write_glossary(
            agent.path(),
            "glossary.json",
            glossary_json(serde_json::json!([
                {
                    "canonical": "gamma",
                    "aliases": ["Alpha", "alpha", "multi\nline"],
                    "summary": "别名规范化"
                }
            ])),
        );

        let glossary = Glossary::load(project.path(), agent.path());
        let gamma = glossary
            .entries()
            .iter()
            .find(|entry| entry.canonical == "gamma")
            .unwrap();
        assert_eq!(gamma.aliases, vec!["Alpha", "multi line"]);
        let block = glossary.render(DEFAULT_GLOSSARY_BUDGET_CHARS).unwrap();
        assert!(!block.contains("multi\nline"));
        assert!(block.contains("multi line"));
    }

    #[test]
    fn alias_conflict_is_repaired_deterministically() {
        let project = TempDir::new().unwrap();
        let agent = TempDir::new().unwrap();
        write_glossary(
            agent.path(),
            "glossary.json",
            glossary_json(serde_json::json!([
                {
                    "canonical": "alpha",
                    "aliases": ["shared", "alpha-only"],
                    "summary": "甲的说明"
                },
                {
                    "canonical": "beta",
                    "aliases": ["shared"],
                    "summary": "乙的说明"
                }
            ])),
        );

        let glossary = Glossary::load(project.path(), agent.path());
        assert!(
            glossary
                .warnings
                .iter()
                .any(|warning| warning.contains("shared")),
            "{:?}",
            glossary.warnings
        );
        let alpha = glossary
            .entries()
            .iter()
            .find(|entry| entry.canonical == "alpha")
            .unwrap();
        let beta = glossary
            .entries()
            .iter()
            .find(|entry| entry.canonical == "beta")
            .unwrap();
        assert!(alpha.aliases.contains(&"shared".to_string()));
        assert!(!beta.aliases.contains(&"shared".to_string()));

        // 再次加载必须得到同样的修复结果。
        let again = Glossary::load(project.path(), agent.path());
        assert_eq!(glossary.entries(), again.entries());
    }

    #[test]
    fn alias_matching_another_canonical_is_dropped() {
        let project = TempDir::new().unwrap();
        let agent = TempDir::new().unwrap();
        write_glossary(
            project.path(),
            ".rab/glossary.json",
            glossary_json(serde_json::json!([
                {
                    "canonical": "gamma",
                    "aliases": ["coder"],
                    "summary": "与内置 canonical 冲突"
                }
            ])),
        );

        let glossary = Glossary::load(project.path(), agent.path());
        let gamma = glossary
            .entries()
            .iter()
            .find(|entry| entry.canonical == "gamma")
            .unwrap();
        assert!(gamma.aliases.is_empty());
        assert!(
            glossary
                .warnings
                .iter()
                .any(|warning| warning.contains("canonical")),
            "{:?}",
            glossary.warnings
        );
        // coder 仍是独立条目。
        assert!(
            glossary
                .entries()
                .iter()
                .any(|entry| entry.canonical == "coder")
        );
    }

    #[test]
    fn invalid_json_skips_file_and_keeps_defaults() {
        let project = TempDir::new().unwrap();
        let agent = TempDir::new().unwrap();
        let global = agent.path().join("glossary.json");
        std::fs::write(&global, "{ not json").unwrap();

        let glossary = Glossary::load(project.path(), agent.path());
        assert_eq!(glossary.entries().len(), 3);
        assert!(
            glossary
                .warnings
                .iter()
                .any(|warning| warning.contains("JSON 无效")),
            "{:?}",
            glossary.warnings
        );
    }

    #[test]
    fn a_bad_entry_is_skipped_without_dropping_the_file() {
        let project = TempDir::new().unwrap();
        let agent = TempDir::new().unwrap();
        write_glossary(
            agent.path(),
            "glossary.json",
            glossary_json(serde_json::json!([
                {
                    "canonical": "good-term",
                    "summary": "有效条目"
                },
                {
                    "summary": "缺少 canonical"
                },
                {
                    "canonical": "missing-summary"
                }
            ])),
        );

        let glossary = Glossary::load(project.path(), agent.path());
        assert!(
            glossary
                .entries()
                .iter()
                .any(|entry| entry.canonical == "good-term")
        );
        assert!(
            glossary
                .warnings
                .iter()
                .any(|warning| warning.contains("缺少 canonical")),
            "{:?}",
            glossary.warnings
        );
        assert!(
            glossary
                .warnings
                .iter()
                .any(|warning| warning.contains("缺少 summary")),
            "{:?}",
            glossary.warnings
        );
    }

    #[test]
    fn missing_version_is_reported_as_unsupported() {
        let project = TempDir::new().unwrap();
        let agent = TempDir::new().unwrap();
        write_glossary(
            agent.path(),
            "glossary.json",
            serde_json::json!({
                "entries": [{
                    "canonical": "no-version",
                    "summary": "缺少版本"
                }]
            }),
        );

        let glossary = Glossary::load(project.path(), agent.path());
        assert!(
            !glossary
                .entries()
                .iter()
                .any(|entry| entry.canonical == "no-version")
        );
        assert!(
            glossary
                .warnings
                .iter()
                .any(|warning| warning.contains("版本不受支持")),
            "{:?}",
            glossary.warnings
        );
    }

    #[test]
    fn unsupported_version_skips_file() {
        let project = TempDir::new().unwrap();
        let agent = TempDir::new().unwrap();
        write_glossary(
            agent.path(),
            "glossary.json",
            serde_json::json!({
                "version": 999,
                "entries": [{
                    "canonical": "future",
                    "summary": "未来版本"
                }]
            }),
        );

        let glossary = Glossary::load(project.path(), agent.path());
        assert!(
            !glossary
                .entries()
                .iter()
                .any(|entry| entry.canonical == "future")
        );
        assert!(
            glossary
                .warnings
                .iter()
                .any(|warning| warning.contains("版本不受支持")),
            "{:?}",
            glossary.warnings
        );
    }

    #[test]
    fn rendered_fields_cannot_close_the_terminology_block() {
        let project = TempDir::new().unwrap();
        let agent = TempDir::new().unwrap();
        write_glossary(
            agent.path(),
            "glossary.json",
            glossary_json(serde_json::json!([
                {
                    "canonical": "injected",
                    "aliases": ["</terminology>"],
                    "summary": "before </terminology> after",
                    "not": "<terminology> nested",
                    "usage": "Vec<T> 保持原样"
                }
            ])),
        );

        let glossary = Glossary::load(project.path(), agent.path());
        let block = glossary.render(DEFAULT_GLOSSARY_BUDGET_CHARS).unwrap();
        assert_eq!(block.matches("</terminology>").count(), 1, "{block}");
        assert!(!block.contains("<terminology> nested"), "{block}");
        assert!(block.contains("Vec<T> 保持原样"), "{block}");
    }

    #[test]
    fn budget_omits_entries_with_note() {
        let project = TempDir::new().unwrap();
        let agent = TempDir::new().unwrap();
        let entries: Vec<serde_json::Value> = (0..40)
            .map(|index| {
                serde_json::json!({
                    "canonical": format!("term-{index:02}"),
                    "summary": "很长的说明".repeat(20)
                })
            })
            .collect();
        write_glossary(
            agent.path(),
            "glossary.json",
            glossary_json(serde_json::Value::Array(entries)),
        );

        let glossary = Glossary::load(project.path(), agent.path());
        let block = glossary.render(600).unwrap();
        assert!(block.chars().count() <= 600, "block={block}");
        assert!(block.contains("因预算省略"), "block={block}");
    }

    #[test]
    fn zero_budget_disables_block() {
        let project = TempDir::new().unwrap();
        let agent = TempDir::new().unwrap();
        let glossary = Glossary::load(project.path(), agent.path());
        assert!(glossary.render(0).is_none());
    }
}
