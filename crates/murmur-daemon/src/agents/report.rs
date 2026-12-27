#![forbid(unsafe_code)]

//! Shows the agents started from here in the swarm view and the traces.
//!
//! An agent whose own hooks report to Murmur would appear there anyway. It gets the same node and
//! the same names, so that it appears once, and its traces are left to the hooks.

use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};
use std::time::Duration;

use murmur_core::{SwarmEvent, workspace_basename};
use serde_json::Value;
use tokio::time::timeout;

use super::control::{Entry, Status};
use super::{AgentEvent, Events, lock};
use crate::hooks::{format_tool_label, infer_subagent_node, vendor_session_key};
use crate::state::{DaemonState, VendorToolStartParams, VendorTurnParams, now_epoch_ms};

/// The swarm view shows a silent node as idle after 90 s.
const REPEAT_WORKING: Duration = Duration::from_secs(60);
/// Shorter, because a hook may show another status while the agent waits.
const REPEAT_WAITING: Duration = Duration::from_secs(10);

/// Keeps the log, the swarm view and the traces up to date until the agent ends.
pub(super) async fn follow(state: Weak<DaemonState>, entry: Arc<Entry>, mut events: Events) {
    let mut traces = Traces::default();
    let mut status = state.upgrade().map(|state| update(&state, &entry, false, None, false));
    loop {
        let limit = if status == Some(Status::Waiting) { REPEAT_WAITING } else { REPEAT_WORKING };
        let event = match timeout(limit, events.recv()).await {
            Ok(Some(event)) => Some(event),
            Ok(None) => return,
            Err(_) => None,
        };
        let state = state.upgrade();
        let repeat = event.is_none();
        let prompt = matches!(event, Some(AgentEvent::User(_)));
        let mut activity = None;
        if let Some(event) = event {
            if let Some(state) = &state {
                activity = traces.record(state, &entry, &event);
            }
            entry.push(event);
        }
        status = state.map(|state| update(&state, &entry, prompt, activity, repeat));
    }
}

/// Updates the node if something changed. Agents can share a node, and the most urgent one counts.
fn update(
    state: &DaemonState,
    entry: &Entry,
    prompt: bool,
    activity: Option<&str>,
    repeat: bool,
) -> Status {
    let mut shown = lock(&state.agents.shown);
    let now = state.agents.node_status(&entry.node);
    let status = now.0;
    let before = shown.get(&entry.node);
    if !prompt && activity.is_none() && before == Some(&now) && (!repeat || status == Status::Idle) {
        return status;
    }
    let (name, task, detail) = match &now {
        (_, Some(request)) => {
            let detail = if request["type"] == "permission" { "Permission required" } else { "Question" };
            ("waiting", Some(activity.unwrap_or("Waiting").into()), Some(detail.into()))
        }
        _ if prompt => ("planning", None, Some("Prompt submitted".into())),
        _ if activity.is_some() => ("active", activity.map(str::to_string), None),
        (Status::Idle, _) => ("idle", None, None),
        // Replaces the request that was shown.
        _ if before.is_some_and(|before| before.0 == Status::Waiting) => {
            ("active", Some("Active".into()), Some("Answered".into()))
        }
        _ => ("active", None, None),
    };
    if name == "planning" || (name == "active" && status == Status::Idle) {
        // A fast turn can end before its queued activity is processed. Still send its final idle.
        shown.remove(&entry.node);
    } else {
        shown.insert(entry.node.clone(), now);
    }
    pulse(state, entry, name, task, detail);
    status
}

fn pulse(
    state: &DaemonState,
    entry: &Entry,
    status: &str,
    active_task: Option<String>,
    detail: Option<String>,
) {
    state.record_swarm_event(SwarmEvent::OrchestratorPulse {
        ts_ms: now_epoch_ms(),
        orchestrator: entry.node.clone(),
        goal: None,
        status: status.to_string(),
        active_task,
        detail,
        session_id: Some(entry.session_id.clone()),
    });
}

