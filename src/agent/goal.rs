//! 有界 Goal Supervisor：围绕一个目标自动续跑，直到验证命令通过或触发刹车。
//!
//! 设计约束：
//! - 只有显式启动（TUI `/goal start` / print `--goal`）才会运行；
//! - 完成判定只信用户提供的验证命令退出码，模型自称完成无效；
//! - 续跑提示由调用方作为**可见、持久化**的 user 消息提交，不使用隐藏注入；
//! - 所有刹车（轮数/时长/费用/无进展/人工 checkpoint）都在本模块内判定。

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use regex::Regex;

pub const DEFAULT_MAX_ITERATIONS: u32 = 28;
pub const MAX_ITERATIONS_CAP: u32 = 50;
pub const DEFAULT_CHECKPOINT_EVERY: u32 = 1;
pub const DEFAULT_MAX_DURATION_SECONDS: u64 = 3600;
pub const DEFAULT_VERIFY_TIMEOUT_SECONDS: u64 = 900;
pub const MAX_NO_PROGRESS_ROUNDS: u32 = 2;

/// 续跑提示里保留的验证输出字符数。
const PROMPT_OUTPUT_CHARS: usize = 1500;

/// 目标与预算配置。
#[derive(Debug, Clone, PartialEq)]
pub struct GoalSpec {
    pub objective: String,
    pub verify_command: String,
    pub max_iterations: u32,
    pub checkpoint_every: u32,
    pub max_cost_usd: Option<f64>,
    /// `0` = 不限。
    pub max_duration_seconds: u64,
    pub verify_timeout_seconds: u64,
    /// 验证命令使用的 shell；与 `bash` 工具保持一致，`None` = 自动探测。
    pub shell_path: Option<String>,
}

impl GoalSpec {
    /// 从设置默认值与目标文本构造，并做安全 clamp。
    pub fn from_limits(
        objective: impl Into<String>,
        verify: impl Into<String>,
        limits: GoalLimits,
    ) -> Self {
        Self {
            objective: objective.into().trim().to_string(),
            verify_command: verify.into().trim().to_string(),
            max_iterations: limits.max_iterations,
            checkpoint_every: limits.checkpoint_every,
            max_cost_usd: limits.max_cost_usd,
            max_duration_seconds: limits.max_duration_seconds,
            verify_timeout_seconds: limits.verify_timeout_seconds,
            shell_path: None,
        }
        .normalized()
    }

    pub fn with_shell_path(mut self, shell_path: Option<String>) -> Self {
        self.shell_path = shell_path;
        self
    }

    pub fn normalized(mut self) -> Self {
        self.max_iterations = if self.max_iterations == 0 {
            DEFAULT_MAX_ITERATIONS
        } else {
            self.max_iterations.min(MAX_ITERATIONS_CAP)
        };
        if self.verify_timeout_seconds == 0 {
            self.verify_timeout_seconds = DEFAULT_VERIFY_TIMEOUT_SECONDS;
        }
        self
    }

    pub fn verify_timeout(&self) -> Duration {
        Duration::from_secs(self.verify_timeout_seconds)
    }
}

/// 从 `agent` 设置解析出的 goal 默认预算；命令/CLI 可覆盖。
#[derive(Debug, Clone, PartialEq)]
pub struct GoalLimits {
    pub max_iterations: u32,
    pub checkpoint_every: u32,
    pub max_cost_usd: Option<f64>,
    pub max_duration_seconds: u64,
    pub verify_timeout_seconds: u64,
}

impl Default for GoalLimits {
    fn default() -> Self {
        Self {
            max_iterations: DEFAULT_MAX_ITERATIONS,
            checkpoint_every: DEFAULT_CHECKPOINT_EVERY,
            max_cost_usd: None,
            max_duration_seconds: DEFAULT_MAX_DURATION_SECONDS,
            verify_timeout_seconds: DEFAULT_VERIFY_TIMEOUT_SECONDS,
        }
    }
}

