#![forbid(unsafe_code)]

//! Shows the agents started from here in the swarm view and the traces.
//!
//! An agent whose own hooks report to Murmur would appear there anyway. It gets the same node and
//! the same names, so that it appears once, and its traces are left to the hooks.

use std::collections::HashSet;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};
use std::time::Duration;

use murmur_core::{SwarmEvent, truncate_utf8, workspace_basename};
use serde_json::Value;
use tokio::time::timeout;

use super::control::{Entry, Status};
use super::{AgentEvent, Events, lock};
use crate::hooks::{
    extract_tool_detail, format_tool_label, infer_subagent_node, vendor_session_key,
};
use crate::state::{DaemonState, VendorToolStartParams, VendorTurnParams, now_epoch_ms};

/// The swarm view shows a silent node as idle after 90 s.
const REPEAT_WORKING: Duration = Duration::from_secs(60);
/// Shorter, because a hook may show another status while the agent waits.
const REPEAT_WAITING: Duration = Duration::from_secs(10);

/// Keeps the log, the swarm view and the traces up to date until the agent ends.
pub(super) async fn follow(state: Weak<DaemonState>, entry: Arc<Entry>, mut events: Events) {
    let mut traces = Traces::default();
    let mut status = state.upgrade().map(|state| update(&state, &entry, None, false));
    loop {
        let limit = if status == Some(Status::Waiting) { REPEAT_WAITING } else { REPEAT_WORKING };
        let event = match timeout(limit, events.recv()).await {
            Ok(Some(event)) => Some(event),
            Ok(None) => return,
            Err(_) => None,
        };
        let state = state.upgrade();
        let repeat = event.is_none();
        let mut prompt = None;
        if let Some(event) = event {
            if let Some(state) = &state {
                traces.record(state, &entry, &event);
            }
            if let AgentEvent::User(text) = &event {
                prompt = Some(text.clone());
            }
            entry.push(event);
        }
        status = state.map(|state| update(&state, &entry, prompt, repeat));
    }
}

/// Updates the node if something changed. Agents can share a node, and the most urgent one counts.
fn update(state: &DaemonState, entry: &Entry, prompt: Option<String>, repeat: bool) -> Status {
    let mut shown = lock(&state.agents.shown);
    let now = state.agents.node_status(&entry.node);
    let status = now.0;
    let before = shown.get(&entry.node);
    if prompt.is_none() && before == Some(&now) && (!repeat || status == Status::Idle) {
        return status;
    }
    let (name, task, detail) = match &now {
        (_, Some(request)) => ("waiting", Some("Waiting".into()), Some(what_it_wants(request))),
        _ if prompt.is_some() => ("planning", None, Some("Prompt submitted".into())),
        (Status::Idle, _) => ("idle", None, None),
        // Replaces the request that was shown.
        _ if before.is_some_and(|before| before.0 == Status::Waiting) => {
            ("active", Some("Active".into()), Some("Answered".into()))
        }
        _ => ("active", None, None),
    };
    if name == "planning" {
        // So that the first sign of work changes it.
        shown.remove(&entry.node);
    } else {
        shown.insert(entry.node.clone(), now);
    }
    pulse(state, entry, name, prompt, task, detail);
    status
}

fn pulse(
    state: &DaemonState,
    entry: &Entry,
    status: &str,
    goal: Option<String>,
    active_task: Option<String>,
    detail: Option<String>,
) {
    state.record_swarm_event(SwarmEvent::OrchestratorPulse {
        ts_ms: now_epoch_ms(),
        orchestrator: entry.node.clone(),
        goal,
        status: status.to_string(),
        active_task,
        detail,
        session_id: Some(entry.session_id.clone()),
    });
}

/// The question, or the tool and its command or file.
fn what_it_wants(request: &Value) -> String {
    let data = &request["data"];
    if let Some(question) = data["message"].as_str() {
        return question.to_string();
    }
    let call = &data["call"];
    match extract_tool_detail(Some(&call["rawInput"]), call) {
        // Claude Code uses the command as the title of the request.
        Some(detail) if call["title"].as_str().is_some_and(|title| title.contains(&detail)) => detail,
        Some(detail) => format!("{}: {detail}", tool_label(call)),
        None => tool_label(call),
    }
}

/// The tool's own name if the agent gives it, or else the title of the call.
fn tool_label(call: &Value) -> String {
    let name = call["_meta"]["claudeCode"]["toolName"].as_str().or(call["title"].as_str());
    format_tool_label(name.unwrap_or("Tool"), Some(&call["rawInput"]))
}

/// Writes a turn and its tool calls to the traces.
#[derive(Default)]
struct Traces {
    in_turn: bool,
    prompt: String,
    /// Tool calls that were started, by id.
    tools: HashSet<String>,
}

impl Traces {
    fn record(&mut self, state: &DaemonState, entry: &Entry, event: &AgentEvent) {
        if let AgentEvent::User(text) = event {
            self.prompt.clone_from(text);
            return;
        }
        if matches!(event, AgentEvent::Earlier { .. } | AgentEvent::Continued) {
            return;
        }
        // Hooks report a message before the agent starts on it, so this is known in time.
        if entry.hooked.load(Ordering::Relaxed) {
            return;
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
            prompt: Some(self.prompt.clone()),
        };
        match event {
            AgentEvent::TurnEnded { .. } | AgentEvent::Ended { .. } => {
                if std::mem::take(&mut self.in_turn) {
                    state.vendor_turn_finish(&session_key, now);
                }
                self.tools.clear();
                return;
            }
            AgentEvent::Settled { .. } => return,
            _ => {}
        }
        if !std::mem::replace(&mut self.in_turn, true) {
            state.vendor_turn_touch(turn.clone(), now);
        }
        let AgentEvent::Tool(call) = event else { return };
        let Some(id) = call["toolCallId"].as_str() else { return };
        let done = matches!(call["status"].as_str(), Some("completed" | "failed"));
        // The first report of a call may come before its input is known.
        let has_input = call["rawInput"].as_object().is_some_and(|input| !input.is_empty());
        if (has_input || done) && self.tools.insert(id.to_string()) {
            let input = has_input.then(|| truncate_utf8(&call["rawInput"].to_string(), 1024));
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
                tool_label: tool_label(call),
                detail: extract_tool_detail(Some(&call["rawInput"]), &Value::Null),
                args_preview: input,
            };
            state.vendor_tool_start(params, now);
        }
        if done {
            let error = (call["status"] == "failed").then(|| "failed or refused".to_string());
            state.vendor_tool_finish(&session_key, None, Some(id), &tool_label(call), error, now);
        }
    }
}
