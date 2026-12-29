//! 文件改动检查点：`/undo` 的数据来源。
//!
//! `write` / `edit` 工具的本地写入统一经过 [`write_tracked`]：某个文件在一个用户回合里
//! 第一次被改之前，先把原内容记到内存；`/undo` 把最近一个有改动的回合恢复原状。
//!
//! 边界（有意保持简单）：
//! - 只覆盖 `write` / `edit` 的本地写入；`bash` 命令造成的改动无法追踪。
//! - 只在内存里，随进程结束、新会话或切换会话而清空，不写入会话目录——
//!   不把工作区源码复制进 `~/.rab/sessions`，也不需要额外的清理逻辑。
//! - 只有 TUI 调用 [`begin_turn`]；没有开启回合时（print 模式、测试）[`write_tracked`]
//!   等同于普通写入。
//! - 不触碰会话历史与系统提示词：模型上下文的修正由调用方作为可见的用户消息追加。

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use sha2::{Digest, Sha256};

/// 单个文件原内容的快照上限；超过的文件不保存原内容，`/undo` 时跳过并说明。
const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;
/// 全部回合快照的内存上限；超出时从最旧的回合开始丢弃。
const MAX_TOTAL_BYTES: usize = 64 * 1024 * 1024;
/// 最多保留的回合数。
const MAX_TURNS: usize = 32;

/// 文件在本回合第一次被改之前的状态。
#[derive(Debug, Clone, PartialEq, Eq)]
enum Before {
    /// 文件原本不存在：撤销时删除。
    Absent,
    /// 原内容（按字节保存，不假设是 UTF-8）。
    Content(Vec<u8>),
    /// 原文件超过 [`MAX_FILE_BYTES`]，没有保存内容。
    TooLarge(u64),
}

impl Before {
    fn bytes(&self) -> usize {
        match self {
            Before::Content(content) => content.len(),
            Before::Absent | Before::TooLarge(_) => 0,
        }
    }
}

#[derive(Debug, Clone)]
struct FileRecord {
    path: PathBuf,
    before: Before,
    /// 工具最后一次写入内容的 SHA-256；撤销前用它判断文件是否又被别处改过。
    after_hash: [u8; 32],
}

#[derive(Debug, Clone)]
struct Turn {
    label: String,
    files: Vec<FileRecord>,
}

impl Turn {
    fn bytes(&self) -> usize {
        self.files.iter().map(|file| file.before.bytes()).sum()
    }
}

/// 一次撤销里单个文件的结局。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UndoOutcome {
    /// 已恢复为回合开始前的内容。
    Restored,
    /// 文件是本回合新建的，已删除。
    Removed,
    /// 文件在工具写入之后又被改动（用户、`bash` 或其它程序），未覆盖。
    Conflict,
    /// 原文件过大，没有保存原内容，无法恢复。
    TooLarge(u64),
    /// 恢复时出错。
    Failed(String),
}

impl UndoOutcome {
    /// 该文件是否已经回到回合开始前的状态。
    pub fn is_done(&self) -> bool {
        matches!(self, UndoOutcome::Restored | UndoOutcome::Removed)
    }
}

/// `/undo` 的结果。
#[derive(Debug, Clone)]
pub struct UndoReport {
    /// 被撤销回合的标签。
    pub label: String,
    pub files: Vec<(PathBuf, UndoOutcome)>,
    /// 撤销后还剩多少个可撤销的回合。
    pub remaining_turns: usize,
}

impl UndoReport {
    /// 已回到原状的文件。
    pub fn done_paths(&self) -> Vec<&Path> {
        self.files
            .iter()
            .filter(|(_, outcome)| outcome.is_done())
            .map(|(path, _)| path.as_path())
            .collect()
    }
}

/// 检查点存储。全局实例见 [`STORE`]；单元测试直接构造本结构体，不依赖全局状态。
#[derive(Debug, Default)]
struct Store {
    turns: VecDeque<Turn>,
}

