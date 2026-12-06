//! 工具输出截断的共享实现（对齐 pi 的 `core/tools/truncate.ts`）。
//!
//! 两个独立上限谁先命中用谁：行数与字节数。head 保留开头（read），
//! tail 保留结尾（bash）；两者都不返回半个普通行，tail 仅在末行超限
//! 且没有其他内容时保留行尾片段。

/// 默认最大行数。
pub const DEFAULT_MAX_LINES: usize = 2000;
/// 默认最大字节数（50KB）。
pub const DEFAULT_MAX_BYTES: usize = 50 * 1024;
/// grep 单行最大字符数。
pub const GREP_MAX_LINE_LENGTH: usize = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TruncatedBy {
    Lines,
    Bytes,
}

impl TruncatedBy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Lines => "lines",
            Self::Bytes => "bytes",
        }
    }
}

#[derive(Debug, Clone)]
pub struct TruncationResult {
    pub content: String,
    pub truncated: bool,
    pub truncated_by: Option<TruncatedBy>,
    pub total_lines: usize,
    pub total_bytes: usize,
    pub output_lines: usize,
    pub output_bytes: usize,
    /// tail 截断时首行是否为行尾片段。
    pub last_line_partial: bool,
    /// head 截断时首行本身超过字节上限。
    pub first_line_exceeds_limit: bool,
    pub max_lines: usize,
    pub max_bytes: usize,
}

/// 保留开头，按行数与字节数截断；不返回半个普通行。
pub fn truncate_head(content: &str, max_lines: usize, max_bytes: usize) -> TruncationResult {
    let total_bytes = content.len();
    let lines = split_lines_for_counting(content);
    let total_lines = lines.len();

    if total_lines <= max_lines && total_bytes <= max_bytes {
        return untruncated(content, total_lines, total_bytes, max_lines, max_bytes);
    }

    if lines.first().is_some_and(|line| line.len() > max_bytes) {
        return TruncationResult {
            content: String::new(),
            truncated: true,
            truncated_by: Some(TruncatedBy::Bytes),
            total_lines,
            total_bytes,
            output_lines: 0,
            output_bytes: 0,
            last_line_partial: false,
            first_line_exceeds_limit: true,
            max_lines,
            max_bytes,
        };
    }

    let mut kept: Vec<&str> = Vec::new();
    let mut byte_count = 0usize;
    let mut truncated_by = TruncatedBy::Lines;

    for line in lines.iter().take(max_lines) {
        let line_bytes = line.len() + usize::from(!kept.is_empty());
        if byte_count + line_bytes > max_bytes {
            truncated_by = TruncatedBy::Bytes;
            break;
        }
        kept.push(line);
        byte_count += line_bytes;
    }

    if kept.len() >= max_lines && byte_count <= max_bytes {
        truncated_by = TruncatedBy::Lines;
    }

    let output = kept.join("\n");
    TruncationResult {
        output_bytes: output.len(),
        content: output,
        truncated: true,
        truncated_by: Some(truncated_by),
        total_lines,
        total_bytes,
        output_lines: kept.len(),
        last_line_partial: false,
        first_line_exceeds_limit: false,
        max_lines,
        max_bytes,
    }
}

/// 保留结尾，按行数与字节数截断；可返回末行的行尾片段。
pub fn truncate_tail(content: &str, max_lines: usize, max_bytes: usize) -> TruncationResult {
    let total_bytes = content.len();
    let lines = split_lines_for_counting(content);
    let total_lines = lines.len();

    if total_lines <= max_lines && total_bytes <= max_bytes {
        return untruncated(content, total_lines, total_bytes, max_lines, max_bytes);
    }

    let mut kept: Vec<&str> = Vec::new();
    let mut byte_count = 0usize;
    let mut truncated_by = TruncatedBy::Lines;
    let mut last_line_partial = false;

    for line in lines.iter().rev().take(max_lines) {
        let line_bytes = line.len() + usize::from(!kept.is_empty());
        if byte_count + line_bytes > max_bytes {
            truncated_by = TruncatedBy::Bytes;
            let remaining = max_bytes.saturating_sub(byte_count + usize::from(!kept.is_empty()));
            let trailing_blank = kept.iter().all(|line| line.trim().is_empty());
            if remaining > 0 && (kept.is_empty() || (!line.trim().is_empty() && trailing_blank)) {
                let partial = truncate_from_end(line, remaining);
                byte_count += partial.len() + usize::from(!kept.is_empty());
                kept.push(partial);
                last_line_partial = true;
            }
            break;
        }
        kept.push(line);
        byte_count += line_bytes;
    }

    if kept.len() >= max_lines && byte_count <= max_bytes {
        truncated_by = TruncatedBy::Lines;
    }

    kept.reverse();
    let output = kept.join("\n");
    TruncationResult {
        output_bytes: output.len(),
        content: output,
        truncated: true,
        truncated_by: Some(truncated_by),
        total_lines,
        total_bytes,
        output_lines: kept.len(),
        last_line_partial,
        first_line_exceeds_limit: false,
        max_lines,
        max_bytes,
    }
}

