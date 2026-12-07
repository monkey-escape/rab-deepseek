//! 从 Linux 剪贴板读取图片（Wayland `wl-paste` / X11 `xclip`）。
//!
//! 终端无法可靠地把“粘贴图片”作为按键事件传给程序，因此这里采用显式
//! `/image paste` 命令：调用系统剪贴板工具取出字节，写成临时文件，再复用
//! `util::image` 的附件管线（格式校验、缩放、大小上限都在那里统一执行）。

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

/// 支持的图片 MIME；顺序即选择优先级（PNG 截图最常用）。
const PREFERRED_MIMES: [&str; 4] = ["image/png", "image/jpeg", "image/gif", "image/webp"];

/// 剪贴板原始字节上限；解码后的 base64/尺寸上限由 `util::image` 继续约束。
const MAX_RAW_BYTES: usize = 32 * 1024 * 1024;

/// 从剪贴板读出的一张图片。
pub struct ClipboardImage {
    pub bytes: Vec<u8>,
    pub mime: &'static str,
}

/// 读取剪贴板中的第一张受支持图片。
///
/// 错误信息面向用户（中文、可操作）：缺少工具、剪贴板无图片、工具执行失败、
/// 图片为空或过大。
pub fn read_clipboard_image() -> Result<ClipboardImage, String> {
    if command_exists("wl-paste") {
        return read_wayland();
    }
    if command_exists("xclip") {
        return read_x11();
    }
    Err("未找到剪贴板工具：请安装 wl-paste（Wayland）或 xclip（X11）。".to_string())
}

fn read_wayland() -> Result<ClipboardImage, String> {
    let types = run_text("wl-paste", &["--list-types"])?;
    let mime = pick_image_mime(&types)
        .ok_or_else(|| "剪贴板中没有可用的图片（支持 PNG/JPEG/GIF/WebP）。".to_string())?;
    let bytes = run_bytes("wl-paste", &["--no-newline", "--type", mime])?;
    Ok(ClipboardImage { bytes, mime })
}

fn read_x11() -> Result<ClipboardImage, String> {
    let targets = run_text("xclip", &["-selection", "clipboard", "-t", "TARGETS", "-o"])?;
    let mime = pick_image_mime(&targets)
        .ok_or_else(|| "剪贴板中没有可用的图片（支持 PNG/JPEG/GIF/WebP）。".to_string())?;
    let bytes = run_bytes("xclip", &["-selection", "clipboard", "-t", mime, "-o"])?;
    Ok(ClipboardImage { bytes, mime })
}

/// 在剪贴板声明的类型里按优先级挑一个受支持的图片 MIME。
fn pick_image_mime(types: &str) -> Option<&'static str> {
    PREFERRED_MIMES.into_iter().find(|mime| {
        types
            .lines()
            .any(|line| line.trim().eq_ignore_ascii_case(mime))
    })
}

/// 把剪贴板图片写到临时文件，返回可供 `/image <path>` 管线加载的路径。
///
/// 文件留在系统临时目录：`pending_images` 只保存路径，提交时才会读取；
/// 由操作系统清理（个人工具，不做额外生命周期管理）。
pub fn write_temp_image(bytes: &[u8], mime: &str) -> Result<PathBuf, String> {
    let ext = mime_extension(mime).ok_or_else(|| format!("不支持的剪贴板图片格式：{mime}"))?;
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let serial = COUNTER.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "rab-clipboard-{}-{serial}.{ext}",
        std::process::id()
    ));
    std::fs::write(&path, bytes).map_err(|err| format!("写入临时图片失败：{err}"))?;
    Ok(path)
}

fn mime_extension(mime: &str) -> Option<&'static str> {
    match mime {
        "image/png" => Some("png"),
        "image/jpeg" => Some("jpg"),
        "image/gif" => Some("gif"),
        "image/webp" => Some("webp"),
        _ => None,
    }
}

fn command_exists(program: &str) -> bool {
    Command::new("which")
        .arg(program)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn run_text(program: &str, args: &[&str]) -> Result<String, String> {
    let output = run_output(program, args)?;
    Ok(String::from_utf8_lossy(&output).to_string())
}

fn run_bytes(program: &str, args: &[&str]) -> Result<Vec<u8>, String> {
    let bytes = run_output(program, args)?;
    if bytes.is_empty() {
        return Err("剪贴板图片为空。".to_string());
    }
    if bytes.len() > MAX_RAW_BYTES {
        return Err("剪贴板图片过大（上限 32 MB）。".to_string());
    }
    Ok(bytes)
}

fn run_output(program: &str, args: &[&str]) -> Result<Vec<u8>, String> {
    let output = Command::new(program)
        .args(args)
        .output()
        .map_err(|err| format!("无法执行 {program}：{err}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr.trim();
        return Err(if detail.is_empty() {
            format!("{program} 读取剪贴板失败。")
        } else {
            format!("{program} 读取剪贴板失败：{detail}")
        });
    }
    Ok(output.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_png_regardless_of_list_order() {
        let types = "text/plain\nimage/jpeg\nimage/png\n";
        assert_eq!(pick_image_mime(types), Some("image/png"));
    }

    #[test]
    fn ignores_unsupported_types() {
        let types = "text/plain\nimage/bmp\n";
        assert_eq!(pick_image_mime(types), None);
    }

    #[test]
    fn maps_supported_mimes_to_extensions() {
        assert_eq!(mime_extension("image/png"), Some("png"));
        assert_eq!(mime_extension("image/jpeg"), Some("jpg"));
        assert_eq!(mime_extension("image/gif"), Some("gif"));
        assert_eq!(mime_extension("image/webp"), Some("webp"));
        assert_eq!(mime_extension("image/bmp"), None);
    }

    #[test]
    fn writes_temp_image_with_matching_extension() {
        let path = write_temp_image(b"not-a-real-image", "image/png").unwrap();
        assert_eq!(path.extension().and_then(|e| e.to_str()), Some("png"));
        assert_eq!(std::fs::read(&path).unwrap(), b"not-a-real-image");
        let _ = std::fs::remove_file(&path);
    }
}