impl Store {
    fn begin_turn(&mut self, label: String) {
        // 上一个回合没有改动文件时直接复用，避免空回合占用名额。
        if let Some(last) = self.turns.back_mut()
            && last.files.is_empty()
        {
            last.label = label;
            return;
        }
        self.turns.push_back(Turn {
            label,
            files: Vec::new(),
        });
        while self.turns.len() > MAX_TURNS {
            self.turns.pop_front();
        }
    }

    fn clear(&mut self) {
        self.turns.clear();
    }

    fn total_bytes(&self) -> usize {
        self.turns.iter().map(Turn::bytes).sum()
    }

    /// 写入文件；已开启回合时先记录原状。
    fn write_tracked(&mut self, path: &Path, content: &[u8]) -> std::io::Result<()> {
        let Some(turn) = self.turns.back_mut() else {
            return std::fs::write(path, content);
        };
        let after_hash = hash(content);
        if let Some(record) = turn.files.iter_mut().find(|record| record.path == path) {
            // 同一回合内的后续写入：保留最早的原状，只更新“工具最后写入的内容”。
            std::fs::write(path, content)?;
            record.after_hash = after_hash;
            return Ok(());
        }
        let before = read_before(path)?;
        std::fs::write(path, content)?;
        turn.files.push(FileRecord {
            path: path.to_path_buf(),
            before,
            after_hash,
        });
        self.enforce_byte_budget();
        Ok(())
    }

    /// 超出内存上限时丢弃最旧的回合；当前回合始终保留。
    fn enforce_byte_budget(&mut self) {
        while self.turns.len() > 1 && self.total_bytes() > MAX_TOTAL_BYTES {
            self.turns.pop_front();
        }
    }

    /// 最近一个有改动的回合在 `turns` 中的下标。
    fn last_changed_turn(&self) -> Option<usize> {
        self.turns.iter().rposition(|turn| !turn.files.is_empty())
    }

    fn undoable_turns(&self) -> usize {
        self.turns
            .iter()
            .filter(|turn| !turn.files.is_empty())
            .count()
    }

    /// 撤销最近一个有改动的回合。
    ///
    /// - `force`：文件在工具写入后又被改动时仍然覆盖。
    /// - `dry_run`：只报告会发生什么，不改文件也不改存储。
    ///
    /// 没能回到原状的文件（冲突、失败）留在该回合里，之后可以用 `force` 再试；
    /// 全部处理完的回合被移除。
    fn undo_last(&mut self, force: bool, dry_run: bool) -> Option<UndoReport> {
        let index = self.last_changed_turn()?;
        let turn = &self.turns[index];
        let label = turn.label.clone();
        let mut files = Vec::with_capacity(turn.files.len());
        let mut pending = Vec::new();
        // 逆序恢复：与写入顺序相反，行为更容易预期。
        for record in turn.files.iter().rev() {
            let outcome = undo_file(record, force, dry_run);
            let retryable = matches!(outcome, UndoOutcome::Conflict | UndoOutcome::Failed(_));
            if retryable {
                pending.push(record.clone());
            }
            files.push((record.path.clone(), outcome));
        }
        if !dry_run {
            if pending.is_empty() {
                self.turns.remove(index);
            } else {
                pending.reverse();
                self.turns[index].files = pending;
            }
        }
        Some(UndoReport {
            label,
            files,
            remaining_turns: self.undoable_turns(),
        })
    }
}

fn hash(content: &[u8]) -> [u8; 32] {
    Sha256::digest(content).into()
}

fn read_before(path: &Path) -> std::io::Result<Before> {
    match std::fs::metadata(path) {
        Ok(meta) if meta.len() > MAX_FILE_BYTES => Ok(Before::TooLarge(meta.len())),
        Ok(_) => Ok(Before::Content(std::fs::read(path)?)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Before::Absent),
        Err(err) => Err(err),
    }
}

