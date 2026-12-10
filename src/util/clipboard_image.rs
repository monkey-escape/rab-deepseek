//! 从系统剪贴板读取图片（macOS `pngpaste`/`osascript`，Linux `wl-paste`/`xclip`）。
//!
//! 终端无法可靠地把“粘贴图片”作为按键事件传给程序，因此这里采用显式
//! `/image paste` 命令：调用系统剪贴板工具取出字节，写成临时文件，再复用
//! `util::image` 的附件管线（格式校验、缩放、大小上限都在那里统一执行）。

use std::collections::HashSet;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant};

/// 支持的图片 MIME；顺序即选择优先级（PNG 截图最常用）。
const PREFERRED_MIMES: [&str; 4] = ["image/png", "image/jpeg", "image/gif", "image/webp"];

/// 剪贴板原始字节上限；解码后的 base64/尺寸上限由 `util::image` 继续约束。
const MAX_RAW_BYTES: usize = 32 * 1024 * 1024;
/// MIME/TARGETS 等元数据输出上限。
const MAX_METADATA_BYTES: usize = 64 * 1024;
/// 剪贴板工具必须有界返回，避免 TUI 被卡住的 clipboard owner 冻结。
const COMMAND_TIMEOUT: Duration = Duration::from_secs(5);
/// 子进程退出后等待 stdout/stderr 读到 EOF 的宽限；超过则杀进程组，
/// 防止后台后代继承管道导致读取线程永久阻塞。
const READER_GRACE: Duration = Duration::from_millis(500);
/// 错误信息里保留的 stderr 字符数，避免整段日志塞进 TUI 状态栏。
const MAX_ERROR_DETAIL_CHARS: usize = 500;

/// 从剪贴板读出的一张图片。
pub struct ClipboardImage {
    pub bytes: Vec<u8>,
    pub mime: &'static str,
}

/// 临时图片路径守卫：尚未转交给 UI 时被丢弃会自动删除文件。
///
/// 后台读取线程把结果放进 channel 后，接收端可能因会话切换/`/image clear`
/// 直接丢弃；Drop guard 保证 channel 缓冲里的路径也不会泄漏。
#[derive(Debug)]
pub struct TempImageFile {
    path: PathBuf,
    armed: bool,
}

impl TempImageFile {
    pub fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    /// 转交所有权；调用方负责后续清理或加入待发送图片。
    pub fn into_path(mut self) -> PathBuf {
        self.armed = false;
        std::mem::take(&mut self.path)
    }
}

impl Drop for TempImageFile {
    fn drop(&mut self) {
        if self.armed {
            cleanup_temp_images(std::slice::from_ref(&self.path));
        }
    }
}

/// 从剪贴板读取第一张受支持图片。
///
/// 按平台优先级逐个尝试可用工具（macOS：`pngpaste` → 系统 `osascript`；
/// Linux：`wl-paste`(Wayland) → `xclip`(X11)），失败原因合并成一条面向用户的
/// 中文错误。
pub fn read_clipboard_image() -> Result<ClipboardImage, String> {
    let routes = current_paste_routes();
    if routes.is_empty() {
        return Err(no_tool_message(std::env::consts::OS));
    }
    let mut errors: Vec<String> = Vec::new();
    for route in routes {
        match route.run() {
            Ok(image) => return Ok(image),
            Err(error) => errors.push(error),
        }
    }
    Err(errors.join("；"))
}

/// 当前平台上真实会被尝试的读取路径（`/doctor` 也用同一套判断，避免漂移）。
fn current_paste_routes() -> Vec<PasteRoute> {
    paste_routes(
        std::env::consts::OS,
        command_exists("pngpaste"),
        command_exists("osascript"),
        command_exists("wl-paste"),
        command_exists("xclip"),
    )
}

/// 当前平台候选工具的展示名，供 `/doctor` 报告。
pub fn available_paste_tools() -> Vec<&'static str> {
    current_paste_routes()
        .into_iter()
        .map(PasteRoute::label)
        .collect()
}

/// 一条可用的剪贴板读取路径。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PasteRoute {
    /// macOS：`pngpaste <file>`（需 `brew install pngpaste`）。
    Pngpaste,
    /// macOS：系统自带 `osascript` 把剪贴板数据写成文件。
    MacOsascript,
    /// Linux Wayland：`wl-paste`。
    Wayland,
    /// Linux X11：`xclip`。
    X11,
}

