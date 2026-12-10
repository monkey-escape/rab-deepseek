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

use serde::{Deserialize, Serialize};

/// 过期判定的默认天数（0 表示禁用）。
pub const DEFAULT_STALE_AFTER_DAYS: u64 = 90;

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

/// 允许进入提示词与召回的编码记忆类别。
///
/// 这是硬门禁：没有类别（旧条目）或使用其他类别的条目不会进入 active、
/// recall、pinned 或 index。用户入口（`remember` 与 `/memory add`）必须显式提供。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MemoryCategory {
    CodingPreference,
    CodingEnvironment,
    CodingWorkflow,
    ProjectKnowledge,
    Tooling,
}

impl MemoryCategory {
    pub const ALL: [Self; 5] = [
        Self::CodingPreference,
        Self::CodingEnvironment,
        Self::CodingWorkflow,
        Self::ProjectKnowledge,
        Self::Tooling,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::CodingPreference => "coding-preference",
            Self::CodingEnvironment => "coding-environment",
            Self::CodingWorkflow => "coding-workflow",
            Self::ProjectKnowledge => "project-knowledge",
            Self::Tooling => "tooling",
        }
    }

    /// 解析类别名；大小写不敏感，未知值返回 None。
    pub fn parse(value: &str) -> Option<Self> {
        let value = value.trim().to_ascii_lowercase();
        Self::ALL.into_iter().find(|category| {
            category.as_str() == value || category.as_str().replace('-', "") == value
        })
    }

    /// 供提示词与错误消息使用的允许值列表。
    pub fn allowed_list() -> String {
        Self::ALL
            .into_iter()
            .map(Self::as_str)
            .collect::<Vec<_>>()
            .join("、")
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
    /// 编码记忆类别；`None` 表示旧条目或非法值，不进入注入与召回。
    pub category: Option<MemoryCategory>,
    /// 是否注入系统提示词。
    pub pinned: bool,
    /// 元数据，不注入提示词。
    pub updated_at: String,
    /// 可选正文，P1 不注入。
    pub body: String,
    /// 可选过期时间（RFC3339）；过期后不再进入 active/recall/pinned。
    pub expires_at: Option<String>,
    /// 可选稳定性："evergreen" / "stable" / "volatile"。
    pub volatility: Option<String>,
    /// 可选最后确认时间（RFC3339）；与 updated_at 取较新者计算新鲜度。
    pub last_verified_at: Option<String>,
    pub path: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Freshness {
    Fresh,
    Current,
    Stale,
    Expired,
}

impl Freshness {
    pub fn label(self) -> &'static str {
        match self {
            Self::Fresh => "新鲜",
            Self::Current => "有效",
            Self::Stale => "陈旧",
            Self::Expired => "已过期",
        }
    }

    pub fn recall_weight(self) -> f64 {
        match self {
            Self::Fresh => 1.0,
            Self::Current => 0.9,
            Self::Stale => 0.65,
            Self::Expired => 0.0,
        }
    }
}

impl MemoryEntry {
    /// 是否属于允许的编码记忆类别（旧的无类别条目返回 false）。
    pub fn is_coding_allowed(&self) -> bool {
        self.category.is_some()
    }

    pub fn is_expired(&self) -> bool {
        self.is_expired_at(chrono::Local::now())
    }

    /// 以固定快照时间判断过期；会话内召回重放必须使用同一时间，
    /// 否则条目跨过 `expires_at` 会改写历史消息前缀。
    pub fn is_expired_at(&self, now: chrono::DateTime<chrono::Local>) -> bool {
        expires_at_in_past_at(self.expires_at.as_deref(), now)
    }

    pub fn is_volatile(&self) -> bool {
        self.volatility.as_deref() == Some("volatile")
    }

    /// 基于内容更新时间/最后确认时间与 volatility 年龄带计算新鲜度。
    pub fn freshness(&self) -> Freshness {
        self.freshness_at(chrono::Local::now())
    }

    pub fn freshness_at(&self, now: chrono::DateTime<chrono::Local>) -> Freshness {
        if self.is_expired_at(now) {
            return Freshness::Expired;
        }
        let volatility = self.volatility.as_deref().unwrap_or("stable");
        if volatility == "evergreen" {
            return Freshness::Fresh;
        }
        let reference = self
            .last_verified_at
            .as_deref()
            .and_then(parse_local_time)
            .into_iter()
            .chain(parse_local_time(&self.updated_at))
            .max();
        let Some(reference) = reference else {
            return Freshness::Fresh;
        };
        let age_days = now.signed_duration_since(reference).num_days().max(0);
        let (fresh_days, current_days) = match volatility {
            "volatile" => (7, 30),
            _ => (90, 365),
        };
        if age_days < fresh_days {
            Freshness::Fresh
        } else if age_days < current_days {
            Freshness::Current
        } else {
            Freshness::Stale
        }
    }
}

fn parse_local_time(value: &str) -> Option<chrono::DateTime<chrono::Local>> {
    chrono::DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|time| time.with_timezone(&chrono::Local))
}

fn expires_at_in_past_at(value: Option<&str>, now: chrono::DateTime<chrono::Local>) -> bool {
    let Some(value) = value else {
        return false;
    };
    chrono::DateTime::parse_from_rfc3339(value)
        .map(|time| time.with_timezone(&chrono::Local) <= now)
        .unwrap_or(false)
}

/// 新增/更新条目时可选的 freshness 元数据。
#[derive(Debug, Clone, Default)]
pub struct MemoryMeta {
    /// `None` 表示保留原值；`Some` 表示覆盖。
    pub expires_at: Option<String>,
    /// `None` 表示保留原值；`Some` 表示覆盖（stable / volatile）。
    pub volatility: Option<String>,
}

/// 修订快照（不包含文件路径）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemorySnapshot {
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<MemoryCategory>,
    pub pinned: bool,
    pub updated_at: String,
    #[serde(default)]
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volatility: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_verified_at: Option<String>,
}

impl From<&MemoryEntry> for MemorySnapshot {
    fn from(entry: &MemoryEntry) -> Self {
        Self {
            description: entry.description.clone(),
            category: entry.category,
            pinned: entry.pinned,
            updated_at: entry.updated_at.clone(),
            body: entry.body.clone(),
            expires_at: entry.expires_at.clone(),
            volatility: entry.volatility.clone(),
            last_verified_at: entry.last_verified_at.clone(),
        }
    }
}

/// 一条记忆修订记录（append-only JSONL）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryRevision {
    pub at: String,
    /// create / update / pin / unpin / verify / remove / prune / reclassify
    pub op: String,
    /// global / project
    pub scope: String,
    /// 项目作用域对应的仓库路径。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    pub subject_key: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<MemorySnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<MemorySnapshot>,
}

/// 全局 + 项目两个记忆目录。
#[derive(Debug, Clone)]
pub struct MemoryStore {
    global_dir: PathBuf,
    project_dir: PathBuf,
    project_root: PathBuf,
}

impl MemoryStore {
    pub fn new(project_root: &Path, agent_dir: &Path) -> Self {
        Self {
            global_dir: agent_dir.join("memory"),
            project_dir: project_root.join(".rab").join("memory"),
            project_root: project_root.to_path_buf(),
        }
    }

