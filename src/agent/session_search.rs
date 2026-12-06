//! 跨会话检索：在本地 JSONL 会话记录中按关键词查找过去的讨论。
//!
//! 复用 `SessionInfo.all_messages_text`（用户/助手/工具结果的文本），
//! 默认只搜当前项目，可显式切到全部项目。检索是只读的，不做索引落盘。

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use chrono::{DateTime, Utc};

#[cfg(test)]
use super::session::encode_cwd_for_dir;
use super::session::{SessionInfo, load_session_info};

/// 单次检索最多读取的会话文件数（按修改时间从新到旧）。
pub const MAX_FILES: usize = 300;
/// 跳过超过该大小的会话文件，避免一次读入超大会话。
pub const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;
const SNIPPET_RADIUS: usize = 160;
const TITLE_CHARS: usize = 80;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchScope {
    /// 仅当前工作目录对应的项目。
    Project,
    /// `~/.rab/sessions` 下的全部项目。
    All,
}

impl SearchScope {
    pub fn parse(value: &str) -> anyhow::Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "project" => Ok(Self::Project),
            "all" => Ok(Self::All),
            other => anyhow::bail!("未知的检索范围：{other}（可选 project、all）"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct SessionHit {
    pub session_id: String,
    /// 会话文件路径；跨项目命中时用于生成可用的 `--session <path>` 提示。
    pub path: std::path::PathBuf,
    pub cwd: String,
    pub title: String,
    pub created: DateTime<Utc>,
    pub modified: DateTime<Utc>,
    pub snippet: String,
    pub score: u32,
}

#[derive(Debug, Clone, Default)]
pub struct SearchOutcome {
    pub hits: Vec<SessionHit>,
    /// 实际检查过的会话文件数。
    pub scanned: usize,
    /// 因大小或解析失败跳过的文件数。
    pub skipped: usize,
    /// 是否因为 `MAX_FILES` 截断了候选文件。
    pub truncated: bool,
}

/// 在会话根目录下检索。`sessions_root` 对应 `~/.rab/sessions`。
pub fn search_sessions(
    project_dir: &Path,
    all_root: &Path,
    query: &str,
    scope: SearchScope,
    limit: usize,
) -> SearchOutcome {
    let query = query.trim();
    if query.is_empty() {
        return SearchOutcome::default();
    }

    let files = collect_session_files(project_dir, all_root, scope);
    let mut outcome = SearchOutcome {
        truncated: files.len() > MAX_FILES,
        ..SearchOutcome::default()
    };

    for path in files.into_iter().take(MAX_FILES) {
        if std::fs::metadata(&path).is_ok_and(|m| m.len() > MAX_FILE_BYTES) {
            outcome.skipped += 1;
            continue;
        }
        let Some(info) = load_session_info(&path) else {
            outcome.skipped += 1;
            continue;
        };
        outcome.scanned += 1;

        if let Some(hit) = match_session(&info, query) {
            outcome.hits.push(hit);
        }
    }

    outcome.hits.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| b.created.cmp(&a.created))
    });
    outcome.hits.truncate(limit.clamp(1, 20));
    outcome
}

/// 收集候选 JSONL：项目范围只看对应目录，全局范围遍历各项目目录。
fn collect_session_files(project_dir: &Path, all_root: &Path, scope: SearchScope) -> Vec<PathBuf> {
    let dirs: Vec<PathBuf> = match scope {
        SearchScope::Project => vec![project_dir.to_path_buf()],
        SearchScope::All => {
            let mut dirs = vec![all_root.to_path_buf()];
            if let Ok(entries) = std::fs::read_dir(all_root) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        dirs.push(path);
                    }
                }
            }
            dirs
        }
    };

    let mut files: Vec<(SystemTime, PathBuf)> = Vec::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_none_or(|ext| ext != "jsonl") {
                continue;
            }
            let modified = entry
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            files.push((modified, path));
        }
    }
    files.sort_by_key(|(modified, _)| std::cmp::Reverse(*modified));
    files.into_iter().map(|(_, path)| path).collect()
}

