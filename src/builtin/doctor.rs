//! `/doctor` — 终端与运行环境自检（不调用模型）。
//!
//! 目的是把「颜色不对 / 复制不了 / 按键行为怪 / 中文宽度乱」这类问题
//! 从靠猜变成一条命令能看清楚的检查表。所有判断都是本地环境读取，
//! 不做任何网络或文件写入（除了读目录元数据）。

use std::path::{Path, PathBuf};

/// 生成自检报告。`cwd` 用于展示与可写性检查。
pub fn format_report(cwd: &Path) -> String {
    let mut lines: Vec<String> = Vec::new();
    lines.push("rab doctor — 终端环境自检".to_string());
    lines.push(String::new());

    lines.push(row(
        "版本",
        format!(
            "{} ({}-{})",
            env!("CARGO_PKG_VERSION"),
            std::env::consts::OS,
            std::env::consts::ARCH
        ),
    ));
    lines.push(row("工作目录", format_cwd(cwd)));
    lines.push(row("Shell", describe_shell()));

    // ── 终端识别 ──
    let term = env_nonempty("TERM");
    let term_program = env_nonempty("TERM_PROGRAM");
    lines.push(row(
        "TERM",
        term.clone().unwrap_or_else(|| "(未设置)".to_string()),
    ));
    lines.push(row(
        "终端程序",
        term_program
            .clone()
            .map(|p| humanize_term_program(&p))
            .unwrap_or_else(|| deduce_terminal_from_term(term.as_deref())),
    ));

    // ── 颜色 ──
    let colorterm = env_nonempty("COLORTERM");
    let truecolor = colorterm
        .as_deref()
        .is_some_and(|v| v.eq_ignore_ascii_case("truecolor") || v.eq_ignore_ascii_case("24bit"));
    lines.push(row(
        "真彩色",
        if truecolor {
            format!("✓ COLORTERM={}", colorterm.unwrap_or_default())
        } else if colorterm.is_some() {
            format!("! COLORTERM={}（不是 truecolor/24bit）", colorterm.unwrap())
        } else {
            "! 未声明 COLORTERM，终端可能只按 256 色渲染".to_string()
        },
    ));

    // ── 复用器 / 远程 ──
    let in_tmux = env_nonempty("TMUX").is_some();
    let in_zellij = env_nonempty("ZELLIJ").is_some();
    let in_screen = env_nonempty("STY").is_some();
    let multiplexer = match (in_tmux, in_zellij, in_screen) {
        (true, _, _) => Some("tmux"),
        (_, true, _) => Some("Zellij"),
        (_, _, true) => Some("GNU screen / byobu"),
        _ => None,
    };
    lines.push(row(
        "复用器",
        match multiplexer {
            Some(name) if !truecolor => {
                format!("! {name}（可能把 24 位色降到 256/8 色）")
            }
            Some(name) => format!("{name}（已声明真彩色）"),
            None => "未检测到".to_string(),
        },
    ));

    let remote = env_nonempty("SSH_CONNECTION")
        .or_else(|| env_nonempty("SSH_CLIENT"))
        .or_else(|| env_nonempty("MOSH_CONNECTION"));
    lines.push(row(
        "远程会话",
        match remote {
            Some(ref conn) => format!("✓ SSH/mosh（{conn}）；复制会回退到 OSC 52"),
            None => "否".to_string(),
        },
    ));

    // ── 键盘协议 ──
    let kitty_capable = supports_kitty_protocol(&term, term_program.as_deref());
    lines.push(row(
        "键盘增强",
        match kitty_capable {
            Some(true) => "✓ 推断支持 CSI-u（kitty 键盘协议）".to_string(),
            Some(false) => "! 推断不支持（Shift+Enter 等组合键可能退化为普通键）".to_string(),
            None => "? 未知（rab 运行时按实际收到的 CSI-u 序列判断）".to_string(),
        },
    ));
    lines.push(row("粘贴", "✓ bracketed paste 由 rab 启用"));

    // ── 剪贴板 ──
    lines.push(row("剪贴板", describe_clipboard(&remote)));
    lines.push(row("图片粘贴", describe_clipboard_image()));

    // ── 本地化 / 宽度 ──
    let locale = env_nonempty("LC_ALL")
        .or_else(|| env_nonempty("LC_CTYPE"))
        .or_else(|| env_nonempty("LANG"));
    let utf8 = locale.as_deref().is_some_and(|v| {
        v.to_ascii_lowercase().contains("utf-8") || v.to_ascii_lowercase().contains("utf8")
    });
    lines.push(row(
        "Locale",
        match locale {
            Some(v) if utf8 => format!("✓ {v}"),
            Some(v) => format!("! {v}（不是 UTF-8，中文可能显示错位）"),
            None => "! 未设置 LANG/LC_ALL（默认按 UTF-8 处理）".to_string(),
        },
    ));
    lines.push(row(
        "CJK 宽度",
        "✓ 使用 unicode-width 计算显示宽度（与终端一致的常见组合）".to_string(),
    ));

    lines.join("\n")
}