impl PasteRoute {
    fn run(self) -> Result<ClipboardImage, String> {
        match self {
            PasteRoute::Pngpaste => read_pngpaste(),
            PasteRoute::MacOsascript => read_macos_osascript(),
            PasteRoute::Wayland => read_wayland(),
            PasteRoute::X11 => read_x11(),
        }
    }

    fn label(self) -> &'static str {
        match self {
            PasteRoute::Pngpaste => "pngpaste",
            PasteRoute::MacOsascript => "osascript",
            PasteRoute::Wayland => "wl-paste",
            PasteRoute::X11 => "xclip",
        }
    }
}

/// 按平台挑选候选读取路径（纯函数，便于在任意平台上测试顺序）。
///
/// 平台优先：macOS 上即使装了 X11 工具也先走系统路径；反之亦然。
fn paste_routes(
    os: &str,
    has_pngpaste: bool,
    has_osascript: bool,
    has_wl_paste: bool,
    has_xclip: bool,
) -> Vec<PasteRoute> {
    let mut routes = Vec::new();
    if os == "macos" {
        if has_pngpaste {
            routes.push(PasteRoute::Pngpaste);
        }
        if has_osascript {
            routes.push(PasteRoute::MacOsascript);
        }
    } else {
        if has_wl_paste {
            routes.push(PasteRoute::Wayland);
        }
        if has_xclip {
            routes.push(PasteRoute::X11);
        }
    }
    routes
}

/// 没有任何可用工具时的可操作提示。
fn no_tool_message(os: &str) -> String {
    if os == "macos" {
        "未找到剪贴板工具：请安装 pngpaste（brew install pngpaste），并确认系统自带 /usr/bin/osascript 可用；也可用 /image <路径> 直接附加图片。"
            .to_string()
    } else {
        "未找到剪贴板工具：请安装 wl-paste（Wayland）或 xclip（X11）；也可用 /image <路径> 直接附加图片。"
            .to_string()
    }
}

/// macOS：`pngpaste <file>` 一步把剪贴板 PNG 写成文件。
fn read_pngpaste() -> Result<ClipboardImage, String> {
    let dir = temp_clipboard_dir()?;
    let path = dir.path().join("clipboard.png");
    let path_str = path.to_string_lossy().to_string();
    let output = run_bounded(
        "pngpaste",
        &[path_str.as_str()],
        MAX_METADATA_BYTES,
        COMMAND_TIMEOUT,
    )?;
    if !output.status.success() {
        return Err(failure_message("pngpaste", &output.stderr));
    }
    read_temp_image(&path, "image/png")
}

/// macOS：用系统自带 `osascript` 取剪贴板位图。
///
/// 依次尝试 PNG → JPEG → TIFF（macOS 剪贴板最常见的三种位图类型）；
/// TIFF 交给系统自带 `sips` 转成 PNG，因为附件管线只接受
/// PNG/JPEG/GIF/WebP。单步失败只记录错误并继续尝试下一个类型，与 Linux
/// 路线「某条工具失败仍继续」的语义一致；全部失败时聚合错误返回。
fn read_macos_osascript() -> Result<ClipboardImage, String> {
    let dir = temp_clipboard_dir()?;
    let mut errors: Vec<String> = Vec::new();

    for (class, file, mime) in [
        ("PNGf", "clipboard.png", "image/png"),
        ("JPEG", "clipboard.jpg", "image/jpeg"),
    ] {
        let path = dir.path().join(file);
        match copy_clipboard_class_to_file(class, &path) {
            Ok(true) => return read_temp_image(&path, mime),
            Ok(false) => {}
            Err(error) => errors.push(error),
        }
    }

    let tiff_path = dir.path().join("clipboard.tiff");
    match copy_clipboard_class_to_file("TIFF", &tiff_path) {
        Ok(true) => {
            let png_path = dir.path().join("clipboard.png");
            convert_tiff_to_png(&tiff_path, &png_path)?;
            return read_temp_image(&png_path, "image/png");
        }
        Ok(false) => {}
        Err(error) => errors.push(error),
    }

    Err(join_or_no_image(errors))
}

