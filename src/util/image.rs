//! 图片预处理：缩放到内联限制内并重新编码。
//!
//! 对齐 pi 的默认值：最长边 2000px、base64 载荷不超过 4.5MB。
//! 输入格式仅接受 PNG / JPEG / GIF / WebP；其他格式不猜测转换。

use std::io::Cursor;
use std::path::{Path, PathBuf};

use anyhow::Context;
use base64::Engine as _;
use yoagent::types::Content;

/// 最长边上限（像素）。
pub const DEFAULT_MAX_DIMENSION: u32 = 2000;
/// base64 载荷上限（字节），略低于常见供应商的 5MB 限制。
pub const DEFAULT_MAX_BASE64_BYTES: usize = 4_718_592; // 4.5 * 1024 * 1024
/// 读取前的原始文件上限：超过后直接报错，避免无谓的内存峰值。
pub const DEFAULT_MAX_INPUT_BYTES: u64 = 64 * 1024 * 1024;
/// 单条消息最多携带的图片数。
pub const DEFAULT_MAX_IMAGES_PER_MESSAGE: usize = 8;
/// 单次上下文保留的图片总数上限；压缩旧消息会释放额度。
pub const DEFAULT_MAX_IMAGES_PER_SESSION: usize = 16;

/// 已处理、可直接放入用户消息的图片附件。
#[derive(Debug, Clone)]
pub struct ImageAttachment {
    pub path: PathBuf,
    pub data_base64: String,
    pub mime_type: String,
    /// 缩放/转码提示，由调用方展示给用户（不进入模型消息）。
    pub hints: Vec<String>,
}

impl ImageAttachment {
    /// 构造用户消息中的图片内容块。
    pub fn content(&self) -> Content {
        Content::Image {
            data: self.data_base64.clone(),
            mime_type: self.mime_type.clone(),
        }
    }
}

/// 按扩展名推断 MIME；不支持的类型返回 None（不做内容猜测）。
pub fn infer_mime_type(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        _ => None,
    }
}

/// 读取并处理一张图片：校验扩展名、大小，再缩放/重编码到内联限制内。
pub fn load_image_attachment(path: &Path) -> anyhow::Result<ImageAttachment> {
    let mime_type = infer_mime_type(path).with_context(|| {
        format!(
            "不支持的图片格式：{}（仅支持 PNG/JPEG/GIF/WebP）",
            path.display()
        )
    })?;

    let metadata =
        std::fs::metadata(path).with_context(|| format!("无法读取图片：{}", path.display()))?;
    if metadata.len() > DEFAULT_MAX_INPUT_BYTES {
        anyhow::bail!(
            "图片过大：{}（{} MB，上限 {} MB）",
            path.display(),
            metadata.len() / (1024 * 1024),
            DEFAULT_MAX_INPUT_BYTES / (1024 * 1024)
        );
    }

    let bytes = std::fs::read(path).with_context(|| format!("无法读取图片：{}", path.display()))?;
    let processed = process_image(&bytes, mime_type)
        .with_context(|| format!("处理图片失败：{}", path.display()))?;

    Ok(ImageAttachment {
        path: path.to_path_buf(),
        data_base64: processed.data_base64,
        mime_type: processed.mime_type,
        hints: processed.hints,
    })
}

/// 按参数顺序加载全部图片；任一失败即整体失败（fail fast）。
pub fn load_image_attachments(paths: &[String]) -> anyhow::Result<Vec<ImageAttachment>> {
    if paths.len() > DEFAULT_MAX_IMAGES_PER_MESSAGE {
        anyhow::bail!(
            "单条消息最多附加 {} 张图片（当前 {} 张）",
            DEFAULT_MAX_IMAGES_PER_MESSAGE,
            paths.len()
        );
    }
    paths
        .iter()
        .map(|p| load_image_attachment(Path::new(p)))
        .collect()
}

