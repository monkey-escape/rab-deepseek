//! Small, rab-owned loop policies around yoagent.
//!
//! yoagent owns the token/tool loop; this module only carries limits and
//! guards that depend on rab's settings or coding posture.

use std::time::Duration;

/// Default cap on model rounds per user turn. `0` in settings means unlimited.
pub const DEFAULT_MAX_TURNS: usize = 256;

/// Execution limits applied to the main TUI/print agent (not summary compaction).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoopLimits {
    pub max_turns: usize,
    pub max_total_tokens: usize,
    pub max_duration: Duration,
    /// Soft reminder after edits when no verification command was observed.
    pub verify_reminder: bool,
}

impl Default for LoopLimits {
    fn default() -> Self {
        Self {
            max_turns: DEFAULT_MAX_TURNS,
            max_total_tokens: usize::MAX,
            max_duration: Duration::from_secs(u64::MAX),
            verify_reminder: true,
        }
    }
}

impl LoopLimits {
    /// Build from user settings. `0` means unlimited for every field.
    pub fn from_settings(settings: &crate::settings::Settings) -> Self {
        let config = settings.agent.as_ref();
        let max_turns = config
            .and_then(|config| config.max_turns)
            .map(limit_or_unlimited)
            .unwrap_or(DEFAULT_MAX_TURNS);
        let max_total_tokens = config
            .and_then(|config| config.max_total_tokens)
            .map(limit_or_unlimited)
            .unwrap_or(usize::MAX);
        let max_duration = config
            .and_then(|config| config.max_duration_seconds)
            .map(|seconds| {
                if seconds == 0 {
                    Duration::from_secs(u64::MAX)
                } else {
                    Duration::from_secs(seconds)
                }
            })
            .unwrap_or_else(|| Duration::from_secs(u64::MAX));
        Self {
            max_turns,
            max_total_tokens,
            max_duration,
            verify_reminder: config
                .and_then(|config| config.verify_reminder)
                .unwrap_or(true),
        }
    }

    pub fn execution_limits(self) -> yoagent::context::ExecutionLimits {
        yoagent::context::ExecutionLimits {
            max_total_tokens: self.max_total_tokens,
            max_turns: self.max_turns,
            max_duration: self.max_duration,
        }
    }
}

fn limit_or_unlimited(value: usize) -> usize {
    if value == 0 { usize::MAX } else { value }
}

/// Consecutive identical read-only calls before the model gets a nudge.
pub const STATIONARITY_NUDGE_AT: usize = 3;
/// Consecutive identical read-only calls before the turn is stopped.
pub const STATIONARITY_STOP_AT: usize = 5;

#[derive(Debug, Default)]
struct StationarityState {
    last_fingerprint: Option<String>,
    count: usize,
    reason: Option<String>,
}

/// Guards against a model repeating the same read-only tool call.
///
/// Only read-only navigation tools participate; `bash`, `edit`, `write` and
/// other side-effecting calls reset the streak. The guard is a loop-protection
/// policy, not a permission layer: the first two calls execute, the third is
/// rejected with an actionable reason, and the fifth marks the turn for a hard
/// stop at the next `before_turn` check.
#[derive(Debug, Clone, Default)]
pub struct StationarityGuard {
    inner: std::sync::Arc<std::sync::Mutex<StationarityState>>,
}

impl StationarityGuard {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&self) {
        let mut state = self.lock();
        *state = StationarityState::default();
    }

    pub fn should_stop(&self) -> bool {
        self.lock().count >= STATIONARITY_STOP_AT
    }

    pub fn stop_reason(&self) -> Option<String> {
        self.lock().reason.clone()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, StationarityState> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn check(&self, tool_name: &str, args: &serde_json::Value) -> yoagent::types::ToolDecision {
        use yoagent::types::ToolDecision;

        if !is_stationarity_candidate(tool_name) {
            self.reset();
            return ToolDecision::Allow;
        }

        let fingerprint = format!(
            "{tool_name}:{}",
            serde_json::to_string(args).unwrap_or_default()
        );
        let mut state = self.lock();
        if state.last_fingerprint.as_deref() == Some(fingerprint.as_str()) {
            state.count = state.count.saturating_add(1);
        } else {
            state.last_fingerprint = Some(fingerprint);
            state.count = 1;
        }

        if state.count >= STATIONARITY_NUDGE_AT {
            let reason = format!(
                "检测到连续 {} 次相同的 {} 调用，已阻止。请改用不同参数、换一个工具，或先说明当前进展。",
                state.count, tool_name
            );
            state.reason = Some(reason.clone());
            return ToolDecision::Deny(reason);
        }
        ToolDecision::Allow
    }
}

