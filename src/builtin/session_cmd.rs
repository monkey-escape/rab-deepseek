//! `/session` 子命令的参数解析与输出（打印模式与 TUI 共用）。

use crate::agent::session::ImagePruneReport;

/// `prune-images` 的默认保留数量与上下文上限一致。
pub(crate) const DEFAULT_PRUNE_KEEP: usize = crate::util::image::DEFAULT_MAX_IMAGES_PER_SESSION;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PruneImagesArgs {
    pub keep: usize,
    pub dry_run: bool,
}

/// 解析 `/session prune-images [--keep N] [--dry-run]`。
pub(crate) fn parse_prune_images(args: &str) -> anyhow::Result<PruneImagesArgs> {
    let mut parsed = PruneImagesArgs {
        keep: DEFAULT_PRUNE_KEEP,
        dry_run: false,
    };
    let mut parts = args.split_whitespace();
    while let Some(part) = parts.next() {
        match part {
            "--dry-run" | "-n" => parsed.dry_run = true,
            "--keep" | "-k" => {
                let Some(value) = parts.next() else {
                    anyhow::bail!("参数 --keep 缺少取值");
                };
                parsed.keep = value
                    .parse()
                    .map_err(|_| anyhow::anyhow!("--keep 需要非负整数：{value}"))?;
            }
            other => anyhow::bail!("未知参数：{other}（可用 --keep N / --dry-run）"),
        }
    }
    Ok(parsed)
}

/// 执行 `/session prune-images`（print 与 TUI 共用）。
///
/// 契约：
/// - `dry_run` 绝不写盘（也不触发 `ensure_flushed`）；
/// - 非 dry-run 先落盘，保证能定位/创建会话文件；
/// - 未持久化的会话在 dry-run 下仍可给出统计。
pub(crate) fn prune(
    session: &mut crate::agent::AgentSession,
    keep: usize,
    dry_run: bool,
) -> anyhow::Result<ImagePruneReport> {
    if !dry_run {
        session.ensure_flushed();
    }
    session.session_mut().prune_images(keep, dry_run)
}

/// 清理结果的用户可读文本。
pub(crate) fn format_prune_report(report: &ImagePruneReport) -> String {
    let prefix = if report.dry_run {
        "会话图片清理（dry-run，未写入）"
    } else {
        "会话图片清理完成"
    };
    let mut text = format!(
        "{prefix}：当前分支发现 {} 张，保留最新 {} 张，清理 {} 张；{} → {}",
        report.found,
        report.kept,
        report.removed,
        crate::util::truncate::format_size(report.bytes_before as usize),
        crate::util::truncate::format_size(report.bytes_after as usize),
    );
    if report.removed == 0 {
        text.push_str("（没有需要清理的图片）");
    } else if !report.dry_run {
        text.push_str("。已重置当前会话上下文，后续请求使用清理后的历史。");
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_defaults_and_flags() {
        let defaults = parse_prune_images("").unwrap();
        assert_eq!(defaults.keep, DEFAULT_PRUNE_KEEP);
        assert!(!defaults.dry_run);

        let parsed = parse_prune_images("--keep 3 --dry-run").unwrap();
        assert_eq!(parsed.keep, 3);
        assert!(parsed.dry_run);
    }

    #[test]
    fn rejects_bad_values() {
        assert!(parse_prune_images("--keep").is_err());
        assert!(parse_prune_images("--keep abc").is_err());
        assert!(parse_prune_images("--unknown").is_err());
    }

    #[test]
    fn formats_report() {
        let text = format_prune_report(&ImagePruneReport {
            found: 5,
            kept: 2,
            removed: 3,
            bytes_before: 2048,
            bytes_after: 1024,
            dry_run: true,
        });
        assert!(text.contains("dry-run"));
        assert!(text.contains("清理 3 张"));
        assert!(text.contains("2.0KB"));
    }
}