fn undo_file(record: &FileRecord, force: bool, dry_run: bool) -> UndoOutcome {
    if let Before::TooLarge(size) = record.before {
        return UndoOutcome::TooLarge(size);
    }
    // 文件当前内容必须仍是工具最后写入的内容；否则说明别处又改过，默认不覆盖。
    let unchanged = match std::fs::read(&record.path) {
        Ok(current) => hash(&current) == record.after_hash,
        Err(_) => false,
    };
    if !unchanged && !force {
        return UndoOutcome::Conflict;
    }
    match &record.before {
        Before::Absent => {
            if !dry_run
                && let Err(err) = std::fs::remove_file(&record.path)
                && err.kind() != std::io::ErrorKind::NotFound
            {
                return UndoOutcome::Failed(err.to_string());
            }
            UndoOutcome::Removed
        }
        Before::Content(content) => {
            if !dry_run && let Err(err) = std::fs::write(&record.path, content) {
                return UndoOutcome::Failed(err.to_string());
            }
            UndoOutcome::Restored
        }
        Before::TooLarge(size) => UndoOutcome::TooLarge(*size),
    }
}

static STORE: LazyLock<Mutex<Store>> = LazyLock::new(|| Mutex::new(Store::default()));

fn store() -> std::sync::MutexGuard<'static, Store> {
    STORE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 开启一个新的用户回合；此后的 [`write_tracked`] 记入该回合。
pub fn begin_turn(label: impl Into<String>) {
    store().begin_turn(label.into());
}

/// 清空全部检查点（新会话、切换会话）。
pub fn clear() {
    store().clear();
}

/// `write` / `edit` 工具的本地写入入口。
pub fn write_tracked(path: &Path, content: &str) -> std::io::Result<()> {
    store().write_tracked(path, content.as_bytes())
}