#[async_trait::async_trait]
impl yoagent::types::ToolMiddleware for StationarityGuard {
    async fn before_tool(
        &self,
        call: &yoagent::types::ToolCallRequest<'_>,
    ) -> yoagent::types::ToolDecision {
        self.check(call.tool_name, call.args)
    }
}

fn is_stationarity_candidate(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "read"
            | "grep"
            | "find"
            | "ls"
            | "list_symbols"
            | "find_definition"
            | "find_callers"
            | "get_symbol_body"
            | "find_callees"
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VerificationState {
    #[default]
    NotRun,
    Passed,
    Failed,
}

/// Per-user-turn coding state used for soft policies (never blocks tools).
#[derive(Debug, Default)]
pub struct CodingTurnState {
    read_files: std::collections::HashSet<String>,
    edited_files: std::collections::HashSet<String>,
    verification: VerificationState,
    verification_call: Option<String>,
    end_notice_shown: bool,
    /// 本轮发生的“有进展”动作数（写入/编辑/非验证命令）。
    activity_count: usize,
}

impl CodingTurnState {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Observe a tool starting. Returns a soft warning for the UI, if any.
    pub fn observe_tool_start(
        &mut self,
        cwd: &std::path::Path,
        tool_name: &str,
        args: &serde_json::Value,
        call_id: &str,
    ) -> Option<String> {
        match tool_name {
            "read" => {
                if let Some(path) = tool_path(args) {
                    self.read_files.insert(resolve_path(cwd, path));
                }
                None
            }
            "write" => {
                let path = tool_path(args)?;
                let key = resolve_path(cwd, path);
                let exists = std::path::Path::new(&key).exists();
                let warning = (exists
                    && !self.read_files.contains(&key)
                    && !self.edited_files.contains(&key))
                .then(|| format!("未先读取 {path} 就覆盖写入；已继续执行（软提醒）。"));
                self.edited_files.insert(key);
                self.activity_count = self.activity_count.saturating_add(1);
                self.mark_edit();
                warning
            }
            "edit" => {
                if let Some(path) = tool_path(args) {
                    self.edited_files.insert(resolve_path(cwd, path));
                }
                self.activity_count = self.activity_count.saturating_add(1);
                self.mark_edit();
                None
            }
            "bash" => {
                let command = args.get("command").and_then(|value| value.as_str());
                if command.is_some_and(is_verification_command) {
                    // 新的验证命令开始；上一次结果不再覆盖它。
                    self.verification = VerificationState::NotRun;
                    self.verification_call = Some(call_id.to_string());
                } else if command.is_some_and(|command| !is_read_only_bash_command(command)) {
                    // 非验证命令只有在可能产生副作用时才视为进展；纯浏览
                    // （cat/grep/git status 等）不能重置无进展刹车。
                    self.activity_count = self.activity_count.saturating_add(1);
                    // 副作用命令同样会让之前的验证结果失效。
                    self.mark_edit();
                }
                None
            }
            _ => None,
        }
    }

    /// Observe a tool ending; only the tracked verification call changes state.
    pub fn observe_tool_end(&mut self, call_id: &str, is_error: bool) {
        if self.verification_call.as_deref() == Some(call_id) {
            self.verification = if is_error {
                VerificationState::Failed
            } else {
                VerificationState::Passed
            };
            self.verification_call = None;
        }
    }

    /// Return the one-shot end-of-turn reminder.
    pub fn end_notice(&mut self, reminder_enabled: bool) -> Option<String> {
        if !reminder_enabled
            || self.edited_files.is_empty()
            || self.verification != VerificationState::NotRun
            || self.end_notice_shown
        {
            return None;
        }
        self.end_notice_shown = true;
        Some(format!(
            "本轮修改了 {} 个文件，但未检测到验证命令（fmt/check/clippy/test）。",
            self.edited_files.len()
        ))
    }

    pub fn edited_count(&self) -> usize {
        self.edited_files.len()
    }

    pub fn activity_count(&self) -> usize {
        self.activity_count
    }

    pub fn verification(&self) -> VerificationState {
        self.verification
    }

    fn mark_edit(&mut self) {
        // 任何新的修改都会让之前的验证结果失效。
        self.verification = VerificationState::NotRun;
        self.verification_call = None;
        self.end_notice_shown = false;
    }
}

fn tool_path(args: &serde_json::Value) -> Option<&str> {
    args.get("path").and_then(|value| value.as_str())
}

fn resolve_path(cwd: &std::path::Path, raw: &str) -> String {
    let path = std::path::Path::new(raw);
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    };
    path.to_string_lossy().into_owned()
}

