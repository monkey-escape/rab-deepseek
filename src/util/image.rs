//! 图片预处理：缩放到内联限制内并重新编码。
//!
//! 对齐 pi 的默认值：最长边 2000px、base64 载荷不超过 4.5MB。
//! 输入格式仅接受 PNG / JPEG / GIF / WebP；其他格式不猜测转换。

use std::io::Cursor;

use anyhow::Context;
use base64::Engine as _;

/// 最长边上限（像素）。
pub const DEFAULT_MAX_DIMENSION: u32 = 2000;
/// base64 载荷上限（字节），略低于常见供应商的 5MB 限制。
pub const DEFAULT_MAX_BASE64_BYTES: usize = 4_718_592; // 4.5 * 1024 * 1024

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
}