/// 用系统自带 `sips` 把 TIFF 转成 PNG（附件管线不接受 TIFF）。
fn convert_tiff_to_png(tiff: &Path, png: &Path) -> Result<(), String> {
    let tiff = tiff.to_string_lossy().to_string();
    let png = png.to_string_lossy().to_string();
    let output = run_bounded(
        "sips",
        &["-s", "format", "png", tiff.as_str(), "--out", png.as_str()],
        MAX_METADATA_BYTES,
        COMMAND_TIMEOUT,
    )?;
    if !output.status.success() {
        return Err(failure_message("sips", &output.stderr));
    }
    Ok(())
}

/// 把各条路由的错误合成一条中文错误；没有任何错误时说明“剪贴板里没图”。
fn join_or_no_image(errors: Vec<String>) -> String {
    if errors.is_empty() {
        no_image_message(std::env::consts::OS)
    } else {
        errors.join("；")
    }
}

/// 「剪贴板里没有图片」的提示，按平台列出实际支持的格式。
fn no_image_message(os: &str) -> String {
    if os == "macos" {
        "剪贴板中没有可用的图片（macOS 剪贴板支持 PNG/JPEG，TIFF 会自动转成 PNG）。".to_string()
    } else {
        "剪贴板中没有可用的图片（支持 PNG/JPEG/GIF/WebP）。".to_string()
    }
}

/// 脚本回报「剪贴板里没有该类型」的标记；与真正的失败区分开。
const APPLESCRIPT_NO_IMAGE: &str = "rab-clipboard-no-image";
/// 脚本回报「已写出文件」的标记。
const APPLESCRIPT_OK: &str = "rab-clipboard-ok";

/// 用 osascript 把剪贴板里指定类型的原始字节写成文件。
///
/// 返回 `Ok(true)` 表示写成功，`Ok(false)` 表示剪贴板里没有该类型；
/// osascript 缺失或脚本报错返回 `Err`。
fn copy_clipboard_class_to_file(class: &str, path: &Path) -> Result<bool, String> {
    let script = applescript_args(class, path);
    let args: Vec<&str> = script.iter().map(String::as_str).collect();
    let output = run_bounded("osascript", &args, MAX_METADATA_BYTES, COMMAND_TIMEOUT)?;
    if !output.status.success() {
        return Err(failure_message("osascript", &output.stderr));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    match stdout.trim() {
        APPLESCRIPT_OK => Ok(true),
        APPLESCRIPT_NO_IMAGE => Ok(false),
        other => Err(format!("osascript 返回了未预期的结果：{other}")),
    }
}

/// 生成 `osascript` 参数：每行脚本一个 `-e`，避免多行字符串在参数里被误解。
///
/// 脚本主体保持 ASCII（四字符类名 `«class PNGf»` 除外，AppleScript 无 ASCII 写法），
/// 用户可见的中文错误由 Rust 侧拼装，避免编码差异。
fn applescript_args(class: &str, path: &Path) -> Vec<String> {
    let path = applescript_escape(&path.to_string_lossy());
    let lines = [
        "try".to_string(),
        format!("    set theData to (the clipboard as «class {class}»)"),
        "on error".to_string(),
        format!("    return \"{APPLESCRIPT_NO_IMAGE}\""),
        "end try".to_string(),
        "try".to_string(),
        format!("    set outFile to open for access (POSIX file \"{path}\") with write permission"),
        "    set eof outFile to 0".to_string(),
        "    write theData to outFile".to_string(),
        "    close access outFile".to_string(),
        "on error errMsg number errNum".to_string(),
        "    try".to_string(),
        "        close access outFile".to_string(),
        "    end try".to_string(),
        "    error \"rab could not write clipboard temp file: \" & errMsg number errNum"
            .to_string(),
        "end try".to_string(),
        format!("return \"{APPLESCRIPT_OK}\""),
    ];
    let mut args = Vec::with_capacity(lines.len() * 2);
    for line in lines {
        args.push("-e".to_string());
        args.push(line);
    }
    args
}

/// AppleScript 字符串字面量转义（临时路径里可能出现引号或反斜杠）。
fn applescript_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            other => out.push(other),
        }
    }
    out
}

/// 剪贴板中转用的临时目录（随机名、0700，随 `TempDir` drop 删除）。
fn temp_clipboard_dir() -> Result<tempfile::TempDir, String> {
    tempfile::Builder::new()
        .prefix("rab-clipboard-")
        .tempdir()
        .map_err(|err| format!("创建剪贴板临时目录失败：{err}"))
}