/// 按显示宽度对齐（中文字符占 2 列，`{:<12}` 只按字符数补齐）。
fn row(label: &str, value: impl std::fmt::Display) -> String {
    let width = crate::tui::util::visible_width(label);
    let padding = 12usize.saturating_sub(width);
    format!("{}{} {}", label, " ".repeat(padding), value)
}

fn env_nonempty(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|v| !v.trim().is_empty())
}

fn format_cwd(cwd: &Path) -> String {
    let writable = is_writable(cwd);
    format!(
        "{} ({})",
        cwd.display(),
        if writable { "可写" } else { "不可写" }
    )
}

#[cfg(unix)]
fn is_writable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|m| m.permissions().mode() & 0o222 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_writable(path: &Path) -> bool {
    std::fs::metadata(path).is_ok()
}

fn describe_shell() -> String {
    match which("zsh") {
        Some(path) => format!("zsh → {}", path.display()),
        None => "! PATH 中找不到 zsh（bash 工具将无法启动）".to_string(),
    }
}

fn describe_clipboard(remote: &Option<String>) -> String {
    // 与 `util::clipboard::copy_to_clipboard` 共用同一张路由表，
    // 所以「报告的工具」= 「实际会尝试的工具」和顺序。
    let routes = crate::util::clipboard::available_copy_tools();
    if routes.is_empty() {
        if remote.is_some() {
            "✓ 无本地工具，使用 OSC 52（SSH/mosh 回退）".to_string()
        } else {
            "! 未找到 pbcopy/wl-copy/xclip/xsel，复制依赖 OSC 52（部分终端不支持）".to_string()
        }
    } else {
        let mut out = format!("✓ {}", routes.join(" / "));
        if remote.is_some() {
            out.push_str("；远程会话同时保留 OSC 52 回退");
        }
        out
    }
}

/// 报告 `/image paste` 可用的剪贴板图片读取工具（与真实选路共用同一套判断）。
fn describe_clipboard_image() -> String {
    let routes = crate::util::clipboard_image::available_paste_tools();
    if routes.is_empty() {
        "! 未找到 pngpaste/osascript/wl-paste/xclip，/image paste 不可用（可用 /image <路径>）"
            .to_string()
    } else {
        format!("✓ {}", routes.join(" / "))
    }
}

fn which(command: &str) -> Option<PathBuf> {
    let output = std::process::Command::new("which")
        .arg(command)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!path.is_empty()).then(|| PathBuf::from(path))
}

fn humanize_term_program(program: &str) -> String {
    match program {
        "Apple_Terminal" => "Apple Terminal".to_string(),
        "iTerm.app" => "iTerm2".to_string(),
        "WezTerm" => "WezTerm".to_string(),
        "ghostty" => "Ghostty".to_string(),
        "vscode" => "VS Code / Cursor / Windsurf (xterm.js)".to_string(),
        "Hyper" => "Hyper".to_string(),
        "WarpTerminal" => "Warp".to_string(),
        other => other.to_string(),
    }
}

fn deduce_terminal_from_term(term: Option<&str>) -> String {
    let Some(term) = term else {
        return "(未知)".to_string();
    };
    let lower = term.to_ascii_lowercase();
    for (needle, name) in [
        ("kitty", "kitty"),
        ("wezterm", "WezTerm"),
        ("alacritty", "Alacritty"),
        ("foot", "foot"),
        ("ghostty", "Ghostty"),
        ("tmux", "tmux 内的终端"),
        ("screen", "screen 内的终端"),
    ] {
        if lower.contains(needle) {
            return name.to_string();
        }
    }
    format!("未识别（TERM={term}）")
}

/// 推断终端是否支持 kitty 键盘协议（CSI-u）。
/// `None` 表示信息不足，不猜测。
fn supports_kitty_protocol(term: &Option<String>, term_program: Option<&str>) -> Option<bool> {
    if let Some(program) = term_program {
        return match program {
            "WezTerm" | "ghostty" => Some(true),
            // xterm.js（VS Code 系）只实现了部分 CSI-u。
            "vscode" => Some(false),
            "Apple_Terminal" => Some(false),
            _ => None,
        };
    }
    let term = term.as_deref()?.to_ascii_lowercase();
    if term.contains("kitty") || term.contains("wezterm") || term.contains("foot") {
        Some(true)
    } else if term.contains("screen") || term.contains("tmux") {
        // 复用器不会自己转发键盘协议能力，取决于外层终端。
        None
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_contains_core_rows() {
        let report = format_report(Path::new("."));
        for label in [
            "版本",
            "TERM",
            "真彩色",
            "剪贴板",
            "图片粘贴",
            "Locale",
            "CJK 宽度",
        ] {
            assert!(report.contains(label), "missing {label} in:\n{report}");
        }
    }

    #[test]
    fn kitty_inference_matches_known_terminals() {
        assert_eq!(supports_kitty_protocol(&None, Some("WezTerm")), Some(true));
        assert_eq!(supports_kitty_protocol(&None, Some("vscode")), Some(false));
        assert_eq!(supports_kitty_protocol(&None, None), None);
    }
}