/// 单行截断到 `max_chars` 个字符，超限时追加提示。
pub fn truncate_line(line: &str, max_chars: usize) -> (String, bool) {
    if line.chars().count() <= max_chars {
        return (line.to_string(), false);
    }
    let prefix: String = line.chars().take(max_chars).collect();
    (format!("{prefix}...[已截断]"), true)
}

/// 按字符数截断文本，不追加提示（调用方负责说明）。
pub fn truncate_chars(text: &str, max_chars: usize) -> (String, bool) {
    if text.chars().count() <= max_chars {
        return (text.to_string(), false);
    }
    (text.chars().take(max_chars).collect(), true)
}

pub fn format_size(bytes: usize) -> String {
    if bytes < 1024 {
        format!("{bytes}B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1}KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1}MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

fn untruncated(
    content: &str,
    total_lines: usize,
    total_bytes: usize,
    max_lines: usize,
    max_bytes: usize,
) -> TruncationResult {
    TruncationResult {
        content: content.to_string(),
        truncated: false,
        truncated_by: None,
        total_lines,
        total_bytes,
        output_lines: total_lines,
        output_bytes: total_bytes,
        last_line_partial: false,
        first_line_exceeds_limit: false,
        max_lines,
        max_bytes,
    }
}

/// 与 pi 一致：按 `\n` 切分，去掉末尾换行带来的空项。
fn split_lines_for_counting(content: &str) -> Vec<&str> {
    if content.is_empty() {
        return Vec::new();
    }
    let mut lines: Vec<&str> = content.split('\n').collect();
    if content.ends_with('\n') {
        lines.pop();
    }
    lines
}

/// 从字符串末尾取至多 `max_bytes` 字节，保证 UTF-8 边界。
fn truncate_from_end(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut start = text.len() - max_bytes;
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn head_keeps_complete_lines() {
        let content: String = (1..=10).map(|i| format!("line {i}\n")).collect();
        let result = truncate_head(&content, 3, DEFAULT_MAX_BYTES);
        assert!(result.truncated);
        assert_eq!(result.truncated_by, Some(TruncatedBy::Lines));
        assert_eq!(result.content, "line 1\nline 2\nline 3");
        assert_eq!(result.output_lines, 3);
        assert_eq!(result.total_lines, 10);
    }

    #[test]
    fn head_hits_bytes_first() {
        let content = format!("{}\n{}\n", "a".repeat(30), "b".repeat(30));
        let result = truncate_head(&content, 100, 40);
        assert_eq!(result.truncated_by, Some(TruncatedBy::Bytes));
        assert_eq!(result.content, "a".repeat(30));
    }

    #[test]
    fn head_first_line_exceeds_budget() {
        let result = truncate_head(&"x".repeat(100), 10, 50);
        assert!(result.first_line_exceeds_limit);
        assert!(result.content.is_empty());
    }

    #[test]
    fn tail_keeps_end_and_partial_last_line() {
        let content = format!("{}\n", "x".repeat(100));
        let result = truncate_tail(&content, 100, 50);
        assert!(result.truncated);
        assert_eq!(result.truncated_by, Some(TruncatedBy::Bytes));
        assert!(result.last_line_partial);
        assert_eq!(result.content.len(), 50);
        assert!(result.content.chars().all(|c| c == 'x'));
    }

    #[test]
    fn tail_keeps_whole_lines_when_possible() {
        let content: String = (1..=10).map(|i| format!("line {i}\n")).collect();
        let result = truncate_tail(&content, 3, DEFAULT_MAX_BYTES);
        assert_eq!(result.content, "line 8\nline 9\nline 10");
        assert_eq!(result.truncated_by, Some(TruncatedBy::Lines));
    }

    #[test]
    fn tail_partial_respects_utf8_boundary() {
        let content = "中".repeat(40);
        let result = truncate_tail(&content, 100, 51);
        assert!(result.last_line_partial);
        assert!(result.content.chars().all(|c| c == '中'));
        assert!(result.content.len() <= 51);
    }

    #[test]
    fn no_truncation_preserves_content() {
        let result = truncate_tail("hello\nworld\n", 2000, 50000);
        assert!(!result.truncated);
        assert_eq!(result.content, "hello\nworld\n");
        assert_eq!(result.output_lines, 2);
        assert_eq!(result.truncated_by, None);
    }

    #[test]
    fn line_and_chars() {
        let (line, truncated) = truncate_line(&"字".repeat(10), 3);
        assert!(truncated);
        assert_eq!(line, "字字字...[已截断]");

        let (text, truncated) = truncate_chars("中文abc", 3);
        assert!(truncated);
        assert_eq!(text, "中文a");
    }

    #[test]
    fn size_formatting() {
        assert_eq!(format_size(500), "500B");
        assert_eq!(format_size(1024), "1.0KB");
        assert_eq!(format_size(50 * 1024), "50.0KB");
        assert_eq!(format_size(1024 * 1024), "1.0MB");
    }
}
