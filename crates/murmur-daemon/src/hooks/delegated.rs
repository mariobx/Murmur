//! The bridge owns the lifetime of a delegated run. Vendor hooks can add
//! activity and children to that run, but cannot start or stop its owner.
use super::*;
use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use murmur_core::SwarmRunSummary;

#[derive(Default)]
pub struct Delegation(pub(super) Option<SwarmRunSummary>);

impl FromRequestParts<Arc<DaemonState>> for Delegation {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, state: &Arc<DaemonState>) -> Result<Self, Self::Rejection> {
        let peer = crate::api::OptionalPeerAddr::from_request_parts(parts, state).await?;
        let run = if peer.is_loopback()
            && let Some(id) = parts.headers.get("x-murmur-delegate-id").and_then(|v| v.to_str().ok())
        {
            let node = match parts.uri.path() {
                "/api/v1/hooks/codex" => "codex-cli",
                "/api/v1/hooks/claude-code" => "claude-cli",
                "/api/v1/hooks/antigravity" => "antigravity-cli",
                _ => return Ok(Self::default()),
            };
            state.open_cli_run(id, node)
        } else {
            None
        };
        Ok(Self(run))
    }
}

impl Delegation {
    pub(super) fn id(&self) -> Option<&str> {
        self.0.as_ref().map(|r| r.request_id.as_str())
    }

    // Native IDs are only unique within one CLI. Scope before Codex's session
    // lookup and Antigravity's pending-launch matching, including child hooks.
    pub(super) fn scope(&self, payload: &mut Value) {
        let Some(id) = self.id() else { return };
        for path in [
            "/session_id", "/sessionId", "/conversation_id", "/conversationId",
            "/agent_id", "/agentId", "/subagent_id", "/subagentId", "/teammate_id",
            "/parent_agent_id", "/parentAgentId", "/parent_id", "/parentId",
            "/tool_use_id", "/toolUseId", "/call_id", "/toolCall/id", "/swarm_id",
            "/tool_input/parent_agent_id", "/tool_input/parent_id",
        ] {
            if let Some(Value::String(value)) = payload.pointer_mut(path)
                && !value.trim().is_empty()
            {
                *value = format!("{id}/{value}");
            }
        }
    }

