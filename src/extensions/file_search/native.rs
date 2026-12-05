//! 原生搜索实现：不依赖 rg/fd/grep 等外部进程。
//!
//! 遍历使用 `ignore`（.gitignore / .ignore / 全局 ignore，行为与 ripgrep 一致），
//! 内容匹配使用 `regex`，路径匹配使用 `globset`。

use std::path::Path;

use anyhow::Context;
use globset::{Glob, GlobSet, GlobSetBuilder};
use ignore::WalkBuilder;
use regex::RegexBuilder;

use super::{FindQuery, FindResult, GrepLine, GrepQuery, GrepResult};

/// 判断二进制文件时检查的前缀字节数。
const BINARY_CHECK_BYTES: usize = 8192;

/// 执行 grep 搜索（同步，供 `spawn_blocking` 调用）。
pub(crate) fn grep_search(query: &GrepQuery) -> anyhow::Result<GrepResult> {
    let pattern = if query.literal {
        regex::escape(&query.pattern)
    } else {
        query.pattern.clone()
    };
    let regex = RegexBuilder::new(&pattern)
        .case_insensitive(query.ignore_case)
        .build()
        .map_err(|e| anyhow::anyhow!("无效的正则表达式：{e}"))?;
    let glob_set = build_glob_set(query.glob.as_deref())?;

    let mut result = GrepResult::default();
    let mut collected = 0usize;

    'files: for entry in walk_files(&query.root) {
        let Ok(entry) = entry else {
            continue;
        };
        let Some(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_file() {
            continue;
        }

        let path = entry.path();
        if is_ignored_path(path, &query.root, false) {
            continue;
        }
        let relative = relative_path(path, &query.root);
        if let Some(ref glob_set) = glob_set
            && !glob_set.is_match(&relative)
        {
            continue;
        }

        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        if is_binary(&bytes) {
            continue;
        }
        let text = String::from_utf8_lossy(&bytes);
        let lines: Vec<&str> = text.lines().collect();

        let mut file_matches: Vec<usize> = Vec::new();
        for (index, line) in lines.iter().enumerate() {
            if !regex.is_match(line) {
                continue;
            }
            if collected == query.limit {
                // 多出一条匹配即证明被 limit 截断（与 pi 的判定一致）。
                result.limit_reached = true;
                break 'files;
            }
            file_matches.push(index);
            collected += 1;
        }
        if file_matches.is_empty() {
            continue;
        }

        push_context_windows(
            &mut result.lines,
            &lines,
            &file_matches,
            query.context,
            &relative,
        );
    }

    Ok(result)
}