/// 读回工具写出的图片文件，套用与其它路径相同的字节上限。
fn read_temp_image(path: &Path, mime: &'static str) -> Result<ClipboardImage, String> {
    let bytes = std::fs::read(path).map_err(|err| format!("读取剪贴板临时文件失败：{err}"))?;
    if bytes.is_empty() {
        return Err("剪贴板图片为空。".to_string());
    }
    if bytes.len() > MAX_RAW_BYTES {
        return Err("剪贴板图片过大（上限 32 MB）。".to_string());
    }
    Ok(ClipboardImage { bytes, mime })
}

fn read_wayland() -> Result<ClipboardImage, String> {
    let types = run_text("wl-paste", &["--list-types"])?;
    let mime = pick_image_mime(&types).ok_or_else(|| no_image_message(std::env::consts::OS))?;
    let bytes = run_bytes("wl-paste", &["--no-newline", "--type", mime])?;
    Ok(ClipboardImage { bytes, mime })
}

fn read_x11() -> Result<ClipboardImage, String> {
    let targets = run_text("xclip", &["-selection", "clipboard", "-t", "TARGETS", "-o"])?;
    let mime = pick_image_mime(&targets).ok_or_else(|| no_image_message(std::env::consts::OS))?;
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
/// 使用 `tempfile`（随机名、`O_EXCL`、0600），避免共享 /tmp 下的符号链接
/// 或可预测路径被其它本地用户利用。文件由 `cleanup_temp_images` 在发送/
/// 清空后删除，进程异常退出时留在系统临时目录。
pub fn write_temp_image(bytes: &[u8], mime: &str) -> Result<PathBuf, String> {
    let ext = mime_extension(mime).ok_or_else(|| format!("不支持的剪贴板图片格式：{mime}"))?;
    let mut file = tempfile::Builder::new()
        .prefix("rab-clipboard-")
        .suffix(&format!(".{ext}"))
        .tempfile()
        .map_err(|err| format!("创建临时图片失败：{err}"))?;
    file.write_all(bytes)
        .map_err(|err| format!("写入临时图片失败：{err}"))?;
    file.flush()
        .map_err(|err| format!("写入临时图片失败：{err}"))?;
    let (_file, path) = file
        .keep()
        .map_err(|err| format!("保留临时图片失败：{}", err.error))?;
    created_temp_images()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(path.clone());
    Ok(path)
}

/// 本模块实际创建过的临时文件；清理时只删除集合内的路径，避免误删
/// 用户自己放进 /tmp 的同前缀文件。
fn created_temp_images() -> &'static Mutex<HashSet<PathBuf>> {
    static CREATED: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    CREATED.get_or_init(|| Mutex::new(HashSet::new()))
}

