//! Hook output belongs to one still-running worker. Never read a transcript path,
//! infer a speaker from a prompt/tool result, or send this text to traces or peers.
use super::*;
use std::borrow::Cow;
use std::collections::HashMap;
use std::time::{Duration, Instant};

const IDLE: Duration = Duration::from_secs(300);
const LIMIT: usize = 256;

#[derive(Default)]
pub(crate) struct HookOutput {
    active: HashMap<String, Worker>,
    pending_agy: HashMap<String, i64>,
}

struct Worker {
    owner: String,
    node: String,
    model: String,
    touched: Instant,
    message: String,
    item: Option<String>,
    #[cfg(unix)]
    watcher: Option<Arc<()>>,
    #[cfg(unix)]
    prompt_pending: Option<i64>,
}

impl HookOutput {
    fn start(&mut self, id: &str, owner: &str, node: &str, model: &str) {
        self.active.retain(|_, w| w.touched.elapsed() < IDLE);
        if id.len() > 512 || owner.len() > 512 {
            return;
        }
        if let Some(worker) = self.active.get_mut(id) {
            // A repeated start must not rewind an existing cursor. A conflicting
            // owner makes the worker ambiguous, so stop showing its messages.
            if worker.owner != owner {
                self.active.remove(id);
            }
            return;
        }
        if self.active.len() >= LIMIT {
            return;
        }
        self.active.insert(
            id.into(),
            Worker {
                owner: owner.into(),
                node: truncate_utf8(node, 256),
                model: truncate_utf8(model, 256),
                touched: Instant::now(),
                message: String::new(),
                item: None,
                #[cfg(unix)]
                watcher: None,
                #[cfg(unix)]
                prompt_pending: None,
            },
        );
    }

    fn message(&mut self, state: &DaemonState, id: &str, owner: &str, payload: &Value, now: i64) {
        let Some(worker) = self.active.get_mut(id) else {
            return;
        };
        if worker.owner != owner || worker.touched.elapsed() >= IDLE {
            return;
        }
        if !public(payload) {
            self.active.remove(id);
            return;
        }
        worker.touched = Instant::now();
        if let Some(text) = assistant_text(payload) {
            worker.emit(state, id, None, &text, now);
        }
    }
}

impl Worker {
    /// Both live reads and the stop hook carry cumulative messages. A hook
    /// usually omits the item id, so compare the actual content as well.
    fn emit(&mut self, state: &DaemonState, id: &str, item: Option<&str>, text: &str, now: i64) {
        if state.local_swarm_tx.receiver_count() == 0
            || text.len() > 65536
            || text.trim().is_empty()
            || sensitive(text)
        {
            return;
        }
        let text = text.trim_end();
        let same_item = item.zip(self.item.as_deref()).is_none_or(|(a, b)| a == b);
        if same_item && self.message.starts_with(text) {
            return;
        }
        let delta = if same_item && text.starts_with(&self.message) {
            text[self.message.len()..].to_owned()
        } else {
            format!("\n{text}")
        };
        self.message = text.to_owned();
        if item.is_some() {
            self.item = item.map(str::to_owned);
        }
        self.touched = Instant::now();
        state.record_local_output(SwarmEvent::Token {
            ts_ms: now,
            request_id: id.into(),
            correlation_id: None,
            node: self.node.clone(),
            model: self.model.clone(),
            token_kind: SwarmTokenKind::Output,
            text: delta,
            decode_tps: 0.0,
        });
    }
}

/// Restrict recovered prompts to the owner’s desktop. The public
/// snapshot, trace store and peer feeds must never receive these additions.
pub(crate) fn local_prompt(state: &DaemonState, id: &str, started_at_ms: i64, text: &str) {
    let text = text.trim();
    if text.is_empty()
        || text.len() > 128 * 1024 || sensitive(text) { return; }
    state.record_local_prompt(id, started_at_ms, truncate_utf8(text, 8192));
}

pub(crate) fn public(data: &Value) -> bool {
    ![
        "private",
        "hidden",
        "sensitive",
        "is_private",
        "is_hidden",
        "isPrivate",
        "isHidden",
        "suppressOutput",
        "suppress_output",
        "internal",
        "redacted",
    ]
    .iter()
    .any(|key| data[*key] == true)
        && data["visibility"]
            .as_str()
            .is_none_or(|v| v == "public" || v == "visible")
        && data["phase"]
            .as_str()
            .is_none_or(|p| matches!(p, "commentary" | "final_answer" | "finalAnswer"))
        && data["peer_access"].is_null()
        && data["peerAccess"].is_null()
}