/// 执行文件查找（同步，供 `spawn_blocking` 调用）。
pub(crate) fn find_files(query: &FindQuery) -> anyhow::Result<FindResult> {
    let glob_set = build_glob_set(Some(&query.pattern))?.context("find 需要有效的 glob 模式")?;

    let mut result = FindResult::default();
    for entry in walk_files(&query.root) {
        let Ok(entry) = entry else {
            continue;
        };
        let Some(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_file() {
            continue;
        }
        let path = entry.path();
        if is_ignored_path(path, &query.root, true) {
            continue;
        }
        let relative = relative_path(path, &query.root);
        if !glob_set.is_match(&relative) {
            continue;
        }
        if result.paths.len() == query.limit {
            result.limit_reached = true;
            break;
        }
        result.paths.push(relative);
    }
    result.paths.sort();
    Ok(result)
}

/// 构建遍历器：包含隐藏文件，遵守各类 ignore 文件（同 rg/fd 语义）。
fn walk_files(root: &Path) -> ignore::Walk {
    WalkBuilder::new(root)
        .hidden(false)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .ignore(true)
        .parents(true)
        .follow_links(false)
        .build()
}

fn build_glob_set(pattern: Option<&str>) -> anyhow::Result<Option<GlobSet>> {
    let Some(pattern) = pattern else {
        return Ok(None);
    };
    let glob = Glob::new(pattern).map_err(|e| anyhow::anyhow!("无效的 glob 模式：{e}"))?;
    let mut builder = GlobSetBuilder::new();
    builder.add(glob);
    Ok(Some(builder.build()?))
}

/// 相对路径（统一使用 '/'），用于输出与 glob 匹配。
fn relative_path(path: &Path, root: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

/// 跳过固定目录；`skip_node_modules` 为 find 打开（与 pi 一致），grep 交给 ignore 文件。
fn is_ignored_path(path: &Path, root: &Path, skip_node_modules: bool) -> bool {
    let relative = path.strip_prefix(root).unwrap_or(path);
    relative.components().any(|component| {
        let name = component.as_os_str().to_string_lossy();
        match name.as_ref() {
            ".git" => true,
            "node_modules" => skip_node_modules,
            _ => false,
        }
    })
}

/// 二进制判定：前 8KB 内出现 NUL 字节（与 ripgrep 一致）。
fn is_binary(bytes: &[u8]) -> bool {
    let limit = bytes.len().min(BINARY_CHECK_BYTES);
    bytes[..limit].contains(&0)
}

/// 把匹配行展开为上下文窗口（重叠区间合并），按行号顺序输出。
fn push_context_windows(
    output: &mut Vec<GrepLine>,
    lines: &[&str],
    matches: &[usize],
    context: usize,
    relative: &str,
) {
    let mut windows: Vec<(usize, usize)> = Vec::new();
    for &index in matches {
        let start = index.saturating_sub(context);
        let end = (index + context).min(lines.len().saturating_sub(1));
        match windows.last_mut() {
            Some(last) if start <= last.1 + 1 => last.1 = last.1.max(end),
            _ => windows.push((start, end)),
        }
    }
    for (start, end) in windows {
        for (offset, line) in lines[start..=end].iter().enumerate() {
            let index = start + offset;
            output.push(GrepLine {
                path: relative.to_string(),
                line_number: index as u64 + 1,
                text: (*line).to_string(),
                is_match: matches.contains(&index),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("a.rs"),
            "fn main() {\n    println!(\"hello\");\n}\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("b.md"), "hello world\n").unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/c.rs"), "// hello\nlet x = 1;\n").unwrap();
        std::fs::create_dir_all(dir.path().join("node_modules/pkg")).unwrap();
        std::fs::write(dir.path().join("node_modules/pkg/d.rs"), "hello deps\n").unwrap();
        std::fs::create_dir_all(dir.path().join(".git")).unwrap();
        std::fs::write(dir.path().join(".git/config"), "hello git\n").unwrap();
        std::fs::write(dir.path().join(".gitignore"), "ignored.txt\n").unwrap();
        std::fs::write(dir.path().join("ignored.txt"), "hello ignored\n").unwrap();
        std::fs::write(dir.path().join(".hidden.md"), "hello hidden\n").unwrap();
        std::fs::write(dir.path().join("bin.dat"), [0u8, 1, 2, 3]).unwrap();
        dir
    }

    fn grep(root: &Path, pattern: &str) -> GrepResult {
        grep_search(&GrepQuery {
            pattern: pattern.into(),
            root: root.to_path_buf(),
            glob: None,
            ignore_case: false,
            literal: false,
            context: 0,
            limit: 100,
        })
        .unwrap()
    }

    #[test]
    fn grep_respects_gitignore_and_skips_git_dir_and_binary() {
        let dir = temp_repo();
        let result = grep(dir.path(), "hello");
        let paths: Vec<&str> = result.lines.iter().map(|l| l.path.as_str()).collect();
        assert!(paths.contains(&"a.rs"));
        assert!(paths.contains(&"b.md"));
        assert!(paths.contains(&"src/c.rs"));
        assert!(paths.contains(&".hidden.md"), "隐藏文件应被包含");
        assert!(!paths.contains(&"ignored.txt"), "应遵守 .gitignore");
        assert!(!paths.iter().any(|p| p.starts_with(".git")), "应跳过 .git");
        assert!(!paths.contains(&"bin.dat"), "应跳过二进制文件");
    }

    #[test]
    fn grep_supports_glob_and_literal_and_case_insensitive() {
        let dir = temp_repo();
        let result = grep_search(&GrepQuery {
            pattern: "HELLO".into(),
            root: dir.path().to_path_buf(),
            glob: Some("*.rs".into()),
            ignore_case: true,
            literal: true,
            context: 0,
            limit: 100,
        })
        .unwrap();
        let paths: Vec<&str> = result.lines.iter().map(|l| l.path.as_str()).collect();
        assert!(paths.contains(&"a.rs"));
        assert!(paths.contains(&"src/c.rs"));
        assert!(!paths.contains(&"b.md"), "glob 过滤应只保留 *.rs");
    }

    #[test]
    fn grep_context_lines_and_flags() {
        let dir = temp_repo();
        let result = grep_search(&GrepQuery {
            pattern: "println".into(),
            root: dir.path().to_path_buf(),
            glob: Some("a.rs".into()),
            ignore_case: false,
            literal: false,
            context: 1,
            limit: 10,
        })
        .unwrap();
        let lines: Vec<(u64, bool)> = result
            .lines
            .iter()
            .map(|l| (l.line_number, l.is_match))
            .collect();
        assert_eq!(
            lines,
            vec![(1, false), (2, true), (3, false)],
            "上下文应包含前后各一行"
        );
    }

    #[test]
    fn grep_limit_flag() {
        let dir = temp_repo();
        let result = grep_search(&GrepQuery {
            pattern: "hello".into(),
            root: dir.path().to_path_buf(),
            glob: None,
            ignore_case: true,
            literal: false,
            context: 0,
            limit: 2,
        })
        .unwrap();
        assert!(result.limit_reached);
        assert_eq!(result.lines.len(), 2);
    }

    #[test]
    fn find_respects_gitignore_and_ignores_dirs() {
        let dir = temp_repo();
        let result = find_files(&FindQuery {
            root: dir.path().to_path_buf(),
            pattern: "*.rs".into(),
            limit: 100,
        })
        .unwrap();
        assert!(result.paths.contains(&"a.rs".to_string()));
        assert!(result.paths.contains(&"src/c.rs".to_string()));
        assert!(
            !result.paths.iter().any(|p| p.contains("node_modules")),
            "应忽略 node_modules"
        );
        assert!(!result.paths.iter().any(|p| p.contains(".git")));
    }

    #[test]
    fn find_limit_flag() {
        let dir = temp_repo();
        let result = find_files(&FindQuery {
            root: dir.path().to_path_buf(),
            pattern: "*".into(),
            limit: 2,
        })
        .unwrap();
        assert_eq!(result.paths.len(), 2);
        assert!(result.limit_reached);
    }

    #[test]
    fn relative_path_uses_forward_slashes() {
        let root = PathBuf::from("/repo");
        let path = root.join("src").join("main.rs");
        assert_eq!(relative_path(&path, &root), "src/main.rs");
    }
}