/// 删除本模块创建的剪贴板临时文件；其它路径原样保留。
pub fn cleanup_temp_images(paths: &[PathBuf]) {
    let mut created = created_temp_images()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    for path in paths {
        if created.remove(path) {
            let _ = std::fs::remove_file(path);
        }
    }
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
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

#[derive(Debug)]
struct CommandOutput {
    status: std::process::ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

fn run_text(program: &str, args: &[&str]) -> Result<String, String> {
    let output = run_bounded(program, args, MAX_METADATA_BYTES, COMMAND_TIMEOUT)?;
    // 先判超限：读取端在 limit+1 处关闭管道，子进程可能因此得到 EPIPE
    // 而非零退出；若先判退出码，用户会看到误导性的读取失败。
    if output.stdout.len() > MAX_METADATA_BYTES {
        return Err(format!("{program} 输出过大。"));
    }
    if !output.status.success() {
        return Err(failure_message(program, &output.stderr));
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

fn run_bytes(program: &str, args: &[&str]) -> Result<Vec<u8>, String> {
    let output = run_bounded(program, args, MAX_RAW_BYTES, COMMAND_TIMEOUT)?;
    // 同 run_text：超限导致的 EPIPE 可能让退出码非零，必须先报告真正原因。
    if output.stdout.len() > MAX_RAW_BYTES {
        return Err("剪贴板图片过大（上限 32 MB）。".to_string());
    }
    if !output.status.success() {
        return Err(failure_message(program, &output.stderr));
    }
    if output.stdout.is_empty() {
        return Err("剪贴板图片为空。".to_string());
    }
    Ok(output.stdout)
}

fn failure_message(program: &str, stderr: &[u8]) -> String {
    let stderr = String::from_utf8_lossy(stderr);
    let detail = stderr.trim();
    if detail.is_empty() {
        format!("{program} 读取剪贴板失败。")
    } else {
        let (mut detail, truncated) =
            crate::util::truncate::truncate_chars(detail, MAX_ERROR_DETAIL_CHARS);
        if truncated {
            detail.pop();
            detail.push('…');
        }
        format!("{program} 读取剪贴板失败：{detail}")
    }
}

/// 有界执行外部命令：并发读取 stdout/stderr，超时/读取卡住时杀进程组，
/// 读取量受限，读取 I/O 错误会向上传播而不是当作截断。
fn run_bounded(
    program: &str,
    args: &[&str],
    stdout_limit: usize,
    timeout: Duration,
) -> Result<CommandOutput, String> {
    let mut child = spawn_command(program, args)?;
    let pid = Some(child.id());
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| format!("无法读取 {program} 的 stdout"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| format!("无法读取 {program} 的 stderr"))?;
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        if let Err(err) = set_nonblocking(stdout.as_raw_fd()) {
            kill_process_group(pid);
            let _ = child.wait();
            return Err(format!("设置 {program} stdout 非阻塞失败：{err}"));
        }
        if let Err(err) = set_nonblocking(stderr.as_raw_fd()) {
            kill_process_group(pid);
            let _ = child.wait();
            return Err(format!("设置 {program} stderr 非阻塞失败：{err}"));
        }
    }
    #[cfg(unix)]
    let stdout_fd = {
        use std::os::unix::io::AsRawFd;
        Some(stdout.as_raw_fd())
    };
    #[cfg(unix)]
    let stderr_fd = {
        use std::os::unix::io::AsRawFd;
        Some(stderr.as_raw_fd())
    };
    #[cfg(not(unix))]
    let stdout_fd: Option<i32> = None;
    #[cfg(not(unix))]
    let stderr_fd: Option<i32> = None;
    let (stdout_tx, stdout_rx) = mpsc::channel();
    let (stderr_tx, stderr_rx) = mpsc::channel();
    // 子进程退出后置位：读取线程用非阻塞 read 轮询，不再阻塞在不属于
    // 本进程的后代所持有的管道上（也避免对已回收 pid 再做 killpg）。
    let stop = Arc::new(AtomicBool::new(false));
    let stdout_stop = Arc::clone(&stop);
    std::thread::spawn(move || {
        let _ = stdout_tx.send(read_bounded(stdout, stdout_limit, &stdout_stop, stdout_fd));
    });
    let stderr_stop = Arc::clone(&stop);
    std::thread::spawn(move || {
        let _ = stderr_tx.send(read_bounded(
            stderr,
            MAX_METADATA_BYTES,
            &stderr_stop,
            stderr_fd,
        ));
    });

    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if started.elapsed() >= timeout {
                    stop.store(true, Ordering::Relaxed);
                    kill_process_group(pid);
                    let _ = child.wait();
                    return Err(format!(
                        "{program} 读取剪贴板超时（{} 秒）。",
                        timeout.as_secs()
                    ));
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(err) => {
                stop.store(true, Ordering::Relaxed);
                kill_process_group(pid);
                let _ = child.wait();
                return Err(format!("等待 {program} 失败：{err}"));
            }
        }
    };

    stop.store(true, Ordering::Relaxed);
    let stdout = wait_reader(stdout_rx, program)?;
    let stderr = wait_reader(stderr_rx, program)?;
    Ok(CommandOutput {
        status,
        stdout,
        stderr,
    })
}

fn spawn_command(program: &str, args: &[&str]) -> Result<std::process::Child, String> {
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        unsafe {
            // SAFETY: pre_exec 只调用 async-signal-safe 的 setpgid；失败时让
            // spawn 返回错误，后续才能安全 killpg。
            command.pre_exec(|| {
                if libc::setpgid(0, 0) == 0 {
                    Ok(())
                } else {
                    Err(std::io::Error::last_os_error())
                }
            });
        }
    }
    command
        .spawn()
        .map_err(|err| format!("无法执行 {program}：{err}"))
}

fn wait_reader(
    rx: mpsc::Receiver<std::io::Result<Vec<u8>>>,
    program: &str,
) -> Result<Vec<u8>, String> {
    match rx.recv_timeout(READER_GRACE) {
        Ok(result) => result.map_err(|err| format!("读取 {program} 输出失败：{err}")),
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            Err(format!("{program} 输出读取线程异常退出。"))
        }
        Err(mpsc::RecvTimeoutError::Timeout) => Err(format!("{program} 输出读取超时。")),
    }
}