fn match_session(info: &SessionInfo, query: &str) -> Option<SessionHit> {
    let text = normalize_whitespace(&info.all_messages_text);
    let title = session_title(info);
    let title_lower = title.to_lowercase();

    let (base_score, position) = score_text(&text, query)?;
    let mut score = base_score;
    if title_lower.contains(&query.to_lowercase()) {
        score += 10;
    }
    // 越新的会话略微加权，避免旧的重复讨论压过近期记录。
    let age_secs = (Utc::now() - info.modified).num_seconds().max(0);
    if age_secs < 7 * 24 * 3600 {
        score += 3;
    } else if age_secs < 30 * 24 * 3600 {
        score += 1;
    }

    Some(SessionHit {
        session_id: info.id.clone(),
        path: info.path.clone(),
        cwd: info.cwd.clone(),
        title,
        created: info.created,
        modified: info.modified,
        snippet: make_snippet(&text, position).unwrap_or_default(),
        score,
    })
}

/// 返回（分数，命中位置）。优先整句匹配，其次全部关键词都出现。
fn score_text(text: &str, query: &str) -> Option<(u32, usize)> {
    let haystack = text.to_lowercase();
    let needle = query.to_lowercase();
    if needle.is_empty() {
        return None;
    }

    let occurrences = haystack.matches(&needle).count();
    if occurrences > 0 {
        let position = haystack.find(&needle)?;
        return Some((10 + occurrences.min(20) as u32, position));
    }

    let tokens: Vec<&str> = needle
        .split_whitespace()
        .filter(|token| !token.is_empty())
        .collect();
    if tokens.len() > 1 && tokens.iter().all(|token| haystack.contains(token)) {
        let position = tokens
            .iter()
            .filter_map(|token| haystack.find(token))
            .min()?;
        let occurrences: usize = tokens
            .iter()
            .map(|token| haystack.matches(token).count())
            .sum();
        return Some((5 + occurrences.min(20) as u32, position));
    }
    None
}

fn make_snippet(text: &str, position: usize) -> Option<String> {
    if text.is_empty() {
        return None;
    }
    // `position` 来自小写副本的字节偏移：某些字符小写后会变长（如 `İ`），
    // 偏移可能超出原文长度，必须先夹住再切分。
    let position = position.min(text.len());
    let mut start = position.saturating_sub(SNIPPET_RADIUS);
    while start > 0 && !text.is_char_boundary(start) {
        start -= 1;
    }
    let mut end = (position + SNIPPET_RADIUS * 2).min(text.len());
    while end < text.len() && !text.is_char_boundary(end) {
        end += 1;
    }
    let snippet = text[start..end].trim();
    if snippet.is_empty() {
        return None;
    }
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    out.push_str(snippet);
    if end < text.len() {
        out.push('…');
    }
    Some(out)
}

fn session_title(info: &SessionInfo) -> String {
    let raw = info
        .name
        .as_deref()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or(&info.first_message);
    truncate_chars(raw.trim(), TITLE_CHARS)
}

