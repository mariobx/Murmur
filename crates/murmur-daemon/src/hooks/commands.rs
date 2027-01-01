//! Observe Antigravity background commands. RPC ids identify the original cards,
//! while vendor task paths identify later events, including after a restart.
use super::{DaemonState, Value};
use super::schedules::{self, Observation, structured_id, task_paths};
use murmur_core::{ScheduledTaskRecord, TaskActionKind, TaskOrbState, TaskTriggerKind};
use sha2::{Digest, Sha256};

pub(super) const STALE: &str = "No recent vendor activity";

fn path(id: &str) -> Option<&str> {
    task_paths(id).find(|candidate| *candidate == id)
}

fn text_of(result: &Value) -> Option<&str> {
    result.as_str().or_else(|| ["text", "output", "content", "message", "stdout"].iter()
        .find_map(|key| result.get(key)?.as_str()))
}

pub(super) fn handoff(result: &Value) -> Option<&str> {
    if let Some(id) = structured_id(result).and_then(path)
        && (result.get("task_id").is_some() || result.get("TaskId").is_some()
            || result.get("taskId").is_some() || result["background"] == true)
        && result["background"] != false
        && result["status"].as_str().and_then(TaskOrbState::parse).is_none_or(|s| !s.is_terminal())
    {
        return Some(id);
    }
    let text = text_of(result)?;
    let marker = "running as a background task with task id:";
    let start = text.to_ascii_lowercase().find(marker)? + marker.len();
    task_paths(&text[start..]).next()
}

pub(super) fn exit_line(line: &str) -> Option<TaskOrbState> {
    let code = line.trim().strip_prefix("Command exited with code ")?
        .trim_end_matches('.').parse::<i32>().ok()?;
    Some(if code == 0 { TaskOrbState::Done } else { TaskOrbState::Failed })
}

pub(super) fn exit_status(result: &Value) -> Option<TaskOrbState> {
    let text = text_of(result)?;
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let first = lines.next()?;
    exit_line(if first.starts_with("Duration: ") { lines.next()? } else { first })
}

pub(super) fn finish(state: &DaemonState, mut task: ScheduledTaskRecord, next: TaskOrbState, now_ms: i64) {
    task.state = next;
    task.updated_at_ms = now_ms;
    task.ephemeral_oneshot = true;
    task.last_ok = match next {
        TaskOrbState::Done => Some(true),
        TaskOrbState::Failed => Some(false),
        _ => None,
    };
    task.last_output = next.as_str().into();
    state.upsert_scheduled_task(&task, false);
}

fn status(word: &str) -> Option<TaskOrbState> {
    TaskOrbState::parse(word).filter(|s| *s == TaskOrbState::Running || s.is_terminal())
}

pub(super) fn notification(payload: &Value) -> Option<(&str, TaskOrbState)> {
    let input = payload.get("lastUserInput")?.as_str()?.trim();
    let lower = input.to_ascii_lowercase();
    let sender = payload.get("sender").and_then(Value::as_str);
    let marker = "sender=";
    let inline = if let Some(index) = lower.find(marker) {
        let start = index + marker.len();
        if input[..index].ends_with(|c: char| c.is_alphanumeric() || c == '_')
            || lower[start..].contains(marker)
        {
            return None;
        }
        let value = input[start..].trim_start_matches(['"', '\'', '<']);
        let token = value.split(['"', '\'', '>', ']', ')', ',', ' ', '\n', '\r', '\t']).next()?;
        Some(path(token)?)
    } else {
        None
    };
    if sender.zip(inline).is_some_and(|(a, b)| a != b) {
        return None;
    }
    let prefix = "task id \"";
    let header = lower.find(prefix).and_then(|i| {
        let start = i + prefix.len();
        let (field, suffix) = lower[start..].split_once('"')?;
        let canceled = suffix.starts_with(" was canceled with result:") || suffix.starts_with(" was cancelled with result:");
        if !canceled && !suffix.starts_with(" finished with result:") { return None; }
        Some((path(&input[start..start + field.len()])?, canceled))
    });
    // A prompt quoting a completion is not a lifecycle event. Only accept
    // the sender marker or a system-wrapped vendor completion.
    let remote = match sender.or(inline) {
        Some(id) => path(id)?,
        None if lower.starts_with("<system") || lower.starts_with("[system") => header?.0,
        None => return None,
    };
    if let Some((id, canceled)) = header {
        if id != remote { return None; }
        if canceled { return Some((remote, TaskOrbState::Killed)); }
    }
    if lower.contains("background command is still running") && header.is_none() {
        return Some((remote, TaskOrbState::Running));
    }
    if let Some((_, tail)) = lower.split_once("command exited with code ") {
        let code = tail.split(|c: char| !c.is_ascii_digit() && c != '-').next()?.parse::<i64>().ok()?;
        return Some((remote, if code == 0 { TaskOrbState::Done } else { TaskOrbState::Failed }));
    }
    header.map(|_| (remote, TaskOrbState::Done))
}