/// Recognize common verification commands without executing or parsing them.
fn is_verification_command(command: &str) -> bool {
    let mut tokens = command.split_whitespace();
    let Some(first) = tokens.next() else {
        return false;
    };
    if matches!(first, "pytest" | "eslint" | "tsc") {
        return true;
    }
    if !matches!(
        first,
        "cargo" | "pnpm" | "npm" | "yarn" | "make" | "just" | "go"
    ) {
        return false;
    }
    tokens.any(|token| {
        matches!(
            token,
            "test" | "check" | "clippy" | "fmt" | "lint" | "build"
        )
    })
}

/// 判断一条非验证 bash 命令是否只是只读探索。
///
/// 只覆盖常见的简单命令；管道/重定向/串联可能写文件，统一按“有活动”
/// 处理。未知命令（自定义脚本等）也按有活动处理，避免把真实修改误判为
/// 无进展而提前停掉目标。
fn is_read_only_bash_command(command: &str) -> bool {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed
        .chars()
        .any(|c| matches!(c, '|' | ';' | '&' | '>' | '<' | '\n'))
    {
        return false;
    }
    let mut tokens = trimmed.split_whitespace();
    let Some(program) = tokens.next() else {
        return false;
    };
    let mut rest = tokens.peekable();
    match program {
        "cat" | "grep" | "rg" | "ls" | "head" | "tail" | "wc" | "pwd" | "which" | "whereis"
        | "stat" | "file" | "du" | "jq" | "cut" | "basename" | "dirname" | "realpath" | "echo"
        | "printf" | "test" | "true" | "false" | "sleep" | "date" => true,
        "find" => !rest.any(|token| {
            matches!(
                token,
                "-exec"
                    | "-execdir"
                    | "-delete"
                    | "-ok"
                    | "-okdir"
                    | "-fprint"
                    | "-fprintf"
                    | "-fprint0"
                    | "-fls"
            )
        }),
        "sed" => {
            // 脚本可能带空格（`'s/a/b/w out.txt'`），split_whitespace 会
            // 打散，因此在整条命令上额外检查写文件/执行命令动作。
            let script_writes = trimmed.contains("w ")
                || trimmed.contains("w/")
                || trimmed.contains("W ")
                || trimmed.contains("W/")
                || trimmed.contains("e ");
            !script_writes
                && !rest.any(|token| {
                    if token.starts_with("--") {
                        token == "--in-place"
                            || token.starts_with("--in-place=")
                            || token.starts_with("--file")
                    } else if let Some(short) = token.strip_prefix('-') {
                        // 短选项可能合并（-ni、-Ei、-f script）。
                        short.contains('i') || short.contains('f')
                    } else {
                        false
                    }
                })
        }
        "uniq" => rest.filter(|token| !token.starts_with('-')).count() < 2,
        "sort" | "tree" => !rest.any(|token| {
            if token.starts_with("--") {
                // 长选项支持无歧义缩写：--out=、--output=；sort 的
                // compress-program 会执行外部程序，临时目录也会写盘。
                token.starts_with("--out")
                    || token.starts_with("--compress-program")
                    || token.starts_with("--temporary-directory")
            } else {
                // 短选项可能合并（sort -no、tree -ao）；-T 指定临时目录。
                token.starts_with('-') && (token[1..].contains('o') || token[1..].contains('T'))
            }
        }),
        "git" => {
            let subcommand = rest.next().unwrap_or_default();
            let writes_output = rest.any(|token| token.starts_with("--output"));
            !writes_output
                && matches!(
                    subcommand,
                    "status"
                        | "diff"
                        | "log"
                        | "show"
                        | "blame"
                        | "rev-parse"
                        | "ls-files"
                        | "grep"
                        | "shortlog"
                        | "describe"
                )
        }
        "cargo" => matches!(
            rest.next().unwrap_or_default(),
            "check" | "test" | "clippy" | "tree" | "metadata" | "search" | "locate-project"
        ),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_limits_cap_turns_but_not_tokens() {
        let limits = LoopLimits::default();
        assert_eq!(limits.max_turns, DEFAULT_MAX_TURNS);
        assert_eq!(limits.max_total_tokens, usize::MAX);
        assert_eq!(limits.max_duration, Duration::from_secs(u64::MAX));
        assert!(limits.verify_reminder);
    }

    #[test]
    fn stationarity_nudges_then_stops_identical_reads() {
        use yoagent::types::ToolDecision;

        let guard = StationarityGuard::new();
        let args = serde_json::json!({"path": "src/lib.rs"});
        assert!(matches!(guard.check("read", &args), ToolDecision::Allow));
        assert!(matches!(guard.check("read", &args), ToolDecision::Allow));
        assert!(matches!(guard.check("read", &args), ToolDecision::Deny(_)));
        assert!(!guard.should_stop());
        assert!(matches!(guard.check("read", &args), ToolDecision::Deny(_)));
        assert!(!guard.should_stop());
        assert!(matches!(guard.check("read", &args), ToolDecision::Deny(_)));
        assert!(guard.should_stop());
        assert!(guard.stop_reason().is_some());
    }

    #[test]
    fn coding_state_warns_on_unread_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let existing = dir.path().join("existing.rs");
        std::fs::write(&existing, "fn main() {}\n").unwrap();
        let new_file = dir.path().join("new.rs");
        let mut state = CodingTurnState::default();

        let warning = state.observe_tool_start(
            dir.path(),
            "write",
            &serde_json::json!({"path": existing.to_str().unwrap()}),
            "w1",
        );
        assert!(warning.is_some(), "existing unread file must warn");
        assert!(
            state
                .observe_tool_start(
                    dir.path(),
                    "write",
                    &serde_json::json!({"path": existing.to_str().unwrap()}),
                    "w2",
                )
                .is_none(),
            "second write in the same turn should not warn again"
        );
        assert!(
            state
                .observe_tool_start(
                    dir.path(),
                    "write",
                    &serde_json::json!({"path": new_file.to_str().unwrap()}),
                    "w3",
                )
                .is_none(),
            "creating a new file must not warn"
        );

        let mut state = CodingTurnState::default();
        state.observe_tool_start(
            dir.path(),
            "read",
            &serde_json::json!({"path": existing.to_str().unwrap()}),
            "r1",
        );
        assert!(
            state
                .observe_tool_start(
                    dir.path(),
                    "write",
                    &serde_json::json!({"path": existing.to_str().unwrap()}),
                    "w4",
                )
                .is_none(),
            "read-before-write must not warn"
        );
    }

    #[test]
    fn coding_state_requires_verification_after_edits() {
        let mut state = CodingTurnState::default();
        state.observe_tool_start(
            std::path::Path::new("/tmp"),
            "edit",
            &serde_json::json!({"path": "a.rs"}),
            "e1",
        );
        assert_eq!(state.verification(), VerificationState::NotRun);
        assert!(state.end_notice(true).is_some());
        assert!(state.end_notice(true).is_none(), "notice is one-shot");

        state.observe_tool_start(
            std::path::Path::new("/tmp"),
            "bash",
            &serde_json::json!({"command": "cargo test --workspace"}),
            "b1",
        );
        state.observe_tool_end("b1", false);
        assert_eq!(state.verification(), VerificationState::Passed);
        assert!(state.end_notice(true).is_none());

        // A later edit invalidates the earlier verification.
        state.observe_tool_start(
            std::path::Path::new("/tmp"),
            "write",
            &serde_json::json!({"path": "new.rs"}),
            "w1",
        );
        assert_eq!(state.verification(), VerificationState::NotRun);
        assert!(state.end_notice(true).is_some());
    }

    #[test]
    fn coding_state_failed_verification_does_not_remind() {
        let mut state = CodingTurnState::default();
        state.observe_tool_start(
            std::path::Path::new("/tmp"),
            "edit",
            &serde_json::json!({"path": "a.rs"}),
            "e1",
        );
        state.observe_tool_start(
            std::path::Path::new("/tmp"),
            "bash",
            &serde_json::json!({"command": "pnpm test"}),
            "b1",
        );
        state.observe_tool_end("b1", true);
        assert_eq!(state.verification(), VerificationState::Failed);
        assert!(state.end_notice(true).is_none());
        assert!(state.end_notice(false).is_none());
    }

    #[test]
    fn coding_state_counts_non_verification_activity() {
        let mut state = CodingTurnState::default();
        state.observe_tool_start(
            std::path::Path::new("/tmp"),
            "bash",
            &serde_json::json!({"command": "sed -i s/a/b/ src/lib.rs"}),
            "b1",
        );
        assert_eq!(state.activity_count(), 1);

        // 只读探索不应重置无进展刹车。
        for command in [
            "cat src/lib.rs",
            "git status",
            "grep -n TODO src/lib.rs",
            "find src -name '*.rs'",
            "sed 's/a/b/' src/lib.rs",
        ] {
            state.observe_tool_start(
                std::path::Path::new("/tmp"),
                "bash",
                &serde_json::json!({"command": command}),
                command,
            );
        }
        assert_eq!(state.activity_count(), 1);

        // 验证命令本身不算进展，否则连续失败的验证会阻止无进展刹车。
        state.observe_tool_start(
            std::path::Path::new("/tmp"),
            "bash",
            &serde_json::json!({"command": "cargo test"}),
            "b2",
        );
        assert_eq!(state.activity_count(), 1);

        state.observe_tool_start(
            std::path::Path::new("/tmp"),
            "edit",
            &serde_json::json!({"path": "src/lib.rs"}),
            "e1",
        );
        state.observe_tool_start(
            std::path::Path::new("/tmp"),
            "read",
            &serde_json::json!({"path": "src/lib.rs"}),
            "r1",
        );
        assert_eq!(state.activity_count(), 2);
        assert_eq!(state.edited_count(), 1);
    }

    #[test]
    fn side_effecting_bash_invalidates_verification() {
        let mut state = CodingTurnState::default();
        let cwd = std::path::Path::new("/tmp");
        state.observe_tool_start(
            cwd,
            "bash",
            &serde_json::json!({"command": "cargo test"}),
            "v1",
        );
        state.observe_tool_end("v1", false);
        assert_eq!(state.verification(), VerificationState::Passed);

        state.observe_tool_start(
            cwd,
            "bash",
            &serde_json::json!({"command": "sed -i s/a/b/ src/lib.rs"}),
            "b1",
        );
        assert_eq!(
            state.verification(),
            VerificationState::NotRun,
            "副作用命令后旧验证结果必须失效"
        );

        // 只读命令不影响验证状态。
        state.observe_tool_start(
            cwd,
            "bash",
            &serde_json::json!({"command": "grep -n TODO src/lib.rs"}),
            "b2",
        );
        state.observe_tool_start(
            cwd,
            "bash",
            &serde_json::json!({"command": "cargo test"}),
            "v2",
        );
        state.observe_tool_end("v2", false);
        state.observe_tool_start(
            cwd,
            "bash",
            &serde_json::json!({"command": "git status"}),
            "b3",
        );
        assert_eq!(state.verification(), VerificationState::Passed);
    }

    #[test]
    fn read_only_bash_recognizer_is_conservative() {
        for command in [
            "cat src/lib.rs",
            "grep -n TODO src/lib.rs",
            "git diff --stat",
            "git status",
            "find src -name '*.rs'",
            "sed 's/a/b/' src/lib.rs",
            "cargo tree",
            "sort src/lib.rs",
            "uniq src/lib.rs",
            "tree src",
        ] {
            assert!(
                is_read_only_bash_command(command),
                "应识别为只读：{command}"
            );
        }
        for command in [
            "sed -i s/a/b/ src/lib.rs",
            "sed -ni 's/a/b/p' src/lib.rs",
            "sed -Ei 's/a/b/' src/lib.rs",
            "sed --in-place=.bak s/a/b/ src/lib.rs",
            "sort -o out.txt src/lib.rs",
            "sort --output=out.txt src/lib.rs",
            "sort -no out.txt src/lib.rs",
            "sort --out=out.txt src/lib.rs",
            "sort -T /tmp src/lib.rs",
            "sort --compress-program=./helper src/lib.rs",
            "uniq src/lib.rs out.txt",
            "tree -o out.txt src",
            "tree -ao out.txt src",
            "sed -n 's/a/b/w out.txt' src/lib.rs",
            "sed 'e touch x' src/lib.rs",
            "sed -f script.sed src/lib.rs",
            "find src -fprint out.txt",
            "find src -fprintf out.txt '%p\\n'",
            "find src -fls out.txt",
            "git apply fix.patch",
            "git diff --output=diff.txt",
            "find src -delete",
            "printf x > out.txt",
            "cat a | tee b",
            "./fix.sh",
        ] {
            assert!(
                !is_read_only_bash_command(command),
                "有副作用或未知命令应算活动：{command}"
            );
        }
    }

    #[test]
    fn verification_command_recognizer_is_narrow() {
        assert!(is_verification_command("cargo fmt --all"));
        assert!(is_verification_command("cargo check --workspace"));
        assert!(is_verification_command("pnpm lint"));
        assert!(is_verification_command("npm run test"));
        assert!(is_verification_command("pytest -q"));
        assert!(!is_verification_command("echo test"));
        assert!(!is_verification_command("cat src/lib.rs"));
    }

    #[test]
    fn stationarity_resets_on_different_args_or_tools() {
        use yoagent::types::ToolDecision;

        let guard = StationarityGuard::new();
        let a = serde_json::json!({"path": "a.rs"});
        let b = serde_json::json!({"path": "b.rs"});
        for _ in 0..2 {
            assert!(matches!(guard.check("read", &a), ToolDecision::Allow));
        }
        assert!(matches!(guard.check("read", &b), ToolDecision::Allow));
        assert!(!guard.should_stop());
        assert!(matches!(guard.check("bash", &a), ToolDecision::Allow));
        assert!(!guard.should_stop());
    }

    #[test]
    fn settings_override_and_zero_means_unlimited() {
        let mut settings = crate::settings::Settings::default();
        settings.agent = Some(crate::settings::AgentLoopConfig {
            max_turns: Some(12),
            max_total_tokens: Some(0),
            max_duration_seconds: Some(30),
            verify_reminder: Some(false),
            ..Default::default()
        });
        let limits = LoopLimits::from_settings(&settings);
        assert!(!limits.verify_reminder);
        assert_eq!(limits.max_turns, 12);
        assert_eq!(limits.max_total_tokens, usize::MAX);
        assert_eq!(limits.max_duration, Duration::from_secs(30));

        settings.agent = Some(crate::settings::AgentLoopConfig {
            max_turns: Some(0),
            max_total_tokens: Some(1000),
            max_duration_seconds: Some(0),
            verify_reminder: None,
            ..Default::default()
        });
        let limits = LoopLimits::from_settings(&settings);
        assert!(limits.verify_reminder);
        assert_eq!(limits.max_turns, usize::MAX);
        assert_eq!(limits.max_total_tokens, 1000);
        assert_eq!(limits.max_duration, Duration::from_secs(u64::MAX));
    }
}