    /// 追加式修订日志；放在全局目录，避免进入项目 git。
    pub fn history_path(&self) -> PathBuf {
        self.global_dir.join("history.jsonl")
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

    /// 以固定快照时间解析有效记忆，供会话级召回快照使用。
    pub fn active_at(&self, now: chrono::DateTime<chrono::Local>) -> Vec<MemoryEntry> {
        let (entries, _) = self.load_all();
        active_entries_at(&entries, now)
    }

    /// 列出缺少或使用非法 category 的旧条目（不进入 active/注入/召回）。
    pub fn legacy_entries(&self) -> Vec<MemoryEntry> {
        let (entries, _) = self.load_all();
        let mut legacy: Vec<MemoryEntry> = entries
            .into_iter()
            .filter(|entry| !entry.is_coding_allowed())
            .collect();
        legacy.sort_by(|a, b| {
            a.scope
                .label()
                .cmp(b.scope.label())
                .then_with(|| a.subject_key.cmp(&b.subject_key))
                .then_with(|| a.name.cmp(&b.name))
        });
        legacy
    }

    /// 按 subject_key 更新已有条目（写入指定作用域）。
    ///
    /// 只能更新**已存在**的条目：新增必须走 [`Self::upsert_categorized`]，否则
    /// 会绕过类别必填与内容门禁。保留该入口只是为了让更新既有条目的调用方
    /// 不必重复声明类别。
    pub fn upsert(
        &self,
        scope: MemoryScope,
        subject_key: &str,
        description: &str,
        pinned: bool,
    ) -> anyhow::Result<MemoryEntry> {
        self.upsert_inner(
            scope,
            None,
            subject_key,
            description,
            pinned,
            MemoryMeta::default(),
        )
    }

    pub fn upsert_with_meta(
        &self,
        scope: MemoryScope,
        subject_key: &str,
        description: &str,
        pinned: bool,
        meta: MemoryMeta,
    ) -> anyhow::Result<MemoryEntry> {
        self.upsert_inner(scope, None, subject_key, description, pinned, meta)
    }

    /// 带显式编码类别的 upsert。
    pub fn upsert_categorized(
        &self,
        scope: MemoryScope,
        category: MemoryCategory,
        subject_key: &str,
        description: &str,
        pinned: bool,
    ) -> anyhow::Result<MemoryEntry> {
        self.upsert_inner(
            scope,
            Some(category),
            subject_key,
            description,
            pinned,
            MemoryMeta::default(),
        )
    }

    /// 带显式编码类别与 freshness 元数据的 upsert。
    pub fn upsert_categorized_with_meta(
        &self,
        scope: MemoryScope,
        category: MemoryCategory,
        subject_key: &str,
        description: &str,
        pinned: bool,
        meta: MemoryMeta,
    ) -> anyhow::Result<MemoryEntry> {
        self.upsert_inner(
            scope,
            Some(category),
            subject_key,
            description,
            pinned,
            meta,
        )
    }

    /// 测试专用：等价于改造前的 `upsert` 语义（新条目默认 `project-knowledge`），
    /// 让既有测试 fixture 不必逐一声明类别。生产代码不得调用。
    #[cfg(test)]
    pub fn upsert_legacy_for_test(
        &self,
        scope: MemoryScope,
        subject_key: &str,
        description: &str,
        pinned: bool,
    ) -> anyhow::Result<MemoryEntry> {
        self.upsert_inner(
            scope,
            Some(MemoryCategory::ProjectKnowledge),
            subject_key,
            description,
            pinned,
            MemoryMeta::default(),
        )
    }

    /// 测试专用：带 freshness 元数据的旧语义 `upsert`。生产代码不得调用。
    #[cfg(test)]
    pub fn upsert_with_meta_legacy_for_test(
        &self,
        scope: MemoryScope,
        subject_key: &str,
        description: &str,
        pinned: bool,
        meta: MemoryMeta,
    ) -> anyhow::Result<MemoryEntry> {
        self.upsert_inner(
            scope,
            Some(MemoryCategory::ProjectKnowledge),
            subject_key,
            description,
            pinned,
            meta,
        )
    }

    fn upsert_inner(
        &self,
        scope: MemoryScope,
        category: Option<MemoryCategory>,
        subject_key: &str,
        description: &str,
        pinned: bool,
        meta: MemoryMeta,
    ) -> anyhow::Result<MemoryEntry> {
        let subject_key = subject_key.trim();
        let description = description.trim();
        if subject_key.is_empty() {
            anyhow::bail!("subject_key 不能为空");
        }
        // subject_key 会进入 <memory-index> 与 memory 工具输出；存储层再
        // 做一次凭证检测（自动生成的键不检查“秘密”短语，避免误伤
        // 已通过内容门禁的描述）。
        crate::memory_gate::validate_credential_material(subject_key)
            .map_err(anyhow::Error::msg)?;
        if description.is_empty() {
            anyhow::bail!("描述不能为空");
        }
        if let Some(ref value) = meta.expires_at
            && chrono::DateTime::parse_from_rfc3339(value).is_err()
        {
            anyhow::bail!("expires_at 必须是 RFC3339 时间：{value}");
        }
        if let Some(ref value) = meta.volatility
            && !matches!(value.as_str(), "evergreen" | "stable" | "volatile")
        {
            anyhow::bail!("volatility 只能是 evergreen、stable 或 volatile：{value}");
        }

        let dir = scope.dir(self);
        fs::create_dir_all(dir)?;
        let (entries, _) = self.load_all();
        let existing = entries
            .iter()
            .find(|e| e.scope == scope && e.subject_key == subject_key);
        let before = existing.cloned();

        let (name, path) = match existing {
            Some(e) => (e.name.clone(), e.path.clone()),
            None => {
                let slug = unique_slug(dir, subject_key);
                (slug.clone(), dir.join(format!("{slug}.md")))
            }
        };
        // 显式元数据优先；否则保留未过期条目的设置。已过期条目更新内容时
        // 默认清除过期时间，避免刚写入就再次不可见。
        let expires_at = meta.expires_at.or_else(|| {
            existing
                .filter(|entry| !entry.is_expired())
                .and_then(|entry| entry.expires_at.clone())
        });
        let volatility = meta
            .volatility
            .or_else(|| existing.and_then(|entry| entry.volatility.clone()));
        // 显式类别优先；更新已有条目时保留其类别（旧条目的 None 保持 None，
        // 必须显式 reclassify）。
        let category = match category {
            Some(category) => Some(category),
            None => match existing {
                Some(entry) => entry.category,
                // 新条目必须显式指定类别：兼容入口不得绕过类别必填与内容门禁。
                None => anyhow::bail!(
                    "新增记忆必须显式指定 category；请使用 upsert_categorized（用户入口用 /memory add --category 或 remember）"
                ),
            },
        };
        let entry = MemoryEntry {
            scope,
            name,
            description: description.to_string(),
            subject_key: subject_key.to_string(),
            category,
            pinned,
            updated_at: chrono::Local::now().to_rfc3339(),
            body: existing.map(|e| e.body.clone()).unwrap_or_default(),
            expires_at,
            volatility,
            // 更新内容不重置“最后确认”：AGENTS 约定更新保留既有新鲜度，
            // 仅 `verify` 刷新该时间。
            last_verified_at: existing.and_then(|e| e.last_verified_at.clone()),
            path,
        };
        write_entry(&entry)?;
        self.record_revision(
            if before.is_some() { "update" } else { "create" },
            before.as_ref(),
            Some(&entry),
        );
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
            .filter(|e| matches_target(e, &needle_lower))
            .collect();
        match matches.as_slice() {
            [entry] => Ok((*entry).clone()),
            [] => {
                // 未命中的条目可能不在 active 集合中（被冲突覆盖），再查原始加载结果。
                let (all, _) = self.load_all();
                let raw: Vec<&MemoryEntry> = all
                    .iter()
                    .filter(|e| scope_filter.is_none_or(|s| e.scope == s))
                    .filter(|e| matches_target(e, &needle_lower))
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
        let before = self.find(target)?;
        if pinned && !before.is_coding_allowed() {
            anyhow::bail!(
                "记忆“{}”缺少或使用非法 category，不能固定；请先 /memory reclassify {} <类别> 或 /memory rm {}",
                before.name,
                before.name,
                before.name
            );
        }
        let mut entry = before.clone();
        entry.pinned = pinned;
        entry.updated_at = chrono::Local::now().to_rfc3339();
        write_entry(&entry)?;
        self.record_revision(
            if pinned { "pin" } else { "unpin" },
            Some(&before),
            Some(&entry),
        );
        Ok(entry)
    }

    /// 为旧条目补充或更换编码类别，使其重新进入 active/注入/召回。
    pub fn reclassify(
        &self,
        target: &str,
        category: MemoryCategory,
    ) -> anyhow::Result<MemoryEntry> {
        let before = self.find_for_reclassify(target)?;
        // 与 verify 一致：过期条目只改元数据不会让它重新可见。
        if before.is_expired() {
            anyhow::bail!(
                "条目已过期（expires_at: {}）；请先更新内容或过期时间，再执行 reclassify",
                before.expires_at.as_deref().unwrap_or("-")
            );
        }
        // reclassify 是旧条目的迁移入口，不能绕过内容门禁：旧条目里的个人/
        // 秘密内容必须在这里被拒绝，而不是换个 category 就进入注入。
        crate::memory_gate::validate_memory_content_with_timeout(
            &before.description,
            crate::memory_gate::COMMAND_GATE_TIMEOUT_MS,
        )
        .map_err(anyhow::Error::msg)?;
        // body 不参与 category/远端分类，但会由 memory 工具原样返回；这里
        // 至少做本地秘密检测，避免换类别把秘密重新带进上下文。
        crate::memory_gate::validate_secret_material(&before.body).map_err(anyhow::Error::msg)?;
        let mut entry = before.clone();
        entry.category = Some(category);
        // 纯元数据变更：不刷新 updated_at，否则陈旧条目会瞬间变新鲜并躲过
        // `prune --days`；审计时间由修订记录负责。
        write_entry(&entry)?;
        self.record_revision("reclassify", Some(&before), Some(&entry));
        Ok(entry)
    }

    /// reclassify 的目标解析：无作用域前缀时优先匹配唯一的旧条目。
    ///
    /// `find` 先查 active；若另一作用域存在同名/同键的 active 条目，裸名称会
    /// 命中它而不是待迁移的旧条目。迁移命令因此先看 legacy 集合，只有未命中
    /// 才回退到普通 `find`（允许给 active 条目换类别）。
    fn find_for_reclassify(&self, target: &str) -> anyhow::Result<MemoryEntry> {
        let trimmed = target.trim();
        let (scope_filter, needle) = match trimmed.split_once(':') {
            Some(("global", rest)) => (Some(MemoryScope::Global), rest),
            Some(("project", rest)) => (Some(MemoryScope::Project), rest),
            _ => (None, trimmed),
        };
        let matches: Vec<MemoryEntry> = self
            .legacy_entries()
            .into_iter()
            .filter(|entry| scope_filter.is_none_or(|scope| entry.scope == scope))
            .filter(|entry| {
                entry.name.eq_ignore_ascii_case(needle)
                    || entry.subject_key.eq_ignore_ascii_case(needle)
            })
            .collect();
        match matches.as_slice() {
            [entry] => Ok(entry.clone()),
            [] => self.find(target),
            _ => anyhow::bail!("旧记忆名称有歧义：{target}（请用 global:/project: 前缀区分）"),
        }
    }

    /// 标记条目已确认：刷新 freshness 时钟，不修改内容与 updated_at。
    pub fn verify(&self, target: &str) -> anyhow::Result<MemoryEntry> {
        let before = self.find(target)?;
        // 过期条目仅刷新 `last_verified_at` 不会改变“已过期”状态，反而让
        // 用户误以为确认成功；要求先更新内容或过期时间。
        if before.is_expired() {
            anyhow::bail!(
                "条目已过期（expires_at: {}）；请先更新内容或过期时间，再执行 verify",
                before.expires_at.as_deref().unwrap_or("-")
            );
        }
        if !before.is_coding_allowed() {
            anyhow::bail!(
                "记忆“{}”缺少或使用非法 category，不能标记确认；请先 /memory reclassify {} <类别> 或 /memory rm {}",
                before.name,
                before.name,
                before.name
            );
        }
        let mut entry = before.clone();
        entry.last_verified_at = Some(chrono::Local::now().to_rfc3339());
        write_entry(&entry)?;
        self.record_revision("verify", Some(&before), Some(&entry));
        Ok(entry)
    }

    /// 删除一条记忆，返回被删除的条目。
    pub fn remove(&self, target: &str) -> anyhow::Result<MemoryEntry> {
        let entry = self.find(target)?;
        self.remove_entry(&entry)?;
        Ok(entry)
    }

    /// 删除指定条目文件（不做名称解析，供 prune 处理被覆盖条目）。
    pub fn remove_entry(&self, entry: &MemoryEntry) -> anyhow::Result<()> {
        self.remove_entry_with_op(entry, "remove")
    }

    /// 删除并指定修订操作名（`remove` 或 `prune`）。
    pub fn remove_entry_with_op(&self, entry: &MemoryEntry, op: &str) -> anyhow::Result<()> {
        fs::remove_file(&entry.path)?;
        self.record_revision(op, Some(entry), None);
        Ok(())
    }

    /// 列出修订记录（新到旧）。默认只看当前项目 + 全局。
    pub fn revisions(
        &self,
        target: Option<&str>,
        limit: usize,
    ) -> anyhow::Result<Vec<MemoryRevision>> {
        let path = self.history_path();
        let content = match fs::read_to_string(&path) {
            Ok(content) => content,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(err.into()),
        };
        let needle = target.map(|t| {
            t.trim()
                .trim_start_matches("global:")
                .trim_start_matches("project:")
                .to_lowercase()
        });
        let project = self.project_root.to_string_lossy();
        let mut revisions: Vec<MemoryRevision> = content
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .filter(|revision: &MemoryRevision| {
                revision.scope == "global" || revision.project.as_deref() == Some(project.as_ref())
            })
            .filter(|revision| {
                needle.as_deref().is_none_or(|needle| {
                    revision.name.to_lowercase() == needle
                        || revision.subject_key.to_lowercase() == needle
                })
            })
            .collect();
        revisions.reverse();
        revisions.truncate(limit.clamp(1, 100));
        Ok(revisions)
    }

    /// 超过 `days` 天未更新的条目（`days = 0` 表示禁用）。
    pub fn stale_entries(&self, days: u64, entries: &[MemoryEntry]) -> Vec<MemoryEntry> {
        let now = chrono::Local::now();
        entries
            .iter()
            .filter(|entry| {
                // expires_at 与全局天数无关：已过期条目始终可被列出/清理。
                if entry.is_expired() {
                    return true;
                }
                // evergreen 永不老化，也不参与按年龄清理。
                if entry.volatility.as_deref() == Some("evergreen") {
                    return false;
                }
                // 条目自身的 volatility 年龄带已是 stale 时，无需等全局天数。
                if entry.freshness_at(now) == Freshness::Stale {
                    return true;
                }
                if days == 0 {
                    return false;
                }
                // 年龄基准与 freshness 一致：取 last_verified_at 与 updated_at
                // 的较新者，因此 /memory verify 能保护条目不被按年龄清理。
                let reference = entry
                    .last_verified_at
                    .as_deref()
                    .and_then(parse_local_time)
                    .into_iter()
                    .chain(parse_local_time(&entry.updated_at))
                    .max();
                let Some(reference) = reference else {
                    return false;
                };
                now.signed_duration_since(reference).num_days() >= days as i64
            })
            .cloned()
            .collect()
    }

    fn record_revision(&self, op: &str, before: Option<&MemoryEntry>, after: Option<&MemoryEntry>) {
        let Some(reference) = after.or(before) else {
            return;
        };
        let revision = MemoryRevision {
            at: chrono::Local::now().to_rfc3339(),
            op: op.to_string(),
            scope: match reference.scope {
                MemoryScope::Global => "global",
                MemoryScope::Project => "project",
            }
            .to_string(),
            project: match reference.scope {
                MemoryScope::Project => Some(self.project_root.to_string_lossy().to_string()),
                MemoryScope::Global => None,
            },
            subject_key: reference.subject_key.clone(),
            name: reference.name.clone(),
            before: before.map(MemorySnapshot::from),
            after: after.map(MemorySnapshot::from),
        };
        if let Err(err) = self.append_revision(&revision) {
            tracing::warn!(error = %err, "写入记忆修订记录失败");
        }
    }

    fn append_revision(&self, revision: &MemoryRevision) -> anyhow::Result<()> {
        const MAX_HISTORY_BYTES: u64 = 2 * 1024 * 1024;
        fs::create_dir_all(&self.global_dir)?;
        let path = self.history_path();
        if fs::metadata(&path).is_ok_and(|meta| meta.len() > MAX_HISTORY_BYTES) {
            let rotated = self.global_dir.join(format!(
                "history.{}.jsonl",
                chrono::Local::now().format("%Y%m%d%H%M%S")
            ));
            let _ = fs::rename(&path, rotated);
        }
        let mut line = serde_json::to_string(revision)?;
        line.push('\n');
        use std::io::Write;
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?;
        file.write_all(line.as_bytes())?;
        Ok(())
    }
}

/// 条目距今天数（以 `last_verified_at` 与 `updated_at` 的较新者为基准）；
/// 解析失败返回 None。
pub fn age_days(entry: &MemoryEntry) -> Option<i64> {
    let reference = entry
        .last_verified_at
        .as_deref()
        .and_then(parse_local_time)
        .into_iter()
        .chain(parse_local_time(&entry.updated_at))
        .max()?;
    Some(
        chrono::Local::now()
            .signed_duration_since(reference)
            .num_days(),
    )
}

/// 名称/键匹配：两侧统一小写比较。
///
/// `find` 先在 active 集合查找、再回退到原始加载结果；两处必须用同一规则，
/// 否则非 ASCII 名称（例如带重音字母）可能在 active 命中但回退不命中。
fn matches_target(entry: &MemoryEntry, needle_lower: &str) -> bool {
    entry.name.to_lowercase() == needle_lower || entry.subject_key.to_lowercase() == needle_lower
}

/// 按冲突规则挑选有效条目：项目覆盖全局，同层取最新，名称兜底排序。
///
/// 这是按墙钟过滤的便捷包装；会话内需要稳定视图时使用 [`active_entries_at`]
/// 固定快照时间。
pub fn active_entries(entries: &[MemoryEntry]) -> Vec<MemoryEntry> {
    active_entries_at(entries, chrono::Local::now())
}

/// 以固定快照时间过滤过期条目并解析冲突。
pub fn active_entries_at(
    entries: &[MemoryEntry],
    now: chrono::DateTime<chrono::Local>,
) -> Vec<MemoryEntry> {
    let mut best: HashMap<&str, &MemoryEntry> = HashMap::new();
    for entry in entries {
        if !entry.is_coding_allowed() || entry.is_expired_at(now) {
            continue;
        }
        match best.get(entry.subject_key.as_str()) {
            None => {
                best.insert(entry.subject_key.as_str(), entry);
            }
            Some(current) => {
                // 项目覆盖全局；同层比较 `updated_at` 的解析值（RFC3339 字符串
                // 在不同时区偏移下不能直接按字典序比较）。
                let new_is_project = entry.scope == MemoryScope::Project;
                let current_is_project = current.scope == MemoryScope::Project;
                let newer = match (new_is_project, current_is_project) {
                    (true, false) => true,
                    (false, true) => false,
                    _ => newer_updated_at(entry, current),
                };
                if newer {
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

/// 比较两条同作用域记忆的 `updated_at`：优先按 RFC3339 解析结果比较，
/// 任一侧无法解析时退回字符串比较（保证确定性）。
fn newer_updated_at(candidate: &MemoryEntry, current: &MemoryEntry) -> bool {
    match (
        parse_local_time(&candidate.updated_at),
        parse_local_time(&current.updated_at),
    ) {
        (Some(a), Some(b)) => {
            if a == b {
                candidate.updated_at > current.updated_at
            } else {
                a > b
            }
        }
        _ => candidate.updated_at > current.updated_at,
    }
}

/// `max_chars` 未设置且窗口未知时使用的默认召回预算。
pub const DEFAULT_RECALL_MAX_CHARS: usize = 2400;

/// 每轮召回的配置。
#[derive(Debug, Clone)]
pub struct RecallConfig {
    /// 最多注入的条目数；0 表示关闭召回。
    pub limit: usize,
    /// 注入内容的显式字符上限；0 表示不设显式上限，此时仍受窗口派生的
    /// 动态字符预算约束（窗口/10 × 2 字符，窗口未知时用 `DEFAULT_RECALL_MAX_CHARS`）。
    pub max_chars: usize,
    /// 当前模型上下文窗口（token）；0 表示未知。
    /// 用于推导字符预算（窗口/10 × 2 字符）。该换算按 2 字符/token 设计，
    /// 纯 CJK 的实际 token 可达窗口约 15%；compaction 开销按 1 token/字符
    /// 计入这个最坏值，因此不会低估（`overhead_tokens_per_user`）。
    pub context_window_tokens: usize,
}

impl Default for RecallConfig {
    fn default() -> Self {
        Self {
            limit: 4,
            max_chars: DEFAULT_RECALL_MAX_CHARS,
            context_window_tokens: 0,
        }
    }
}

impl RecallConfig {
    /// 动态预算：显式 `max_chars` 与窗口派生的字符预算取较小值。
    ///
    /// 窗口预算按 1 token = 2 字符粗略换算（窗口/10 × 2 字符），并保证至少
    /// 256 字符，避免小窗口下召回失效。
    /// `max_chars = 0` 不再表示“无界”：显式上限关闭后，窗口派生的字符预算
    /// （窗口未知时 `DEFAULT_RECALL_MAX_CHARS`）仍是硬性字符上限，注入块在
    /// 字符数上有确定界。token 开销见 [`RecallConfig::overhead_tokens_per_user`]。
    pub fn effective_max_chars(&self) -> usize {
        let dynamic = if self.context_window_tokens == 0 {
            DEFAULT_RECALL_MAX_CHARS
        } else {
            (self.context_window_tokens / 10).saturating_mul(2).max(256)
        };
        if self.max_chars == 0 {
            dynamic
        } else if self.context_window_tokens == 0 {
            self.max_chars
        } else {
            self.max_chars.min(dynamic)
        }
    }

    pub fn with_context_tokens(mut self, tokens: usize) -> Self {
        self.context_window_tokens = tokens;
        self
    }

    /// 单条 user 消息召回块的 token 开销上界，用于 compaction/上下文预算。
    ///
    /// history 侧估算器按 `bytes/4` 计 token。UTF-8 每字符最多 4 字节，因此
    /// `bytes/4 <= 字符数`；召回块总字符数不超过 `effective_max_chars()` 加上
    /// 标签/条目包装的固定余量，所以“1 token/字符 + 160”是该估算器下的严格上界。
    /// `limit = 0` 时为 0。
    pub fn overhead_tokens_per_user(&self) -> u64 {
        if self.limit == 0 {
            return 0;
        }
        self.effective_max_chars().saturating_add(160) as u64
    }
}

const BM25_K1: f64 = 1.2;
const BM25_B: f64 = 0.75;

/// 从有效记忆中召回与查询相关的非 pinned 条目。
///
/// DeepSeek 不提供 embeddings 接口，这里使用本地 BM25（ASCII 词 + 中文二字组），
/// 零索引、零网络；同分时较新条目优先。快照由调用方固定。
pub fn recall(entries: &[MemoryEntry], query: &str, config: &RecallConfig) -> Vec<MemoryEntry> {
    recall_at(entries, query, config, chrono::Local::now())
}

/// 以固定快照时间执行召回；过期与新鲜度都按 `now` 判断，保证同一会话内
/// 历史消息的召回重放逐字节稳定。
pub fn recall_at(
    entries: &[MemoryEntry],
    query: &str,
    config: &RecallConfig,
    now: chrono::DateTime<chrono::Local>,
) -> Vec<MemoryEntry> {
    if config.limit == 0 {
        return Vec::new();
    }
    let query_tokens = dedup_tokens(tokenize(query));
    if query_tokens.is_empty() {
        return Vec::new();
    }

    struct Document<'a> {
        entry: &'a MemoryEntry,
        haystack: String,
        term_freq: HashMap<String, usize>,
        length: usize,
    }

    let documents: Vec<Document<'_>> = entries
        .iter()
        .filter(|entry| {
            entry.is_coding_allowed()
                && !entry.pinned
                && !entry.description.is_empty()
                && !entry.is_expired_at(now)
        })
        .map(|entry| {
            let haystack = format!(
                "{} {} {} {}",
                entry.description, entry.subject_key, entry.name, entry.body
            )
            .to_lowercase();
            let tokens = tokenize(&haystack);
            let mut term_freq: HashMap<String, usize> = HashMap::new();
            for token in &tokens {
                *term_freq.entry(token.clone()).or_insert(0) += 1;
            }
            Document {
                entry,
                haystack,
                length: tokens.len(),
                term_freq,
            }
        })
        .collect();
    if documents.is_empty() {
        return Vec::new();
    }

    let total = documents.len() as f64;
    let average_length =
        documents.iter().map(|doc| doc.length as f64).sum::<f64>() / total.max(1.0);
    let idf: HashMap<&str, f64> = query_tokens
        .iter()
        .map(|token| {
            let df = documents
                .iter()
                .filter(|doc| doc.term_freq.contains_key(token))
                .count() as f64;
            let value = (1.0 + (total - df + 0.5) / (df + 0.5)).ln();
            (token.as_str(), value)
        })
        .collect();
    let phrase = query.trim().to_lowercase();

    let mut scored: Vec<(f64, &MemoryEntry)> = documents
        .iter()
        .filter_map(|doc| {
            let mut score = 0.0f64;
            for token in &query_tokens {
                let Some(&frequency) = doc.term_freq.get(token) else {
                    continue;
                };
                let freq = frequency as f64;
                let length_ratio = doc.length as f64 / average_length.max(1.0);
                let denominator = freq + BM25_K1 * (1.0 - BM25_B + BM25_B * length_ratio);
                score += idf[token.as_str()] * (freq * (BM25_K1 + 1.0)) / denominator;
            }
            if score <= 0.0 {
                return None;
            }
            // 整句命中比零散词命中更可信。
            if !phrase.is_empty() && doc.haystack.contains(&phrase) {
                score += 1.0;
            }
            score *= doc.entry.freshness_at(now).recall_weight();
            Some((score, doc.entry))
        })
        .collect();
    scored.sort_by(|a, b| {
        b.0.total_cmp(&a.0)
            .then_with(|| b.1.updated_at.cmp(&a.1.updated_at))
            .then_with(|| a.1.subject_key.cmp(&b.1.subject_key))
    });

    let budget = config.effective_max_chars();
    let mut picked = Vec::new();
    let mut used = 0usize;
    for (_, entry) in scored {
        if picked.len() >= config.limit {
            break;
        }
        let cost = entry.description.chars().count() + 16;
        if budget > 0 && used + cost > budget {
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
    recall_block_at(entries, query, config, chrono::Local::now())
}

/// 以固定快照时间渲染召回块（会话内历史重放使用同一时间）。
pub fn recall_block_at(
    entries: &[MemoryEntry],
    query: &str,
    config: &RecallConfig,
    now: chrono::DateTime<chrono::Local>,
) -> Option<(String, usize)> {
    let picked = recall_at(entries, query, config, now);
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
/// 便于 DeepSeek 前缀缓存命中。这是按墙钟过滤的包装；会话内需要与召回
/// 使用同一快照时调用 [`render_pinned_at`]。
pub fn render_pinned(entries: &[MemoryEntry], budget_chars: usize) -> Option<String> {
    render_pinned_at(entries, budget_chars, chrono::Local::now())
}

/// 以固定快照时间渲染 pinned 记忆块。
pub fn render_pinned_at(
    entries: &[MemoryEntry],
    budget_chars: usize,
    now: chrono::DateTime<chrono::Local>,
) -> Option<String> {
    let pinned: Vec<&MemoryEntry> = entries
        .iter()
        .filter(|e| {
            e.is_coding_allowed() && e.pinned && !e.description.is_empty() && !e.is_expired_at(now)
        })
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

/// 渲染未固定记忆的紧凑索引；`budget_chars = 0` 表示关闭索引。
///
/// 索引只含名称、subject_key 与截短描述，让模型知道有哪些记忆可按需读取；
/// 详情由 `memory` 工具提供。输出不含时间戳，保证会话前缀稳定。
pub fn render_index(entries: &[MemoryEntry], budget_chars: usize) -> Option<String> {
    render_index_at(entries, budget_chars, chrono::Local::now())
}

/// 以固定快照时间渲染未固定记忆索引。
pub fn render_index_at(
    entries: &[MemoryEntry],
    budget_chars: usize,
    now: chrono::DateTime<chrono::Local>,
) -> Option<String> {
    if budget_chars == 0 {
        return None;
    }
    let candidates: Vec<&MemoryEntry> = entries
        .iter()
        .filter(|entry| {
            entry.is_coding_allowed()
                && !entry.pinned
                && !entry.description.is_empty()
                && !entry.is_expired_at(now)
        })
        .collect();
    if candidates.is_empty() {
        return None;
    }

    let mut lines = Vec::new();
    let mut used = 0usize;
    let mut skipped = 0usize;
    for entry in candidates {
        let (description, _) = crate::util::truncate::truncate_chars(&entry.description, 100);
        // 前缀必须字节稳定：索引不渲染由墙钟派生的新鲜度/过期标记；
        // 新鲜度只在 /memory 列表与召回评分中使用。
        let line = format!(
            "- [{}] {}（{}）：{}",
            entry.scope.label(),
            entry.name,
            entry.subject_key,
            description
        );
        let cost = line.chars().count() + 1;
        if used + cost > budget_chars {
            skipped += 1;
            continue;
        }
        used += cost;
        lines.push(line);
    }
    if lines.is_empty() {
        return None;
    }

    let mut block = String::from(
        "<memory-index note=\"未固定记忆索引；需要详情时用 memory 工具按名称或 subject_key 读取\">\n",
    );
    for line in &lines {
        block.push_str(line);
        block.push('\n');
    }
    if skipped > 0 {
        block.push_str(&format!("（另有 {skipped} 条因预算省略）\n"));
    }
    block.push_str("</memory-index>");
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
        return "暂无记忆。使用 /memory add --category <类别> [--global] [--key <键>] <描述> 添加。"
            .to_string();
    }
    let pinned = entries.iter().filter(|e| e.pinned).count();
    let mut text = format!("记忆共 {} 条（已固定 {pinned} 条）：\n", entries.len());
    for entry in entries {
        let scope = entry.scope.label();
        let pin = if entry.pinned { " [已固定]" } else { "" };
        let freshness = entry.freshness();
        let freshness_marker = if freshness == Freshness::Fresh {
            String::new()
        } else {
            format!(" [{}]", freshness.label())
        };
        text.push_str(&format!(
            "- [{scope}] {}{pin}{freshness_marker}\n  键：{}\n  类别：{}\n  说明：{}\n",
            entry.name,
            entry.subject_key,
            entry
                .category
                .map(|category| category.as_str())
                .unwrap_or("未分类（不注入）"),
            entry.description
        ));
        if let Some(ref expires_at) = entry.expires_at {
            text.push_str(&format!("  过期时间：{expires_at}\n"));
        }
        if let Some(ref volatility) = entry.volatility {
            text.push_str(&format!("  稳定性：{volatility}\n"));
        }
        if let Some(ref verified) = entry.last_verified_at {
            text.push_str(&format!("  最后确认：{verified}\n"));
        }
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
    let mut category: Option<MemoryCategory> = None;
    let mut pinned = false;
    let mut updated_at: Option<String> = None;
    let mut expires_at: Option<String> = None;
    let mut volatility: Option<String> = None;
    let mut last_verified_at: Option<String> = None;

    for line in frontmatter.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = unquote(value.trim());
        match key.trim() {
            "name" => name = Some(value),
            "description" => description = Some(value),
            "subject_key" => subject_key = Some(value),
            // 旧条目没有 category；非法值同样落为 None，由 /memory legacy
            // 列出后人工迁移或清理。
            "category" => category = MemoryCategory::parse(&value),
            "pinned" => pinned = matches!(value.as_str(), "true" | "yes" | "1"),
            "updated_at" => updated_at = Some(value),
            "expires_at" => expires_at = Some(value).filter(|v| !v.trim().is_empty()),
            "volatility" => volatility = Some(value).filter(|v| !v.trim().is_empty()),
            "last_verified_at" => last_verified_at = Some(value).filter(|v| !v.trim().is_empty()),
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
        category,
        pinned,
        updated_at: updated_at.unwrap_or_default(),
        body: body.trim().to_string(),
        expires_at,
        volatility,
        last_verified_at,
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
    content.push_str(&format!("name: {}\n", frontmatter_scalar(&entry.name)));
    content.push_str(&format!(
        "description: {}\n",
        frontmatter_scalar(&entry.description)
    ));
    content.push_str(&format!(
        "subject_key: {}\n",
        frontmatter_scalar(&entry.subject_key)
    ));
    if let Some(category) = entry.category {
        content.push_str(&format!("category: {}\n", category.as_str()));
    }
    content.push_str(&format!("pinned: {}\n", entry.pinned));
    content.push_str(&format!("updated_at: {}\n", entry.updated_at));
    if let Some(ref expires_at) = entry.expires_at {
        content.push_str(&format!("expires_at: {}\n", frontmatter_scalar(expires_at)));
    }
    if let Some(ref volatility) = entry.volatility {
        content.push_str(&format!("volatility: {}\n", frontmatter_scalar(volatility)));
    }
    if let Some(ref verified) = entry.last_verified_at {
        content.push_str(&format!(
            "last_verified_at: {}\n",
            frontmatter_scalar(verified)
        ));
    }
    content.push_str("---\n");
    if !entry.body.is_empty() {
        content.push('\n');
        content.push_str(&entry.body);
        content.push('\n');
    }
    fs::write(&entry.path, content)?;
    Ok(())
}

/// 把 frontmatter 标量压成单行：换行/控制字符折叠为空格。
///
/// frontmatter 按行解析，值里出现 `\n` 会让下一条字段错位；
/// 描述性文本不需要保留原始换行，因此写入前统一折叠。
fn frontmatter_scalar(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut pending_space = false;
    for ch in value.chars() {
        if ch.is_whitespace() || ch.is_control() {
            pending_space = !out.is_empty();
            continue;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        out.push(ch);
    }
    out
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

    fn write_raw_entry(
        store: &MemoryStore,
        scope: MemoryScope,
        key: &str,
        category: Option<&str>,
        pinned: bool,
    ) {
        let dir = match scope {
            MemoryScope::Global => store.global_dir(),
            MemoryScope::Project => store.project_dir(),
        };
        fs::create_dir_all(dir).unwrap();
        let category_line = category
            .map(|category| format!("category: {category}\n"))
            .unwrap_or_default();
        let content = format!(
            "---\nname: {key}\ndescription: {key} 的说明\nsubject_key: {key}\n{category_line}pinned: {pinned}\nupdated_at: {}\n---\n",
            chrono::Local::now().to_rfc3339()
        );
        fs::write(dir.join(format!("{key}.md")), content).unwrap();
    }

    #[test]
    fn uncategorized_and_invalid_categories_never_enter_active_or_injection() {
        let (_root, _agent, store) = store();
        write_raw_entry(&store, MemoryScope::Project, "legacy.one", None, true);
        write_raw_entry(
            &store,
            MemoryScope::Project,
            "legacy.two",
            Some("personal-life"),
            false,
        );
        store
            .upsert_categorized(
                MemoryScope::Project,
                MemoryCategory::Tooling,
                "build.tool",
                "构建统一使用 pnpm",
                true,
            )
            .unwrap();
        store
            .upsert_categorized(
                MemoryScope::Project,
                MemoryCategory::ProjectKnowledge,
                "build.note",
                "前端包管理器使用 pnpm",
                false,
            )
            .unwrap();

        let (all, _) = store.load_all();
        assert_eq!(all.len(), 4);
        assert_eq!(store.legacy_entries().len(), 2);
        let active = active_entries(&all);
        assert_eq!(active.len(), 2);

        let pinned = render_pinned(&all, 0).unwrap();
        assert!(pinned.contains("构建统一使用 pnpm"));
        assert!(!pinned.contains("legacy.one"));
        let index = render_index(&all, 2000).unwrap();
        assert!(index.contains("build.note"));
        assert!(!index.contains("legacy.two"));
        assert!(
            recall(&all, "legacy one two", &RecallConfig::default()).is_empty(),
            "门禁外条目不参与召回"
        );
    }

    #[test]
    fn compat_upsert_does_not_promote_legacy_entries() {
        let (_root, _agent, store) = store();
        write_raw_entry(&store, MemoryScope::Project, "legacy.one", None, false);
        store
            .upsert(MemoryScope::Project, "legacy.one", "更新后的描述", false)
            .unwrap();
        let entry = store.find("legacy.one").unwrap();
        assert_eq!(entry.category, None, "兼容 upsert 不得给旧条目补类别");
        assert!(store.active().is_empty());
    }

    #[test]
    fn reclassify_moves_a_legacy_entry_back_into_scope() {
        let (_root, _agent, store) = store();
        write_raw_entry(&store, MemoryScope::Project, "legacy.one", None, false);
        assert!(store.active().is_empty());

        let entry = store
            .reclassify("legacy.one", MemoryCategory::CodingWorkflow)
            .unwrap();
        assert_eq!(entry.category, Some(MemoryCategory::CodingWorkflow));
        assert_eq!(store.active().len(), 1);
        let (all, _) = store.load_all();
        assert!(render_index(&all, 2000).unwrap().contains("legacy.one"));
    }

    #[test]
    fn reclassify_rejects_non_coding_legacy_content() {
        let (_root, _agent, store) = store();
        write_raw_entry(&store, MemoryScope::Project, "legacy.personal", None, false);
        let mut entry = store.find("legacy.personal").unwrap();
        entry.description = "我的家人健康状况不太好".to_string();
        write_entry(&entry).unwrap();

        let error = store
            .reclassify("legacy.personal", MemoryCategory::ProjectKnowledge)
            .unwrap_err()
            .to_string();
        assert!(error.contains("拒绝记录"), "{error}");
        assert!(store.active().is_empty());
    }

    #[test]
    fn reclassify_rejects_secret_body() {
        let (_root, _agent, store) = store();
        write_raw_entry(&store, MemoryScope::Project, "legacy.secret", None, false);
        let mut entry = store.find("legacy.secret").unwrap();
        entry.body = "我的密码是 hunter2".to_string();
        write_entry(&entry).unwrap();

        let error = store
            .reclassify("legacy.secret", MemoryCategory::Tooling)
            .unwrap_err()
            .to_string();
        assert!(error.contains("拒绝记录"), "{error}");
        assert!(store.active().is_empty());
    }

    #[test]
    fn upsert_rejects_secret_subject_key() {
        let (_root, _agent, store) = store();
        let error = store
            .upsert_categorized(
                MemoryScope::Project,
                MemoryCategory::Tooling,
                "sk-proj-1234567890abcdef",
                "构建统一使用 pnpm",
                false,
            )
            .unwrap_err()
            .to_string();
        assert!(error.contains("拒绝记录"), "{error}");
        assert!(store.load_all().0.is_empty(), "拒绝后不应写入任何文件");
    }

    #[test]
    fn reclassify_prefers_the_legacy_entry_over_a_same_key_active_entry() {
        let (_root, _agent, store) = store();
        store
            .upsert_categorized(
                MemoryScope::Global,
                MemoryCategory::Tooling,
                "shared.key",
                "全局 active 条目",
                false,
            )
            .unwrap();
        write_raw_entry(&store, MemoryScope::Project, "shared.key", None, false);

        let reclassified = store
            .reclassify("shared.key", MemoryCategory::CodingWorkflow)
            .unwrap();
        assert_eq!(reclassified.scope, MemoryScope::Project);
        assert_eq!(reclassified.category, Some(MemoryCategory::CodingWorkflow));
        let active_global = store.find("global:shared.key").unwrap();
        assert_eq!(active_global.category, Some(MemoryCategory::Tooling));
    }

    #[test]
    fn category_names_roundtrip_through_parse_and_serde() {
        for category in MemoryCategory::ALL {
            assert_eq!(
                MemoryCategory::parse(category.as_str()),
                Some(category),
                "parse 必须接受 as_str 的输出"
            );
            let encoded = serde_json::to_string(&category).unwrap();
            assert_eq!(encoded, format!("\"{}\"", category.as_str()));
            let decoded: MemoryCategory = serde_json::from_str(&encoded).unwrap();
            assert_eq!(decoded, category);
        }
    }

    #[test]
    fn reclassify_rejects_expired_entries_and_preserves_updated_at() {
        let (_root, _agent, store) = store();
        write_raw_entry(&store, MemoryScope::Project, "legacy.one", None, false);

        let mut entry = store.find("legacy.one").unwrap();
        entry.expires_at = Some((chrono::Local::now() - chrono::Duration::days(1)).to_rfc3339());
        write_entry(&entry).unwrap();
        let error = store
            .reclassify("legacy.one", MemoryCategory::CodingWorkflow)
            .unwrap_err()
            .to_string();
        assert!(error.contains("已过期"), "{error}");

        let mut entry = store.find("legacy.one").unwrap();
        entry.expires_at = None;
        let old_updated_at = (chrono::Local::now() - chrono::Duration::days(400)).to_rfc3339();
        entry.updated_at = old_updated_at.clone();
        write_entry(&entry).unwrap();

        let reclassified = store
            .reclassify("legacy.one", MemoryCategory::CodingWorkflow)
            .unwrap();
        assert_eq!(reclassified.updated_at, old_updated_at);
        assert_eq!(reclassified.category, Some(MemoryCategory::CodingWorkflow));
    }

    #[test]
    fn freshness_roundtrip_and_expiry_filtering() {
        let (_root, _agent, store) = store();
        let past = (chrono::Local::now() - chrono::Duration::days(1)).to_rfc3339();
        store
            .upsert_with_meta_legacy_for_test(
                MemoryScope::Project,
                "temp.fact",
                "这是一条临时事实",
                true,
                MemoryMeta {
                    expires_at: Some(past.clone()),
                    volatility: Some("volatile".to_string()),
                },
            )
            .unwrap();

        let (all, _) = store.load_all();
        let entry = all.iter().find(|e| e.subject_key == "temp.fact").unwrap();
        assert_eq!(entry.expires_at.as_deref(), Some(past.as_str()));
        assert_eq!(entry.volatility.as_deref(), Some("volatile"));
        assert!(entry.is_expired());
        assert!(store.active().is_empty(), "过期条目不应进入 active");
        assert!(render_pinned(&all, 0).is_none(), "过期 pinned 也不应注入");
        assert_eq!(
            store.stale_entries(0, &all).len(),
            1,
            "过期条目必须能被 stale 列出"
        );
    }

    #[test]
    fn freshness_bands_and_verify() {
        let (_root, _agent, store) = store();
        let set_age = |key: &str, days: i64| {
            let mut entry = store.find(key).unwrap();
            entry.updated_at = (chrono::Local::now() - chrono::Duration::days(days)).to_rfc3339();
            write_entry(&entry).unwrap();
        };

        store
            .upsert_with_meta_legacy_for_test(
                MemoryScope::Project,
                "fact.stable",
                "稳定事实",
                false,
                MemoryMeta {
                    volatility: Some("stable".to_string()),
                    ..Default::default()
                },
            )
            .unwrap();
        set_age("fact.stable", 100);
        assert_eq!(
            store.find("fact.stable").unwrap().freshness(),
            Freshness::Current
        );
        set_age("fact.stable", 400);
        assert_eq!(
            store.find("fact.stable").unwrap().freshness(),
            Freshness::Stale
        );
        store.verify("fact.stable").unwrap();
        assert_eq!(
            store.find("fact.stable").unwrap().freshness(),
            Freshness::Fresh,
            "verify 应刷新新鲜度"
        );

        store
            .upsert_with_meta_legacy_for_test(
                MemoryScope::Project,
                "fact.evergreen",
                "长期事实",
                false,
                MemoryMeta {
                    volatility: Some("evergreen".to_string()),
                    ..Default::default()
                },
            )
            .unwrap();
        set_age("fact.evergreen", 1000);
        assert_eq!(
            store.find("fact.evergreen").unwrap().freshness(),
            Freshness::Fresh
        );

        store
            .upsert_with_meta_legacy_for_test(
                MemoryScope::Project,
                "fact.volatile",
                "易变事实",
                false,
                MemoryMeta {
                    volatility: Some("volatile".to_string()),
                    ..Default::default()
                },
            )
            .unwrap();
        set_age("fact.volatile", 10);
        assert_eq!(
            store.find("fact.volatile").unwrap().freshness(),
            Freshness::Current
        );
        set_age("fact.volatile", 40);
        assert_eq!(
            store.find("fact.volatile").unwrap().freshness(),
            Freshness::Stale
        );
    }

    #[test]
    fn stale_entries_protect_evergreen_and_verified() {
        let (_root, _agent, store) = store();
        let set_age = |key: &str, days: i64| {
            let mut entry = store.find(key).unwrap();
            entry.updated_at = (chrono::Local::now() - chrono::Duration::days(days)).to_rfc3339();
            write_entry(&entry).unwrap();
        };

        store
            .upsert_with_meta_legacy_for_test(
                MemoryScope::Project,
                "fact.verified",
                "刚确认的旧事实",
                false,
                MemoryMeta {
                    volatility: Some("stable".to_string()),
                    ..Default::default()
                },
            )
            .unwrap();
        set_age("fact.verified", 400);
        store.verify("fact.verified").unwrap();
        let (all, _) = store.load_all();
        assert!(
            !store
                .stale_entries(90, &all)
                .iter()
                .any(|e| e.subject_key == "fact.verified"),
            "verify 后不应再按年龄列入 stale"
        );

        store
            .upsert_with_meta_legacy_for_test(
                MemoryScope::Project,
                "fact.evergreen",
                "长期事实",
                false,
                MemoryMeta {
                    volatility: Some("evergreen".to_string()),
                    ..Default::default()
                },
            )
            .unwrap();
        set_age("fact.evergreen", 1000);
        let (all, _) = store.load_all();
        assert!(
            !store
                .stale_entries(90, &all)
                .iter()
                .any(|e| e.subject_key == "fact.evergreen"),
            "evergreen 不应参与年龄清理"
        );
        assert!(
            !store
                .stale_entries(0, &all)
                .iter()
                .any(|e| e.subject_key == "fact.evergreen"),
            "days=0 也不应清理 evergreen"
        );
    }

    #[test]
    fn volatile_entries_rank_below_stable() {
        let (_root, _agent, store) = store();
        store
            .upsert_with_meta_legacy_for_test(
                MemoryScope::Project,
                "deploy.stable",
                "部署区域说明",
                false,
                MemoryMeta {
                    volatility: Some("stable".to_string()),
                    ..MemoryMeta::default()
                },
            )
            .unwrap();
        store
            .upsert_with_meta_legacy_for_test(
                MemoryScope::Project,
                "deploy.volatile",
                "部署区域说明",
                false,
                MemoryMeta {
                    volatility: Some("volatile".to_string()),
                    ..MemoryMeta::default()
                },
            )
            .unwrap();

        let mut volatile = store.find("deploy.volatile").unwrap();
        volatile.updated_at = (chrono::Local::now() - chrono::Duration::days(10)).to_rfc3339();
        write_entry(&volatile).unwrap();

        let hits = recall(&store.active(), "部署区域", &RecallConfig::default());
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].subject_key, "deploy.stable");
    }

    #[test]
    fn write_and_parse_roundtrip() {
        let (_root, _agent, store) = store();
        let entry = store
            .upsert_legacy_for_test(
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
        assert_eq!(
            entries[0].category,
            Some(MemoryCategory::ProjectKnowledge),
            "兼容入口的默认类别必须可解析"
        );
    }

    #[test]
    fn categorized_upsert_roundtrips_the_selected_category() {
        let (_root, _agent, store) = store();
        store
            .upsert_categorized(
                MemoryScope::Project,
                MemoryCategory::CodingPreference,
                "pref.pkg",
                "统一使用 pnpm",
                false,
            )
            .unwrap();
        let (entries, warnings) = store.load_all();
        assert!(warnings.is_empty(), "warnings: {warnings:?}");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].category, Some(MemoryCategory::CodingPreference));
    }

    #[test]
    fn multiline_description_is_flattened_and_still_parses() {
        let (_root, _agent, store) = store();
        store
            .upsert_legacy_for_test(
                MemoryScope::Project,
                "project.deploy_region",
                "第一行\n第二行\r\n第三行",
                false,
            )
            .unwrap();

        let (entries, warnings) = store.load_all();
        assert!(warnings.is_empty(), "warnings: {warnings:?}");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].description, "第一行 第二行 第三行");
    }

    #[test]
    fn project_scope_overrides_global_for_same_subject_key() {
        let (_root, _agent, store) = store();
        store
            .upsert_legacy_for_test(
                MemoryScope::Global,
                "project.deploy_region",
                "us-east-1",
                true,
            )
            .unwrap();
        store
            .upsert_legacy_for_test(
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
            .upsert_legacy_for_test(MemoryScope::Project, "build.tool", "使用 npm", true)
            .unwrap();
        // 稍后写入同键内容，updated_at 应更新并胜出。
        std::thread::sleep(std::time::Duration::from_millis(5));
        store
            .upsert_legacy_for_test(MemoryScope::Project, "build.tool", "使用 pnpm", true)
            .unwrap();

        let active = store.active();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].description, "使用 pnpm");
        // 更新写回同一文件。
        assert_eq!(active[0].path, old.path);
    }

    #[test]
    fn same_scope_compares_updated_at_as_timestamps() {
        let entry = |updated_at: &str, description: &str| MemoryEntry {
            scope: MemoryScope::Project,
            name: description.to_string(),
            description: description.to_string(),
            subject_key: "tz.test".to_string(),
            category: Some(MemoryCategory::ProjectKnowledge),
            pinned: false,
            updated_at: updated_at.to_string(),
            body: String::new(),
            expires_at: None,
            volatility: None,
            last_verified_at: None,
            path: std::path::PathBuf::from(format!("/tmp/{description}.md")),
        };
        // 字符串序把 10:00+08:00 排在 03:00+00:00 之后，但实际时间更早。
        let earlier = entry("2026-12-06T10:00:00+08:00", "较早");
        let later = entry("2026-12-06T03:00:00+00:00", "较新");
        let active = active_entries(&[earlier, later]);
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].description, "较新", "应按时间而非字符串序取最新");
    }

    #[test]
    fn render_is_deterministic_and_respects_budget() {
        let (_root, _agent, store) = store();
        store
            .upsert_legacy_for_test(MemoryScope::Global, "a.first", "全局事实", true)
            .unwrap();
        store
            .upsert_legacy_for_test(MemoryScope::Project, "b.second", "项目事实", true)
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
    fn index_lists_unpinned_entries_and_respects_budget() {
        let (_root, _agent, store) = store();
        store
            .upsert_legacy_for_test(MemoryScope::Project, "project.pinned", "固定事实", true)
            .unwrap();
        store
            .upsert_legacy_for_test(MemoryScope::Project, "project.note", "未固定事实", false)
            .unwrap();

        let index = render_index(&store.active(), 2000).expect("index");
        assert!(index.starts_with("<memory-index"));
        assert!(index.contains("project.note"));
        assert!(index.contains("未固定事实"));
        assert!(!index.contains("project.pinned"), "pinned 不应重复进入索引");

        assert!(render_index(&store.active(), 0).is_none());
        let tiny = render_index(&store.active(), 10);
        assert!(tiny.is_none(), "预算装不下时索引应为空");
    }

    #[test]
    fn unpinned_entries_are_not_injected() {
        let (_root, _agent, store) = store();
        store
            .upsert_legacy_for_test(MemoryScope::Project, "note.wip", "临时想法", false)
            .unwrap();
        assert!(render_pinned(&store.active(), 0).is_none());
    }

    #[test]
    fn find_by_name_or_subject_key_and_scope_prefix() {
        let (_root, _agent, store) = store();
        store
            .upsert_legacy_for_test(
                MemoryScope::Global,
                "project.deploy_region",
                "us-east-1",
                true,
            )
            .unwrap();
        store
            .upsert_legacy_for_test(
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
    fn find_matches_non_ascii_subject_key_case_insensitively() {
        let (_root, _agent, store) = store();
        store
            .upsert_legacy_for_test(
                MemoryScope::Project,
                "café.deploy",
                "部署到 eu-central-1",
                false,
            )
            .unwrap();
        // active 与 raw 回退必须用同一比较规则：重音字母的大小写变换不是 ASCII 规则。
        assert!(store.find("CAFÉ.DEPLOY").is_ok());
        assert!(store.find("café.deploy").is_ok());
        assert!(store.find("cafe.deploy").is_err());
    }

    #[test]
    fn cjk_roundtrip_and_slug() {
        let (_root, _agent, store) = store();
        let entry = store
            .upsert_legacy_for_test(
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
            .upsert_legacy_for_test(
                MemoryScope::Project,
                "project.deploy_region",
                "部署到 eu-central-1",
                false,
            )
            .unwrap();
        store
            .upsert_legacy_for_test(MemoryScope::Project, "ui.color", "主色是绿色", false)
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
            .upsert_legacy_for_test(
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
    fn bm25_ranks_rarer_term_above_common_term() {
        let (_root, _agent, store) = store();
        store
            .upsert_legacy_for_test(
                MemoryScope::Project,
                "deploy.generic",
                "部署流程说明",
                false,
            )
            .unwrap();
        store
            .upsert_legacy_for_test(
                MemoryScope::Project,
                "deploy.region",
                "部署到 eu-central-1",
                false,
            )
            .unwrap();
        let hits = recall(
            &store.active(),
            "部署 eu-central-1",
            &RecallConfig::default(),
        );
        assert_eq!(hits[0].subject_key, "deploy.region");
    }

    #[test]
    fn recall_budget_scales_with_context_window() {
        let base = RecallConfig::default();
        assert_eq!(base.effective_max_chars(), 2400);
        assert_eq!(
            base.clone()
                .with_context_tokens(8_000)
                .effective_max_chars(),
            1600
        );
        assert_eq!(
            base.clone()
                .with_context_tokens(1_000_000)
                .effective_max_chars(),
            2400
        );
        assert_eq!(
            RecallConfig {
                limit: 4,
                max_chars: 0,
                context_window_tokens: 8_000,
            }
            .effective_max_chars(),
            1_600
        );
        // 窗口未知时，关闭显式上限仍回退到默认预算而不是无界。
        assert_eq!(
            RecallConfig {
                limit: 4,
                max_chars: 0,
                context_window_tokens: 0,
            }
            .effective_max_chars(),
            DEFAULT_RECALL_MAX_CHARS
        );
    }

    #[test]
    fn recall_excludes_pinned_entries() {
        let (_root, _agent, store) = store();
        store
            .upsert_legacy_for_test(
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
                .upsert_legacy_for_test(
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
                context_window_tokens: 0,
            },
        );
        assert_eq!(hits.len(), 2);

        let tiny = recall(
            &entries,
            "部署区域",
            &RecallConfig {
                limit: 4,
                max_chars: 20,
                context_window_tokens: 0,
            },
        );
        assert!(tiny.len() <= 1, "预算过小时应只保留少量条目");
    }

    #[test]
    fn recall_block_wraps_hits() {
        let (_root, _agent, store) = store();
        store
            .upsert_legacy_for_test(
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

    /// P1-5：召回按固定快照时间判断过期，历史重放不受墙钟影响。
    #[test]
    fn recall_uses_the_frozen_snapshot_time() {
        let (_root, _agent, store) = store();
        let now = chrono::Local::now();
        let expires = (now + chrono::Duration::days(1)).to_rfc3339();
        store
            .upsert_with_meta_legacy_for_test(
                MemoryScope::Project,
                "project.deploy_region",
                "部署到 eu-central-1",
                false,
                MemoryMeta {
                    expires_at: Some(expires),
                    volatility: None,
                },
            )
            .unwrap();
        let entries = store.active();
        let config = RecallConfig::default();

        assert_eq!(recall_at(&entries, "部署区域", &config, now).len(), 1);
        // 快照时间之后条目已过期：同一份快照也不应再召回。
        assert!(
            recall_at(
                &entries,
                "部署区域",
                &config,
                now + chrono::Duration::days(2)
            )
            .is_empty()
        );
    }

    /// P3-38：pinned/索引/active 都提供固定快照版本，同一快照内不再按墙钟分叉。
    #[test]
    fn snapshot_views_share_one_expiry_clock() {
        let (_root, _agent, store) = store();
        let now = chrono::Local::now();
        let expires = (now + chrono::Duration::days(1)).to_rfc3339();
        for (key, pinned) in [("pinned.fact", true), ("recall.fact", false)] {
            store
                .upsert_with_meta_legacy_for_test(
                    MemoryScope::Project,
                    key,
                    "部署到 eu-central-1",
                    pinned,
                    MemoryMeta {
                        expires_at: Some(expires.clone()),
                        volatility: None,
                    },
                )
                .unwrap();
        }
        let (entries, _) = store.load_all();
        let later = now + chrono::Duration::days(2);

        assert_eq!(active_entries_at(&entries, now).len(), 2);
        assert!(render_pinned_at(&entries, 0, now).is_some());
        assert!(render_index_at(&entries, 2000, now).is_some());

        assert!(active_entries_at(&entries, later).is_empty());
        assert!(render_pinned_at(&entries, 0, later).is_none());
        assert!(render_index_at(&entries, 2000, later).is_none());
    }

    /// P3-17：前缀索引不渲染墙钟派生的新鲜度标记。
    #[test]
    fn memory_index_has_no_freshness_markers() {
        let stale = (chrono::Local::now() - chrono::Duration::days(200)).to_rfc3339();
        let entry = MemoryEntry {
            scope: MemoryScope::Project,
            name: "stale".to_string(),
            description: "旧事实".to_string(),
            subject_key: "project.stale".to_string(),
            category: Some(MemoryCategory::ProjectKnowledge),
            pinned: false,
            updated_at: stale,
            body: String::new(),
            expires_at: None,
            volatility: Some("stable".to_string()),
            last_verified_at: None,
            path: PathBuf::from("stale.md"),
        };
        let index = render_index(std::slice::from_ref(&entry), 2000).expect("index");
        assert!(index.contains("project.stale"));
        assert!(!index.contains("[陈旧]"), "index={index}");
        assert!(!index.contains("[有效]"), "index={index}");
        assert!(!index.contains("[已过期]"), "index={index}");
    }

    /// P1-6：召回的开销估算用于压缩预算；关闭召回时为 0。
    #[test]
    fn recall_overhead_per_user_tracks_config() {
        assert!(RecallConfig::default().overhead_tokens_per_user() > 0);
        assert_eq!(
            RecallConfig {
                limit: 0,
                ..RecallConfig::default()
            }
            .overhead_tokens_per_user(),
            0
        );
    }

    /// P2-31：`overhead_tokens_per_user` 在 history 的 bytes/4 估算器下是严格上界，
    /// 纯 CJK 召回块也不会超出。
    #[test]
    fn recall_overhead_is_a_strict_token_upper_bound() {
        let (_root, _agent, store) = store();
        for index in 0..24 {
            store
                .upsert_legacy_for_test(
                    MemoryScope::Project,
                    &format!("deploy.region.{index}"),
                    &format!("部署区域说明{}", "汉".repeat(90)),
                    false,
                )
                .unwrap();
        }
        let entries = store.active();
        let configs = [
            // 窗口派生预算：1600 字符。
            RecallConfig {
                limit: 24,
                max_chars: 0,
                context_window_tokens: 8_000,
            },
            // 显式小预算。
            RecallConfig {
                limit: 24,
                max_chars: 240,
                context_window_tokens: 0,
            },
        ];
        for config in configs {
            let (block, count) = recall_block(&entries, "部署区域", &config).expect("命中");
            assert!(count > 0);
            assert!(
                block.chars().count() <= config.effective_max_chars() + 160,
                "块字符数必须落在预算余量内"
            );
            let message = yoagent::AgentMessage::Llm(yoagent::types::Message::user(block));
            let tokens = yoagent::context::message_tokens(&message) as u64;
            assert!(
                tokens <= config.overhead_tokens_per_user(),
                "tokens={tokens} overhead={}",
                config.overhead_tokens_per_user()
            );
        }
    }

    /// P3-18：过期条目不能靠 verify“变新鲜”，必须先更新内容或过期时间。
    #[test]
    fn verify_rejects_expired_entries() {
        let (_root, _agent, store) = store();
        let past = (chrono::Local::now() - chrono::Duration::days(1)).to_rfc3339();
        store
            .upsert_with_meta_legacy_for_test(
                MemoryScope::Project,
                "temp.expired",
                "过期事实",
                false,
                MemoryMeta {
                    expires_at: Some(past),
                    volatility: None,
                },
            )
            .unwrap();

        let err = store.verify("temp.expired").unwrap_err().to_string();
        assert!(err.contains("已过期"), "err={err}");
        let entry = store.find("temp.expired").unwrap();
        assert!(entry.last_verified_at.is_none());
    }

    /// P3-18：upsert 保留既有 `last_verified_at`，与 AGENTS 的“更新保留新鲜度”一致。
    #[test]
    fn upsert_preserves_last_verified_at() {
        let (_root, _agent, store) = store();
        store
            .upsert_legacy_for_test(MemoryScope::Project, "project.deploy", "第一版", false)
            .unwrap();
        let verified = store.verify("project.deploy").unwrap();
        assert!(verified.last_verified_at.is_some());

        let updated = store
            .upsert_legacy_for_test(MemoryScope::Project, "project.deploy", "第二版", false)
            .unwrap();
        assert_eq!(updated.last_verified_at, verified.last_verified_at);
    }
}