fn confirmed_kill(result: &Value, remote: &str) -> bool {
    if schedules::failed(result) || structured_id(result).is_some_and(|id| id != remote)
        || result["killed"] == false || result["deleted"] == false
    {
        return false;
    }
    if let Some(current) = result.get("status").or_else(|| result.get("Status"))
        .and_then(Value::as_str).and_then(status)
    {
        return current == TaskOrbState::Killed;
    }
    if let Some(text) = text_of(result) {
        return schedules::confirmed_delete(&Value::String(text.into()), remote);
    }
    result == true || ["killed", "deleted", "ok", "success"].iter().any(|k| result[*k] == true)
}

impl Observation<'_> {
    pub(super) fn in_scope(&self, t: &ScheduledTaskRecord) -> bool {
        t.is_external && t.orchestrator == self.orchestrator
            && t.workspace.as_deref() == self.workspace
            && t.parent_request_id.as_deref() == self.parent
            && t.id.split('-').nth(2) == Some(self.scope)
    }

    // Caller holds task_runs, just like schedule updates and task deletion.
    pub(super) fn command_update(&self, state: &DaemonState, remote: &str, next: TaskOrbState) {
        let mut task = match state.external_command(self.scope, remote) {
            Some(t) if self.in_scope(&t)
                && (t.state == TaskOrbState::Running || t.last_output == STALE) => t,
            None if next == TaskOrbState::Running
                && state.get_task(&schedules::task_id(self.scope, remote)).is_none() => {
                // Recreate only on fresh running evidence. Never copy log contents
                // or command output into the name, and never execute the command.
                ScheduledTaskRecord {
                    id: format!("ext-cmd-{}-recovered-{:x}", self.scope, Sha256::digest(remote)),
                    name: format!("Background {}", remote.rsplit('/').next().unwrap_or(remote)),
                    orchestrator: self.orchestrator.into(),
                    workspace: self.workspace.map(str::to_owned),
                    parent_request_id: self.parent.map(str::to_owned),
                    vendor_task_id: Some(remote.to_owned()),
                    trigger_kind: TaskTriggerKind::OneShot,
                    action_kind: TaskActionKind::Shell,
                    is_external: true,
                    ephemeral_oneshot: true,
                    run_count: 1,
                    timeout_secs: 0,
                    created_at_ms: self.now_ms,
                    last_run_at_ms: Some(self.now_ms),
                    ..Default::default()
                }
            }
            _ => return,
        };
        if next.is_terminal() {
            finish(state, task, next, self.now_ms);
            return;
        }
        task.updated_at_ms = self.now_ms;
        task.state = next;
        task.last_ok = None;
        task.last_output = "background".into();
        state.upsert_scheduled_task(&task, true);
    }

    pub(super) fn manage_commands(&self, state: &DaemonState, input: &Value, result: &Value, payload: &Value) {
        let Some(action) = input.get("Action").and_then(Value::as_str) else { return };
        if schedules::failed(payload) {
            return;
        }
        let requested = structured_id(input).and_then(path);
        let _guard = state.task_runs.lock().unwrap_or_else(|e| e.into_inner());
        if action.eq_ignore_ascii_case("kill") {
            if let Some(remote) = requested && confirmed_kill(result, remote) {
                self.command_update(state, remote, TaskOrbState::Killed);
            }
            return;
        }
        let list = action.eq_ignore_ascii_case("list");
        if !list && (!action.eq_ignore_ascii_case("status") || requested.is_none()) {
            return;
        }
        let update = |remote: &str, next| {
            if list || Some(remote) == requested {
                self.command_update(state, remote, next);
            }
        };
        let rows = result.as_array().or_else(|| result.get("tasks")?.as_array());
        for row in rows.map(Vec::as_slice).unwrap_or_else(|| std::slice::from_ref(result)) {
            if row["error"].as_str().is_some_and(|e| !e.is_empty())
                || row["ok"] == false || row["success"] == false || row["isError"] == true
            {
                continue;
            }
            let id = structured_id(row).or(if list { None } else { requested });
            if let Some(next) = row.get("Status").or_else(|| row.get("status"))
                .and_then(Value::as_str).and_then(status)
            {
                if let Some(remote) = id.and_then(path) {
                    update(remote, next);
                }
            } else if let Some(text) = text_of(row) {
                // Consume at most one Status field per task header. In particular,
                // status-looking text in the trailing Log is just command output.
                let mut current = id.and_then(path);
                for line in text.lines().map(str::trim) {
                    let lower = line.to_ascii_lowercase();
                    if lower.starts_with("log:") {
                        if !list {
                            break;
                        }
                        current = None;
                        continue;
                    }
                    if lower.starts_with("command:") {
                        continue;
                    }
                    if let Some(remote) = task_paths(line).next() {
                        current = Some(remote);
                    }
                    if let Some((_, field)) = lower.split_once("status:")
                        && let Some(remote) = current.take()
                        && let Some(next) = field.split_whitespace().next().and_then(status)
                    {
                        update(remote, next);
                        if !list {
                            break;
                        }
                    }
                }
            }
        }
    }
}
