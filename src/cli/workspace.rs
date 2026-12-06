//! 启动时的工作区切换：`rab <path>` 与 `-C/--cd <dir>`。
//!
//! 裸路径只接受“看起来像路径”的形式，避免把一次性提示词（如 `rab notes`）
//! 误判成目录；slash 命令（`/cache-stats`、`/doctor`）也不受影响。

use std::path::{Path, PathBuf};

use crate::cli::args::CliArgs;
use crate::util::paths::resolve_path;

/// 解析需要切换的工作区目录。
///
/// - `-C/--cd` 优先，接受任意相对/绝对路径；
/// - 否则仅当恰好一个位置参数且形如路径、并且确实是目录时才返回；
/// - 路径语法命中但目录不存在时返回错误（不回退成提示词）。
pub fn resolve(args: &CliArgs, cwd: &Path) -> Result<Option<PathBuf>, String> {
    if let Some(ref raw) = args.cd_path {
        return resolve_dir(raw, cwd).map(Some);
    }
    if args.message_parts.len() != 1 {
        return Ok(None);
    }
    let candidate = args.message_parts[0].as_str();
    if !looks_like_path(candidate, cwd) {
        return Ok(None);
    }
    resolve_dir(candidate, cwd).map(Some)
}

/// 判断一个位置参数是否应按“路径”处理。
///
/// 单段绝对路径（`/tmp`、`/cache-stats`）无法靠语法区分：只有确实存在为目录时
/// 才当成路径，否则留给 slash 命令（`/cache-stats`、`/doctor`）。
fn looks_like_path(raw: &str, cwd: &Path) -> bool {
    if matches!(raw, "." | ".." | "~" | "/") {
        return true;
    }
    if raw.starts_with("./") || raw.starts_with("../") || raw.starts_with("~/") {
        return true;
    }
    let path = Path::new(raw);
    if !path.is_absolute() {
        return false;
    }
    // 根目录之外至少两段（如 /abs/dir）视为明确路径，即使不存在也要报错。
    if path.components().count().saturating_sub(1) >= 2 {
        return true;
    }
    resolve_path(raw, cwd).is_dir()
}

fn resolve_dir(raw: &str, cwd: &Path) -> Result<PathBuf, String> {
    let path = resolve_path(raw, cwd);
    if path.is_dir() {
        Ok(path)
    } else {
        Err(format!(
            "工作目录不存在或不是目录：{}（使用 -C <目录> 指定）",
            path.display()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args_with(parts: &[&str]) -> CliArgs {
        CliArgs {
            message_parts: parts.iter().map(|s| s.to_string()).collect(),
            ..CliArgs::default()
        }
    }

    #[test]
    fn path_detection_is_conservative() {
        let tmp = tempfile::tempdir().unwrap();
        for yes in [
            ".", "..", "~", "/", "./proj", "../proj", "~/proj", "/abs/dir", "/tmp",
        ] {
            assert!(looks_like_path(yes, tmp.path()), "{yes} should be a path");
        }
        for no in ["src", "notes", "/cache-stats", "/doctor", "fix this"] {
            assert!(!looks_like_path(no, tmp.path()), "{no} should be a prompt");
        }
    }

    #[test]
    fn bare_relative_path_switches_workspace() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("proj");
        std::fs::create_dir_all(&project).unwrap();

        let args = args_with(&["./proj"]);
        let resolved = resolve(&args, tmp.path()).unwrap().expect("should switch");
        assert_eq!(resolved, project);
    }

    #[test]
    fn plain_directory_name_stays_a_prompt() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("notes")).unwrap();

        let args = args_with(&["notes"]);
        assert!(resolve(&args, tmp.path()).unwrap().is_none());
    }

    #[test]
    fn missing_path_reports_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        let args = args_with(&["./missing"]);
        assert!(resolve(&args, tmp.path()).is_err());
    }

    #[test]
    fn cd_flag_accepts_plain_names() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("proj");
        std::fs::create_dir_all(&project).unwrap();

        let args = CliArgs {
            cd_path: Some("proj".to_string()),
            ..CliArgs::default()
        };
        let resolved = resolve(&args, tmp.path()).unwrap().expect("should switch");
        assert_eq!(resolved, project);
    }
}
