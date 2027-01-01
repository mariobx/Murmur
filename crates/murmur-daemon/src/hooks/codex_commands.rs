//! Codex can yield an exec session before the command exits. The eventual
//! commandExecution item has the original exec ID even when no matching
//! PostToolUse arrives. Check these items independently of GUI subscribers.
use super::*;
use murmur_core::{ScheduledTaskRecord, TaskOrbState};
use std::collections::HashMap;
use std::time::Duration;

type Turn = (String, Option<String>);
type Batch = HashMap<String, (String, i64)>; // exec ID -> (orb ID, creation time)
pub(crate) type Pending = HashMap<Turn, Batch>;

fn running(task: &ScheduledTaskRecord) -> bool {
    task.is_external && task.ephemeral_oneshot
        && task.state == TaskOrbState::Running && task.vendor_task_id.is_none()
        && task.last_output != "background"
}

// Called only for local, non-delegated Codex hooks with agent control on.
pub(super) fn watch(state: &Arc<DaemonState>, payload: &Value) {
    if !payload_event_name(payload).eq_ignore_ascii_case("PreToolUse")
        || !is_shell_tool(&payload_tool_name(payload)) { return; }
    let uuid = |key: &str| payload[key].as_str().filter(|id| output::thread_id(id));
    let (Some(owner), Some(exec)) = (uuid("session_id"),
        payload["tool_use_id"].as_str().filter(|id| id.strip_prefix("exec-").is_some_and(output::thread_id)))
    else { return };
    // A metadata-only bridge can omit the turn. Never reinterpret a malformed ID.
    let turn = if payload["turn_id"].is_null() { None }
        else if let Some(id) = uuid("turn_id") { Some(id.to_owned()) } else { return };
    let thread = if payload["agent_id"].is_null() { owner }
        else if let Some(child) = uuid("agent_id") { child } else { return };
    let workspace = extract_workspace_from_payload(payload);
    let orchestrator = compose_orchestrator_id("Codex", workspace.as_deref(), None);
    let path = extract_workspace_path_from_payload(payload);
    let scope = schedules::scope_key(&orchestrator, path.as_deref(), payload);
    let id = format!("ext-cmd-{scope}-{exec}");
    let Some(task) = state.get_task(&id) else { return };
    if !running(&task) { return; }

    let key = (thread.to_owned(), turn);
    {
        let Ok(mut pending) = state.codex_commands.lock() else { return };
        if pending.len() >= 32 && !pending.contains_key(&key) { return; }
        let batch = pending.entry(key.clone()).or_default();
        // thread/items/read accepts up to 100 IDs at once.
        if batch.len() >= 100 || batch.contains_key(exec) { return; }
        batch.insert(exec.to_owned(), (id, task.created_at_ms));
        if batch.len() > 1 { return; }
    }
    let weak = Arc::downgrade(state);
    tokio::spawn(async move {
        let mut delay = 1;
        let mut unavailable = 0;
        loop {
            // Normal foreground commands finish via hooks without any RPC.
            tokio::time::sleep(Duration::from_secs(delay)).await;
            let Some(state) = weak.upgrade() else { break };
            let Some(batch) = active(&state, &key) else { break };
            let ids: Vec<_> = batch.keys().cloned().collect();
            let results = crate::agents::codex_command_results(&key.0, key.1.as_deref(), &ids).await;
            delay = (delay * 2).min(8);
            if let Some(results) = results {
                unavailable = 0;
                if !results.is_empty() {
                    finish(&state, &batch, results);
                    delay = 1;
                }
            } else {
                // A closed chat or older server may never answer this RPC.
                // Leave the orbs to normal hooks. Missing evidence isn't an exit.
                unavailable += 1;
                if unavailable >= 6 {
                    if let Ok(mut pending) = state.codex_commands.lock() {
                        pending.remove(&key);
                    }
                    break;
                }
            }
        }
    });
}

fn active(state: &DaemonState, key: &Turn) -> Option<Batch> {
    let mut pending = state.codex_commands.lock().ok()?;
    let batch = pending.get_mut(key)?;
    if state.agents.is_on() {
        batch.retain(|_, (id, created)| state.get_task(id).is_some_and(|t| t.created_at_ms == *created && running(&t)));
        if !batch.is_empty() { return Some(batch.clone()); }
    }
    pending.remove(key);
    None
}