/// 统计一组内容块中的图片数量。
pub fn count_images(content: &[Content]) -> usize {
    content
        .iter()
        .filter(|c| matches!(c, Content::Image { .. }))
        .count()
}

/// 校验本轮图片是否超出保留策略；返回可直接展示的中文错误。
pub fn check_image_budget(existing_in_context: usize, pending: usize) -> Result<(), String> {
    if pending > DEFAULT_MAX_IMAGES_PER_MESSAGE {
        return Err(format!(
            "单条消息最多附加 {} 张图片（当前 {} 张）",
            DEFAULT_MAX_IMAGES_PER_MESSAGE, pending
        ));
    }
    if existing_in_context + pending > DEFAULT_MAX_IMAGES_PER_SESSION {
        return Err(format!(
            "上下文已有 {existing_in_context} 张图片，再附加 {pending} 张会超过上限 {}；\
             请先用 /compact 压缩会话或新开会话",
            DEFAULT_MAX_IMAGES_PER_SESSION
        ));
    }
    Ok(())
}

/// 发送前守卫：工具结果（read / MCP）追加的图片同样计入上下文上限。
pub fn check_context_image_budget(count: usize) -> Result<(), String> {
    if count <= DEFAULT_MAX_IMAGES_PER_SESSION {
        return Ok(());
    }
    Err(format!(
        "上下文已有 {count} 张图片，超过上限 {}；请先 /compact 压缩会话或新开会话后再继续",
        DEFAULT_MAX_IMAGES_PER_SESSION
    ))
}

#[derive(Debug, Clone, Copy)]
pub struct ImageLimits {
    pub max_dimension: u32,
    pub max_base64_bytes: usize,
    pub jpeg_quality: u8,
}

impl Default for ImageLimits {
    fn default() -> Self {
        Self {
            max_dimension: DEFAULT_MAX_DIMENSION,
            max_base64_bytes: DEFAULT_MAX_BASE64_BYTES,
            jpeg_quality: 80,
        }
    }
}

/// 处理结果：base64 数据、最终 MIME 与给用户/模型的提示。
#[derive(Debug)]
pub struct ProcessedImage {
    pub data_base64: String,
    pub mime_type: String,
    pub hints: Vec<String>,
}

/// 把图片处理到内联限制内；格式不受支持时返回错误（调用方转成说明文字）。
pub fn process_image(bytes: &[u8], mime_type: &str) -> anyhow::Result<ProcessedImage> {
    process_image_with_limits(bytes, mime_type, ImageLimits::default())
}

pub fn process_image_with_limits(
    bytes: &[u8],
    mime_type: &str,
    limits: ImageLimits,
) -> anyhow::Result<ProcessedImage> {
    let format =
        supported_format(mime_type).with_context(|| format!("不支持的图片格式：{mime_type}"))?;

    let initial_base64_len = base64_len(bytes.len());
    let image =
        image::load_from_memory_with_format(bytes, format).with_context(|| "无法解码图片")?;

    let width = image.width();
    let height = image.height();
    let within_dimensions = width <= limits.max_dimension && height <= limits.max_dimension;
    if within_dimensions && initial_base64_len <= limits.max_base64_bytes {
        return Ok(ProcessedImage {
            data_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
            mime_type: mime_type.to_string(),
            hints: Vec::new(),
        });
    }

    let mut scale = if within_dimensions {
        1.0
    } else {
        let max_side = width.max(height) as f64;
        limits.max_dimension as f64 / max_side
    };

    loop {
        let target_w = ((width as f64 * scale).round() as u32).max(1);
        let target_h = ((height as f64 * scale).round() as u32).max(1);
        let resized = if target_w == width && target_h == height {
            image.clone()
        } else {
            image.thumbnail(target_w, target_h)
        };

        if let Some(encoded) = encode_candidates(&resized, limits.jpeg_quality)
            && base64_len(encoded.1.len()) <= limits.max_base64_bytes
        {
            let (mime, data) = encoded;
            let mut hints = Vec::new();
            if resized.width() != width || resized.height() != height {
                hints.push(format!(
                    "[图片已缩放：{width}x{height} → {}x{}]",
                    resized.width(),
                    resized.height()
                ));
            }
            if mime != mime_type {
                hints.push(format!("[图片已转为 {mime}]"));
            }
            return Ok(ProcessedImage {
                data_base64: base64::engine::general_purpose::STANDARD.encode(&data),
                mime_type: mime.to_string(),
                hints,
            });
        }

        // 逐步缩小，直到 1x1 仍放不下则失败。
        if target_w <= 1 && target_h <= 1 {
            anyhow::bail!("图片无法压缩到内联大小限制内");
        }
        scale *= 0.8;
    }
}

