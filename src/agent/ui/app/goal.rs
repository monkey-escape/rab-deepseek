//! TUI 侧 Goal Supervisor 接线：命令处理、验证任务轮询、状态展示。

use super::App;
use crate::agent::goal::{
    GoalAction, GoalLimits, GoalSpec, GoalSupervisor, TurnOutcome, VerifyResult,
};
use crate::agent::goal_runner::run_verification;
use crate::extension::CommandResult;

/// `/goal start` 后立即提交首轮可见 prompt。
pub(crate) fn start_goal(app: &mut App, spec: GoalSpec) {
    if app.goal.as_ref().is_some_and(GoalSupervisor::is_active) {
        super::show_status(app, "已有进行中的目标；先 /goal stop。".to_string());
        return;
    }
    if app.is_streaming {
        super::show_status(app, "当前回合进行中；结束后再 /goal start。".to_string());
        return;
    }
    if app.pending_submit.is_some() {
        super::show_status(
            app,
            "有尚未发送的消息；发送完成后再 /goal start。".to_string(),
        );
        return;
    }
    if !app.pending_images.is_empty() {
        super::show_status(
            app,
            "目标模式不支持待发送图片；请先发送或 /image clear 后再启动。".to_string(),
        );
        return;
    }
    let goal = GoalSupervisor::new(spec, current_cost(app));
    let prompt = goal.initial_prompt();
    app.goal = Some(goal);
    abort_verification(app);
    app.pending_goal_outcome = None;
    app.goal_submission = true;
    app.pending_submit = Some(prompt);
    refresh_goal_status(app);
    super::show_status(app, "目标已启动（第 1 轮）。".to_string());
}

pub(crate) fn handle_goal_command(app: &mut App, result: CommandResult) {
    match result {
        CommandResult::GoalStart {
            objective,
            verify_command,
            max_iterations,
            checkpoint_every,
            max_cost_usd,
            max_duration_seconds,
            verify_timeout_seconds,
        } => {
            let mut limits = GoalLimits::from_settings(&app.settings);
            if let Some(value) = max_iterations {
                limits.max_iterations = value;
            }
            if let Some(value) = checkpoint_every {
                limits.checkpoint_every = value;
            }
            if let Some(value) = max_cost_usd {
                limits.max_cost_usd = Some(value);
            }
            if let Some(value) = max_duration_seconds {
                limits.max_duration_seconds = value;
            }
            if let Some(value) = verify_timeout_seconds {
                limits.verify_timeout_seconds = value;
            }
            let spec = GoalSpec::from_limits(objective, verify_command, limits)
                .with_shell_path(app.settings.shell_path.clone());
            start_goal(app, spec);
        }
        CommandResult::GoalStatus => {
            let text = app
                .goal
                .as_ref()
                .map(GoalSupervisor::status_text)
                .unwrap_or_else(|| "当前没有目标。".to_string());
            super::show_status(app, text);
        }
        CommandResult::GoalContinue => {
            if app.is_streaming {
                super::show_status(app, "当前回合进行中；结束后再 /goal continue。".to_string());
                return;
            }
            if app.pending_submit.is_some() {
                super::show_status(
                    app,
                    "有尚未发送的消息；发送完成后再 /goal continue。".to_string(),
                );
                return;
            }
            let cost = current_cost(app);
            let action = app
                .goal
                .as_mut()
                .map(|goal| goal.continue_after_checkpoint(cost));
            match action {
                Some(action) => apply_goal_action(app, action),
                None => super::show_status(app, "当前没有目标。".to_string()),
            }
        }
        CommandResult::GoalStop => {
            let action = app.goal.as_mut().map(|goal| goal.stop("用户停止。"));
            match action {
                Some(action) => apply_goal_action(app, action),
                None => super::show_status(app, "当前没有目标。".to_string()),
            }
        }
        _ => {}
    }
}

/// 主循环调用：只在没有其它续跑/压缩任务时推进 goal。
/// 返回是否产生了需要重绘的状态变化。
pub(crate) fn handle_goal_step(app: &mut App) -> bool {
    if app.is_streaming
        || app.pending_submit.is_some()
        || app.pending_stop_gate.is_some()
        || app.pending_overflow_compact
        || app.pending_auto_compact
        || app.pending_compact.is_some()
    {
        return false;
    }

    // 1) 验证任务结果
    if app.goal_verify_rx.is_some() {
        let received = app.goal_verify_rx.as_mut().map(|rx| rx.try_recv());
        match received {
            Some(Ok(result)) => {
                app.goal_verify_rx = None;
                // 任务已完成，句柄只需丢弃。
                app.goal_verify_handle = None;
                let cost = current_cost(app);
                let action = app
                    .goal
                    .as_mut()
                    .map(|goal| goal.on_verification(result, cost));
                if let Some(action) = action {
                    apply_goal_action(app, action);
                }
                return true;
            }
            Some(Err(tokio::sync::oneshot::error::TryRecvError::Empty)) => return false,
            Some(Err(tokio::sync::oneshot::error::TryRecvError::Closed)) => {
                abort_verification(app);
                let action = app
                    .goal
                    .as_mut()
                    .map(|goal| goal.fail("验证任务异常结束，目标已停止。"));
                if let Some(action) = action {
                    apply_goal_action(app, action);
                }
                return true;
            }
            None => {}
        }
    }

    // 2) 本轮结束 → 启动验证
    let Some(outcome) = app.pending_goal_outcome.take() else {
        return false;
    };
    let cost = current_cost(app);
    let action = app
        .goal
        .as_mut()
        .and_then(|goal| goal.on_turn_finished(outcome, cost));
    let Some(action) = action else {
        return false;
    };
    apply_goal_action(app, action);
    true
}