fn finish(state: &DaemonState, batch: &Batch, results: Vec<(String, bool)>) {
    // Recheck after the RPC under the same lock as PostToolUse and deletion.
    let _guard = state.task_runs.lock().unwrap_or_else(|e| e.into_inner());
    if !state.agents.is_on() { return; }
    for (exec, ok) in results {
        let Some((id, created)) = batch.get(&exec) else { continue };
        let Some(mut task) = state.get_task(id) else { continue };
        if task.created_at_ms != *created || !running(&task) { continue; }
        task.state = if ok { TaskOrbState::Done } else { TaskOrbState::Failed };
        task.last_ok = Some(ok);
        task.updated_at_ms = now_epoch_ms();
        state.upsert_scheduled_task(&task, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use murmur_core::{AppConfig, TelemetryCollector, TelemetryStore};

    const OWNER: &str = "00000000-1111-2222-3333-000000000001";
    const TURN: &str = "00000000-1111-2222-3333-000000000002";
    const A: &str = "exec-00000000-1111-2222-3333-000000000003";
    const B: &str = "exec-00000000-1111-2222-3333-000000000004";

    fn enabled() -> Arc<DaemonState> {
        Arc::new(DaemonState::new(
            AppConfig { agent_control: true, ..Default::default() },
            TelemetryStore::open_in_memory().unwrap(), TelemetryCollector::new(),
        ))
    }

    fn shell(exec: &str) -> Value {
        json!({"session_id":OWNER,"turn_id":TURN,"hook_event_name":"PreToolUse",
            "tool_use_id":exec,"tool_name":"Bash","tool_input":{"command":"cd /other && sleep 3"},
            "cwd":"/work/docs"})
    }

    fn send(state: &Arc<DaemonState>, input: Value) {
        let _ = codex_hook_inner(state.clone(), Delegation::default(), input, true);
    }

    #[tokio::test]
    async fn yielded_shell_finishes_without_post_or_open_gui() {
        let state = enabled();
        send(&state, shell(A));
        send(&state, shell(B));
        let key = (OWNER.into(), Some(TURN.into()));
        let batch = active(&state, &key).unwrap();
        assert_eq!(batch.len(), 2);
        let task = |id: &str| state.get_task(&batch[id].0).unwrap();
        finish(&state, &batch, vec![(A.into(), true)]);
        assert_eq!(task(A).state, TaskOrbState::Done);
        assert_eq!(task(A).last_ok, Some(true));
        assert_eq!(task(B).state, TaskOrbState::Running);
        assert_eq!(active(&state, &key).unwrap().len(), 1);
        finish(&state, &batch, vec![(B.into(), false)]);
        assert_eq!(task(B).state, TaskOrbState::Failed);
        assert_eq!(task(B).last_ok, Some(false));
        assert!(active(&state, &key).is_none());
        assert!(state.codex_commands.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn late_results_cannot_overwrite_a_post_or_replacement() {
        let state = enabled();
        send(&state, shell(A));
        send(&state, shell(B));
        let batch = active(&state, &(OWNER.into(), Some(TURN.into()))).unwrap();
        let mut post = shell(A);
        post["hook_event_name"] = json!("PostToolUse");
        send(&state, post);
        let mut newer = state.get_task(&batch[B].0).unwrap();
        newer.created_at_ms += 1;
        state.upsert_scheduled_task(&newer, true);
        finish(&state, &batch, vec![(A.into(), false), (B.into(), true)]);
        assert_eq!(state.get_task(&batch[A].0).unwrap().state, TaskOrbState::Done);
        assert_eq!(state.get_task(&batch[B].0).unwrap(), newer);
        assert!(active(&state, &(OWNER.into(), Some(TURN.into()))).is_none());
    }

    #[tokio::test]
    async fn worker_completion_is_scoped_to_the_child_and_cannot_revive_a_killed_task() {
        let state = enabled();
        let child = "00000000-1111-2222-3333-000000000005";
        let mut pre = shell(A);
        pre["agent_id"] = json!(child);
        send(&state, pre);
        assert!(active(&state, &(OWNER.into(), Some(TURN.into()))).is_none());
        let batch = active(&state, &(child.into(), Some(TURN.into()))).unwrap();
        let mut task = state.get_task(&batch[A].0).unwrap();
        task.state = TaskOrbState::Killed;
        state.upsert_scheduled_task(&task, false);
        finish(&state, &batch, vec![(A.into(), true)]);
        assert_eq!(state.get_task(&task.id).unwrap().state, TaskOrbState::Killed);
    }

    #[tokio::test]
    async fn metadata_only_bridge_keeps_the_execution_scoped_to_its_thread() {
        let state = enabled();
        let mut pre = shell(A);
        pre.as_object_mut().unwrap().remove("turn_id");
        pre["tool_input"] = json!({"toolSummary":"cd"});
        send(&state, pre);
        let batch = active(&state, &(OWNER.into(), None)).unwrap();
        let id = &batch[A].0;
        assert_eq!(state.get_task(id).unwrap().name, "cd");
        finish(&state, &batch, vec![(B.into(), true)]);
        assert!(running(&state.get_task(id).unwrap()));
        finish(&state, &batch, vec![(A.into(), true)]);
        assert_eq!(state.get_task(id).unwrap().state, TaskOrbState::Done);
    }

    #[tokio::test]
    async fn remote_or_malformed_hooks_never_start_a_lookup() {
        let state = enabled();
        let _ = codex_hook_inner(state.clone(), Delegation::default(), shell(A), false);
        let mut missing = shell(B);
        missing["turn_id"] = json!("bad-id");
        send(&state, missing);
        assert!(state.codex_commands.lock().unwrap().is_empty());
    }
}