fn supported_format(mime_type: &str) -> Option<image::ImageFormat> {
    let base = mime_type
        .split(';')
        .next()
        .unwrap_or(mime_type)
        .trim()
        .to_ascii_lowercase();
    match base.as_str() {
        "image/png" => Some(image::ImageFormat::Png),
        "image/jpeg" | "image/jpg" => Some(image::ImageFormat::Jpeg),
        "image/gif" => Some(image::ImageFormat::Gif),
        "image/webp" => Some(image::ImageFormat::WebP),
        _ => None,
    }
}

/// 同时编码 PNG 与 JPEG，返回更小的一个。
fn encode_candidates(
    image: &image::DynamicImage,
    jpeg_quality: u8,
) -> Option<(&'static str, Vec<u8>)> {
    let mut png = Vec::new();
    let png_ok = image
        .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
        .is_ok();
    let mut jpeg = Vec::new();
    let jpeg_ok = image
        .write_to(&mut Cursor::new(&mut jpeg), image::ImageFormat::Jpeg)
        .is_ok();
    // image crate 的 JPEG 编码器不直接暴露 quality；这里仍以体积较小者为准。
    let _ = jpeg_quality;

    match (png_ok, jpeg_ok) {
        (true, true) => {
            if jpeg.len() < png.len() {
                Some(("image/jpeg", jpeg))
            } else {
                Some(("image/png", png))
            }
        }
        (true, false) => Some(("image/png", png)),
        (false, true) => Some(("image/jpeg", jpeg)),
        (false, false) => None,
    }
}