/// AgentEnd 时记录本轮回合结果；只有活跃目标才保留。
pub(crate) fn record_turn_outcome(app: &mut App, outcome: TurnOutcome) {
    if app.goal.as_ref().is_some_and(GoalSupervisor::is_active) {
        app.pending_goal_outcome = Some(outcome);
    }
}

/// 用户输入 / 中断 / `/stop`：暂停目标，绝不自动续跑。
pub(crate) fn pause_goal(app: &mut App, reason: &str) {
    let Some(goal) = app.goal.as_mut() else {
        return;
    };
    if !goal.is_active() {
        return;
    }
    goal.pause(reason);
    abort_verification(app);
    app.pending_goal_outcome = None;
    cancel_queued_goal_prompt(app);
    refresh_goal_status(app);
    super::show_status(
        app,
        format!("目标已暂停（{reason}）；输入 /goal continue 恢复，或 /goal stop 停止。"),
    );
}

/// `/new`、切换/导入会话时清空目标（v1 不持久化）。
pub(crate) fn clear_goal(app: &mut App) {
    app.goal = None;
    abort_verification(app);
    app.goal_submission = false;
    app.pending_goal_outcome = None;
    app.footer_provider
        .borrow_mut()
        .set_extension_status("goal", None);
}

fn apply_goal_action(app: &mut App, action: GoalAction) {
    match action {
        GoalAction::Verify => spawn_verification(app),
        GoalAction::Continue { prompt } => {
            app.goal_submission = true;
            app.pending_submit = Some(prompt);
            refresh_goal_status(app);
        }
        GoalAction::Pause { notice } | GoalAction::Complete { notice } => {
            super::show_status(app, notice);
            refresh_goal_status(app);
        }
        GoalAction::Stop { reason } => {
            abort_verification(app);
            cancel_queued_goal_prompt(app);
            super::show_status(app, reason);
            refresh_goal_status(app);
        }
    }
}

/// 取消尚未被主循环消费的 goal 续跑提示；普通用户消息不受影响。
fn cancel_queued_goal_prompt(app: &mut App) {
    if app.goal_submission {
        app.goal_submission = false;
        app.pending_submit = None;
    }
}

fn spawn_verification(app: &mut App) {
    let Some(goal) = app.goal.as_ref() else {
        return;
    };
    let command = goal.spec().verify_command.clone();
    let timeout = goal.spec().verify_timeout();
    let shell_path = goal.spec().shell_path.clone();
    let cwd = app.cwd.clone();
    abort_verification(app);
    let (tx, rx) = tokio::sync::oneshot::channel::<VerifyResult>();
    let handle = tokio::spawn(async move {
        let result = run_verification(&command, &cwd, timeout, shell_path.as_deref()).await;
        let _ = tx.send(result);
    });
    app.goal_verify_rx = Some(rx);
    app.goal_verify_handle = Some(handle);
    refresh_goal_status(app);
    super::show_status(app, "目标验证中…".to_string());
}

/// 中止验证任务并清理接收端；任务 future 被 drop 时 runner 的
/// `ProcessGroupGuard` 会杀掉整个进程组。
fn abort_verification(app: &mut App) {
    if let Some(handle) = app.goal_verify_handle.take() {
        handle.abort();
    }
    app.goal_verify_rx = None;
}

fn refresh_goal_status(app: &mut App) {
    let status = app.goal.as_ref().map(GoalSupervisor::footer_status);
    app.footer_provider
        .borrow_mut()
        .set_extension_status("goal", status.as_deref());
}

fn current_cost(app: &App) -> f64 {
    app.session
        .as_ref()
        .map(|session| session.session().total_cost())
        .unwrap_or(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn goal_limits_override_order_keeps_explicit_zero() {
        let mut limits = GoalLimits {
            max_iterations: 20,
            checkpoint_every: 1,
            max_cost_usd: Some(2.0),
            max_duration_seconds: 3600,
            verify_timeout_seconds: 900,
        };
        // 命令显式 0 表示“无中间 checkpoint / 不限时长”，不能被默认值覆盖。
        limits.checkpoint_every = 0;
        limits.max_duration_seconds = 0;
        let spec = GoalSpec::from_limits("修复", "cargo test", limits.clone());
        assert_eq!(spec.checkpoint_every, 0);
        assert_eq!(spec.max_duration_seconds, 0);
        assert_eq!(spec.max_cost_usd, Some(2.0));
    }
}
