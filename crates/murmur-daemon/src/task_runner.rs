#![forbid(unsafe_code)]

//! Native scheduled & condition-check task runner for `murmurd`.
//!
//! Periodically scans persisted native tasks and executes due ones across
//! `Shell`, `ModelPrompt`, `OrchestrateFile`, and `External` actions.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use murmur_core::{
    compute_next_run_ms, truncate_utf8, OrchestrateFileRequest, ScheduledTaskRecord,
    TaskActionKind, TaskOrbState, TaskTriggerKind, MURMUR_HDR_AGENT, MURMUR_HDR_ORCHESTRATOR,
    MURMUR_HDR_PARENT,
};
use tokio::sync::watch;
use tokio::time::interval;

use crate::orchestrator::signatures::resolve_workspace_root;
use crate::orchestrator::worker::run_orchestrate_file;
use crate::router::with_sanitized_header;
use crate::state::{now_epoch_ms, DaemonState};

const RUNNER_TICK_SECS: u64 = 2;
const OUTPUT_TRUNCATE_BYTES: usize = 2048;
pub(crate) const FALLBACK_RESCHEDULE_MS: i64 = 300_000;

/// A rejected schedule must never appear as an armed task with no due time.
pub(crate) fn initial_run_ms(
    trigger: TaskTriggerKind, expr: Option<&str>, delay: Option<u64>, now: i64,
) -> Result<i64, String> {
    if let Some(expr) = expr { return compute_next_run_ms(expr, now); }
    if trigger == TaskTriggerKind::Cron {
        return Err("cron tasks require a schedule".into());
    }
    i64::try_from(delay.unwrap_or(0)).ok()
        .and_then(|seconds| seconds.checked_mul(1_000))
        .and_then(|ms| now.checked_add(ms))
        .ok_or_else(|| "task delay out of range".into())
}

/// Spawn the background native task runner loop.
///
/// Wakes every 2 seconds, checks global pause and dispatches each job.
/// The worker revalidates the schedule under the same lock as deletion.
pub fn spawn_task_runner_task(
    state: Arc<DaemonState>,
    mut shutdown: watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = interval(Duration::from_secs(RUNNER_TICK_SECS));
        loop {
            tokio::select! {
                _ = shutdown.changed() => {
                    if *shutdown.borrow() {
                        break;
                    }
                }
                _ = ticker.tick() => {
                    let now_ms = now_epoch_ms();
                    // Keep external hook-observed timers and crons accurate even when native
                    // Murmur tasks are paused (host harnesses fire their own schedules).
                    state.reconcile_external_scheduled_tasks(now_ms);
                    if state.tasks_global_paused() {
                        continue;
                    }
                    let due: Vec<ScheduledTaskRecord> = state
                        .list_all_tasks()
                        .into_iter()
                        .filter(|t| {
                            !t.is_external
                                && t.state == TaskOrbState::Armed
                                && t.next_run_at_ms.is_some_and(|n| n <= now_ms)
                        })
                        .collect();

                    for task in due {
                        let state = Arc::clone(&state);
                        tokio::spawn(async move {
                            let _ = execute_task(state, &task.id, true).await;
                        });
                    }
                }
            }
        }
    })
}

/// Execute a single native scheduled task immediately by ID.
pub async fn execute_task_now(
    state: Arc<DaemonState>,
    task_id: &str,
) -> Result<ScheduledTaskRecord, String> {
    // A disconnected REST/MCP caller must not drop the future that owns
    // the running record. Explicit cancellation still uses task_runs.
    let id = task_id.to_owned();
    tokio::spawn(async move { execute_task(state, &id, false).await })
        .await.map_err(|_| "scheduled worker stopped unexpectedly".to_string())?
}

