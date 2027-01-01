//! Antigravity can deliver a task result to its own message inbox without
//! forwarding the notification in lastUserInput. Read only the current local
//! conversation's task envelopes. Never infer an exit from silence or a log.
use super::{DaemonState, commands, now_epoch_ms, schedules};
use crate::agents::antigravity::{directory, open, profile, uuid};
use murmur_core::{ScheduledTaskRecord, TaskOrbState};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

struct Exit {
    remote: String,
    call: String,
    state: TaskOrbState,
}

fn parse(row: &Value, cid: &str) -> Option<Exit> {
    let meta = &row["sourceMetadata"];
    let tool = &meta["tool"];
    let step = meta["stepIndex"].as_u64()?;
    let remote = format!("{cid}/task-{step}");
    if row["recipient"] != cid || row["sender"] != remote
        || meta["conversationId"] != cid || tool["conversationId"] != cid
        || tool["stepIndex"] != step || tool["toolCall"]["name"] != "run_command"
    {
        return None;
    }
    let call = tool["toolCall"]["id"].as_str().filter(|s| !s.is_empty() && s.len() <= 256)?;
    let mut lines = row["content"].as_str()?.lines();
    let header = lines.next()?.strip_prefix(&format!("Task id \"{remote}\" "))?;
    let state = match header {
        "was canceled with result:" | "was cancelled with result:" => TaskOrbState::Killed,
        "finished with result:" => lines.take(10)
            .take_while(|line| !line.trim_start().starts_with("Command output:"))
            .find_map(commands::exit_line)?,
        _ => return None,
    };
    Some(Exit { remote, call: call.into(), state })
}

#[derive(Default)]
struct Inbox {
    seen: HashSet<String>,
    unchanged_since: Option<std::time::SystemTime>,
    exits: Vec<Exit>,
}

impl Inbox {
    // Bound work per scan. Remember only message IDs and validated terminal
    // identities, never argument strings, prompts, output or transcript rows.
    fn scan(&mut self, home: &Path, cid: &str) {
        if !uuid(cid) { return; }
        let parts = ["brain", cid, ".system_generated", "messages"];
        let Ok(Some(dir)) = directory(home, &parts) else { return };
        let modified = dir.metadata().and_then(|m| m.modified()).ok();
        if modified.is_some() && self.unchanged_since == modified { return; }
        let Ok(entries) = dir.read_dir() else { return };
        let mut budget = 128;
        let mut complete = true;
        for entry in entries.flatten() {
            if budget == 0 || self.seen.len() >= 8192 { complete = false; break; }
            let Ok(name) = entry.file_name().into_string() else { continue };
            let Some(id) = name.strip_suffix(".json").filter(|id| uuid(id)) else { continue };
            if self.seen.contains(id) { continue; }
            budget -= 1;
            let Ok(Some(file)) = open(home, &["brain", cid, ".system_generated", "messages", &name]) else {
                continue;
            };
            const LIMIT: u64 = 256 * 1024;
            if file.metadata().is_ok_and(|m| m.len() > LIMIT) {
                self.seen.insert(id.into());
                continue;
            }
            let mut bytes = Vec::new();
            if file.take(LIMIT + 1).read_to_end(&mut bytes).is_err() || bytes.len() > LIMIT as usize {
                complete = false;
                continue;
            }
            // Retry an incomplete file on the next pass.
            let Ok(row) = serde_json::from_slice::<Value>(&bytes) else {
                complete = false;
                continue;
            };
            self.seen.insert(id.into());
            if row["id"] == id && let Some(exit) = parse(&row, cid) {
                self.exits.push(exit);
            }
        }
        self.unchanged_since = if complete { modified } else { None };
    }
}

fn pending(state: &DaemonState, cid: &str) -> Vec<ScheduledTaskRecord> {
    let payload = json!({"conversationId":cid});
    state.running_external_commands().into_iter().filter(|t| {
        t.is_external && murmur_core::split_orchestrator_id(&t.orchestrator).0 == "Antigravity"
            && t.id.split('-').nth(2) == Some(&schedules::scope_key(
                &t.orchestrator, t.workspace.as_deref(), &payload))
    }).collect()
}

fn reconcile(state: &DaemonState, tasks: &[ScheduledTaskRecord], exits: &[Exit]) {
    for task in tasks {
        let Some(call) = task.id.splitn(4, '-').nth(3) else { continue };
        let Some(exit) = exits.iter().find(|exit| {
            // A recovered card has only a vendor ID. A timing-only card has
            // only a tool call ID. When both exist, require both to agree.
            match task.vendor_task_id.as_deref() {
                Some(id) => exit.remote == id && (call.starts_with("recovered-") || call == exit.call),
                None => call == exit.call,
            }
        }) else { continue };
        let _guard = state.task_runs.lock().unwrap_or_else(|e| e.into_inner());
        if !state.agents.is_on() { return; }
        let Some(current) = state.get_task(&task.id) else { continue };
        if current == *task && current.state == TaskOrbState::Running {
            commands::finish(state, current, exit.state, now_epoch_ms());
        }
    }
}