fn base64_len(raw_len: usize) -> usize {
    raw_len.div_ceil(3) * 4
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgba, RgbaImage};
    use std::io::Cursor;

    fn png_bytes(width: u32, height: u32) -> Vec<u8> {
        let mut img = RgbaImage::new(width, height);
        for y in 0..height {
            for x in 0..width {
                img.put_pixel(x, y, Rgba([(x % 256) as u8, (y % 256) as u8, 128, 255]));
            }
        }
        let mut out = Vec::new();
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    #[test]
    fn small_image_is_returned_untouched() {
        let bytes = png_bytes(16, 16);
        let processed = process_image(&bytes, "image/png").unwrap();
        assert_eq!(processed.mime_type, "image/png");
        assert!(processed.hints.is_empty());
        assert_eq!(
            processed.data_base64,
            base64::engine::general_purpose::STANDARD.encode(&bytes)
        );
    }

    #[test]
    fn large_image_is_scaled_within_dimension_limit() {
        let bytes = png_bytes(3000, 1000);
        let processed = process_image(&bytes, "image/png").unwrap();
        assert!(!processed.hints.is_empty());
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(&processed.data_base64)
            .unwrap();
        let img = image::load_from_memory(&decoded).unwrap();
        assert!(img.width() <= DEFAULT_MAX_DIMENSION);
        assert!(img.height() <= DEFAULT_MAX_DIMENSION);
        assert!(base64_len(decoded.len()) <= DEFAULT_MAX_BASE64_BYTES);
    }

    #[test]
    fn unsupported_format_is_rejected() {
        let err = process_image(b"not an image", "image/bmp").unwrap_err();
        assert!(err.to_string().contains("不支持的图片格式"));
    }

    #[test]
    fn base64_size_budget_is_enforced() {
        let bytes = png_bytes(600, 600);
        let limits = ImageLimits {
            max_base64_bytes: 4096,
            ..ImageLimits::default()
        };
        let processed = process_image_with_limits(&bytes, "image/png", limits).unwrap();
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(&processed.data_base64)
            .unwrap();
        assert!(base64_len(decoded.len()) <= 4096);
    }

    #[test]
    fn jpeg_input_stays_supported() {
        let mut jpeg = Vec::new();
        image::DynamicImage::ImageRgba8(RgbaImage::new(8, 8))
            .write_to(&mut Cursor::new(&mut jpeg), image::ImageFormat::Jpeg)
            .unwrap();
        let processed = process_image(&jpeg, "image/jpeg").unwrap();
        assert_eq!(processed.mime_type, "image/jpeg");
    }

    #[test]
    fn infer_mime_type_from_extension() {
        assert_eq!(infer_mime_type(Path::new("shot.PNG")), Some("image/png"));
        assert_eq!(infer_mime_type(Path::new("shot.jpeg")), Some("image/jpeg"));
        assert_eq!(infer_mime_type(Path::new("shot.bmp")), None);
        assert_eq!(infer_mime_type(Path::new("noext")), None);
    }

    #[test]
    fn load_image_attachment_processes_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shot.png");
        std::fs::write(&path, png_bytes(32, 32)).unwrap();

        let image = load_image_attachment(&path).unwrap();
        assert_eq!(image.mime_type, "image/png");
        assert!(image.hints.is_empty());
        assert_eq!(
            image.data_base64,
            base64::engine::general_purpose::STANDARD.encode(png_bytes(32, 32))
        );
        assert!(matches!(image.content(), Content::Image { .. }));
    }

    #[test]
    fn load_image_attachment_rejects_unsupported_extension() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("note.txt");
        std::fs::write(&path, b"hello").unwrap();
        let err = load_image_attachment(&path).unwrap_err();
        assert!(err.to_string().contains("不支持的图片格式"));
    }

    #[test]
    fn load_image_attachment_reports_missing_file() {
        let err = load_image_attachment(Path::new("/nonexistent/shot.png")).unwrap_err();
        assert!(err.to_string().contains("无法读取图片"));
    }

    #[test]
    fn count_images_only_counts_image_blocks() {
        let content = vec![
            Content::Text {
                text: "看图".into(),
            },
            Content::Image {
                data: "QQ==".into(),
                mime_type: "image/png".into(),
            },
            Content::Image {
                data: "Qg==".into(),
                mime_type: "image/jpeg".into(),
            },
        ];
        assert_eq!(count_images(&content), 2);
        assert_eq!(count_images(&[]), 0);
    }

    #[test]
    fn image_budget_enforces_message_and_session_caps() {
        assert!(check_image_budget(0, DEFAULT_MAX_IMAGES_PER_MESSAGE).is_ok());
        assert!(check_image_budget(0, DEFAULT_MAX_IMAGES_PER_MESSAGE + 1).is_err());
        assert!(check_image_budget(DEFAULT_MAX_IMAGES_PER_SESSION - 1, 1).is_ok());
        let err = check_image_budget(DEFAULT_MAX_IMAGES_PER_SESSION, 1).unwrap_err();
        assert!(err.contains("超过上限"));
    }

    #[test]
    fn context_budget_rejects_only_above_session_cap() {
        assert!(check_context_image_budget(0).is_ok());
        assert!(check_context_image_budget(DEFAULT_MAX_IMAGES_PER_SESSION).is_ok());
        let err = check_context_image_budget(DEFAULT_MAX_IMAGES_PER_SESSION + 1).unwrap_err();
        assert!(err.contains("超过上限"), "{err}");
        assert!(err.contains("compact"), "{err}");
    }
}
