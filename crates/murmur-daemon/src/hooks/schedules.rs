//! Mirror vendor-owned schedules only after the vendor has confirmed the operation.
//! The tool call ID identifies the RPC, never the remote task.

use super::{DaemonState, Value, non_empty_str, truncate_utf8};
use murmur_core::{ScheduledTaskRecord, TaskActionKind, TaskOrbState, TaskTriggerKind};
use sha2::{Digest, Sha256};

fn session(payload: &Value) -> Option<String> {
    ["session_id", "sessionId", "conversation_id", "conversationId"]
        .iter()
        .find_map(|key| non_empty_str(payload.get(key)))
}

pub(super) fn has_session(payload: &Value) -> bool {
    session(payload).is_some()
}

pub(super) fn scope_key(orchestrator: &str, workspace: Option<&str>, payload: &Value) -> String {
    let session = session(payload);
    // Frame fields explicitly. Two checkouts may have the same basename and orchestrator label.
    let fields = serde_json::json!([orchestrator, workspace, session]);
    format!("{:x}", Sha256::digest(fields.to_string()))
}

pub(super) fn task_id(scope: &str, remote_id: &str) -> String {
    // Keep the persisted task ID usable in a single URL segment, even for path-like vendor IDs.
    format!("ext-sched-{scope}-{:x}", Sha256::digest(remote_id))
}

pub(super) fn is_schedule_tool(tool: &str) -> bool {
    matches!(tool, "schedule" | "manage_task" | "CronCreate" | "CronDelete")
}

pub(super) fn failed(value: &Value) -> bool {
    value.get("error").is_some_and(|e| {
        !e.is_null() && e != false && !e.as_str().is_some_and(|s| s.trim().is_empty())
    }) || value.get("is_error") == Some(&Value::Bool(true))
        || value.get("isError") == Some(&Value::Bool(true))
        || ["success", "ok"].iter().any(|k| value.get(k) == Some(&Value::Bool(false)))
        || matches!(value.get("status").and_then(Value::as_str), Some("failed" | "error" | "denied"))
}

pub(super) fn structured_id(value: &Value) -> Option<&str> {
    ["TaskId", "task_id", "taskId", "id"].iter().find_map(|key| {
        value.get(key)?.as_str().map(str::trim).filter(|s| !s.is_empty())
    })
}

// Antigravity 1.6.4 returns human-readable text containing a conversation-scoped task path.
// Accept the nested system-generated form as a distinct identity, never just the last component.
pub(super) fn task_paths(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '-' | '_' | '/' | '.'))
        .map(|s| s.trim_end_matches('.'))
        .filter(|s| {
            let Some((conversation, path)) = s.split_once('/') else { return false };
            let path = path.strip_prefix(".system_generated/tasks/").unwrap_or(path);
            !conversation.is_empty() && path.strip_prefix("task-").is_some_and(|n| {
                !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit())
            })
        })
}

fn response_id(result: &Value) -> Option<&str> {
    if let Some(id) = structured_id(result) {
        return Some(id);
    }
    let text = result.as_str()?.trim();
    let first_line = text.lines().next()?.to_ascii_lowercase();
    if first_line.split(|c: char| !c.is_ascii_alphabetic())
        .any(|word| matches!(word, "error" | "failed" | "denied" | "unable" | "not"))
    {
        return None;
    }
    let mut ids = task_paths(text);
    let first = ids.next()?;
    ids.all(|id| id == first).then_some(first)
}

pub(super) fn confirmed_delete(result: &Value, requested: &str) -> bool {
    if let Some(text) = result.as_str() {
        if task_paths(text).any(|id| id != requested) {
            return false;
        }
        let lower = text.to_ascii_lowercase();
        let mut words = lower.split(|c: char| !c.is_ascii_alphabetic());
        return !words.clone().any(|w| matches!(w, "error" | "failed" | "not" | "unable" | "denied"))
            && words.any(|w| matches!(w, "killed" | "deleted" | "cancelled" | "canceled" | "terminated"));
    }
    if ["killed", "deleted"].iter().any(|k| result.get(k) == Some(&Value::Bool(false))) {
        return false;
    }
    if let Some(id) = structured_id(result) {
        return id == requested;
    }
    result == true || ["success", "ok", "deleted", "killed"].iter().any(|k| result.get(k) == Some(&Value::Bool(true)))
}