/// Tool titles, arguments and paths can all contain private text. Only a category leaves the chat.
fn tool_label(call: &Value, previous: &'static str) -> &'static str {
    let input = &call["rawInput"];
    let name = call["_meta"]["claudeCode"]["toolName"].as_str()
        .or_else(|| call["_meta"]["toolName"].as_str())
        .or_else(|| call["title"].as_str()).unwrap_or_default();
    let label = format_tool_label(name, None).to_ascii_lowercase();
    let kind = call["kind"].as_str().unwrap_or_default();
    let category = match label.as_str() {
        "mcp" => "mcp",
        name if name.starts_with("mcp:") || name.starts_with("mcp__") => "mcp",
        "skill" | "load_skill" | "use_skill" | "read_skill" => "Skill",
        "read" | "read_file" | "view_file" | "open_file" | "readfile" => "Read",
        "edit" | "write" | "write_file" | "edit_file" | "write_to_file" | "apply_patch"
        | "multiedit" | "replace_file_content" | "multi_replace_file_content" => "Write",
        "bash" => "Bash",
        "shell" | "run_command" | "exec_command" => "run_command",
        "precompact" | "context_compaction" | "compact_context" => "context_compaction",
        _ => match kind {
            "read" => "Read",
            "edit" | "move" | "delete" => "Write",
            "execute" => "run_command",
            "search" => "Search",
            "fetch" => "Fetch",
            _ if previous == "Tool" && input["command"].is_string() => "run_command",
            _ => previous,
        },
    };
    let skill = |path: &str| path.rsplit(['/', char::from(92)]).next() == Some("SKILL.md");
    if matches!(category, "Bash" | "run_command")
        && let Some(path) = input["command"].as_str().and_then(|cmd| cmd.strip_prefix("cat "))
        && !path.contains([';', '|', '&', '>', '<', '\n'])
        && skill(path.trim().trim_matches(['"', char::from(39)]))
    {
        return "Skill";
    }
    if category == "Read" && (
        ["file_path", "filePath", "path", "AbsolutePath"].iter()
            .any(|key| input[*key].as_str().is_some_and(skill))
        || call["locations"].as_array().is_some_and(|locations| locations.iter()
            .any(|location| location["path"].as_str().is_some_and(skill)))
    ) {
        return "Skill";
    }
    category
}

/// Writes a turn and its tool calls to the traces.
#[derive(Default)]
struct Traces {
    in_turn: bool,
    /// ACP often provides kind, raw input and final status in three separate updates.
    tools: HashMap<String, Tool>,
}

struct Tool {
    label: &'static str,
    started: bool,
    finished: bool,
}

impl Traces {
    fn record(&mut self, state: &DaemonState, entry: &Entry, event: &AgentEvent) -> Option<&'static str> {
        // A hooked session already sends tool, permission and compaction events.
        if entry.hooked.load(Ordering::Relaxed) {
            return None;
        }
        match event {
            AgentEvent::User(_) | AgentEvent::Earlier { .. } | AgentEvent::Continued => return None,
            AgentEvent::Permission { .. } => return Some("permission_request"),
            AgentEvent::Compaction => return Some("context_compaction"),
            _ => {}
        }
        let now = now_epoch_ms();
        let session_key = vendor_session_key(entry.name, &entry.session_id);
        let turn = VendorTurnParams {
            session_key: session_key.clone(),
            orchestrator: entry.node.clone(),
            harness: entry.name.to_string(),
            node: infer_subagent_node("agent", entry.name),
            model: entry.name.to_string(),
            workspace: entry.node.split_once(" · ").and_then(|(_, folder)| workspace_basename(folder)),
            prompt: None,
        };
        match event {
            AgentEvent::TurnEnded { .. } | AgentEvent::Ended { .. } => {
                if std::mem::take(&mut self.in_turn) {
                    state.vendor_turn_finish(&session_key, now);
                }
                self.tools.clear();
                return None;
            }
            AgentEvent::Settled { .. } => return None,
            _ => {}
        }
        if !std::mem::replace(&mut self.in_turn, true) {
            state.vendor_turn_touch(turn.clone(), now);
        }
        let AgentEvent::Tool(call) = event else { return None };
        let id = call["toolCallId"].as_str()?;
        let tool = self.tools.entry(id.to_string()).or_insert(Tool {
            label: "Tool", started: false, finished: false,
        });
        if tool.finished {
            return None;
        }
        let status = call["status"].as_str();
        let done = matches!(status, Some("completed" | "failed"));
        let has_input = call["rawInput"].as_object().is_some_and(|input| !input.is_empty());
        let mut activity = None;
        if !tool.started {
            tool.label = tool_label(call, tool.label);
            if !has_input && !done && status != Some("in_progress") {
                return None;
            }
            tool.started = true;
            activity = Some(tool.label);
            let params = VendorToolStartParams {
                session_key: session_key.clone(),
                subagent_request_id: None,
                tool_call_id: Some(id.to_string()),
                orchestrator: turn.orchestrator,
                harness: turn.harness,
                node: turn.node,
                model: turn.model,
                workspace: turn.workspace,
                prompt: turn.prompt,
                tool_label: tool.label.into(),
                detail: None,
                args_preview: None,
            };
            state.vendor_tool_start(params, now);
        }
        if done {
            let error = (call["status"] == "failed").then(|| "failed or refused".to_string());
            state.vendor_tool_finish(&session_key, None, Some(id), tool.label, error, now);
            tool.finished = true;
        }
        activity
    }
}