async fn execute_task(
    state: Arc<DaemonState>,
    task_id: &str,
    due_only: bool,
) -> Result<ScheduledTaskRecord, String> {
    let cancel = tokio_util::sync::CancellationToken::new();
    let (mut task, cwd) = {
        let mut runs = state.task_runs.lock().unwrap_or_else(|e| e.into_inner());
        let mut task = state.get_task(task_id).ok_or("task not found")?;
        if task.is_external {
            return Err("cannot execute external hook-observed task".to_string());
        }
        let now = now_epoch_ms();
        if task.state == TaskOrbState::Killed || runs.contains_key(task_id) {
            return Err("task stopped or already running".into());
        }
        if due_only && (state.tasks_global_paused() || task.state != TaskOrbState::Armed
            || task.next_run_at_ms.is_none_or(|due| due > now))
        {
            return Err("task is no longer due".into());
        }
        let cwd = match resolve_task_cwd(task.workspace.as_deref()) {
            Ok(path) => path,
            Err(message) => {
                if due_only {
                    task.state = TaskOrbState::Failed;
                    task.next_run_at_ms = None;
                    task.updated_at_ms = now;
                    task.last_ok = Some(false);
                    task.last_output = truncate_utf8(&message, OUTPUT_TRUNCATE_BYTES);
                    state.upsert_scheduled_task(&task, false);
                }
                return Err(message);
            }
        };
        runs.insert(task_id.to_owned(), cancel.clone());
        task.state = TaskOrbState::Running;
        task.run_count = task.run_count.saturating_add(1);
        task.last_run_at_ms = Some(now);
        task.updated_at_ms = now;
        state.upsert_scheduled_task(&task, true);
        (task, cwd)
    };

    // Dropping the command future also drops its process-group guard on Unix.
    let (ok, output) = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err("task cancelled".into()),
        result = execute_action(&state, &task, &cwd) => result,
    };

    let mut runs = state.task_runs.lock().unwrap_or_else(|e| e.into_inner());
    if cancel.is_cancelled() {
        return Err("task cancelled".into());
    }
    runs.remove(task_id);
    let latest = state.get_task(task_id).ok_or("task deleted")?;
    let finish_ms = now_epoch_ms();
    task.last_ok = Some(ok);
    task.last_output = truncate_utf8(&output, OUTPUT_TRUNCATE_BYTES);
    task.updated_at_ms = finish_ms;

    // Reload current state so an external Pause/Kill during execution is respected.
    if latest.state == TaskOrbState::Killed {
        task.state = latest.state;
        task.next_run_at_ms = latest.next_run_at_ms;
    } else if !task.ephemeral_oneshot && task.trigger_kind != TaskTriggerKind::OneShot {
        let next = task.cron_expr.as_deref().map_or_else(
            || Ok(finish_ms + FALLBACK_RESCHEDULE_MS),
            |expr| compute_next_run_ms(expr, finish_ms),
        );
        match next {
            Ok(at) => {
                task.next_run_at_ms = Some(at);
                task.state = if latest.state == TaskOrbState::Paused {
                    TaskOrbState::Paused
                } else {
                    TaskOrbState::Armed
                };
            }
            Err(reason) => {
                task.next_run_at_ms = None;
                task.state = TaskOrbState::Failed;
                task.last_output = reason;
            }
        }
    } else {
        task.next_run_at_ms = None;
        task.state = if ok {
            TaskOrbState::Done
        } else {
            TaskOrbState::Failed
        };
    }

    state.upsert_scheduled_task(&task, false);
    Ok(task)
}

async fn execute_action(
    state: &Arc<DaemonState>,
    task: &ScheduledTaskRecord,
    cwd: &Path,
) -> (bool, String) {
    let run_timeout = Duration::from_secs(task.timeout_secs.clamp(5, 1800));

    if task.trigger_kind == TaskTriggerKind::ConditionCheck {
        let check_cmd = task.check_cmd.as_deref().unwrap_or_default().trim();
        let (check_ok, check_out) = run_shell_command(check_cmd, cwd, run_timeout).await;
        if is_clean_condition_check(check_ok, &check_out, task.check_match_pattern.as_deref()) {
            let msg = if check_out.trim().is_empty() {
                "clean check (no action needed)".to_string()
            } else {
                check_out
            };
            (true, msg)
        } else {
            run_task_action(state, task, cwd, run_timeout, Some(&check_out)).await
        }
    } else {
        run_task_action(state, task, cwd, run_timeout, None).await
    }
}

fn resolve_task_cwd(workspace: Option<&str>) -> Result<PathBuf, String> {
    if let Some(ws) = workspace.map(str::trim).filter(|s| !s.is_empty()) {
        resolve_workspace_root(ws, false)
    } else {
        std::env::current_dir().map_err(|e| format!("failed to resolve current directory: {e}"))
    }
}

/// Returns `true` when a condition check passed and did not match the failure pattern,
/// allowing the runner to skip invoking the task action (saving model tokens).
fn is_clean_condition_check(
    exit_ok: bool,
    combined_output: &str,
    match_pattern: Option<&str>,
) -> bool {
    if !exit_ok {
        return false;
    }
    match match_pattern.map(str::trim).filter(|p| !p.is_empty()) {
        None => true,
        Some(pattern) => !combined_output
            .to_ascii_lowercase()
            .contains(&pattern.to_ascii_lowercase()),
    }
}