    pub(super) fn route(&self, events: &mut Vec<SwarmEvent>, payload: &Value, now_ms: i64) {
        let Some(run) = &self.0 else { return };
        events.retain_mut(|event| match event {
            SwarmEvent::OrchestratorPulse { .. } => false,
            SwarmEvent::Dispatch { orchestrator, parent_request_id, .. } => {
                *orchestrator = run.orchestrator.clone();
                parent_request_id.get_or_insert_with(|| run.request_id.clone());
                true
            }
            _ => true,
        });
        if !events.is_empty() { return; }
        let event = payload_event_name(payload).to_ascii_lowercase().replace(['-', '_'], "");
        if !matches!(event.as_str(), "pretooluse" | "posttooluse" | "beforemcpexecution") { return; }
        let tool = payload_tool_name(payload);
        if tool.is_empty() { return; }
        emit_vendor_subagent_tool_event(
            events, now_ms, run.request_id.clone(), run.node.clone(), run.model.clone(),
            &tool, payload_tool_input(payload), payload, event == "posttooluse",
            payload.get("error").and_then(Value::as_str),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::ConnectInfo;
    use axum::http::Request;
    use std::net::SocketAddr;

    const OWNER: &str = "Codex · project";

    fn start(state: &DaemonState, node_name: &str) {
        let mut event = normalize_claude_code_hook(
            &json!({"hook_event_name":"SubagentStart","agent_id":"worker"}), now_epoch_ms(),
        ).pop().unwrap();
        let SwarmEvent::Dispatch { request_id, correlation_id, node, orchestrator, .. } = &mut event
            else { unreachable!() };
        *request_id = "cli-7".into();
        *correlation_id = Some(request_id.clone());
        *node = node_name.into();
        *orchestrator = OWNER.into();
        state.record_swarm_event(event);
    }

    async fn extract(state: &Arc<DaemonState>, route: &str, ip: Option<[u8; 4]>, id: &str) -> Delegation {
        let (mut parts, _) = Request::builder().uri(format!("/api/v1/hooks/{route}"))
            .header("X-Murmur-Delegate-Id", id).body(()).unwrap().into_parts();
        if let Some(ip) = ip {
            parts.extensions.insert(ConnectInfo(SocketAddr::from((ip, 31337))));
        }
        Delegation::from_request_parts(&mut parts, state).await.unwrap()
    }

    #[tokio::test]
    async fn binding_requires_loopback_correct_vendor_and_open_run() {
        let state = super::super::tests::test_state();
        start(&state, "codex-cli");
        let local = Some([127, 0, 0, 1]);
        for (route, ip, id) in [
            ("codex", Some([192, 168, 1, 2]), "cli-7"),
            ("codex", None, "cli-7"),
            ("claude-code", local, "cli-7"),
            ("codex", local, "cli-8"),
        ] {
            assert!(extract(&state, route, ip, id).await.id().is_none());
        }
        assert_eq!(extract(&state, "codex", local, "cli-7").await.id(), Some("cli-7"));
        let mut event = normalize_claude_code_hook(
            &json!({"hook_event_name":"SubagentStop","agent_id":"worker"}), now_epoch_ms(),
        ).pop().unwrap();
        let SwarmEvent::Complete { request_id, .. } = &mut event else { unreachable!() };
        *request_id = "cli-7".into();
        state.record_swarm_event(event);
        assert!(extract(&state, "codex", local, "cli-7").await.id().is_none());
    }

    #[tokio::test]
    async fn delegated_tools_and_nested_workers_never_become_chat_owners() {
        for (route, node) in [
            ("codex", "codex-cli"), ("claude-code", "claude-cli"), ("antigravity", "antigravity-cli"),
        ] {
            let state = super::super::tests::test_state();
            start(&state, node);
            for event in ["SessionStart", "PreToolUse", "SubagentStart", "Stop"] {
                let delegate = extract(&state, route, Some([127, 0, 0, 1]), "cli-7").await;
                let s = State(Arc::clone(&state));
                if route == "antigravity" {
                    let mut json = json!({
                        "hookEventName":event, "conversationId":"worker", "workspacePaths":["/tmp/child"]
                    });
                    if event == "SubagentStart" {
                        json["hookEventName"] = json!("PreToolUse");
                        json["toolCall"] = json!({"name":"invoke_subagent","id":"nested","args":{"Role":"Tester"}});
                    } else if event == "PreToolUse" {
                        json["toolCall"] = json!({"name":"read_file","id":"read","args":{"Path":"sample.rs"}});
                    }
                    let _ = antigravity_hook(s, delegate, Json(json)).await;
                } else {
                    let mut json = json!({
                        "hook_event_name":event, "session_id":"worker", "cwd":"/tmp/child"
                    });
                    if event == "SubagentStart" {
                        json["agent_id"] = json!("nested");
                    } else if event == "PreToolUse" {
                        json["tool_name"] = json!("Read");
                        json["tool_input"] = json!({"file_path":"sample.rs"});
                    }
                    if route == "codex" {
                        let _ = codex_hook(s, delegate, Json(json)).await;
                    } else {
                        let _ = claude_code_hook(s, delegate, Json(json)).await;
                    }
                }
            }
            let snapshot = state.swarm_snapshot();
            assert_eq!(snapshot.orchestrators.len(), 1, "{route}");
            let owner = &snapshot.orchestrators[0];
            assert_eq!(owner.name, OWNER);
            assert_ne!(owner.status, "idle");
            assert!(owner.active_sessions.is_empty());
            assert!(owner.workspace_path.is_none());
            assert_eq!(snapshot.runs.len(), 2);
            let run = snapshot.runs.iter().find(|r| r.request_id == "cli-7").unwrap();
            assert!(!run.phase.is_terminal());
            assert!(!run.tool_preview.is_empty(), "{route}");
            let child = snapshot.runs.iter().find(|r| r.request_id != "cli-7").unwrap();
            assert_eq!(child.parent_request_id.as_deref(), Some("cli-7"));
            assert_eq!(child.orchestrator, OWNER);
        }
    }

    #[tokio::test]
    async fn cli_exit_retires_only_its_unconfirmed_foreground_commands() {
        use murmur_core::{TaskOrbState, ScheduledTaskRecord};
        for outcome in ["success", "timeout", "cancel"] {
            let state = super::super::tests::test_state();
            start(&state, "codex-cli");
            let mut guard = crate::router::SwarmRunGuard::new(
                state.clone(), "cli-7".into(), "cli-7".into(), "codex-cli".into(),
                "model".into(), None, std::time::Instant::now(),
            );
            let pre = json!({"hook_event_name":"PreToolUse","session_id":"session",
                "tool_name":"Bash","tool_use_id":"exec-123","tool_input":{"toolSummary":"cd"}});
            let delegate = || extract(&state, "codex", Some([127,0,0,1]), "cli-7");
            let _ = codex_hook(State(state.clone()), delegate().await, Json(pre.clone())).await;
            let original = state.running_external_commands().pop().unwrap();
            assert_eq!(original.parent_request_id.as_deref(), Some("cli-7"));
            let add = |id: &str, parent: &str, bg: bool| {
                let mut task = ScheduledTaskRecord {
                    id: format!("ext-cmd-scope-{id}"), parent_request_id: Some(parent.into()),
                    ..original.clone()
                };
                if bg { task.last_output = "background".into(); }
                state.upsert_scheduled_task(&task, true);
                task
            };
            let sibling = add("cli-70/exec-123", "cli-70", false);
            let child = add("cli-7/exec-child", "codex-sub-cli-7/nested", false);
            let bg = add("cli-7/exec-bg", "cli-7", true);
            let mut confirmed = add("cli-7/exec-confirmed", "cli-7", false);
            confirmed.vendor_task_id = Some("conv/task-7".into());
            state.upsert_scheduled_task(&confirmed, true);
            let stale = delegate().await;
            let mut rx = state.local_swarm_tx.subscribe();
            match outcome {
                "success" => guard.set_status(200),
                "timeout" => guard.set_error(Some(500), "timeout"),
                _ => {}
            }
            drop(guard);
            assert!(state.get_task(&original.id).is_none());
            assert!(state.get_task(&child.id).is_none());
            for survivor in [sibling, bg, confirmed] {
                assert_eq!(state.get_task(&survivor.id).unwrap(), survivor);
            }
            assert_eq!(std::iter::from_fn(|| rx.try_recv().ok()).filter(|e| matches!(
                e, SwarmEvent::TaskOrb { task, heartbeat: false, .. }
                    if task.state == TaskOrbState::Killed && task.last_ok.is_none()
            )).count(), 2);
            let _ = codex_hook(State(state.clone()), stale, Json(pre)).await;
            assert!(state.get_task(&original.id).is_none());
        }
    }
}