// Refuse the entire message on recognizable credential or hidden-reasoning
// markers, including when embedded inside otherwise public, formatted prose.
pub(super) fn sensitive(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    [
        "<think",
        "</think",
        "<analysis",
        "<reasoning",
        "<|channel|>analysis",
        "-----begin ",
        "bearer ",
        "authorization:",
        "api_key",
        "api-key",
        "apikey",
        "password",
        "passwd",
        "secret=",
        "secret:",
        "token=",
        "token:",
        "access_token",
        "ghp_",
        "github_pat_",
        "xoxb-",
        "xoxp-",
        "akia",
        "eyj",
        "aiza",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
        || lower
            .split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '-' | '_'))
            .any(|part| part.starts_with("sk-") || part.starts_with("glpat-"))
}

fn assistant_text(payload: &Value) -> Option<Cow<'_, str>> {
    let event = payload_event_name(payload)
        .to_ascii_lowercase()
        .replace(['-', '_'], "");
    let explicit = matches!(
        event.as_str(),
        "assistantmessage" | "subagentmessage" | "subagentoutput"
    );
    if !explicit
        && !matches!(
            event.as_str(),
            "subagentstop" | "stop" | "pretooluse" | "posttooluse"
        )
    {
        return None;
    }
    if payload["role"].as_str().is_some_and(|r| r != "assistant") {
        return None;
    }
    for key in [
        "last_assistant_message",
        "lastAssistantMessage",
        "assistant_message",
        "assistantMessage",
        "message",
    ] {
        let message = &payload[key];
        if key != "message"
            && let Some(text) = message.as_str()
        {
            return Some(Cow::Borrowed(text));
        }
        if message["role"] != "assistant" || !public(message) {
            continue;
        }
        if let Some(text) = message["content"].as_str() {
            return Some(Cow::Borrowed(text));
        }
        let mut text = String::new();
        for part in message["content"].as_array()? {
            if !matches!(part["type"].as_str(), Some("text" | "output_text"))
                || !public(part)
                || part["role"].as_str().is_some_and(|r| r != "assistant")
            {
                continue;
            }
            let fragment = part["text"].as_str()?;
            if text.len() + fragment.len() > 65536 {
                return None;
            }
            text.push_str(fragment);
        }
        return Some(Cow::Owned(text));
    }
    if explicit && (event == "assistantmessage" || payload["role"] == "assistant") {
        return payload["text"].as_str().map(Cow::Borrowed);
    }
    None
}

/// Called before the corresponding Complete is applied to Swarm.
pub(super) fn vendor(
    state: &DaemonState,
    owner: Option<&str>,
    child: Option<&str>,
    payload: &Value,
    events: &[SwarmEvent],
    now: i64,
) {
    let Ok(mut output) = state.hook_output.lock() else {
        return;
    };
    for event in events {
        if let SwarmEvent::Dispatch {
            request_id,
            node,
            model,
            ..
        } = event
        {
            if let Some(owner) = owner.filter(|_| public(payload)) {
                output.start(request_id, owner, node, model);
                #[cfg(unix)]
                if let SwarmEvent::Dispatch { ts_ms, prompt_preview, peer_access: None, .. } = event
                    && request_id.starts_with("codex-sub-") && prompt_preview.is_empty()
                    && let Some(worker) = output.active.get_mut(request_id)
                {
                    worker.prompt_pending = Some(*ts_ms);
                }
            } else {
                output.active.remove(request_id);
            }
        }
    }
    if let (Some(id), Some(owner)) = (child, owner) {
        output.message(state, id, owner, payload, now);
    }
    for event in events {
        if let SwarmEvent::Complete { request_id, .. } = event {
            output.active.remove(request_id);
        }
    }
}

pub(super) fn antigravity_launch(
    state: &DaemonState,
    launch: &PendingSubagentLaunch,
    payload: &Value,
) {
    let Ok(mut output) = state.hook_output.lock() else {
        return;
    };
    output
        .pending_agy
        .retain(|_, at| launch.started_at_ms.saturating_sub(*at) < 45_000);
    output.pending_agy.remove(&launch.request_id);
    if launch.parent_conv_id.is_some()
        && public(payload)
        && output.pending_agy.len() < LIMIT
        && launch.request_id.len() <= 512
        && launch
            .parent_request_id
            .as_ref()
            .is_none_or(|p| output.active.contains_key(p))
    {
        output
            .pending_agy
            .insert(launch.request_id.clone(), launch.started_at_ms);
    }
}