async fn run_task_action(
    state: &Arc<DaemonState>,
    task: &ScheduledTaskRecord,
    cwd: &Path,
    run_timeout: Duration,
    check_context: Option<&str>,
) -> (bool, String) {
    match task.action_kind {
        TaskActionKind::Shell => {
            let cmd = task.command.as_deref().unwrap_or_default();
            run_shell_command(cmd, cwd, run_timeout).await
        }
        TaskActionKind::ModelPrompt => {
            run_model_prompt(state, task, run_timeout, check_context).await
        }
        TaskActionKind::OrchestrateFile => {
            let workspace = task
                .workspace
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| cwd.display().to_string());
            let target = task.target_file.clone().unwrap_or_default();
            let spec = task.prompt.clone().unwrap_or_default();
            let req = OrchestrateFileRequest {
                workspace,
                target,
                spec,
                model: task.model.clone(),
                orchestrator: Some(task.orchestrator.clone()),
                parent_request_id: Some(task.id.clone()),
                agent_name: Some(task.name.clone()),
                ..Default::default()
            };
            let resp = run_orchestrate_file(Arc::clone(state), req).await;
            let detail = if resp.ok {
                format!(
                    "ok · {} attempts · {} lines written",
                    resp.attempts, resp.lines_written
                )
            } else {
                resp.error
                    .unwrap_or_else(|| format!("orchestrate_file failed: {}", resp.verify_output))
            };
            (resp.ok, detail)
        }
        TaskActionKind::External => (true, "external hook task (no-op)".to_string()),
    }
}

async fn run_shell_command(cmd: &str, cwd: &Path, run_timeout: Duration) -> (bool, String) {
    if cmd.trim().is_empty() {
        return (false, "empty shell command".to_string());
    }
    crate::orchestrator::worker::run_cmd_with_timeout(cmd, cwd, run_timeout.as_secs()).await
}

