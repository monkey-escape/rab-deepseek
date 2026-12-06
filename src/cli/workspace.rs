//! 启动时的工作区切换：`rab <path>` 与 `-C/--cd <dir>`。
//!
//! 裸路径只接受“看起来像路径”的形式，避免把一次性提示词（如 `rab notes`）
//! 误判成目录；slash 命令（`/cache-stats`、`/doctor`）也不受影响。

use std::path::{Path, PathBuf};

use crate::cli::args::CliArgs;
use crate::util::paths::resolve_path;

/// 需要切换的工作区目录，以及是否消费首个位置参数。
pub struct WorkspaceTarget {
    pub path: PathBuf,
    /// `true` 表示来自裸路径，调用方应从 `message_parts` 删除它。
    pub consume_argument: bool,
}

/// 解析需要切换的工作区目录。
///
/// - `-C/--cd` 优先，接受任意相对/绝对路径，且不消费后续参数；
/// - 否则检查第一个位置参数：形如路径且确实是目录时切换，并消费该参数，
///   其余参数继续作为提示词（`rab ./proj "修复问题"`）；
/// - 路径语法命中但目录不存在时返回错误（不回退成提示词）。
pub fn resolve(args: &CliArgs, cwd: &Path) -> Result<Option<WorkspaceTarget>, String> {
    if let Some(ref raw) = args.cd_path {
        return resolve_dir(raw, cwd).map(|path| {
            Some(WorkspaceTarget {
                path,
                consume_argument: false,
            })
        });
    }
    let Some(candidate) = args.message_parts.first() else {
        return Ok(None);
    };
    if !looks_like_path(candidate, cwd) {
        return Ok(None);
    }
    let path = resolve_dir(candidate, cwd)?;
    Ok(Some(WorkspaceTarget {
        path,
        consume_argument: true,
    }))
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
        let target = resolve(&args, tmp.path()).unwrap().expect("should switch");
        assert_eq!(target.path, project);
        assert!(target.consume_argument);
    }

    /// 首个位置参数是路径时只消费它，剩余参数继续作为提示词。
    #[test]
    fn bare_path_keeps_the_remaining_prompt() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("proj");
        std::fs::create_dir_all(&project).unwrap();

        let args = args_with(&["./proj", "修复问题"]);
        let target = resolve(&args, tmp.path()).unwrap().expect("should switch");
        assert_eq!(target.path, project);
        assert!(target.consume_argument);
    }

    #[test]
    fn plain_directory_name_stays_a_prompt() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("notes")).unwrap();

        let args = args_with(&["notes", "修复问题"]);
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
        let target = resolve(&args, tmp.path()).unwrap().expect("should switch");
        assert_eq!(target.path, project);
        assert!(!target.consume_argument);
    }
}