pub(super) fn antigravity(
    state: &DaemonState,
    cid: &str,
    sub: &crate::state::ActiveSubagentConv,
    payload: &Value,
    was_bound: bool,
    now: i64,
) {
    let Ok(mut output) = state.hook_output.lock() else {
        return;
    };
    if !was_bound {
        if output.pending_agy.remove(&sub.request_id) == Some(sub.started_at_ms)
            && public(payload)
            && payload_event_name(payload) != "Stop"
        {
            output.start(&sub.request_id, cid, &sub.node, &sub.model);
        }
        return;
    }
    output.message(state, &sub.request_id, cid, payload, now);
    if payload_event_name(payload) == "Stop" {
        output.active.remove(&sub.request_id);
    }
}

#[cfg(unix)]
pub(super) fn thread_id(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(idx, b)| {
            if matches!(idx, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
}

#[cfg(unix)]
pub(super) fn watch_codex(state: &Arc<DaemonState>, payload: &Value) {
    static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);
    let event = payload_event_name(payload)
        .to_ascii_lowercase()
        .replace(['-', '_'], "");
    if !matches!(event.as_str(), "subagentstart" | "pretooluse") || !public(payload) {
        return;
    }
    let Some(child) = payload["agent_id"].as_str().filter(|id| thread_id(id)) else {
        return;
    };
    let Some(owner) = payload["session_id"].as_str().filter(|id| thread_id(id)) else {
        return;
    };
    if owner == child {
        return;
    }
    let request = format!("codex-sub-{child}");
    let marker = Arc::new(());
    {
        let Ok(mut output) = state.hook_output.lock() else {
            return;
        };
        let Some(worker) = output.active.get_mut(&request) else {
            return;
        };
        if worker.owner != owner || worker.watcher.is_some() {
            return;
        }
        worker.watcher = Some(marker.clone());
    }
    let state = Arc::downgrade(state);
    let owner = owner.to_owned();
    let child = child.to_owned();
    tokio::spawn(async move {
        let active = |worker: &Worker| {
            worker.touched.elapsed() < IDLE
                && worker
                    .watcher
                    .as_ref()
                    .is_some_and(|m| Arc::ptr_eq(m, &marker))
        };
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let Some(state) = state.upgrade() else { break };
            if !state.agents.is_on()
                || !state
                    .hook_output
                    .lock()
                    .is_ok_and(|o| o.active.get(&request).is_some_and(active))
            {
                break;
            }
            if state.local_swarm_tx.receiver_count() == 0 {
                continue;
            }
            let Ok(_slot) = SLOTS.try_acquire() else {
                continue;
            };
            let Some(update) = crate::agents::codex_public_output(&owner, &child).await
            else {
                continue;
            };
            if !state.agents.is_on() {
                break;
            }
            let Ok(mut output) = state.hook_output.lock() else {
                break;
            };
            let Some(worker) = output.active.get_mut(&request).filter(|w| active(w)) else {
                break;
            };
            if let Some(prompt) = update.prompt
                && let Some(start) = worker.prompt_pending.take()
            {
                local_prompt(&state, &request, start, &prompt);
            }
            if let Some((item, text)) = update.message {
                worker.emit(&state, &request, Some(&item), &text, now_epoch_ms());
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::super::tests::test_state;
    use super::*;
    use tokio::sync::broadcast::Receiver;

    #[tokio::test]
    async fn recovered_prompt_only_reaches_local_stream_and_rejects_sensitive_text() {
        let state = test_state();
        let payload = json!({"event":"SubagentStart","session_id":"owner","agent_id":"child"});
        let _ = cursor_hook(State(state.clone()), Json(payload)).await;
        let run = state.swarm_snapshot().runs.remove(0);
        let mut local = state.local_swarm_tx.subscribe();
        let mut shared = state.events_tx.subscribe();
        for text in ["", "Bearer credential", "<think>hidden", "password: private"] {
            local_prompt(&state, &run.request_id, run.started_at_ms, text);
        }
        local_prompt(&state, &run.request_id, run.started_at_ms, "Review the UI");
        assert!(matches!(local.try_recv(), Ok(SwarmEvent::WorkerPrompt {
            request_id, started_at_ms, text,
        }) if request_id == run.request_id && started_at_ms == run.started_at_ms && text == "Review the UI"));
        assert!(local.try_recv().is_err());
        assert!(shared.try_recv().is_err());
    }

    fn outputs(feed: &mut Receiver<SwarmEvent>) -> Vec<(String, String)> {
        let mut values = Vec::new();
        while let Ok(event) = feed.try_recv() {
            if let SwarmEvent::Token {
                request_id,
                token_kind: SwarmTokenKind::Output,
                text,
                ..
            } = event
            {
                values.push((request_id, text));
            }
        }
        values
    }

    #[test]
    fn typed_assistant_blocks_never_include_tools_or_hidden_reasoning() {
        let hook = json!({"event":"SubagentStop","message":{"role":"assistant","content":[
            {"type":"text","text":"Visible "},
            {"type":"reasoning","text":"reasoning"},
            {"type":"thinking","text":"thinking"},
            {"type":"tool_result","text":"tool"},
            {"type":"text","hidden":true,"text":"hidden"},
            {"type":"text","role":"user","text":"user"},
            {"type":"output_text","text":"answer"}
        ]}});
        assert_eq!(assistant_text(&hook).as_deref(), Some("Visible answer"));
    }

    #[tokio::test]
    async fn codex_progress_and_final_hook_share_one_local_cursor() {
        let state = test_state();
        let mut local = state.local_swarm_tx.subscribe();
        let mut shared = state.events_tx.subscribe();
        let folder = std::env::temp_dir();
        let start = json!({"hook_event_name":"SubagentStart","session_id":"owner","agent_id":"worker","cwd":folder});
        let _ = codex_hook(State(state.clone()), Delegation::default(), Json(start)).await;
        let id = "codex-sub-worker";
        {
            let mut output = state.hook_output.lock().unwrap();
            let worker = output.active.get_mut(id).unwrap();
            for (item, text) in [
                ("a", "Reading"),
                ("a", "Reading files"),
                ("a", "Reading files"),
                ("a", "Reading"),
                ("b", "Ready"),
            ] {
                worker.emit(&state, id, Some(item), text, now_epoch_ms());
            }
        }
        let final_hook = json!({"hook_event_name":"Stop","session_id":"worker",
            "last_assistant_message":"Ready to review","lastUserInput":"not part of the answer"});
        let _ = codex_hook(
            State(state.clone()),
            Delegation::default(),
            Json(final_hook),
        )
        .await;
        let mut order = Vec::new();
        while let Ok(event) = local.try_recv() {
            match event {
                SwarmEvent::Token {
                    request_id,
                    token_kind: SwarmTokenKind::Output,
                    text,
                    ..
                } => {
                    assert_eq!(request_id, id);
                    order.push(text);
                }
                SwarmEvent::Complete { .. } => order.push("completed".into()),
                _ => {}
            }
        }
        assert_eq!(
            order,
            ["Reading", " files", "\nReady", " to review", "completed"]
        );
        assert!(!state.hook_output.lock().unwrap().active.contains_key(id));
        while let Ok(event) = shared.try_recv() {
            assert!(!matches!(
                event,
                murmur_core::StreamEvent::Swarm {
                    event: SwarmEvent::Token {
                        token_kind: SwarmTokenKind::Output,
                        ..
                    }
                }
            ));
        }
        assert!(
            state
                .swarm_snapshot()
                .runs
                .iter()
                .all(|r| r.output_preview.is_empty())
        );
    }

    #[tokio::test]
    async fn claude_messages_require_the_same_active_child_and_session() {
        let state = test_state();
        let mut feed = state.local_swarm_tx.subscribe();
        for payload in [
            json!({"hook_event_name":"SubagentStart","session_id":"one","agent_id":"worker"}),
            json!({"hook_event_name":"AssistantMessage","session_id":"two","agent_id":"worker","text":"wrong owner"}),
            json!({"hook_event_name":"AssistantMessage","session_id":"one","agent_id":"other","text":"wrong child"}),
            json!({"hook_event_name":"AssistantMessage","session_id":"one","agent_id":"worker","text":"Visible"}),
            json!({"hook_event_name":"SubagentStop","session_id":"one","agent_id":"worker","last_assistant_message":"Visible"}),
            json!({"hook_event_name":"AssistantMessage","session_id":"one","agent_id":"worker","text":"too late"}),
        ] {
            let _ =
                claude_code_hook(State(state.clone()), Delegation::default(), Json(payload)).await;
        }
        assert_eq!(
            outputs(&mut feed),
            vec![("cc-sub-worker".into(), "Visible".into())]
        );
    }

    #[tokio::test]
    async fn hook_output_needs_a_live_subagent_and_never_reads_private_fields() {
        let state = test_state();
        let mut feed = state.local_swarm_tx.subscribe();
        let start =
            json!({"hookEventName":"SubagentStart","session_id":"parent","agent_id":"child"});
        let mut dispatch = normalize_kimi_hook(&start, now_epoch_ms()).pop().unwrap();
        let id = "kimi-sub-child";
        let output = json!({"hookEventName":"SubagentStop","lastAssistantMessage":"Visible"});
        let mut cache = HookOutput::default();
        cache.start(id, "parent", "kimi", "model");
        cache.message(&state, id, "parent", &output, now_epoch_ms());
        assert!(
            outputs(&mut feed).is_empty(),
            "an unknown run must not be created"
        );
        let SwarmEvent::Dispatch { task_type, .. } = &mut dispatch else {
            unreachable!()
        };
        *task_type = Some("tool".to_owned());
        state.record_swarm_event(dispatch);
        cache.message(
            &state,
            id,
            "parent",
            &json!({"event":"AssistantMessage","text":"wrong kind"}),
            now_epoch_ms(),
        );
        assert!(outputs(&mut feed).is_empty(), "wrong run kind");

        let _ = kimi_hook(State(state.clone()), Json(start)).await;
        for fields in [
            json!({"prompt":"user","text":"user","lastUserInput":"user","tool_result":"result",
                   "reasoning":"hidden","transcript_path":"/nonexistent"}),
            json!({"role":"user","lastAssistantMessage":"user"}),
            json!({"message":{"role":"assistant","content":"thinking","phase":"analysis"}}),
            json!({"message":{"role":"assistant","content":"private","hidden":true}}),
            json!({"assistant_message":"<think>hidden</think>"}),
            json!({"assistant_message":"Authorization: Bearer fake"}),
            json!({"assistant_message":"sk-placeholder"}),
        ] {
            let mut payload = fields;
            payload["event"] = json!("PreToolUse");
            payload["session_id"] = json!("parent");
            payload["agent_id"] = json!("child");
            let _ = kimi_hook(State(state.clone()), Json(payload)).await;
        }
        assert!(outputs(&mut feed).is_empty());
        let _ = kimi_hook(
            State(state.clone()),
            Json(json!({"hookEventName":"SubagentStop",
            "session_id":"parent","agent_id":"child","lastAssistantMessage":"Visible"})),
        )
        .await;
        assert_eq!(outputs(&mut feed), vec![(id.into(), "Visible".into())]);
    }

    #[tokio::test]
    async fn antigravity_requires_a_public_launch_and_an_already_bound_child() {
        for (private, bind) in [(false, true), (true, true), (false, false)] {
            let state = test_state();
            let mut feed = state.local_swarm_tx.subscribe();
            let launch = json!({"hookEventName":"PreToolUse","conversationId":"parent","private":private,
                "toolCall":{"name":"invoke_subagent","id":"launch","args":{"Role":"Reviewer"}}});
            let _ =
                antigravity_hook(State(state.clone()), Delegation::default(), Json(launch)).await;
            if bind {
                let child = json!({"hookEventName":"SessionStart","conversationId":"child"});
                let _ = antigravity_hook(State(state.clone()), Delegation::default(), Json(child))
                    .await;
            }
            let stop = json!({"hookEventName":"Stop","conversationId":"child","lastAssistantMessage":"Done"});
            let _ = antigravity_hook(State(state.clone()), Delegation::default(), Json(stop)).await;
            let expected: Vec<(String, String)> = if !private && bind {
                vec![("agy-sub-launch".into(), "Done".into())]
            } else {
                Vec::new()
            };
            assert_eq!(outputs(&mut feed), expected);
        }
    }

    #[tokio::test]
    async fn private_worker_stays_private_even_when_the_stop_omits_the_flag() {
        let state = test_state();
        let mut feed = state.local_swarm_tx.subscribe();
        for payload in [
            json!({"event":"SubagentStart","session_id":"owner","agent_id":"worker","private":true}),
            json!({"event":"SubagentStop","session_id":"owner","agent_id":"worker","lastAssistantMessage":"hidden"}),
        ] {
            let _ = cursor_hook(State(state.clone()), Json(payload)).await;
        }
        assert!(outputs(&mut feed).is_empty());
    }
}