async fn run_model_prompt(
    state: &Arc<DaemonState>,
    task: &ScheduledTaskRecord,
    run_timeout: Duration,
    check_context: Option<&str>,
) -> (bool, String) {
    let model = match task.model.as_deref().map(str::trim) {
        Some(m) if !m.is_empty() && !m.eq_ignore_ascii_case("auto") => m.to_string(),
        _ => {
            let snap = state.current_snapshot().await;
            crate::mcp::select_auto_model(&snap)
                .unwrap_or_else(|| "auto".to_string())
        }
    };

    let mut prompt = task.prompt.clone().unwrap_or_default();
    if let Some(ctx) = check_context
        && !ctx.trim().is_empty()
    {
        prompt.push_str("\n\n# Condition check output\n");
        prompt.push_str(&truncate_utf8(ctx, OUTPUT_TRUNCATE_BYTES));
    }

    let body = serde_json::json!({
        "model": model,
        "messages": [
            {"role": "user", "content": prompt}
        ],
        "stream": false,
    });

    let url = format!("http://127.0.0.1:{}/v1/chat/completions", state.config.port);
    let client = reqwest::Client::new();
    let mut rb = client.post(&url).timeout(run_timeout).json(&body);
    rb = with_sanitized_header(
        rb,
        reqwest::header::HeaderName::from_static(MURMUR_HDR_ORCHESTRATOR),
        &task.orchestrator,
        128,
    );
    rb = with_sanitized_header(
        rb,
        reqwest::header::HeaderName::from_static(MURMUR_HDR_PARENT),
        &task.id,
        128,
    );
    rb = with_sanitized_header(
        rb,
        reqwest::header::HeaderName::from_static(MURMUR_HDR_AGENT),
        &task.name,
        128,
    );

    match rb.send().await {
        Ok(resp) => {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            if !status.is_success() {
                return (false, format!("loopback returned {status}: {text}"));
            }
            match serde_json::from_str::<serde_json::Value>(&text) {
                Ok(json) => {
                    let reply = json["choices"][0]["message"]["content"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string();
                    (true, reply)
                }
                Err(e) => (false, format!("invalid JSON from loopback: {e}")),
            }
        }
        Err(e) => (false, format!("model_prompt request failed: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creation_checks_schedule_and_delay_before_arming() {
        let next = |kind, expr, secs| initial_run_ms(kind, expr, secs, 123);
        assert!(next(TaskTriggerKind::Cron, None, None).is_err());
        assert!(next(TaskTriggerKind::Cron, Some("every Monday"), None).is_err());
        assert!(next(TaskTriggerKind::OneShot, None, Some(u64::MAX)).is_err());
        assert_eq!(next(TaskTriggerKind::OneShot, None, Some(3)), Ok(3123));
        assert_eq!(next(TaskTriggerKind::Cron, Some("5m"), None), Ok(300123));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn dropping_manual_request_does_not_strand_an_active_one_shot() {
        use murmur_core::{AppConfig, TelemetryCollector, TelemetryStore};
        use tokio::time::{sleep, timeout};
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(".git")).unwrap();
        let state = Arc::new(DaemonState::new(AppConfig::default(),
            TelemetryStore::open_in_memory().unwrap(), TelemetryCollector::new()));
        let task = ScheduledTaskRecord {
            id: "once".into(), name: "once".into(), trigger_kind: TaskTriggerKind::OneShot,
            workspace: Some(dir.path().display().to_string()),
            command: Some("touch started; sleep 0.2".into()),
            ephemeral_oneshot: false, ..Default::default()
        };
        state.upsert_scheduled_task(&task, false);
        let caller = tokio::spawn(execute_task_now(state.clone(), "once"));
        timeout(Duration::from_secs(5), async {
            while !dir.path().join("started").exists() { sleep(Duration::from_millis(5)).await; }
            caller.abort();
            while !state.get_task("once").unwrap().state.is_terminal() {
                sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        let finished = state.get_task("once").unwrap();
        assert_eq!(finished.state, TaskOrbState::Done);
        assert_eq!(finished.next_run_at_ms, None);
        assert!(!state.task_runs.lock().unwrap().contains_key("once"));
    }

    #[cfg(unix)]
    async fn cancel_running_cron(delete: bool) {
        use murmur_core::{AppConfig, TelemetryCollector, TelemetryStore};
        use tokio::time::{sleep, timeout};

        let dir = tempfile::tempdir().unwrap();
        // The workspace resolver walks up to the enclosing Git root, even under a
        // sandbox that exposes /tmp/.git. Keep shell marker files inside this test.
        std::fs::create_dir(dir.path().join(".git")).unwrap();
        let state = Arc::new(DaemonState::new(
            AppConfig::default(),
            TelemetryStore::open_in_memory().unwrap(),
            TelemetryCollector::new(),
        ));
        let task = ScheduledTaskRecord {
            id: "cancel-cron".into(),
            name: "test cancellation".into(),
            workspace: Some(dir.path().display().to_string()),
            command: Some("(touch started; sleep 0.5; touch escaped) & wait".into()),
            cron_expr: Some("*/5 * * * *".into()),
            next_run_at_ms: Some(now_epoch_ms() - 1),
            ..Default::default()
        };
        state.upsert_scheduled_task(&task, false);
        let worker = tokio::spawn(execute_task(state.clone(), "cancel-cron", true));
        // Wait for a real descendant to start, so this exercises cancellation during the action.
        timeout(Duration::from_secs(5), async {
            while !dir.path().join("started").exists() {
                sleep(Duration::from_millis(5)).await;
            }
        }).await.expect("shell child started");
        assert_eq!(state.get_task(&task.id).unwrap().state, TaskOrbState::Running);
        assert!(execute_task_now(state.clone(), &task.id).await.is_err());

        if delete {
            assert!(state.delete_task(&task.id));
        } else {
            state.set_task_state(&task.id, TaskOrbState::Killed).unwrap();
        }
        let result = timeout(Duration::from_secs(2), worker)
            .await.expect("worker stopped").expect("worker joined");
        assert_eq!(result.unwrap_err(), "task cancelled");
        assert!(state.task_runs.lock().unwrap().is_empty());
        sleep(Duration::from_millis(600)).await;
        assert!(!dir.path().join("escaped").exists(), "shell child outlived cancellation");
        assert!(execute_task(state.clone(), &task.id, true).await.is_err());
        if delete {
            assert!(state.get_task(&task.id).is_none(), "cancelled run recreated a deleted task");
        } else {
            let stopped = state.get_task(&task.id).unwrap();
            assert_eq!(stopped.state, TaskOrbState::Killed);
            assert_eq!(stopped.run_count, 1);
            assert!(stopped.next_run_at_ms.is_none());
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn deleting_running_cron_stops_its_children_and_never_recreates_the_task() {
        cancel_running_cron(true).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn killing_running_cron_stops_its_children_and_never_rearms_the_task() {
        cancel_running_cron(false).await;
    }

    #[tokio::test]
    async fn test_run_shell_command_pass_fail_and_empty() {
        let dir = std::env::temp_dir();
        let (ok, out) = run_shell_command("echo task-runner-ok", &dir, Duration::from_secs(5)).await;
        assert!(ok);
        assert!(out.contains("task-runner-ok"));

        let (ok2, out2) =
            run_shell_command("echo task-runner-err >&2; exit 3", &dir, Duration::from_secs(5))
                .await;
        assert!(!ok2);
        assert!(out2.contains("task-runner-err"));

        let (ok3, out3) = run_shell_command("   ", &dir, Duration::from_secs(5)).await;
        assert!(!ok3);
        assert!(out3.contains("empty"));
    }

    #[test]
    fn test_is_clean_condition_check() {
        assert!(is_clean_condition_check(true, "all good", None));
        assert!(is_clean_condition_check(true, "all good", Some("ERROR")));
        assert!(!is_clean_condition_check(true, "found Error in log", Some("error")));
        assert!(!is_clean_condition_check(false, "all good", None));
        assert!(!is_clean_condition_check(false, "all good", Some("ERROR")));
    }
}