fn kill_process_group(pid: Option<u32>) {
    #[cfg(unix)]
    if let Some(pid) = pid {
        unsafe {
            // SAFETY: killpg 只发送信号，不涉及内存安全。pid 来自本模块
            // spawn 的子进程，且 pre_exec 已 setpgid(0,0) 建立独立进程组；
            // 这里只在子进程尚未回收（超时/try_wait 错误）时调用，组要么
            // 仍属于该子进程，要么已消失（ESRCH），不会针对已回收的裸 pid。
            libc::killpg(pid as libc::pid_t, libc::SIGKILL);
        }
    }
    #[cfg(not(unix))]
    let _ = pid;
}

fn read_bounded(
    mut reader: impl Read,
    limit: usize,
    stop: &AtomicBool,
    fd: Option<i32>,
) -> std::io::Result<Vec<u8>> {
    let target = limit.saturating_add(1);
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 8192];
    while bytes.len() < target {
        let want = (target - bytes.len()).min(chunk.len());
        match reader.read(&mut chunk[..want]) {
            Ok(0) => break,
            Ok(n) => bytes.extend_from_slice(&chunk[..n]),
            // 信号（如 SIGCHLD）会打断 read；输出本身仍然有效。
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                wait_readable(fd, Duration::from_millis(50));
            }
            Err(err) => return Err(err),
        }
    }
    Ok(bytes)
}

#[cfg(unix)]
fn wait_readable(fd: Option<i32>, timeout: Duration) {
    if let Some(fd) = fd {
        let mut pollfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        unsafe {
            // SAFETY: pollfd 指向本栈上的单个有效结构，poll 只读写该结构；
            // 超时保证调用有界返回，EINTR 时直接进入下一轮 read 重试。
            libc::poll(&mut pollfd, 1, timeout.as_millis() as i32);
        }
    } else {
        std::thread::sleep(timeout);
    }
}

#[cfg(not(unix))]
fn wait_readable(_fd: Option<i32>, timeout: Duration) {
    std::thread::sleep(timeout);
}