/// 撤销最近一个有改动的回合；没有可撤销的回合时返回 `None`。
pub fn undo_last(force: bool, dry_run: bool) -> Option<UndoReport> {
    store().undo_last(force, dry_run)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(path: &Path) -> String {
        std::fs::read_to_string(path).unwrap()
    }

    #[test]
    fn writes_pass_through_when_no_turn_is_open() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        let mut store = Store::default();
        store.write_tracked(&path, b"one").unwrap();
        assert_eq!(read(&path), "one");
        assert!(store.undo_last(false, false).is_none());
    }

    #[test]
    fn undo_restores_the_content_from_before_the_turn() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        std::fs::write(&path, "original").unwrap();
        let mut store = Store::default();
        store.begin_turn("t1".into());
        store.write_tracked(&path, b"first edit").unwrap();
        // 同一回合的第二次写入不能覆盖最早的原状。
        store.write_tracked(&path, b"second edit").unwrap();

        let report = store.undo_last(false, false).unwrap();
        assert_eq!(report.label, "t1");
        assert_eq!(report.files, vec![(path.clone(), UndoOutcome::Restored)]);
        assert_eq!(report.remaining_turns, 0);
        assert_eq!(read(&path), "original");
        assert!(store.undo_last(false, false).is_none(), "回合应已移除");
    }

    #[test]
    fn undo_removes_files_created_in_the_turn() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("new.txt");
        let mut store = Store::default();
        store.begin_turn("t1".into());
        store.write_tracked(&path, b"created").unwrap();

        let report = store.undo_last(false, false).unwrap();
        assert_eq!(report.files, vec![(path.clone(), UndoOutcome::Removed)]);
        assert!(!path.exists());
    }

    #[test]
    fn undo_goes_back_one_turn_at_a_time() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        std::fs::write(&path, "v0").unwrap();
        let mut store = Store::default();
        store.begin_turn("t1".into());
        store.write_tracked(&path, b"v1").unwrap();
        store.begin_turn("t2".into());
        store.write_tracked(&path, b"v2").unwrap();
        // 没有改动的回合不占用撤销步数。
        store.begin_turn("t3".into());

        let report = store.undo_last(false, false).unwrap();
        assert_eq!(report.label, "t2");
        assert_eq!(report.remaining_turns, 1);
        assert_eq!(read(&path), "v1");

        let report = store.undo_last(false, false).unwrap();
        assert_eq!(report.label, "t1");
        assert_eq!(read(&path), "v0");
    }

    #[test]
    fn external_changes_are_not_overwritten_without_force() {
        let dir = tempfile::tempdir().unwrap();
        let edited = dir.path().join("edited.txt");
        let untouched = dir.path().join("untouched.txt");
        std::fs::write(&edited, "original").unwrap();
        std::fs::write(&untouched, "original").unwrap();
        let mut store = Store::default();
        store.begin_turn("t1".into());
        store.write_tracked(&edited, b"by tool").unwrap();
        store.write_tracked(&untouched, b"by tool").unwrap();
        // 工具写入之后，用户又手动改了其中一个文件。
        std::fs::write(&edited, "by user").unwrap();

        let report = store.undo_last(false, false).unwrap();
        assert!(
            report
                .files
                .contains(&(edited.clone(), UndoOutcome::Conflict))
        );
        assert!(
            report
                .files
                .contains(&(untouched.clone(), UndoOutcome::Restored))
        );
        assert_eq!(read(&edited), "by user", "冲突文件不得被覆盖");
        assert_eq!(read(&untouched), "original");
        assert_eq!(report.remaining_turns, 1, "冲突文件留待 --force");

        let report = store.undo_last(true, false).unwrap();
        assert_eq!(report.files, vec![(edited.clone(), UndoOutcome::Restored)]);
        assert_eq!(read(&edited), "original");
        assert!(store.undo_last(true, false).is_none());
    }

    #[test]
    fn dry_run_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        std::fs::write(&path, "original").unwrap();
        let mut store = Store::default();
        store.begin_turn("t1".into());
        store.write_tracked(&path, b"edited").unwrap();

        let report = store.undo_last(false, true).unwrap();
        assert_eq!(report.files, vec![(path.clone(), UndoOutcome::Restored)]);
        assert_eq!(report.remaining_turns, 1);
        assert_eq!(read(&path), "edited");

        // dry-run 之后真正的撤销仍然可用。
        store.undo_last(false, false).unwrap();
        assert_eq!(read(&path), "original");
    }

    #[test]
    fn non_utf8_content_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("latin1.txt");
        let original = vec![0xff, 0xfe, 0x00, 0x41];
        std::fs::write(&path, &original).unwrap();
        let mut store = Store::default();
        store.begin_turn("t1".into());
        store.write_tracked(&path, b"replaced").unwrap();
        store.undo_last(false, false).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), original);
    }

    #[test]
    fn oversized_originals_are_reported_not_restored() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big.bin");
        let file = std::fs::File::create(&path).unwrap();
        file.set_len(MAX_FILE_BYTES + 1).unwrap();
        drop(file);
        let mut store = Store::default();
        store.begin_turn("t1".into());
        store.write_tracked(&path, b"small").unwrap();
        assert_eq!(store.total_bytes(), 0, "超限文件不占用快照内存");

        let report = store.undo_last(false, false).unwrap();
        assert_eq!(
            report.files,
            vec![(path.clone(), UndoOutcome::TooLarge(MAX_FILE_BYTES + 1))]
        );
        assert_eq!(read(&path), "small");
        assert!(
            store.undo_last(false, false).is_none(),
            "无法恢复的回合不保留"
        );
    }

    #[test]
    fn old_turns_are_dropped_beyond_the_turn_limit() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::default();
        for index in 0..(MAX_TURNS + 5) {
            store.begin_turn(format!("t{index}"));
            store
                .write_tracked(&dir.path().join(format!("{index}.txt")), b"x")
                .unwrap();
        }
        assert_eq!(store.undoable_turns(), MAX_TURNS);
        assert_eq!(store.turns.front().unwrap().label, "t5");
    }

    #[test]
    fn clear_drops_everything() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        let mut store = Store::default();
        store.begin_turn("t1".into());
        store.write_tracked(&path, b"x").unwrap();
        store.clear();
        assert!(store.undo_last(false, false).is_none());
        assert_eq!(read(&path), "x");
    }
}