impl GoalLimits {
    /// `goalMaxIterations=0` 回退默认 28；超过 50 截断到 50。
    /// `goalCheckpointEvery=0` 表示不设中间 checkpoint。
    /// `goalMaxCostUsd<=0` 表示不限；`goalMaxDurationSeconds=0` 表示不限。
    pub fn from_settings(settings: &crate::settings::Settings) -> Self {
        let config = settings.agent.as_ref();
        let max_iterations = config
            .and_then(|config| config.goal_max_iterations)
            .map(|value| {
                if value == 0 {
                    DEFAULT_MAX_ITERATIONS
                } else {
                    value.min(MAX_ITERATIONS_CAP)
                }
            })
            .unwrap_or(DEFAULT_MAX_ITERATIONS);
        let checkpoint_every = config
            .and_then(|config| config.goal_checkpoint_every)
            .unwrap_or(DEFAULT_CHECKPOINT_EVERY);
        let max_cost_usd = config
            .and_then(|config| config.goal_max_cost_usd)
            .filter(|value| *value > 0.0);
        let max_duration_seconds = config
            .and_then(|config| config.goal_max_duration_seconds)
            .unwrap_or(DEFAULT_MAX_DURATION_SECONDS);
        let verify_timeout_seconds = config
            .and_then(|config| config.goal_verify_timeout_seconds)
            .map(|value| {
                if value == 0 {
                    DEFAULT_VERIFY_TIMEOUT_SECONDS
                } else {
                    value
                }
            })
            .unwrap_or(DEFAULT_VERIFY_TIMEOUT_SECONDS);
        Self {
            max_iterations,
            checkpoint_every,
            max_cost_usd,
            max_duration_seconds,
            verify_timeout_seconds,
        }
    }
}

/// 一轮结束后的可见结果（由事件层采集）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TurnOutcome {
    pub provider_error: bool,
    pub context_overflow: bool,
    pub stationarity_stopped: bool,
    pub user_interrupted: bool,
    /// 系统停止（执行预算/最大 token 等），与用户中断区分。
    pub system_stopped: bool,
    /// 本轮修改过的文件数（`CodingTurnState::edited_count`）。
    pub edited_files: usize,
    /// 本轮除验证外的工具活动数（write/edit/bash），用于避免把
    /// `sed -i`/`git apply` 等非 write/edit 修改误判为“无进展”。
    pub activity: usize,
}

/// 验证命令的一次执行结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyResult {
    pub success: bool,
    pub exit_code: Option<i32>,
    pub output_tail: String,
    pub duration: Duration,
    pub timed_out: bool,
}