pub(super) struct Observation<'a> {
    pub orchestrator: &'a str,
    pub workspace: Option<&'a str>,
    pub parent: Option<&'a str>,
    pub scope: &'a str,
    pub now_ms: i64,
}

impl Observation<'_> {
    pub fn apply(&self, state: &DaemonState, tool: &str, input: &Value, result: &Value, payload: &Value) {
        if failed(payload) || failed(result) {
            return;
        }
        let deleting = match tool {
            "schedule" | "CronCreate" => false,
            "CronDelete" => true,
            "manage_task" if input.get("Action").and_then(Value::as_str)
                .is_some_and(|action| action.eq_ignore_ascii_case("kill")) => true,
            _ => return,
        };
        if deleting {
            let Some(remote) = structured_id(input) else { return };
            if !confirmed_delete(result, remote) {
                return;
            }
            let id = task_id(self.scope, remote);
            let _guard = state.task_runs.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(mut task) = state.get_task(&id)
                && task.is_external
                && task.orchestrator == self.orchestrator
                && task.workspace.as_deref() == self.workspace
                && task.state != TaskOrbState::Killed
            {
                task.state = TaskOrbState::Killed;
                task.next_run_at_ms = None;
                task.updated_at_ms = self.now_ms;
                state.upsert_scheduled_task(&task, false);
            }
            return;
        }
        let Some(remote) = response_id(result) else { return };
        let id = task_id(self.scope, remote);
        let cron_expr = non_empty_str(input.get("CronExpression").or_else(|| input.get("cron")));
        let duration = input.get("DurationSeconds").and_then(Value::as_u64);
        let next_run_at_ms = if let Some(expr) = &cron_expr {
            murmur_core::compute_next_run_ms(expr, self.now_ms).ok()
        } else {
            duration.and_then(|d| i64::try_from(d).ok()?.checked_mul(1_000))
                .and_then(|ms| self.now_ms.checked_add(ms))
        };
        // An incomplete event with no usable trigger cannot produce an indefinite Armed card.
        if next_run_at_ms.is_none() {
            return;
        }
        let recurring = cron_expr.is_some()
            && input.get("recurring").or_else(|| result.get("recurring")) != Some(&Value::Bool(false));
        let prompt = non_empty_str(input.get("Prompt").or_else(|| input.get("prompt")));
        let name = prompt.as_deref().and_then(|s| s.lines().next())
            .map(|line| truncate_utf8(line.trim(), 48))
            .unwrap_or_else(|| if recurring { "External Cron" } else { "External Timer" }.to_string());
        let task = ScheduledTaskRecord {
            id,
            name,
            orchestrator: self.orchestrator.to_string(),
            workspace: self.workspace.map(str::to_owned),
            parent_request_id: self.parent.map(str::to_owned),
            trigger_kind: if recurring { TaskTriggerKind::Cron } else { TaskTriggerKind::OneShot },
            action_kind: TaskActionKind::External,
            state: TaskOrbState::Armed,
            is_external: true,
            ephemeral_oneshot: !recurring,
            cron_expr,
            prompt,
            timeout_secs: duration.unwrap_or(60),
            next_run_at_ms,
            created_at_ms: self.now_ms,
            updated_at_ms: self.now_ms,
            ..Default::default()
        };
        let _guard = state.task_runs.lock().unwrap_or_else(|e| e.into_inner());
        // A duplicate PostToolUse must not reset heartbeat counters or revive a killed task.
        if state.get_task(&task.id).is_none() {
            state.upsert_scheduled_task(&task, true);
        }
    }
}