// One reader per active conversation, independent of GUI subscribers.
// File IO stays off the async hook path and outside the task lock.
pub(super) fn watch(state: &Arc<DaemonState>, cid: String) {
    let Ok(mut watched) = state.agy_watchers.lock() else { return };
    if watched.len() >= 32 || watched.contains(&cid) || pending(state, &cid).is_empty() { return; }
    watched.insert(cid.clone());
    let weak = Arc::downgrade(state);
    tokio::spawn(async move {
        let mut inbox = Inbox::default();
        loop {
            tokio::time::sleep(Duration::from_secs(3)).await;
            let Some(state) = weak.upgrade() else { return };
            let tasks = {
                let Ok(mut watched) = state.agy_watchers.lock() else { return };
                let tasks = pending(&state, &cid);
                if !state.agents.is_on() || tasks.is_empty() {
                    watched.remove(&cid);
                    return;
                }
                tasks
            };
            let id = cid.clone();
            let result = tokio::task::spawn_blocking(move || {
                if let Ok(home) = profile(None) {
                    inbox.scan(&home, &id);
                }
                inbox
            }).await;
            let Ok(updated) = result else {
                if let Ok(mut watched) = state.agy_watchers.lock() { watched.remove(&cid); }
                return;
            };
            inbox = updated;
            reconcile(&state, &tasks, &inbox.exits);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hooks::{antigravity_hook, Delegation};
    use axum::{Json, extract::State};
    use murmur_core::{AppConfig, TelemetryCollector, TelemetryStore};
    use std::fs;

    const CID: &str = "00000000-1111-2222-3333-000000000001";
    const OTHER: &str = "00000000-1111-2222-3333-000000000002";

    fn message() -> Value {
        json!({
            "id": OTHER, "recipient": CID, "sender": format!("{CID}/task-42"),
            "content": format!("Task id \"{CID}/task-42\" finished with result:\nDuration: 3s\nCommand exited with code 1.\nCommand output:\nCommand exited with code 0."),
            "sourceMetadata": {"conversationId":CID,"stepIndex":42,
                "tool":{"conversationId":CID,"stepIndex":42,"toolCall":{"id":"call_123","name":"run_command"}}}
        })
    }

    #[test]
    fn only_a_trusted_command_header_and_matching_envelope_count() {
        let row = message();
        assert_eq!(parse(&row, CID).unwrap().state, TaskOrbState::Failed);
        assert!(parse(&row, OTHER).is_none());
        for key in ["/recipient", "/sender", "/sourceMetadata/conversationId",
            "/sourceMetadata/tool/conversationId", "/sourceMetadata/tool/toolCall/name",
            "/sourceMetadata/tool/stepIndex", "/sourceMetadata/stepIndex"]
        {
            let mut bad = row.clone();
            *bad.pointer_mut(key).unwrap() = json!(OTHER);
            assert!(parse(&bad, CID).is_none());
        }
        let mut row = row;
        row["content"] = json!(format!("Task id \"{CID}/task-42\" finished with result:\nCommand output:\nCommand exited with code 0."));
        assert!(parse(&row, CID).is_none());
        row["content"] = json!(format!("Task id \"{CID}/task-42\" was canceled with result:\nTool execution was canceled"));
        assert_eq!(parse(&row, CID).unwrap().state, TaskOrbState::Killed);
    }

    #[test]
    fn incomplete_messages_retry_and_symlinks_are_ignored() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join(".gemini/antigravity-cli/brain").join(CID).join(".system_generated/messages");
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join(format!("{OTHER}.json"));
        let mut inbox = Inbox::default();
        #[cfg(unix)]
        {
            let outside = home.path().join("outside");
            fs::write(&outside, message().to_string()).unwrap();
            std::os::unix::fs::symlink(outside, &file).unwrap();
            inbox.scan(home.path(), CID);
            assert!(inbox.exits.is_empty());
            fs::remove_file(&file).unwrap();
        }
        fs::write(&file, "{").unwrap();
        inbox.scan(home.path(), CID);
        assert!(inbox.exits.is_empty());
        fs::write(file, message().to_string()).unwrap();
        inbox.scan(home.path(), CID);
        inbox.scan(home.path(), CID);
        assert_eq!(inbox.exits.len(), 1);
    }

    #[tokio::test]
    async fn match_recovered_and_timing_only_commands_without_closing_siblings() {
        let state = Arc::new(DaemonState::new(
            AppConfig { agent_control: true, ..Default::default() },
            TelemetryStore::open_in_memory().unwrap(), TelemetryCollector::new(),
        ));
        let hook = |payload| antigravity_hook(State(state.clone()), Delegation::default(), Json(payload));
        for (cid, call) in [(CID,"call_123"), (CID,"call_1234"), (OTHER,"call_123")] {
            let mut event = json!({"conversationId":cid,"workspacePaths":["/demo"],
                "hookEventName":"PreToolUse","toolCall":{"id":call,"name":"run_command",
                "args":{"CommandLine":"test","WaitMsBeforeAsync":1}}});
            let _ = hook(event.clone()).await;
            event["hookEventName"] = json!("PostToolUse");
            let _ = hook(event).await;
        }
        let _ = hook(json!({"conversationId":CID,"workspacePaths":["/demo"],
            "hookEventName":"PreInvocation","lastUserInput":format!("[sender={CID}/task-42] Background command is still running after 360s")})).await;
        let current = pending(&state, CID);
        assert_eq!(current.len(), 3);
        let exits = [parse(&message(), CID).unwrap()];
        reconcile(&state, &current, &exits);
        assert_eq!(state.list_all_tasks().iter().filter(|t| t.state == TaskOrbState::Failed
            && t.last_ok == Some(false) && t.ephemeral_oneshot).count(), 2);
        assert_eq!(pending(&state, OTHER).len(), 1);
        assert_eq!(pending(&state, CID).len(), 1);
        let mut killed = current.iter().find(|t| t.id.ends_with("-call_123")).unwrap().clone();
        killed.state = TaskOrbState::Killed;
        state.upsert_scheduled_task(&killed, false);
        reconcile(&state, &current, &exits);
        assert_eq!(state.get_task(&killed.id).unwrap(), killed);
    }
}