impl VerifyResult {
    pub fn failure_reason(&self) -> String {
        if self.timed_out {
            "验证命令超时".to_string()
        } else {
            match self.exit_code {
                Some(code) => format!("exit {code}"),
                None => "验证命令被信号终止".to_string(),
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GoalPhase {
    Running,
    Verifying,
    AwaitingCheckpoint,
    Paused(String),
    Completed,
    Stopped(String),
    Failed(String),
}

impl GoalPhase {
    pub fn is_active(&self) -> bool {
        matches!(
            self,
            Self::Running | Self::Verifying | Self::AwaitingCheckpoint | Self::Paused(_)
        )
    }

    pub fn is_terminal(&self) -> bool {
        !self.is_active()
    }
}

/// supervisor 交给调用方的下一步动作。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GoalAction {
    /// 启动验证命令。
    Verify,
    /// 提交下一轮可见 goal prompt。
    Continue { prompt: String },
    /// 已到 checkpoint / 被用户暂停，等待 `/goal continue`。
    Pause { notice: String },
    /// 验证通过，目标完成。
    Complete { notice: String },
    /// 触发刹车，目标停止。
    Stop { reason: String },
}

/// `--json` 输出中的 goal 结果。
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GoalReport {
    pub iterations: u32,
    pub completed: bool,
    pub stop_reason: Option<String>,
    pub last_exit_code: Option<i32>,
}

/// 单个目标的运行时状态机。
#[derive(Debug, Clone)]
pub struct GoalSupervisor {
    spec: GoalSpec,
    phase: GoalPhase,
    iterations_done: u32,
    started_at: Instant,
    cost_baseline_usd: f64,
    last_verify: Option<VerifyResult>,
    no_progress_rounds: u32,
    last_edited_files: usize,
    last_activity: usize,
    /// 上一轮失败验证的归一化指纹；连续相同失败视为卡死。
    last_failure_fingerprint: Option<String>,
    same_failure_rounds: u32,
}

impl GoalSupervisor {
    pub fn new(spec: GoalSpec, cost_baseline_usd: f64) -> Self {
        Self {
            spec: spec.normalized(),
            phase: GoalPhase::Running,
            iterations_done: 0,
            started_at: Instant::now(),
            cost_baseline_usd,
            last_verify: None,
            no_progress_rounds: 0,
            last_edited_files: 0,
            last_activity: 0,
            last_failure_fingerprint: None,
            same_failure_rounds: 0,
        }
    }

    pub fn phase(&self) -> &GoalPhase {
        &self.phase
    }

    pub fn spec(&self) -> &GoalSpec {
        &self.spec
    }

    pub fn iterations_done(&self) -> u32 {
        self.iterations_done
    }

    pub fn last_verify(&self) -> Option<&VerifyResult> {
        self.last_verify.as_ref()
    }

    pub fn is_active(&self) -> bool {
        self.phase.is_active()
    }

    /// 首轮可见 prompt。
    pub fn initial_prompt(&self) -> String {
        format!(
            "[goal 1/{}] 目标：{}\n验证命令：{}\n系统会在每轮结束后运行该命令；只有退出码 0 才算完成。不要自行宣布完成。\n请开始执行：阅读相关代码、修改并自行运行必要的验证。",
            self.spec.max_iterations, self.spec.objective, self.spec.verify_command
        )
    }

    /// 一轮真正结束（没有 recovery/stop-gate/overflow 续跑）后调用。
    ///
    /// 返回 `None` 表示不再处理（已终止或状态不匹配）。
    pub fn on_turn_finished(
        &mut self,
        outcome: TurnOutcome,
        cost_now_usd: f64,
    ) -> Option<GoalAction> {
        if self.phase != GoalPhase::Running {
            return None;
        }
        if outcome.provider_error {
            return Some(self.fail("供应商错误，目标已停止。"));
        }
        if outcome.context_overflow {
            return Some(self.fail("上下文溢出，目标已停止。"));
        }
        if outcome.stationarity_stopped {
            return Some(self.fail("检测到重复工具调用，目标已停止。"));
        }
        if outcome.user_interrupted {
            return Some(self.stop("用户中断，目标已停止。"));
        }
        if outcome.system_stopped {
            return Some(self.stop("系统停止（执行预算/终止），目标已停止。"));
        }
        // 预算刹车在验证前评估：超限时不再启动可能很长的验证命令。
        // 若目标其实已经达成，用户可提高预算后重开。
        if let Some(reason) = self.budget_stop_reason(cost_now_usd) {
            return Some(self.stop(reason));
        }
        self.iterations_done = self.iterations_done.saturating_add(1);
        self.last_edited_files = outcome.edited_files;
        self.last_activity = outcome.activity;
        self.phase = GoalPhase::Verifying;
        Some(GoalAction::Verify)
    }

    /// 验证命令返回后调用。
    pub fn on_verification(&mut self, result: VerifyResult, cost_now_usd: f64) -> GoalAction {
        if self.phase != GoalPhase::Verifying {
            return self.stop("目标状态不一致，已停止。");
        }
        self.last_verify = Some(result.clone());
        if result.success {
            self.phase = GoalPhase::Completed;
            self.last_failure_fingerprint = None;
            self.same_failure_rounds = 0;
            return GoalAction::Complete {
                notice: format!(
                    "目标完成：验证命令通过（{}/{} 轮，耗时 {}）。",
                    self.iterations_done,
                    self.spec.max_iterations,
                    format_duration(self.elapsed())
                ),
            };
        }

        // 无进展：验证失败且本轮既未修改文件、也没有任何工具活动，
        // 连续两轮即停。bash（sed -i/git apply/cargo fmt 等）算作活动，
        // 避免把非 write/edit 的合法修改误判为无进展。
        if self.last_edited_files == 0 && self.last_activity == 0 {
            self.no_progress_rounds = self.no_progress_rounds.saturating_add(1);
        } else {
            self.no_progress_rounds = 0;
        }
        if self.no_progress_rounds >= MAX_NO_PROGRESS_ROUNDS {
            return self.stop(format!(
                "连续 {} 轮既未修改文件也未执行命令且验证失败，目标已停止。",
                self.no_progress_rounds
            ));
        }

        // 同一个验证失败在连续两轮中完全复现，即使本轮有编辑/命令活动，
        // 也说明当前修改没有改变失败面；停止空转。
        let fingerprint = failure_fingerprint(&result);
        if self.last_failure_fingerprint.as_deref() == Some(fingerprint.as_str()) {
            self.same_failure_rounds = self.same_failure_rounds.saturating_add(1);
        } else {
            self.last_failure_fingerprint = Some(fingerprint);
            self.same_failure_rounds = 1;
        }
        if self.same_failure_rounds >= 2 {
            return self.stop("连续 2 轮验证失败且输出完全相同，目标已停止。");
        }

        if let Some(reason) = self.budget_stop_reason(cost_now_usd) {
            return self.stop(reason);
        }

        if self.checkpoint_due() {
            self.phase = GoalPhase::AwaitingCheckpoint;
            return GoalAction::Pause {
                notice: format!(
                    "目标第 {}/{} 轮验证未通过（{}）。输入 /goal continue 继续，或 /goal stop 停止。",
                    self.iterations_done,
                    self.spec.max_iterations,
                    result.failure_reason()
                ),
            };
        }

        self.phase = GoalPhase::Running;
        GoalAction::Continue {
            prompt: self.continue_prompt(&result),
        }
    }

    /// `/goal continue`：从 checkpoint 或用户暂停恢复，提交下一轮。
    pub fn continue_after_checkpoint(&mut self, cost_now_usd: f64) -> GoalAction {
        match &self.phase {
            GoalPhase::AwaitingCheckpoint | GoalPhase::Paused(_) => {}
            _ => {
                return GoalAction::Pause {
                    notice: "当前没有等待确认的目标。".to_string(),
                };
            }
        }
        if let Some(reason) = self.budget_stop_reason(cost_now_usd) {
            return self.stop(reason);
        }
        if self
            .last_verify
            .as_ref()
            .is_some_and(|result| result.success)
        {
            self.phase = GoalPhase::Completed;
            return GoalAction::Complete {
                notice: format!(
                    "目标完成：验证命令通过（{}/{} 轮）。",
                    self.iterations_done, self.spec.max_iterations
                ),
            };
        }
        self.phase = GoalPhase::Running;
        // 用户显式继续后重新给两次相同的失败机会。
        self.last_failure_fingerprint = None;
        self.same_failure_rounds = 0;
        let prompt = match self.last_verify.as_ref() {
            Some(result) => self.continue_prompt(result),
            None => format!(
                "[goal {}/{}] 继续推进目标：{}\n验证命令：{}\n请直接修改/验证；不要只解释，也不要自行宣布完成。",
                self.iterations_done.saturating_add(1),
                self.spec.max_iterations,
                self.spec.objective,
                self.spec.verify_command
            ),
        };
        GoalAction::Continue { prompt }
    }

    /// 用户输入 / 中断时暂停；终止态不会被覆盖。
    pub fn pause(&mut self, reason: impl Into<String>) {
        // 验证中也可以暂停：调用方会丢弃验证结果接收端，后台任务自行结束。
        if self.phase.is_active() {
            self.phase = GoalPhase::Paused(reason.into());
        }
    }

    pub fn stop(&mut self, reason: impl Into<String>) -> GoalAction {
        let reason = reason.into();
        self.phase = GoalPhase::Stopped(reason.clone());
        GoalAction::Stop { reason }
    }

    pub fn fail(&mut self, reason: impl Into<String>) -> GoalAction {
        let reason = reason.into();
        self.phase = GoalPhase::Failed(reason.clone());
        GoalAction::Stop { reason }
    }

    /// `/goal status` 的多行中文摘要。
    pub fn status_text(&self) -> String {
        let mut text = format!(
            "目标：{}\n验证命令：{}\n状态：{}\n轮次：{}/{}",
            self.spec.objective,
            self.spec.verify_command,
            self.phase_text(),
            self.iterations_done,
            self.spec.max_iterations
        );
        if let Some(result) = &self.last_verify {
            let verdict = if result.success {
                format!("通过（{}）", format_duration(result.duration))
            } else {
                format!(
                    "{}（{}）",
                    result.failure_reason(),
                    format_duration(result.duration)
                )
            };
            text.push_str(&format!("\n最近验证：{verdict}"));
        }
        text
    }

    /// footer 常驻的短状态。
    pub fn footer_status(&self) -> String {
        match &self.phase {
            GoalPhase::Running => {
                format!("goal {}/{}", self.iterations_done, self.spec.max_iterations)
            }
            GoalPhase::Verifying => format!(
                "goal {}/{} 验证中",
                self.iterations_done, self.spec.max_iterations
            ),
            GoalPhase::AwaitingCheckpoint | GoalPhase::Paused(_) => format!(
                "goal {}/{} 待确认",
                self.iterations_done, self.spec.max_iterations
            ),
            GoalPhase::Completed => "goal 完成".to_string(),
            GoalPhase::Stopped(_) => "goal 已停止".to_string(),
            GoalPhase::Failed(_) => "goal 失败".to_string(),
        }
    }

    /// `--json` 使用的结构化结果。
    pub fn report(&self) -> GoalReport {
        GoalReport {
            iterations: self.iterations_done,
            completed: matches!(self.phase, GoalPhase::Completed),
            stop_reason: match &self.phase {
                GoalPhase::Stopped(reason) | GoalPhase::Failed(reason) => Some(reason.clone()),
                _ => None,
            },
            last_exit_code: self
                .last_verify
                .as_ref()
                .and_then(|result| result.exit_code),
        }
    }

    fn phase_text(&self) -> String {
        match &self.phase {
            GoalPhase::Running => "运行中".to_string(),
            GoalPhase::Verifying => "验证中".to_string(),
            GoalPhase::AwaitingCheckpoint => "等待确认".to_string(),
            GoalPhase::Paused(reason) => format!("已暂停（{reason}）"),
            GoalPhase::Completed => "已完成".to_string(),
            GoalPhase::Stopped(reason) => format!("已停止（{reason}）"),
            GoalPhase::Failed(reason) => format!("失败（{reason}）"),
        }
    }

    fn checkpoint_due(&self) -> bool {
        self.spec.checkpoint_every > 0
            && self.iterations_done > 0
            && self
                .iterations_done
                .is_multiple_of(self.spec.checkpoint_every)
    }

    fn budget_stop_reason(&self, cost_now_usd: f64) -> Option<String> {
        if self.iterations_done >= self.spec.max_iterations {
            return Some(format!(
                "达到最大轮数 {}，验证仍未通过，目标已停止。",
                self.spec.max_iterations
            ));
        }
        if self.spec.max_duration_seconds > 0
            && self.elapsed().as_secs() >= self.spec.max_duration_seconds
        {
            return Some(format!(
                "目标总时长超过 {} 秒，已停止。",
                self.spec.max_duration_seconds
            ));
        }
        if let Some(limit) = self.spec.max_cost_usd {
            let spent = (cost_now_usd - self.cost_baseline_usd).max(0.0);
            if spent > limit {
                return Some(format!(
                    "目标费用 ${spent:.2} 超过上限 ${limit:.2}，已停止。"
                ));
            }
        }
        None
    }

    fn continue_prompt(&self, result: &VerifyResult) -> String {
        let tail = result.output_tail.trim();
        let tail = if tail.is_empty() {
            "（无输出）".to_string()
        } else {
            let (mut text, truncated) =
                crate::util::truncate::truncate_chars(tail, PROMPT_OUTPUT_CHARS);
            if truncated {
                text.push('…');
            }
            text
        };
        format!(
            "[goal {}/{}] 验证未通过（{}）。本轮修改文件数：{}。\n验证输出摘要：\n{}\n继续推进目标：{}\n请直接修改/验证；不要只解释，也不要自行宣布完成。",
            self.iterations_done.saturating_add(1),
            self.spec.max_iterations,
            result.failure_reason(),
            self.last_edited_files,
            tail,
            self.spec.objective
        )
    }

    fn elapsed(&self) -> Duration {
        self.started_at.elapsed()
    }

    #[cfg(test)]
    fn backdate(&mut self, duration: Duration) {
        self.started_at = Instant::now() - duration;
    }
}

fn format_duration(duration: Duration) -> String {
    let seconds = duration.as_secs();
    if seconds < 60 {
        format!("{seconds}s")
    } else if seconds < 3600 {
        format!("{}m{}s", seconds / 60, seconds % 60)
    } else {
        format!("{}h{}m", seconds / 3600, (seconds % 3600) / 60)
    }
}

/// 归一化验证输出中的时间/临时路径/地址/行号噪声，用于判断两轮失败是否
/// 是同一个卡点。保留错误码与测试名等实质内容。
fn normalize_failure_output(text: &str) -> String {
    static DURATION: OnceLock<Regex> = OnceLock::new();
    static ADDRESS: OnceLock<Regex> = OnceLock::new();
    static TIMESTAMP: OnceLock<Regex> = OnceLock::new();
    static LOCATION: OnceLock<Regex> = OnceLock::new();
    let duration = DURATION.get_or_init(|| {
        Regex::new(r"\b\d+(?:\.\d+)?\s*(?:ms|msec|millis|s|sec|secs|seconds)\b")
            .expect("valid duration regex")
    });
    let address =
        ADDRESS.get_or_init(|| Regex::new(r"\b0x[0-9a-fA-F]+\b").expect("valid address regex"));
    let timestamp = TIMESTAMP.get_or_init(|| {
        Regex::new(r"\b\d{4}-\d{2}-\d{2}[T ][0-9:.+-]+\b").expect("valid timestamp regex")
    });
    let location =
        LOCATION.get_or_init(|| Regex::new(r"(?P<path>[^\s:]+):\d+:\d+").expect("valid loc regex"));
    let temp_dir = std::env::temp_dir().to_string_lossy().to_string();
    let mut out = String::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let line = line.replace(&temp_dir, "<tmp>");
        let line = duration.replace_all(&line, "<dur>");
        let line = address.replace_all(&line, "<addr>");
        let line = timestamp.replace_all(&line, "<ts>");
        let line = location.replace_all(&line, "${path}:<loc>");
        out.push_str(&line.to_ascii_lowercase());
        out.push('\n');
    }
    out
}

fn failure_fingerprint(result: &VerifyResult) -> String {
    format!(
        "exit={:?}\n{}",
        result.exit_code,
        normalize_failure_output(&result.output_tail)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(max_iterations: u32, checkpoint_every: u32) -> GoalSpec {
        GoalSpec {
            objective: "修复测试".to_string(),
            verify_command: "cargo test".to_string(),
            max_iterations,
            checkpoint_every,
            max_cost_usd: None,
            max_duration_seconds: 0,
            verify_timeout_seconds: DEFAULT_VERIFY_TIMEOUT_SECONDS,
            shell_path: None,
        }
        .normalized()
    }

    fn failure() -> VerifyResult {
        VerifyResult {
            success: false,
            exit_code: Some(1),
            output_tail: "test failed".to_string(),
            duration: Duration::from_millis(120),
            timed_out: false,
        }
    }

    fn failure_with(output: impl Into<String>) -> VerifyResult {
        VerifyResult {
            output_tail: output.into(),
            ..failure()
        }
    }

    fn success() -> VerifyResult {
        VerifyResult {
            success: true,
            exit_code: Some(0),
            output_tail: "ok".to_string(),
            duration: Duration::from_millis(80),
            timed_out: false,
        }
    }

    #[test]
    fn completes_only_when_verification_passes() {
        let mut goal = GoalSupervisor::new(spec(20, 0), 0.0);
        let action = goal
            .on_turn_finished(
                TurnOutcome {
                    edited_files: 1,
                    ..Default::default()
                },
                0.0,
            )
            .expect("running goal verifies");
        assert_eq!(action, GoalAction::Verify);
        assert_eq!(*goal.phase(), GoalPhase::Verifying);
        assert!(matches!(
            goal.on_verification(success(), 0.0),
            GoalAction::Complete { .. }
        ));
        assert_eq!(*goal.phase(), GoalPhase::Completed);
    }

    #[test]
    fn pauses_at_checkpoint_and_continues() {
        let mut goal = GoalSupervisor::new(spec(5, 1), 0.0);
        assert_eq!(
            goal.on_turn_finished(
                TurnOutcome {
                    edited_files: 1,
                    ..Default::default()
                },
                0.0,
            ),
            Some(GoalAction::Verify)
        );
        let action = goal.on_verification(failure(), 0.0);
        let GoalAction::Pause { notice } = action else {
            panic!("expected pause, got {action:?}");
        };
        assert!(notice.contains("/goal continue"));
        assert!(matches!(goal.phase(), GoalPhase::AwaitingCheckpoint));
        let action = goal.continue_after_checkpoint(0.0);
        let GoalAction::Continue { prompt } = action else {
            panic!("expected continue, got {action:?}");
        };
        assert!(prompt.contains("[goal 2/5]"));
        assert_eq!(*goal.phase(), GoalPhase::Running);
    }

    #[test]
    fn stops_at_max_iterations() {
        let mut goal = GoalSupervisor::new(spec(2, 0), 0.0);
        for round in 0..2 {
            assert_eq!(
                goal.on_turn_finished(
                    TurnOutcome {
                        edited_files: 1,
                        ..Default::default()
                    },
                    0.0,
                ),
                Some(GoalAction::Verify)
            );
            let action = goal.on_verification(failure_with(format!("failure-{round}")), 0.0);
            if goal.iterations_done() == 2 {
                assert!(
                    matches!(&action, GoalAction::Stop { reason } if reason.contains("最大轮数")),
                    "expected iteration stop, got {action:?}"
                );
            } else {
                assert!(matches!(action, GoalAction::Continue { .. }));
            }
        }
        assert!(matches!(goal.phase(), GoalPhase::Stopped(_)));
    }

    #[test]
    fn stops_when_two_failed_rounds_make_no_edits() {
        let mut goal = GoalSupervisor::new(spec(5, 0), 0.0);
        assert_eq!(
            goal.on_turn_finished(
                TurnOutcome {
                    edited_files: 0,
                    ..Default::default()
                },
                0.0,
            ),
            Some(GoalAction::Verify)
        );
        assert!(matches!(
            goal.on_verification(failure(), 0.0),
            GoalAction::Continue { .. }
        ));
        assert_eq!(
            goal.on_turn_finished(
                TurnOutcome {
                    edited_files: 0,
                    ..Default::default()
                },
                0.0,
            ),
            Some(GoalAction::Verify)
        );
        let action = goal.on_verification(failure(), 0.0);
        assert!(
            matches!(&action, GoalAction::Stop { reason } if reason.contains("未修改文件")),
            "expected no-progress stop, got {action:?}"
        );
    }

    #[test]
    fn edits_reset_the_no_progress_counter() {
        let mut goal = GoalSupervisor::new(spec(5, 0), 0.0);
        for (round, edited) in [0, 1, 0].into_iter().enumerate() {
            assert_eq!(
                goal.on_turn_finished(
                    TurnOutcome {
                        edited_files: edited,
                        ..Default::default()
                    },
                    0.0
                ),
                Some(GoalAction::Verify)
            );
            let action = goal.on_verification(failure_with(format!("failure-{round}")), 0.0);
            if goal.iterations_done() < 3 {
                assert!(
                    matches!(action, GoalAction::Continue { .. }),
                    "round {} should continue, got {action:?}",
                    goal.iterations_done()
                );
            }
        }
    }

    #[test]
    fn activity_resets_the_no_progress_counter_without_edits() {
        let mut goal = GoalSupervisor::new(spec(5, 0), 0.0);

        // 第 1 轮完全无进展。
        assert_eq!(
            goal.on_turn_finished(TurnOutcome::default(), 0.0),
            Some(GoalAction::Verify)
        );
        assert!(matches!(
            goal.on_verification(failure_with("failure-1"), 0.0),
            GoalAction::Continue { .. }
        ));
        // 第 2 轮只执行了非验证命令（如 sed -i），即使没有 write/edit
        // 也必须重置无进展计数。
        assert_eq!(
            goal.on_turn_finished(
                TurnOutcome {
                    edited_files: 0,
                    activity: 1,
                    ..Default::default()
                },
                0.0
            ),
            Some(GoalAction::Verify)
        );
        assert!(matches!(
            goal.on_verification(failure_with("failure-2"), 0.0),
            GoalAction::Continue { .. }
        ));

        // 第 3、4 轮再次无进展；第 4 轮才是连续第 2 轮，应停止。
        for round in 0..2 {
            assert_eq!(
                goal.on_turn_finished(TurnOutcome::default(), 0.0),
                Some(GoalAction::Verify)
            );
            let action = goal.on_verification(failure_with(format!("failure-{}", round + 3)), 0.0);
            if goal.iterations_done() < 4 {
                assert!(
                    matches!(action, GoalAction::Continue { .. }),
                    "round {} should continue, got {action:?}",
                    goal.iterations_done()
                );
                continue;
            }
            assert!(
                matches!(&action, GoalAction::Stop { reason } if reason.contains("既未修改文件也未执行命令")),
                "expected no-progress stop, got {action:?}"
            );
        }
    }

    /// 预算刹车在验证前生效：即使验证本来会通过，也不再启动命令。
    /// 这是 D-22 的有界设计取舍，用户可提高预算后重开。
    #[test]
    fn over_budget_stops_without_running_verification() {
        let mut goal = GoalSupervisor::new(spec(5, 0), 0.0);
        goal.spec_mut_for_tests().max_cost_usd = Some(0.1);
        let action = goal
            .on_turn_finished(
                TurnOutcome {
                    edited_files: 1,
                    activity: 1,
                    ..Default::default()
                },
                1.0,
            )
            .expect("budget stop");
        assert!(
            matches!(&action, GoalAction::Stop { reason } if reason.contains("费用")),
            "expected cost stop, got {action:?}"
        );
        assert!(goal.phase().is_terminal());
        assert!(
            !goal.status_text().contains("最近验证"),
            "超预算时不应启动验证命令"
        );
    }

    #[test]
    fn identical_failures_stop_even_when_edits_happened() {
        let mut goal = GoalSupervisor::new(spec(5, 0), 0.0);
        for round in 0..2 {
            assert_eq!(
                goal.on_turn_finished(
                    TurnOutcome {
                        edited_files: 1,
                        activity: 1,
                        ..Default::default()
                    },
                    0.0
                ),
                Some(GoalAction::Verify)
            );
            let action = goal.on_verification(failure_with("same failure"), 0.0);
            if round == 0 {
                assert!(matches!(action, GoalAction::Continue { .. }));
            } else {
                assert!(
                    matches!(&action, GoalAction::Stop { reason } if reason.contains("输出完全相同")),
                    "expected identical-failure stop, got {action:?}"
                );
            }
        }
        assert!(matches!(goal.phase(), GoalPhase::Stopped(_)));
    }

    #[test]
    fn different_failure_output_keeps_goal_running() {
        let mut goal = GoalSupervisor::new(spec(5, 0), 0.0);
        for output in ["failure-one", "failure-two"] {
            assert_eq!(
                goal.on_turn_finished(
                    TurnOutcome {
                        edited_files: 1,
                        ..Default::default()
                    },
                    0.0
                ),
                Some(GoalAction::Verify)
            );
            assert!(matches!(
                goal.on_verification(failure_with(output), 0.0),
                GoalAction::Continue { .. }
            ));
        }
        assert_eq!(*goal.phase(), GoalPhase::Running);
    }

    #[test]
    fn failure_fingerprint_ignores_runtime_noise() {
        let path = std::env::temp_dir().join("fingerprint.rs");
        let first = format!(
            "error at {}:12:3 after 120ms addr 0xdeadbeef",
            path.display()
        );
        let second = format!("error at {}:99:8 after 3s addr 0x1234", path.display());
        assert_eq!(
            normalize_failure_output(&first),
            normalize_failure_output(&second)
        );
        assert_ne!(
            normalize_failure_output("E0308: mismatched types"),
            normalize_failure_output("E0309: other error")
        );
    }

    #[test]
    fn hard_failures_stop_the_goal() {
        for (outcome, needle) in [
            (
                TurnOutcome {
                    provider_error: true,
                    ..Default::default()
                },
                "供应商错误",
            ),
            (
                TurnOutcome {
                    context_overflow: true,
                    ..Default::default()
                },
                "上下文溢出",
            ),
            (
                TurnOutcome {
                    stationarity_stopped: true,
                    ..Default::default()
                },
                "重复工具调用",
            ),
            (
                TurnOutcome {
                    user_interrupted: true,
                    ..Default::default()
                },
                "用户中断",
            ),
            (
                TurnOutcome {
                    system_stopped: true,
                    ..Default::default()
                },
                "系统停止",
            ),
        ] {
            let mut goal = GoalSupervisor::new(spec(5, 0), 0.0);
            let action = goal
                .on_turn_finished(outcome, 0.0)
                .expect("hard failure returns stop");
            assert!(
                matches!(&action, GoalAction::Stop { reason } if reason.contains(needle)),
                "expected {needle}, got {action:?}"
            );
            assert!(goal.phase().is_terminal());
        }
    }

    #[test]
    fn cost_and_duration_brakes_stop_before_verification() {
        let mut goal = GoalSupervisor::new(spec(5, 0), 1.0);
        goal.spec_mut_for_tests().max_cost_usd = Some(0.5);
        // 超预算时不再启动验证命令，直接停止。
        let action = goal
            .on_turn_finished(
                TurnOutcome {
                    edited_files: 1,
                    ..Default::default()
                },
                2.0,
            )
            .expect("budget stop");
        assert!(
            matches!(&action, GoalAction::Stop { reason } if reason.contains("费用")),
            "expected cost stop, got {action:?}"
        );
        assert!(goal.phase().is_terminal());

        let mut goal = GoalSupervisor::new(spec(5, 0), 0.0);
        goal.spec_mut_for_tests().max_duration_seconds = 30;
        goal.backdate(Duration::from_secs(31));
        let action = goal
            .on_turn_finished(
                TurnOutcome {
                    edited_files: 1,
                    ..Default::default()
                },
                0.0,
            )
            .expect("duration stop");
        assert!(
            matches!(&action, GoalAction::Stop { reason } if reason.contains("时长")),
            "expected duration stop, got {action:?}"
        );
        assert!(goal.phase().is_terminal());
    }

    #[test]
    fn user_pause_then_continue_keeps_the_same_iteration() {
        let mut goal = GoalSupervisor::new(spec(5, 0), 0.0);
        goal.pause("用户输入");
        assert!(matches!(goal.phase(), GoalPhase::Paused(_)));
        let action = goal.continue_after_checkpoint(0.0);
        let GoalAction::Continue { prompt } = action else {
            panic!("expected continue, got {action:?}");
        };
        assert!(prompt.contains("[goal 1/5]"));
    }

    #[test]
    fn limits_from_settings_apply_defaults_and_clamps() {
        let mut settings = crate::settings::Settings::default();
        let limits = GoalLimits::from_settings(&settings);
        assert_eq!(limits.max_iterations, DEFAULT_MAX_ITERATIONS);
        assert_eq!(limits.checkpoint_every, 1);
        assert_eq!(limits.max_duration_seconds, DEFAULT_MAX_DURATION_SECONDS);
        assert_eq!(
            limits.verify_timeout_seconds,
            DEFAULT_VERIFY_TIMEOUT_SECONDS
        );

        settings.agent = Some(crate::settings::AgentLoopConfig {
            goal_max_iterations: Some(999),
            goal_checkpoint_every: Some(0),
            goal_max_cost_usd: Some(0.0),
            goal_max_duration_seconds: Some(0),
            goal_verify_timeout_seconds: Some(0),
            ..Default::default()
        });
        let limits = GoalLimits::from_settings(&settings);
        assert_eq!(limits.max_iterations, MAX_ITERATIONS_CAP);
        assert_eq!(limits.checkpoint_every, 0);
        assert_eq!(limits.max_cost_usd, None);
        assert_eq!(limits.max_duration_seconds, 0);
        assert_eq!(
            limits.verify_timeout_seconds,
            DEFAULT_VERIFY_TIMEOUT_SECONDS
        );
    }

    #[test]
    fn zero_iterations_falls_back_to_default_and_upper_cap_applies() {
        assert_eq!(
            spec(0, 0).max_iterations,
            DEFAULT_MAX_ITERATIONS,
            "0 轮应回退默认 28，而不是无界或 1"
        );
        let mut high = spec(999, 0);
        assert_eq!(high.max_iterations, MAX_ITERATIONS_CAP);
        high.max_iterations = 0;
        assert_eq!(high.normalized().max_iterations, DEFAULT_MAX_ITERATIONS);
    }

    // 测试辅助：允许修改预算而不重建 supervisor。
    impl GoalSupervisor {
        fn spec_mut_for_tests(&mut self) -> &mut GoalSpec {
            &mut self.spec
        }
    }
}
