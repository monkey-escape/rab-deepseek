//! 文本复制到系统剪贴板：按平台顺序尝试系统工具，最后回退 OSC 52。
//!
//! 路由表是顺序与启用条件的唯一来源；`/doctor` 通过
//! [`available_copy_tools`] 复用同一张表，因此「报告的工具」和「实际尝试的
//! 工具」不会漂移。
//!
//! 平台差异只靠运行时探测（环境变量 + 可执行文件是否存在），不使用
//! `#[cfg(target_os)]`：macOS 的 `pbcopy` 分支在 Linux 上也参与编译和测试。

use std::io::Write;
use std::process::{Command, Stdio};

/// 一条文本复制路由。
pub(crate) struct CopyRoute {
    /// 展示名（`/doctor` 用）。
    name: &'static str,
    /// 可执行文件。
    program: &'static str,
    /// 传给可执行文件的参数。
    args: &'static [&'static str],
    /// 是否等待子进程退出再判定成功。
    ///
    /// `wl-copy` 把内容交给守护进程后自身常驻，等待会一直阻塞，因此为 `false`。
    wait: bool,
    /// 必须存在的环境变量；缺失时该路由整体跳过（而不是尝试后失败）。
    requires_env: Option<&'static str>,
}

/// 文本复制路由，顺序即实际尝试顺序。
///
/// pbcopy（macOS）→ termux（Termux）→ wl-copy（Wayland）→ xclip → xsel（X11）。
const ROUTES: &[CopyRoute] = &[
    CopyRoute {
        name: "pbcopy",
        program: "pbcopy",
        args: &[],
        wait: true,
        requires_env: None,
    },
    CopyRoute {
        name: "termux",
        program: "termux-clipboard-set",
        args: &[],
        wait: true,
        requires_env: Some("TERMUX_VERSION"),
    },
    CopyRoute {
        name: "wl-copy",
        program: "wl-copy",
        args: &[],
        wait: false,
        requires_env: Some("WAYLAND_DISPLAY"),
    },
    CopyRoute {
        name: "xclip",
        program: "xclip",
        args: &["-selection", "clipboard", "-i"],
        wait: true,
        requires_env: None,
    },
    CopyRoute {
        name: "xsel",
        program: "xsel",
        args: &["--clipboard", "--input"],
        wait: true,
        requires_env: None,
    },
];

/// 把文本复制到系统剪贴板。
///
/// 依次尝试 [`ROUTES`] 中当前环境可用的工具；全部失败或处于远程会话时
/// 追加 OSC 52 转义序列。返回 `true` 表示至少有一条路径生效。
pub fn copy_to_clipboard(text: &str) -> bool {
    let remote = is_remote_session();
    let mut copied = false;
    for route in ROUTES {
        if !route.enabled() {
            continue;
        }
        if copy_via_route(route, text) {
            copied = true;
            break;
        }
    }
    // 远程会话即使本地复制成功也要发 OSC 52：终端可能在本机、剪贴板在那边。
    if remote || !copied {
        copied = osc52_copy(text) || copied;
    }
    copied
}

/// 当前环境实际会用到的复制工具名称，供 `/doctor` 报告。
pub fn available_copy_tools() -> Vec<&'static str> {
    available_copy_tools_with(command_exists, |var| std::env::var(var).is_ok())
}

/// [`available_copy_tools`] 的纯逻辑部分：`is_installed` 判断可执行文件是否存在，
/// `has_env` 判断环境变量是否存在。
fn available_copy_tools_with(
    is_installed: impl Fn(&str) -> bool,
    has_env: impl Fn(&str) -> bool,
) -> Vec<&'static str> {
    ROUTES
        .iter()
        .filter(|route| route.requires_env.is_none_or(&has_env))
        .filter(|route| is_installed(route.program))
        .map(|route| route.name)
        .collect()
}

impl CopyRoute {
    /// 环境变量先决条件是否满足。
    fn enabled(&self) -> bool {
        self.requires_env
            .is_none_or(|var| std::env::var(var).is_ok())
    }
}

fn copy_via_route(route: &CopyRoute, text: &str) -> bool {
    let mut command = Command::new(route.program);
    command
        .args(route.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let Ok(mut child) = command.spawn() else {
        return false;
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(text.as_bytes());
        // stdin 在此 drop，管道关闭后工具才能读到 EOF 并写入剪贴板。
    }
    if !route.wait {
        return true;
    }
    child.wait().ok().is_some_and(|status| status.success())
}

/// OSC 52：把文本交给终端写系统剪贴板（SSH/mosh 与无本地工具时的回退）。
///
/// 与 pi 一致，超过 100KB 的 payload 直接跳过，避免把大段文本塞进转义序列。
fn osc52_copy(text: &str) -> bool {
    use base64::Engine as _;
    let encoded = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
    if encoded.len() > 100_000 {
        return false;
    }
    let _ = writeln!(std::io::stdout(), "\x1b]52;c;{encoded}\x07");
    let _ = std::io::stdout().flush();
    true
}

fn is_remote_session() -> bool {
    std::env::var("SSH_CONNECTION").is_ok()
        || std::env::var("SSH_CLIENT").is_ok()
        || std::env::var("MOSH_CONNECTION").is_ok()
}

fn command_exists(program: &str) -> bool {
    Command::new("which")
        .arg(program)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_keep_platform_priority_order() {
        let names: Vec<&str> = ROUTES.iter().map(|route| route.name).collect();
        assert_eq!(
            names,
            vec!["pbcopy", "termux", "wl-copy", "xclip", "xsel"],
            "顺序即实际尝试顺序，/doctor 依赖它"
        );
    }

    #[test]
    fn available_tools_follow_route_order_and_env_gates() {
        // macOS 风格：只有 pbcopy。
        assert_eq!(
            available_copy_tools_with(|program| program == "pbcopy", |_| false),
            vec!["pbcopy"]
        );

        // Linux 风格：Wayland 会话下 wl-copy 与 xclip 都存在。
        assert_eq!(
            available_copy_tools_with(
                |program| program == "wl-copy" || program == "xclip",
                |var| var == "WAYLAND_DISPLAY"
            ),
            vec!["wl-copy", "xclip"]
        );
    }

    #[test]
    fn env_gated_routes_are_skipped_when_the_variable_is_missing() {
        // 装了 wl-copy 但没有 WAYLAND_DISPLAY：不能报告/尝试它。
        assert_eq!(
            available_copy_tools_with(|program| program == "wl-copy", |_| false),
            Vec::<&str>::new()
        );
        // xclip 没有环境变量先决条件，任何时候装了就可用。
        assert_eq!(
            available_copy_tools_with(|program| program == "xclip", |_| false),
            vec!["xclip"]
        );
    }

    #[test]
    fn termux_route_requires_the_termux_marker() {
        assert_eq!(
            available_copy_tools_with(
                |program| program == "termux-clipboard-set",
                |var| var == "TERMUX_VERSION"
            ),
            vec!["termux"]
        );
        assert_eq!(
            available_copy_tools_with(|program| program == "termux-clipboard-set", |_| false),
            Vec::<&str>::new()
        );
    }
}