#[cfg(unix)]
fn set_nonblocking(fd: std::os::unix::io::RawFd) -> std::io::Result<()> {
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags < 0 {
            return Err(std::io::Error::last_os_error());
        }
        if libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paste_routes_prefers_macos_tools_on_macos() {
        assert_eq!(
            paste_routes("macos", true, true, true, true),
            vec![PasteRoute::Pngpaste, PasteRoute::MacOsascript]
        );
        assert_eq!(
            paste_routes("macos", false, true, false, false),
            vec![PasteRoute::MacOsascript]
        );
    }

    #[test]
    fn paste_routes_uses_linux_tools_elsewhere() {
        assert_eq!(
            paste_routes("linux", true, true, true, true),
            vec![PasteRoute::Wayland, PasteRoute::X11]
        );
        assert_eq!(
            paste_routes("linux", false, false, false, false),
            Vec::new()
        );
    }

    #[test]
    fn no_tool_message_points_at_platform_tools() {
        assert!(no_tool_message("macos").contains("pngpaste"));
        assert!(no_tool_message("linux").contains("wl-paste"));
        assert!(no_tool_message("linux").contains("/image <路径>"));
    }

    #[test]
    fn no_image_message_names_platform_formats() {
        assert!(no_image_message("macos").contains("TIFF"));
        assert!(!no_image_message("macos").contains("WebP"));
        assert!(no_image_message("linux").contains("WebP"));
        assert!(!no_image_message("linux").contains("TIFF"));
    }

    #[test]
    fn join_or_no_image_reports_aggregated_errors_first() {
        assert!(join_or_no_image(Vec::new()).contains("没有可用的图片"));
        assert_eq!(
            join_or_no_image(vec!["a 失败".to_string(), "b 失败".to_string()]),
            "a 失败；b 失败"
        );
    }

    #[test]
    fn applescript_args_write_requested_class_to_escaped_path() {
        let args = applescript_args("PNGf", Path::new("/tmp/ra\"b\\c.png"));
        assert!(args.chunks(2).all(|pair| pair[0] == "-e"), "{args:?}");
        let script = args
            .chunks(2)
            .map(|pair| pair[1].as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(script.contains("«class PNGf»"), "{script}");
        assert!(
            script.contains(r#"POSIX file "/tmp/ra\"b\\c.png""#),
            "路径必须按 AppleScript 字符串字面量转义：{script}"
        );
        assert!(script.contains(APPLESCRIPT_OK), "{script}");
        assert!(script.contains(APPLESCRIPT_NO_IMAGE), "{script}");
    }

    #[test]
    fn read_temp_image_rejects_empty_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("empty.png");
        std::fs::write(&path, b"").unwrap();
        let error = match read_temp_image(&path, "image/png") {
            Ok(_) => panic!("空图片必须报错"),
            Err(error) => error,
        };
        assert!(error.contains("为空"), "{error}");
    }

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
        assert!(
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("rab-clipboard-")),
            "临时文件名应带前缀：{}",
            path.display()
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"not-a-real-image");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "剪贴板临时文件必须是 0600");
        }
        cleanup_temp_images(std::slice::from_ref(&path));
        assert!(!path.exists());
    }

    #[test]
    fn temp_image_guard_cleans_when_dropped() {
        let path = write_temp_image(b"x", "image/png").unwrap();
        let file = TempImageFile::new(path.clone());
        drop(file);
        assert!(!path.exists(), "Drop guard 应清理临时图片");
    }

    #[test]
    fn temp_image_guard_disarms_on_into_path() {
        let path = write_temp_image(b"x", "image/png").unwrap();
        let file = TempImageFile::new(path.clone());
        let handed_off = file.into_path();
        assert_eq!(handed_off, path);
        assert!(path.exists(), "转交所有权后 guard 不应删除文件");
        cleanup_temp_images(std::slice::from_ref(&path));
    }

    #[test]
    fn cleanup_ignores_non_clipboard_paths() {
        let dir = tempfile::tempdir().unwrap();
        let normal = dir.path().join("keep-me.png");
        std::fs::write(&normal, b"x").unwrap();
        cleanup_temp_images(std::slice::from_ref(&normal));
        assert!(normal.exists(), "非剪贴板临时文件不能被删除");
    }

    #[test]
    fn cleanup_ignores_user_file_with_clipboard_prefix() {
        // 模拟用户通过 /image 添加的同前缀文件；没有经过 write_temp_image，
        // 不应被清理逻辑误删。
        let file = tempfile::Builder::new()
            .prefix("rab-clipboard-")
            .suffix(".png")
            .tempfile()
            .unwrap();
        let (_file, path) = file.keep().unwrap();
        cleanup_temp_images(std::slice::from_ref(&path));
        assert!(path.exists(), "用户文件不能被同前缀清理误删");
        let _ = std::fs::remove_file(path);
    }

    #[cfg(unix)]
    #[test]
    fn bounded_runner_reads_and_limits_output() {
        let output = run_bounded(
            "sh",
            &["-c", "printf abcdefghij"],
            4,
            Duration::from_secs(2),
        )
        .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"abcde", "读取上限 +1 用于判断是否超限");
    }

    #[cfg(unix)]
    #[test]
    fn bounded_runner_times_out() {
        let error =
            run_bounded("sh", &["-c", "sleep 5"], 64, Duration::from_millis(100)).unwrap_err();
        assert!(error.contains("超时"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn bounded_runner_captures_stderr_on_failure() {
        let output = run_bounded(
            "sh",
            &["-c", "printf 'boom' >&2; exit 1"],
            64,
            Duration::from_secs(2),
        )
        .unwrap();
        assert!(!output.status.success());
        assert_eq!(output.stderr, b"boom");
    }

    #[cfg(unix)]
    #[test]
    fn bounded_runner_does_not_wait_for_orphaned_descendants() {
        let started = Instant::now();
        let output = run_bounded(
            "sh",
            &["-c", "sleep 5 & printf x"],
            64,
            Duration::from_secs(2),
        )
        .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"x");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "不能等待继承了管道的后台子进程"
        );
    }
}