fn normalize_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    format!("{}…", text.chars().take(max).collect::<String>())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    fn write_session(dir: &Path, id: &str, cwd: &str, text: &str, created: &str) -> PathBuf {
        fs::create_dir_all(dir).unwrap();
        let path = dir.join(format!("{id}.jsonl"));
        let meta = serde_json::json!({
            "id": id,
            "cwd": cwd,
            "createdAt": created,
        });
        let entry = serde_json::json!({
            "id": "e1",
            "parent_id": null,
            "message": {
                "role": "user",
                "content": [{"type": "text", "text": text}],
                "timestamp": 1
            },
            "timestamp": 1
        });
        fs::write(&path, format!("{meta}\n{entry}\n")).unwrap();
        path
    }

    #[test]
    fn snippet_tolerates_lowercase_byte_offset_growth() {
        // `İ`.to_lowercase() 是 `i̇`（3 字节），小写副本比原文长，匹配偏移
        // 可能超过原文长度；此处不得 panic。
        let text = format!("{}keyword", "İ".repeat(200));
        let position = text.to_lowercase().find("keyword").expect("hit");
        assert!(position > text.len());
        let snippet = make_snippet(&text, position).expect("snippet");
        assert!(!snippet.is_empty());
    }

    #[test]
    fn make_snippet_clamps_out_of_range_position() {
        let snippet = make_snippet("hello world", 9_999).expect("snippet");
        assert!(snippet.contains("world"));
    }

    #[test]
    fn finds_project_session_and_builds_snippet() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let cwd = PathBuf::from("/project/alpha");
        // 测试根目录下的 sessions/<encoded-project>/。
        let project_dir = root.join("sessions").join(encode_cwd_for_dir(&cwd));
        write_session(
            &project_dir,
            "s1",
            "/project/alpha",
            "上次我们把部署区域改成了 eu-central-1，并修复了缓存问题。",
            "2026-12-01T00:00:00Z",
        );

        let outcome = search_sessions(
            &project_dir,
            &root.join("sessions"),
            "eu-central-1",
            SearchScope::Project,
            5,
        );
        assert_eq!(outcome.hits.len(), 1);
        assert_eq!(outcome.hits[0].session_id, "s1");
        assert!(outcome.hits[0].snippet.contains("eu-central-1"));
    }

    #[test]
    fn project_scope_excludes_other_projects() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("sessions");
        let alpha = root.join(encode_cwd_for_dir(Path::new("/project/alpha")));
        let beta = root.join(encode_cwd_for_dir(Path::new("/project/beta")));
        write_session(
            &alpha,
            "a1",
            "/project/alpha",
            "alpha 专属内容",
            "2026-12-01T00:00:00Z",
        );
        write_session(
            &beta,
            "b1",
            "/project/beta",
            "beta 专属内容",
            "2026-12-02T00:00:00Z",
        );

        let project = search_sessions(&alpha, &root, "专属内容", SearchScope::Project, 5);
        assert_eq!(project.hits.len(), 1);
        assert_eq!(project.hits[0].session_id, "a1");

        let all = search_sessions(&alpha, &root, "专属内容", SearchScope::All, 5);
        assert_eq!(all.hits.len(), 2);
    }

    #[test]
    fn multi_token_query_requires_all_tokens() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("sessions");
        let dir = root.join(encode_cwd_for_dir(Path::new("/p")));
        write_session(
            &dir,
            "s1",
            "/p",
            "DeepSeek 的 prefix cache 命中率提升",
            "2026-12-01T00:00:00Z",
        );

        let hit = search_sessions(&dir, &root, "prefix cache", SearchScope::Project, 5);
        assert_eq!(hit.hits.len(), 1);
        let miss = search_sessions(&dir, &root, "prefix missing", SearchScope::Project, 5);
        assert!(miss.hits.is_empty());
    }

    #[test]
    fn malformed_and_oversized_files_are_skipped() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("sessions");
        let dir = root.join(encode_cwd_for_dir(Path::new("/p")));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("bad.jsonl"), "not json\n").unwrap();
        write_session(&dir, "good", "/p", "有效会话内容", "2026-12-01T00:00:00Z");

        let outcome = search_sessions(&dir, &root, "有效", SearchScope::Project, 5);
        assert_eq!(outcome.hits.len(), 1);
        assert_eq!(outcome.skipped, 1);
    }

    #[test]
    fn limit_is_capped() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("sessions");
        let dir = root.join(encode_cwd_for_dir(Path::new("/p")));
        for i in 0..5 {
            write_session(
                &dir,
                &format!("s{i}"),
                "/p",
                "同一个关键词重复出现",
                "2026-12-01T00:00:00Z",
            );
        }
        let outcome = search_sessions(&dir, &root, "关键词", SearchScope::Project, 2);
        assert_eq!(outcome.hits.len(), 2);
        assert_eq!(outcome.scanned, 5);
    }

    #[test]
    fn scope_parsing_rejects_unknown() {
        assert_eq!(SearchScope::parse("project").unwrap(), SearchScope::Project);
        assert_eq!(SearchScope::parse("ALL").unwrap(), SearchScope::All);
        assert!(SearchScope::parse("global").is_err());
    }
}
