#![forbid(unsafe_code)]

mod codex_projects;
#[cfg(unix)]
pub(crate) mod codex_commands;
mod output;
#[cfg(unix)]
pub(crate) use output::public as public_hook_content;
pub(crate) use output::{HookOutput, local_prompt};
mod delegated;
pub use delegated::Delegation;
mod schedules;
mod commands;
mod agy_commands;

pub(crate) use codex_projects::CodexProjects;

use std::path::PathBuf;
use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use murmur_core::{
    BackendKind, OrchestratorMode, SwarmEvent, SwarmTokenKind, compose_orchestrator_id,
    truncate_utf8, workspace_basename,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::state::{
    DaemonState, ExternalSubagentEntry, PendingSubagentLaunch, VendorSubagentStartParams,
    VendorToolStartParams, VendorTurnParams, now_epoch_ms,
};

fn non_empty_str(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn extract_workspace_path_from_payload(payload: &Value) -> Option<String> {
    if let Some(arr) = payload.get("workspacePaths").and_then(Value::as_array) {
        for item in arr {
            if let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                return Some(s.to_string());
            }
        }
    }
    for key in ["cwd", "workingDirectory", "workspace", "workspace_root"] {
        if let Some(s) = non_empty_str(payload.get(key)) {
            return Some(s);
        }
    }
    None
}

fn extract_workspace_from_payload(payload: &Value) -> Option<String> {
    if let Some(arr) = payload.get("workspacePaths").and_then(Value::as_array) {
        for item in arr {
            if let Some(s) = item.as_str()
                && let Some(ws) = workspace_basename(s)
            {
                return Some(ws);
            }
        }
    }
    for key in ["workspace", "project", "cwd", "workingDirectory", "workspace_root"] {
        if let Some(s) = non_empty_str(payload.get(key))
            && let Some(ws) = workspace_basename(&s)
        {
            return Some(ws);
        }
    }
    None
}

fn looks_like_verify_cmd(cmd: &str) -> bool {
    let l = cmd.to_ascii_lowercase();
    l.contains("cargo test")
        || l.contains("cargo clippy")
        || l.contains("cargo check")
        || l.contains("pytest")
        || l.contains("ruff")
        || l.contains("vitest")
        || l.contains("jest")
        || l.contains("npm test")
        || l.contains("go test")
}

/// Maps a subagent model identifier onto its vendor node so Pods & Petals get the exact
/// company logo and signature brand color (e.g. `Gemini Helium (Low)` -> `"google"`).
pub(crate) fn infer_subagent_node(default_node: &str, model: &str) -> String {
    let m = model.trim().to_ascii_lowercase();
    let tail = m.rsplit('/').next().unwrap_or(&m);
    if m.contains("gemini") || m.contains("google") {
        "google".to_string()
    } else if m.contains("claude") || m.contains("anthropic") {
        "anthropic".to_string()
    } else if m.contains("kimi") || m.contains("moonshot") {
        "kimi".to_string()
    } else if m.contains("deepseek") {
        "deepseek".to_string()
    } else if m.contains("grok") || m.contains("xai") || m.contains("x-ai/") {
        "xai".to_string()
    } else if m.contains("mistral")
        || m.contains("codestral")
        || m.contains("devstral")
        || m.contains("mixtral")
    {
        "mistral".to_string()
    } else if m.contains("hermes") || m.contains("nous") {
        "nous".to_string()
    } else if m.contains("codex")
        || m.contains("openai")
        || m.contains("chatgpt")
        || tail.starts_with("gpt-")
        || tail.starts_with("o1")
        || tail.starts_with("o3")
        || tail.starts_with("o4")
    {
        "openai".to_string()
    } else {
        default_node.to_string()
    }
}

/// Formats any tool or MCP invocation cleanly for Swarm spark pills.
/// - `call_mcp_tool` with `{ServerName, ToolName}` -> `mcp:<server>.<tool>`
/// - `mcp__server__tool` -> `mcp:<server>.<tool>`
/// - Standard tools (`Bash`, `Read`, `run_command`, `apply_patch`, etc.) preserved crisply.
pub(crate) fn format_tool_label(tool_name: &str, args: Option<&Value>) -> String {
    let trimmed = tool_name.trim();
    if trimmed.eq_ignore_ascii_case("call_mcp_tool") {
        let server = non_empty_str(args.and_then(|a| a.get("ServerName")))
            .or_else(|| non_empty_str(args.and_then(|a| a.get("server_name"))))
            .or_else(|| non_empty_str(args.and_then(|a| a.get("server"))));
        let tool = non_empty_str(args.and_then(|a| a.get("ToolName")))
            .or_else(|| non_empty_str(args.and_then(|a| a.get("tool_name"))))
            .or_else(|| non_empty_str(args.and_then(|a| a.get("tool"))));
        return match (server, tool) {
            (Some(s), Some(t)) => format!("mcp:{s}.{t}"),
            (None, Some(t)) => format!("mcp:{t}"),
            (Some(s), None) => format!("mcp:{s}"),
            (None, None) => "mcp".to_string(),
        };
    }
    if let Some(rest) = trimmed.strip_prefix("mcp__") {
        if let Some((srv, tool)) = rest.split_once("__") {
            return format!("mcp:{srv}.{tool}");
        }
        return format!("mcp:{rest}");
    }
    trimmed.to_string()
}

pub(crate) fn extract_tool_detail(args: Option<&Value>, payload: &Value) -> Option<String> {
    if let Some(a) = args {
        for key in [
            "toolSummary",
            "CommandLine",
            "command",
            "cmd",
            "Path",
            "file_path",
            "path",
            "TargetFile",
            "pattern",
            "query",
            "url",
            "description",
            "ToolName",
            "prompt",
        ] {
            if let Some(s) = non_empty_str(a.get(key)) {
                return Some(truncate_utf8(&s, 140));
            }
        }
    }
    for key in ["command", "file_path", "path", "detail", "description", "prompt"] {
        if let Some(s) = non_empty_str(payload.get(key)) {
            return Some(truncate_utf8(&s, 140));
        }
    }
    None
}

fn is_shell_tool(tool_name: &str) -> bool {
    matches!(
        tool_name.trim().to_ascii_lowercase().as_str(),
        "run_command" | "bash" | "shell" | "exec" | "exec_command" | "terminal" | "run_shell_command"
    )
}

fn is_write_tool(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "write_file"
            | "edit_file"
            | "write_to_file"
            | "replace_file_content"
            | "multi_replace_file_content"
    )
}

fn is_allowed_orchestrate_write(
    target: &std::path::Path,
    ws_root: &std::path::Path,
    artifact_dir: Option<&std::path::Path>,
) -> bool {
    let resolved = std::fs::canonicalize(target).unwrap_or_else(|_| target.to_path_buf());
    if let Some(art) = artifact_dir {
        let art_res = std::fs::canonicalize(art).unwrap_or_else(|_| art.to_path_buf());
        if resolved.starts_with(&art_res) {
            return true;
        }
    }
    let s = resolved.to_string_lossy();
    if s.contains("/.gemini/") && s.contains("/scratch/") {
        return true;
    }
    let ws_res = std::fs::canonicalize(ws_root).unwrap_or_else(|_| ws_root.to_path_buf());
    if !resolved.starts_with(&ws_res) {
        return true;
    }
    if resolved.starts_with(ws_res.join("milestones"))
        && resolved
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("md"))
    {
        return true;
    }
    false
}

fn is_antigravity_subagent_tool(tool_name: &str, args: Option<&Value>) -> bool {
    tool_name == "invoke_subagent"
        || tool_name == "run_workflow"
        || (tool_name == "swarm"
            && non_empty_str(args.and_then(|a| a.get("action"))).as_deref() == Some("add"))
}

#[allow(clippy::too_many_arguments)]
fn build_antigravity_subagent_launches(
    payload: &Value,
    tool_name: &str,
    tool_id: Option<&str>,
    args: Option<&Value>,
    parent_conv_id: Option<&str>,
    parent_request_id: Option<&str>,
    orchestrator: &str,
    workspace: Option<&str>,
    now_ms: i64,
) -> (Vec<PendingSubagentLaunch>, Vec<SwarmEvent>) {
    let model_name = non_empty_str(payload.get("modelName"));
    let goal = non_empty_str(payload.get("lastUserInput"))
        .filter(|s| {
            let l = s.trim().to_ascii_lowercase();
            !(l.starts_with("log scanner (")
                || l.starts_with("issue fixer (")
                || l.starts_with("[5-min")
                || l.starts_with("[20-min")
                || l.contains("(iteration ")
                || l.contains("finished with result:"))
        })
        .map(|s| truncate_utf8(&s, 180));
    let raw_model = non_empty_str(args.and_then(|a| a.get("Model")))
        .or_else(|| non_empty_str(args.and_then(|a| a.get("model"))))
        .or(model_name);
    let model = match raw_model.as_deref() {
        None | Some("inherit") | Some("auto") | Some("") => "Antigravity Subagent".to_string(),
        Some(m) => m.to_string(),
    };
    let node = infer_subagent_node("antigravity", &model);
    let base_suffix = tool_id
        .map(str::to_string)
        .unwrap_or_else(|| format!("{now_ms}"));

    let mut launches = Vec::new();
    let mut events = Vec::new();

    // Handle `swarm(action="add")` with sharded `tasks` array or `n > 1` copies!
    let mut workers: Vec<(String, String, String)> = Vec::new();
    if tool_name == "swarm" {
        let base_name = non_empty_str(args.and_then(|a| a.get("name")))
            .unwrap_or_else(|| "worker".to_string());
        let brief = non_empty_str(args.and_then(|a| a.get("brief"))).unwrap_or_default();
        if let Some(tasks) = args.and_then(|a| a.get("tasks")).and_then(Value::as_array)
            && !tasks.is_empty()
        {
            for (i, t) in tasks.iter().enumerate() {
                let target = t.as_str().unwrap_or("").trim();
                let role = format!("{base_name}-{}", i + 1);
                let prompt = if target.is_empty() {
                    brief.clone()
                } else {
                    format!("{target}: {brief}")
                };
                workers.push((format!("{base_suffix}-{}", i + 1), role, prompt));
            }
        } else {
            let count = args
                .and_then(|a| a.get("n"))
                .and_then(Value::as_u64)
                .unwrap_or(1)
                .clamp(1, 16) as usize;
            if count > 1 {
                for i in 0..count {
                    workers.push((
                        format!("{base_suffix}-{}", i + 1),
                        format!("{base_name}-{}", i + 1),
                        brief.clone(),
                    ));
                }
            } else {
                workers.push((base_suffix.clone(), base_name, brief));
            }
        }
    } else if tool_name == "run_workflow" {
        let desc = non_empty_str(args.and_then(|a| a.get("Description")))
            .unwrap_or_else(|| "Workflow".to_string());
        workers.push((base_suffix.clone(), "Workflow".to_string(), desc));
    } else {
        let role = non_empty_str(args.and_then(|a| a.get("Role")))
            .or_else(|| non_empty_str(args.and_then(|a| a.get("TypeName"))))
            .unwrap_or_else(|| "subagent".to_string());
        let prompt = non_empty_str(args.and_then(|a| a.get("Prompt"))).unwrap_or_default();
        workers.push((base_suffix.clone(), role, prompt));
    }

    let share_prompt = output::public(payload) && output::public(&payload["toolCall"])
        && args.is_none_or(output::public);
    for (suffix, role, prompt) in workers {
        let req_id = format!("agy-sub-{suffix}");
        launches.push(PendingSubagentLaunch {
            tool_id: tool_id.unwrap_or(&suffix).to_string(),
            request_id: req_id.clone(),
            parent_conv_id: parent_conv_id.map(str::to_string),
            parent_request_id: parent_request_id.map(str::to_string),
            parent_orch: orchestrator.to_string(),
            workspace: workspace.map(str::to_string),
            node: node.clone(),
            model: model.clone(),
            role: role.clone(),
            prompt_prefix: truncate_utf8(&prompt, 240),
            started_at_ms: now_ms,
        });

        // The matching prefix stays internal. Never put a suppressed assignment on the card.
        let prompt = if share_prompt && !output::sensitive(&prompt) { prompt } else { String::new() };
        if parent_request_id.is_none() {
            events.push(SwarmEvent::OrchestratorPulse {
                ts_ms: now_ms,
                orchestrator: orchestrator.to_string(),
                goal: goal.clone(),
                status: "active".to_string(),
                active_task: Some(format!("Spawned {role}")),
                detail: (!prompt.is_empty()).then(|| truncate_utf8(&prompt, 160)),
                session_id: parent_conv_id.map(str::to_string),
            });
        }
        events.push(SwarmEvent::Dispatch {
            ts_ms: now_ms,
            request_id: req_id,
            correlation_id: None,
            parent_request_id: parent_request_id.map(str::to_string),
            orchestrator: orchestrator.to_string(),
            agent_name: Some(role),
            node: node.clone(),
            backend: BackendKind::Remote,
            model: model.clone(),
            asked_model: model.clone(),
            task_type: Some("subagent".to_string()),
            peer_access: None,
            route_reason: Some(match tool_name {
                "swarm" => "Antigravity swarm worker".to_string(),
                "run_workflow" => "Antigravity workflow".to_string(),
                _ => "Antigravity subagent".to_string(),
            }),
            attempt: Some(1),
            prompt_preview: truncate_utf8(&prompt, 1024),
            system_preview: None,
            stream: true,
            trace_id: parent_conv_id.map(str::to_string),
            span_id: tool_id.map(str::to_string),
        });
    }

    (launches, events)
}

/// `POST /api/v1/hooks/antigravity`
///
/// Unified Antigravity lifecycle hook:
/// - Tracks background `invoke_subagent`, `swarm(action="add")`, and `run_workflow` launches by
///   pairing each spawned subagent's own `conversationId` via workspace + `lastUserInput`/FIFO
///   (since Antigravity `PostToolUse` does not receive `toolResult`).
/// - Routes every subagent tool call (`run_command`, `read_file`, `edit_file`, `call_mcp_tool`,
///   etc.) directly onto that subagent's Pod/Petal as live flint sparks until its own `Stop` hook.
/// - Supports multi-hop subagent -> sub-subagent nesting via `parent_request_id`.
/// - Enforces optional per-workspace Murmur Stage 1 edit guardrails and `PreInvocation` reminders.
/// - Always returns `200 OK` (default `{}`) so hooks remain fail-open.
pub(crate) async fn antigravity_endpoint(
    State(state): State<Arc<DaemonState>>,
    delegate: Delegation,
    peer: crate::api::OptionalPeerAddr,
    Json(payload): Json<Value>,
) -> impl IntoResponse {
    let local = peer.is_loopback() && delegate.id().is_none() && state.agents.is_on();
    let cid = payload["conversationId"].as_str().filter(|id| local && crate::agents::antigravity::uuid(id))
        .filter(|_| matches!(payload["hookEventName"].as_str(),
            Some("PreInvocation" | "SessionStart" | "Stop" | "PostToolUse" | "PreToolUse")))
        .map(str::to_owned);
    let response = antigravity_hook(State(state.clone()), delegate, Json(payload)).await;
    if let Some(cid) = cid {
        agy_commands::watch(&state, cid);
    }
    response
}

pub async fn antigravity_hook(
    State(state): State<Arc<DaemonState>>,
    delegate: Delegation,
    Json(mut payload): Json<Value>,
) -> impl IntoResponse {
    let now_ms = now_epoch_ms();
    delegate.scope(&mut payload);
    let hook_event = payload
        .get("hookEventName")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let conv_id = non_empty_str(payload.get("conversationId")).or_else(|| delegate.id().map(|id| format!("{id}/root")));
    let ws_path = extract_workspace_path_from_payload(&payload);
    let workspace = extract_workspace_from_payload(&payload);
    let last_user_input = non_empty_str(payload.get("lastUserInput"));
    let model_name = non_empty_str(payload.get("modelName"));
    let tc = payload.get("toolCall");
    let tool_name = non_empty_str(tc.and_then(|t| t.get("name"))).unwrap_or_default();
    let tool_id = non_empty_str(tc.and_then(|t| t.get("id")));
    let args = tc.and_then(|t| t.get("args"));

    // 1. Check whether this `conversationId` belongs to an active or newly spawned background
    //    Antigravity subagent!
    if let Some(ref cid) = conv_id {
        let known = state.touch_subagent_conversation(cid, now_ms);
        let was_bound = known.is_some();
        let bound = known.or_else(|| {
            if matches!(
                hook_event,
                "SessionStart" | "PreInvocation" | "PreToolUse" | "PostToolUse" | "Stop"
            ) {
                state.try_bind_subagent_conversation(
                    cid,
                    workspace.as_deref(),
                    last_user_input.as_deref(),
                    model_name.as_deref(),
                    now_ms,
                )
            } else {
                None
            }
        });

        if let Some(sub) = bound {
            // Never forward text from a Stop which only guessed its worker by FIFO.
            if delegate.id().is_none() {
                output::antigravity(&state, cid, &sub, &payload, was_bound, now_ms);
            }
            match hook_event {
                "PreToolUse" if is_antigravity_subagent_tool(&tool_name, args) => {
                    // Multi-hop: a background subagent is spawning its own child subagent!
                    let (launches, mut events) = build_antigravity_subagent_launches(
                        &payload,
                        &tool_name,
                        tool_id.as_deref(),
                        args,
                        Some(cid.as_str()),
                        Some(&sub.request_id),
                        &sub.parent_orch,
                        sub.workspace.as_deref().or(workspace.as_deref()),
                        now_ms,
                    );
                    let mut trace_ids: std::collections::HashMap<String, (String, String)> =
                        std::collections::HashMap::new();
                    for launch in launches {
                        if let Some(ids) = state.vendor_subagent_start(
                            VendorSubagentStartParams {
                                request_id: launch.request_id.clone(),
                                parent_session_key: None,
                                parent_subagent_request_id: Some(sub.request_id.clone()),
                                orchestrator: launch.parent_orch.clone(),
                                harness: "Antigravity".to_string(),
                                node: launch.node.clone(),
                                model: launch.model.clone(),
                                role: launch.role.clone(),
                                workspace: launch.workspace.clone(),
                                prompt: launch.prompt_prefix.clone(),
                            },
                            now_ms,
                        ) {
                            trace_ids.insert(launch.request_id.clone(), ids);
                        }
                        if delegate.id().is_none() {
                            output::antigravity_launch(&state, &launch, &payload);
                        }
                        state.register_pending_subagent_launch(launch);
                    }
                    for ev in &mut events {
                        if let SwarmEvent::Dispatch {
                            request_id,
                            trace_id,
                            span_id,
                            ..
                        } = ev
                            && let Some((tid, sid)) = trace_ids.get(request_id)
                        {
                            *trace_id = Some(tid.clone());
                            *span_id = Some(sid.clone());
                        }
                    }
                    for ev in events {
                        state.record_swarm_event(ev);
                    }
                }
                "PreToolUse" if !tool_name.is_empty() => {
                    capture_external_task_orb(
                        &state,
                        hook_event,
                        &tool_name,
                        tool_id.as_deref(),
                        args,
                        &payload,
                        &sub.parent_orch,
                        ws_path.as_deref().or(sub.workspace.as_deref()),
                        Some(&sub.request_id),
                        now_ms,
                    );
                    let label = format_tool_label(&tool_name, args);
                    let detail = extract_tool_detail(args, &payload).unwrap_or_default();
                    let args_preview = args.map(|a| truncate_utf8(&a.to_string(), 1024));
                    state.vendor_tool_start(
                        VendorToolStartParams {
                            session_key: format!("antigravity:{cid}"),
                            subagent_request_id: Some(sub.request_id.clone()),
                            tool_call_id: tool_id.clone(),
                            orchestrator: sub.parent_orch.clone(),
                            harness: "Antigravity".to_string(),
                            node: sub.node.clone(),
                            model: sub.model.clone(),
                            workspace: sub.workspace.clone().or_else(|| workspace.clone()),
                            prompt: None,
                            tool_label: label.clone(),
                            detail: (!detail.is_empty()).then(|| detail.clone()),
                            args_preview,
                        },
                        now_ms,
                    );
                    state.record_swarm_event(SwarmEvent::Token {
                        ts_ms: now_ms,
                        request_id: sub.request_id,
                        correlation_id: None,
                        node: sub.node,
                        model: sub.model,
                        token_kind: SwarmTokenKind::ToolCall,
                        text: format!("{label}({detail})"),
                        decode_tps: 0.0,
                    });
                }
                "PostToolUse" => {
                    capture_external_task_orb(
                        &state,
                        hook_event,
                        &tool_name,
                        tool_id.as_deref(),
                        args,
                        &payload,
                        &sub.parent_orch,
                        ws_path.as_deref().or(sub.workspace.as_deref()),
                        Some(&sub.request_id),
                        now_ms,
                    );
                    let error = non_empty_str(payload.get("error"));
                    if is_antigravity_subagent_tool(&tool_name, args) {
                        if let Some(err_msg) = error
                            && let Some(ref tid) = tool_id
                            && let Some(cancelled) = state.cancel_pending_subagent_launch(tid)
                        {
                            let real_trace_id = state.vendor_subagent_finish(
                                &cancelled.request_id,
                                false,
                                Some(truncate_utf8(&err_msg, 512)),
                                now_ms,
                            );
                            state.record_swarm_event(SwarmEvent::Complete {
                                ts_ms: now_ms,
                                request_id: cancelled.request_id,
                                correlation_id: None,
                                node: cancelled.node,
                                model: cancelled.model,
                                ok: false,
                                status_code: 500,
                                latency_ms: (now_ms - cancelled.started_at_ms).max(0) as f64,
                                ttft_ms: None,
                                decode_tps: 0.0,
                                prompt_tokens: 0,
                                completion_tokens: 0,
                                reasoning_tokens: 0,
                                error: Some(truncate_utf8(&err_msg, 512)),
                                trace_id: real_trace_id.or_else(|| Some(cid.clone())),
                            });
                        }
                    } else {
                        let label = format_tool_label(&tool_name, args);
                        state.vendor_tool_finish(
                            &format!("antigravity:{cid}"),
                            Some(&sub.request_id),
                            tool_id.as_deref(),
                            &label,
                            error.as_deref().map(|e| truncate_utf8(e, 512)),
                            now_ms,
                        );
                        if is_shell_tool(&tool_name) {
                            let cmd = non_empty_str(args.and_then(|a| a.get("CommandLine")))
                                .or_else(|| non_empty_str(args.and_then(|a| a.get("command"))))
                                .unwrap_or_default();
                            if looks_like_verify_cmd(&cmd) {
                                let tag = if error.is_none() {
                                    "verify_pass"
                                } else {
                                    "verify_fail"
                                };
                                state.record_swarm_event(SwarmEvent::Token {
                                    ts_ms: now_ms,
                                    request_id: sub.request_id,
                                    correlation_id: None,
                                    node: sub.node,
                                    model: sub.model,
                                    token_kind: SwarmTokenKind::ToolCall,
                                    text: format!("{tag}({})", truncate_utf8(&cmd, 120)),
                                    decode_tps: 0.0,
                                });
                            }
                        } else if let Some(err) = error {
                            state.record_swarm_event(SwarmEvent::Token {
                                ts_ms: now_ms,
                                request_id: sub.request_id,
                                correlation_id: None,
                                node: sub.node,
                                model: sub.model,
                                token_kind: SwarmTokenKind::ToolCall,
                                text: format!("verify_fail({})", truncate_utf8(&err, 120)),
                                decode_tps: 0.0,
                            });
                        }
                    }
                }
                "PreInvocation" | "SessionStart" => {
                    capture_external_task_orb(
                        &state, hook_event, "", None, None, &payload, &sub.parent_orch,
                        ws_path.as_deref().or(sub.workspace.as_deref()), Some(&sub.request_id), now_ms,
                    );
                }
                "Stop" => {
                    capture_external_task_orb(
                        &state,
                        hook_event,
                        "",
                        None,
                        None,
                        &payload,
                        &sub.parent_orch,
                        ws_path.as_deref().or(sub.workspace.as_deref()),
                        Some(&sub.request_id),
                        now_ms,
                    );
                    if let Some(done) = state.complete_subagent_conversation(cid) {
                        let real_trace_id =
                            state.vendor_subagent_finish(&done.request_id, true, None, now_ms);
                        state.record_swarm_event(SwarmEvent::Complete {
                            ts_ms: now_ms,
                            request_id: done.request_id,
                            correlation_id: None,
                            node: done.node,
                            model: done.model,
                            ok: true,
                            status_code: 200,
                            latency_ms: (now_ms - done.started_at_ms).max(0) as f64,
                            ttft_ms: None,
                            decode_tps: 0.0,
                            prompt_tokens: 0,
                            completion_tokens: 0,
                            reasoning_tokens: 0,
                            error: None,
                            trace_id: real_trace_id.or_else(|| Some(cid.clone())),
                        });
                    }
                }
                _ => {}
            }
            return (StatusCode::OK, Json(json!({})));
        }

        // Known normal parent conversation: record it so a second tab in the same workspace
        // never steals a pending subagent launch.
        state.note_parent_conversation(cid, now_ms);
        if delegate.id().is_none() { state.agents.note_hook("Antigravity", cid); }
    }

    let orchestrator = delegate.0.as_ref().map(|run| run.orchestrator.clone())
        .unwrap_or_else(|| compose_orchestrator_id("Antigravity", workspace.as_deref(), None));
    if delegate.id().is_none() && let Some(ref p) = ws_path {
        state.note_orchestrator_workspace_path(&orchestrator, conv_id.as_deref(), p);
    }
    let agy_session_key = format!(
        "antigravity:{}",
        conv_id
            .as_deref()
            .or(workspace.as_deref())
            .unwrap_or("default")
    );
    let agy_model = model_name
        .clone()
        .unwrap_or_else(|| "Antigravity".to_string());

    // 2. Parent launching a background subagent / swarm / workflow: register pending launches
    //    and emit immediate Dispatches (staying alive past PostToolUse until child Stop!).
    if hook_event == "PreToolUse" && is_antigravity_subagent_tool(&tool_name, args) {
        let (launches, mut events) = build_antigravity_subagent_launches(
            &payload,
            &tool_name,
            tool_id.as_deref(),
            args,
            conv_id.as_deref(),
            delegate.id(),
            &orchestrator,
            workspace.as_deref(),
            now_ms,
        );
        let mut trace_ids: std::collections::HashMap<String, (String, String)> =
            std::collections::HashMap::new();
        for launch in launches {
            if let Some(ids) = state.vendor_subagent_start(
                VendorSubagentStartParams {
                    request_id: launch.request_id.clone(),
                    parent_session_key: Some(agy_session_key.clone()),
                    parent_subagent_request_id: delegate.id().map(str::to_string),
                    orchestrator: launch.parent_orch.clone(),
                    harness: "Antigravity".to_string(),
                    node: launch.node.clone(),
                    model: launch.model.clone(),
                    role: launch.role.clone(),
                    workspace: launch.workspace.clone(),
                    prompt: launch.prompt_prefix.clone(),
                },
                now_ms,
            ) {
                trace_ids.insert(launch.request_id.clone(), ids);
            }
            if delegate.id().is_none() {
                output::antigravity_launch(&state, &launch, &payload);
            }
            state.register_pending_subagent_launch(launch);
        }
        for ev in &mut events {
            if let SwarmEvent::Dispatch {
                request_id,
                trace_id,
                span_id,
                ..
            } = ev
                && let Some((tid, sid)) = trace_ids.get(request_id)
            {
                *trace_id = Some(tid.clone());
                *span_id = Some(sid.clone());
            }
        }
        for ev in events {
            state.record_swarm_event(ev);
        }
        return (StatusCode::OK, Json(json!({})));
    }

    if hook_event == "PostToolUse" && is_antigravity_subagent_tool(&tool_name, args) {
        if let Some(err_msg) = non_empty_str(payload.get("error"))
            && let Some(ref tid) = tool_id
        {
            let cancelled = state.cancel_pending_subagent_launch(tid);
            let (req_id, node, model, started) = cancelled
                .map(|c| (c.request_id, c.node, c.model, c.started_at_ms))
                .unwrap_or_else(|| {
                    (
                        format!("agy-sub-{tid}"),
                        "antigravity".to_string(),
                        "Antigravity Subagent".to_string(),
                        now_ms,
                    )
                });
            let real_trace_id = state.vendor_subagent_finish(
                &req_id,
                false,
                Some(truncate_utf8(&err_msg, 512)),
                now_ms,
            );
            state.record_swarm_event(SwarmEvent::Complete {
                ts_ms: now_ms,
                request_id: req_id,
                correlation_id: None,
                node,
                model,
                ok: false,
                status_code: 500,
                latency_ms: (now_ms - started).max(0) as f64,
                ttft_ms: None,
                decode_tps: 0.0,
                prompt_tokens: 0,
                completion_tokens: 0,
                reasoning_tokens: 0,
                error: Some(truncate_utf8(&err_msg, 512)),
                trace_id: real_trace_id.or(conv_id),
            });
        }
        // On success, do NOT close here: background subagents remain alive until their own `Stop`!
        return (StatusCode::OK, Json(json!({})));
    }

    // 2.25 Record Antigravity parent turn & tool flow spans in SQLite Traces.
    match hook_event {
        "PreInvocation" => {
            state.vendor_turn_touch(
                VendorTurnParams {
                    session_key: agy_session_key.clone(),
                    orchestrator: orchestrator.clone(),
                    harness: "Antigravity".to_string(),
                    node: "antigravity".to_string(),
                    model: agy_model.clone(),
                    workspace: workspace.clone(),
                    prompt: last_user_input.clone(),
                },
                now_ms,
            );
        }
        "PreToolUse" if !tool_name.is_empty() => {
            let label = format_tool_label(&tool_name, args);
            let detail = extract_tool_detail(args, &payload);
            let args_preview = args.map(|a| truncate_utf8(&a.to_string(), 1024));
            state.vendor_tool_start(
                VendorToolStartParams {
                    session_key: agy_session_key.clone(),
                    subagent_request_id: None,
                    tool_call_id: tool_id.clone(),
                    orchestrator: orchestrator.clone(),
                    harness: "Antigravity".to_string(),
                    node: "antigravity".to_string(),
                    model: agy_model.clone(),
                    workspace: workspace.clone(),
                    prompt: last_user_input.clone(),
                    tool_label: label,
                    detail,
                    args_preview,
                },
                now_ms,
            );
        }
        "PostToolUse" if !tool_name.is_empty() => {
            let label = format_tool_label(&tool_name, args);
            let error = non_empty_str(payload.get("error")).map(|e| truncate_utf8(&e, 512));
            state.vendor_tool_finish(
                &agy_session_key,
                None,
                tool_id.as_deref(),
                &label,
                error,
                now_ms,
            );
        }
        "Stop" => {
            state.vendor_turn_finish(&agy_session_key, now_ms);
        }
        _ => {}
    }

    // 2.5 Capture external schedules, timers, daemons, kills, and cron heartbeats as Task Orbs.
    capture_external_task_orb(
        &state,
        hook_event,
        &tool_name,
        tool_id.as_deref(),
        args,
        &payload,
        &orchestrator,
        ws_path.as_deref(),
        delegate.id(),
        now_ms,
    );

    // 3. Emit standard telemetry events.
    let mut events = normalize_antigravity_hook(&payload, now_ms);
    delegate.route(&mut events, &payload, now_ms);
    for ev in events {
        state.record_swarm_event(ev);
    }

    // 4. Enforce optional Murmur per-workspace orchestrator policy (default Off -> zero friction).
    let policy = state.get_workspace_policy(ws_path.as_deref());
    if policy.mode != OrchestratorMode::Off {
        if hook_event == "PreInvocation"
            && payload
                .get("invocationNum")
                .and_then(Value::as_u64)
                .unwrap_or(1)
                == 0
        {
            let mode_note = if policy.mode == OrchestratorMode::Orchestrate {
                "Murmur Orchestrate mode active: delegate code/test edits via Murmur MCP (`orchestrate_file` / `orchestrate_batch`) or `murmur run`."
            } else {
                "Murmur Triage mode active: direct edits unlocked for final review and cleanup."
            };
            let silent_note = if policy.silent {
                " Silent mode ON: keep intermediate progress updates to 1-2 terse lines."
            } else {
                ""
            };
            let msg = format!(
                "[murmur | {}] mode={} scope={} silent={} stop_gate={}\n{}{}",
                policy.scope_key,
                policy.mode.as_str(),
                policy.routing_scope.as_str(),
                policy.silent,
                policy.stop_gate,
                mode_note,
                silent_note,
            );
            return (
                StatusCode::OK,
                Json(json!({
                    "injectSteps": [{ "systemMessage": { "systemMessage": msg } }]
                })),
            );
        }

        if hook_event == "PreToolUse" && policy.mode == OrchestratorMode::Orchestrate {
            if tool_name == "run_command" {
                let cmd = non_empty_str(args.and_then(|a| a.get("CommandLine")))
                    .or_else(|| non_empty_str(args.and_then(|a| a.get("command"))))
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                if cmd.contains("murmur mode off")
                    || cmd.contains("murmur mode triage")
                    || cmd.contains("local-orch off")
                    || cmd.contains("local-orch triage")
                {
                    return (
                        StatusCode::OK,
                        Json(json!({
                            "decision": "force_ask",
                            "reason": "Confirm switching Murmur orchestrator mode (unlocks direct code edits)."
                        })),
                    );
                }
            } else if is_write_tool(&tool_name)
                && let Some(raw_target) = non_empty_str(args.and_then(|a| a.get("Path")))
                    .or_else(|| non_empty_str(args.and_then(|a| a.get("TargetFile"))))
                    .or_else(|| non_empty_str(args.and_then(|a| a.get("path"))))
                    .or_else(|| non_empty_str(args.and_then(|a| a.get("file_path"))))
                && let Some(ref wsp) = ws_path
            {
                let ws_root = PathBuf::from(wsp);
                let mut target_path = PathBuf::from(&raw_target);
                if !target_path.is_absolute() {
                    target_path = ws_root.join(&target_path);
                }
                let art_dir =
                    non_empty_str(payload.get("artifactDirectoryPath")).map(PathBuf::from);
                if !is_allowed_orchestrate_write(&target_path, &ws_root, art_dir.as_deref()) {
                    return (
                        StatusCode::OK,
                        Json(json!({
                            "decision": "deny",
                            "reason": format!(
                                "Murmur Orchestrate mode is active: direct edit to '{}' is blocked. Delegate via Murmur MCP `orchestrate_file` or `murmur run`, or request `murmur mode triage`.",
                                target_path.display()
                            )
                        })),
                    );
                }
            }
        }
    }

    (StatusCode::OK, Json(json!({})))
}

fn record_events_and_sync_external_subagents(
    state: &DaemonState,
    vendor_prefix: &str,
    events: Vec<SwarmEvent>,
    now_ms: i64,
) {
    for ev in events {
        match &ev {
            SwarmEvent::Dispatch {
                request_id,
                node,
                model,
                orchestrator,
                ..
            } => {
                state.register_external_subagent(
                    format!("{vendor_prefix}:{request_id}"),
                    ExternalSubagentEntry {
                        request_id: request_id.clone(),
                        node: node.clone(),
                        model: model.clone(),
                        parent_orch: orchestrator.clone(),
                        started_at_ms: now_ms,
                        last_activity_ms: now_ms,
                    },
                );
            }
            SwarmEvent::Token { request_id, .. } => {
                let _ = state.touch_external_subagent(
                    &format!("{vendor_prefix}:{request_id}"),
                    now_ms,
                );
            }
            SwarmEvent::Complete { request_id, .. } => {
                let _ = state.complete_external_subagent(&format!("{vendor_prefix}:{request_id}"));
            }
            SwarmEvent::OrchestratorPulse { .. } | SwarmEvent::TaskOrb { .. } | SwarmEvent::WorkerPrompt { .. } | SwarmEvent::PrivateProgress { .. } => {}
        }
        state.record_swarm_event(ev);
    }
}

/// Names a session in the traces, the same way for hooks and for agents started from here.
pub(crate) fn vendor_session_key(harness_name: &str, session: &str) -> String {
    let harness = compose_orchestrator_id(harness_name, None, None);
    format!("{}:{session}", harness.to_ascii_lowercase().replace(' ', "-"))
}

#[allow(clippy::too_many_arguments)]
fn record_vendor_hook_traces(
    state: &DaemonState,
    delegate: &Delegation,
    harness_name: &str,
    default_node: &str,
    default_model: &str,
    sub_prefix: &str,
    payload: &Value,
    events: &mut [SwarmEvent],
    now_ms: i64,
) {
    let raw_event = payload_event_name(payload);
    let event_key = raw_event.to_ascii_lowercase().replace(['-', '_'], "");
    let workspace = extract_workspace_from_payload(payload);
    let orchestrator = delegate.0.as_ref().map(|run| run.orchestrator.clone())
        .unwrap_or_else(|| compose_orchestrator_id(harness_name, workspace.as_deref(), None));
    let session_id = non_empty_str(payload.get("session_id"))
        .or_else(|| non_empty_str(payload.get("sessionId")))
        .or_else(|| non_empty_str(payload.get("conversation_id")))
        .or_else(|| non_empty_str(payload.get("conversationId")));
    if delegate.id().is_none() && let Some(p) = extract_workspace_path_from_payload(payload) {
        state.note_orchestrator_workspace_path(&orchestrator, session_id.as_deref(), &p);
    }
    if delegate.id().is_none() && let Some(id) = &session_id {
        state.agents.note_hook(harness_name, id);
    }
    let session_key = vendor_session_key(
        harness_name,
        session_id
            .as_deref()
            .or(delegate.id())
            .or(workspace.as_deref())
            .unwrap_or("default"),
    );
    let prompt = non_empty_str(payload.get("prompt"))
        .or_else(|| non_empty_str(payload.get("user_prompt")))
        .or_else(|| non_empty_str(payload.get("lastUserInput")))
        .or_else(|| non_empty_str(payload.get("goal")));
    let model = non_empty_str(payload.get("model"))
        .unwrap_or_else(|| default_model.to_string());
    let node = infer_subagent_node(default_node, &model);
    let tool_name = payload_tool_name(payload);
    let tool_input = payload_tool_input(payload);
    let tool_use_id = non_empty_str(payload.get("tool_use_id"))
        .or_else(|| non_empty_str(payload.get("toolUseId")))
        .or_else(|| non_empty_str(payload.get("call_id")))
        .or_else(|| non_empty_str(payload.get("id")));
    let agent_id = non_empty_str(payload.get("agent_id"))
        .or_else(|| non_empty_str(payload.get("agentId")))
        .or_else(|| non_empty_str(payload.get("subagent_id")))
        .or_else(|| non_empty_str(payload.get("subagentId")))
        .or_else(|| non_empty_str(payload.get("teammate_id")));
    let subagent_req_id = agent_id.as_deref().map(|id| format_prefixed_id(sub_prefix, id));
    if delegate.id().is_none() {
        output::vendor(
            state, session_id.as_deref(), subagent_req_id.as_deref(), payload, events, now_ms,
        );
    }
    let error = non_empty_str(payload.get("error")).map(|e| truncate_utf8(&e, 512));

    let mut had_subagent_lifecycle = false;
    for ev in events.iter_mut() {
        match ev {
            SwarmEvent::Dispatch {
                request_id,
                parent_request_id,
                orchestrator: ev_orch,
                agent_name,
                node: ev_node,
                model: ev_model,
                prompt_preview,
                trace_id,
                span_id,
                ..
            } => {
                had_subagent_lifecycle = true;
                if let Some((real_tid, real_sid)) = state.vendor_subagent_start(
                    VendorSubagentStartParams {
                        request_id: request_id.clone(),
                        parent_session_key: parent_request_id
                            .is_none()
                            .then(|| session_key.clone()),
                        parent_subagent_request_id: parent_request_id.clone(),
                        orchestrator: ev_orch.clone(),
                        harness: harness_name.to_string(),
                        node: ev_node.clone(),
                        model: ev_model.clone(),
                        role: agent_name
                            .clone()
                            .unwrap_or_else(|| format!("{harness_name} Subagent")),
                        workspace: workspace.clone(),
                        prompt: prompt_preview.clone(),
                    },
                    now_ms,
                ) {
                    *trace_id = Some(real_tid);
                    *span_id = Some(real_sid);
                }
            }
            SwarmEvent::Complete {
                request_id,
                ok,
                error: ev_err,
                trace_id,
                ..
            } => {
                had_subagent_lifecycle = true;
                if let Some(real_tid) =
                    state.vendor_subagent_finish(request_id, *ok, ev_err.clone(), now_ms)
                {
                    *trace_id = Some(real_tid);
                }
            }
            _ => {}
        }
    }

    if had_subagent_lifecycle {
        return;
    }

    match event_key.as_str() {
        "userpromptsubmit" | "preinvocation" | "beforeagent" => {
            state.vendor_turn_touch(
                VendorTurnParams {
                    session_key,
                    orchestrator,
                    harness: harness_name.to_string(),
                    node,
                    model,
                    workspace,
                    prompt,
                },
                now_ms,
            );
        }
        "sessionstart" if prompt.is_some() => {
            state.vendor_turn_touch(
                VendorTurnParams {
                    session_key,
                    orchestrator,
                    harness: harness_name.to_string(),
                    node,
                    model,
                    workspace,
                    prompt,
                },
                now_ms,
            );
        }
        "pretooluse" | "beforetooluse" | "beforetool" if !tool_name.is_empty() => {
            let label = format_tool_label(&tool_name, tool_input);
            let detail = extract_tool_detail(tool_input, payload);
            let args_preview = tool_input.map(|a| truncate_utf8(&a.to_string(), 1024));
            state.vendor_tool_start(
                VendorToolStartParams {
                    session_key,
                    subagent_request_id: subagent_req_id,
                    tool_call_id: tool_use_id,
                    orchestrator,
                    harness: harness_name.to_string(),
                    node,
                    model,
                    workspace,
                    prompt,
                    tool_label: label,
                    detail,
                    args_preview,
                },
                now_ms,
            );
        }
        "posttooluse" | "aftertooluse" | "aftertool" if !tool_name.is_empty() => {
            let label = format_tool_label(&tool_name, tool_input);
            state.vendor_tool_finish(
                &session_key,
                subagent_req_id.as_deref(),
                tool_use_id.as_deref(),
                &label,
                error,
                now_ms,
            );
        }
        "stop" | "afteragent" | "sessionend" if subagent_req_id.is_none() => {
            state.vendor_turn_finish(&session_key, now_ms);
        }
        _ => {}
    }
}

/// `POST /api/v1/hooks/claude-code`
pub async fn claude_code_hook(
    State(state): State<Arc<DaemonState>>,
    delegate: Delegation,
    Json(mut payload): Json<Value>,
) -> impl IntoResponse {
    let now_ms = now_epoch_ms();
    delegate.scope(&mut payload);
    // Claude Code reports a failed tool call as an event of its own.
    if payload_event_name(&payload) == "PostToolUseFailure" && let Some(fields) = payload.as_object_mut() {
        let error = non_empty_str(fields.get("error")).unwrap_or_else(|| "failed".into());
        fields.insert("error".into(), json!(error));
        fields.insert("hook_event_name".into(), json!("PostToolUse"));
    }
    capture_vendor_task_orb(&state, &delegate, "Claude Code", "cc-sub-", &payload, now_ms);
    let mut events = normalize_claude_code_hook(&payload, now_ms);
    delegate.route(&mut events, &payload, now_ms);
    // Some subagents never announce their start. Without one, nothing would close them, and they
    // would belong to whichever project was active last.
    if let Some(SwarmEvent::Token { request_id, .. }) = events.first()
        && delegate.id() != Some(request_id.as_str())
        && state.touch_external_subagent(&format!("cc:{request_id}"), now_ms).is_none()
    {
        if payload_event_name(&payload) == "PreToolUse" {
            let start = json!({
                "hook_event_name": "SubagentStart", "session_id": payload["session_id"], "cwd": payload["cwd"],
                "agent_id": payload["agent_id"], "agent_type": payload["agent_type"], "model": payload["model"],
            });
            let mut dispatch = normalize_claude_code_hook(&start, now_ms);
            delegate.route(&mut dispatch, &start, now_ms);
            record_vendor_hook_traces(
                &state, &delegate, "Claude Code", "anthropic", "Claude Code", "cc-sub-", &start, &mut dispatch, now_ms,
            );
            record_events_and_sync_external_subagents(&state, "cc", dispatch, now_ms);
        } else {
            events.clear();
        }
    }
    record_vendor_hook_traces(
        &state,
        &delegate,
        "Claude Code",
        "anthropic",
        "Claude Code",
        "cc-sub-",
        &payload,
        &mut events,
        now_ms,
    );
    record_events_and_sync_external_subagents(&state, "cc", events, now_ms);
    (StatusCode::OK, Json(json!({})))
}

/// `POST /api/v1/hooks/kimi`
pub async fn kimi_hook(
    State(state): State<Arc<DaemonState>>,
    Json(payload): Json<Value>,
) -> impl IntoResponse {
    let now_ms = now_epoch_ms();
    capture_vendor_task_orb(&state, &Delegation::default(), "Kimi Code", "kimi-sub-", &payload, now_ms);
    let mut events = normalize_kimi_hook(&payload, now_ms);
    record_vendor_hook_traces(
        &state,
        &Delegation::default(),
        "Kimi Code",
        "kimi",
        "Kimi Code",
        "kimi-sub-",
        &payload,
        &mut events,
        now_ms,
    );
    record_events_and_sync_external_subagents(&state, "kimi", events, now_ms);
    (StatusCode::OK, Json(json!({})))
}

/// Check a missing binding once, only for local hooks while agent control is enabled.
/// An explicit session start or prompt already supplies the project.
pub(crate) async fn codex_endpoint(
    State(state): State<Arc<DaemonState>>,
    delegate: Delegation,
    _peer: crate::api::OptionalPeerAddr,
    Json(payload): Json<Value>,
) -> impl IntoResponse {
    #[cfg(unix)]
    if _peer.is_loopback() && delegate.id().is_none() && state.agents.is_on()
        && let Some(id) = payload["session_id"].as_str().filter(|id| id.len() == 36 && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-'))
        && !matches!(payload_event_name(&payload).to_ascii_lowercase().as_str(),
            "sessionstart" | "userpromptsubmit" | "beforesubmitprompt" | "sessionend")
        && state.codex_projects.lock().is_ok_and(|cache| !cache.known(id))
        && let Some((root, project)) = crate::agents::codex_project(id).await
        && let Ok(mut cache) = state.codex_projects.lock()
    {
        cache.restore(id, root, &project);
    }
    let local = _peer.is_loopback() && delegate.id().is_none() && state.agents.is_on();
    codex_hook_inner(state, delegate, payload, local)
}

/// `POST /api/v1/hooks/codex`
pub async fn codex_hook(
    State(state): State<Arc<DaemonState>>,
    delegate: Delegation,
    Json(payload): Json<Value>,
) -> impl IntoResponse {
    codex_hook_inner(state, delegate, payload, false)
}

fn codex_hook_inner(
    state: Arc<DaemonState>,
    delegate: Delegation,
    mut payload: Value,
    _local: bool,
) -> impl IntoResponse {
    let now_ms = now_epoch_ms();
    delegate.scope(&mut payload);
    if let Ok(mut projects) = state.codex_projects.lock() {
        projects.scope(&mut payload);
    }
    capture_vendor_task_orb(&state, &delegate, "Codex", "codex-sub-", &payload, now_ms);
    let mut events = normalize_codex_hook(&payload, now_ms);
    delegate.route(&mut events, &payload, now_ms);
    // A worker can resume after its completed run expired. Never attach a
    // late token or completion to the most recently active unrelated project.
    if let Some(SwarmEvent::Token { request_id, .. } | SwarmEvent::Complete { request_id, .. }) = events.first()
        && delegate.id() != Some(request_id.as_str())
        && state.touch_external_subagent(&format!("codex:{request_id}"), now_ms).is_none()
    {
        if payload_event_name(&payload).eq_ignore_ascii_case("PreToolUse")
            && non_empty_str(payload.get("agent_id")).is_some()
        {
            let start = json!({
                "hook_event_name":"SubagentStart", "session_id":payload["session_id"],
                "agent_id":payload["agent_id"], "agent_type":payload["agent_type"],
                "model":payload["model"], "workspacePaths":payload["workspacePaths"]
            });
            let mut dispatch = normalize_codex_hook(&start, now_ms);
            delegate.route(&mut dispatch, &start, now_ms);
            record_vendor_hook_traces(&state, &delegate, "Codex", "openai", "Codex", "codex-sub-", &start, &mut dispatch, now_ms);
            record_events_and_sync_external_subagents(&state, "codex", dispatch, now_ms);
        } else {
            events.clear();
        }
    }
    record_vendor_hook_traces(
        &state,
        &delegate,
        "Codex",
        "openai",
        "Codex",
        "codex-sub-",
        &payload,
        &mut events,
        now_ms,
    );
    record_events_and_sync_external_subagents(&state, "codex", events, now_ms);
    #[cfg(unix)]
    if _local {
        codex_commands::watch(&state, &payload);
        output::watch_codex(&state, &payload);
    }
    (StatusCode::OK, Json(json!({})))
}

/// `POST /api/v1/hooks/cursor`
pub async fn cursor_hook(
    State(state): State<Arc<DaemonState>>,
    Json(payload): Json<Value>,
) -> impl IntoResponse {
    let now_ms = now_epoch_ms();
    capture_vendor_task_orb(&state, &Delegation::default(), "Cursor", "cursor-sub-", &payload, now_ms);
    let mut events = normalize_cursor_hook(&payload, now_ms);
    record_vendor_hook_traces(
        &state,
        &Delegation::default(),
        "Cursor",
        "cursor",
        "Cursor",
        "cursor-sub-",
        &payload,
        &mut events,
        now_ms,
    );
    record_events_and_sync_external_subagents(&state, "cursor", events, now_ms);
    (StatusCode::OK, Json(json!({})))
}

/// `POST /api/v1/hooks/hermes`
pub async fn hermes_hook(
    State(state): State<Arc<DaemonState>>,
    Json(mut payload): Json<Value>,
) -> impl IntoResponse {
    let now_ms = now_epoch_ms();
    let native = prepare_hermes_payload(&mut payload);
    capture_vendor_task_orb(&state, &Delegation::default(), "Hermes", "hermes-sub-", &payload, now_ms);
    let mut events = hermes_events(&payload, native, now_ms);
    record_vendor_hook_traces(
        &state,
        &Delegation::default(),
        "Hermes",
        "nous",
        "Hermes",
        "hermes-sub-",
        &payload,
        &mut events,
        now_ms,
    );
    record_events_and_sync_external_subagents(&state, "hermes", events, now_ms);
    (StatusCode::OK, Json(json!({})))
}

#[derive(Debug, Clone, Deserialize)]
pub struct GenericHookPayload {
    pub orchestrator: String,
    pub event: String,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub workspace: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub parent_id: Option<String>,
    #[serde(default)]
    pub agent_name: Option<String>,
    #[serde(default)]
    pub node: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub goal: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub task: Option<String>,
    #[serde(default)]
    pub detail: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub ok: Option<bool>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub decode_tps: Option<f64>,
    #[serde(default, alias = "args")]
    pub tool_input: Option<Value>,
    #[serde(default, alias = "result")]
    pub tool_response: Option<Value>,
}

/// `POST /api/v1/hooks/generic`
///
/// Universal webhook for custom agents, scripts, or external orchestrators.
pub async fn generic_hook(
    State(state): State<Arc<DaemonState>>,
    Json(payload): Json<GenericHookPayload>,
) -> impl IntoResponse {
    let now_ms = now_epoch_ms();
    if payload.event.eq_ignore_ascii_case("tool_end")
        && payload.task.as_deref().is_some_and(schedules::is_schedule_tool)
    {
        capture_vendor_task_orb(&state, &Delegation::default(), &payload.orchestrator, "gen-sub-", &json!({
            "event": "tool_end", "task": payload.task, "session_id": payload.session_id,
            "workspace": payload.workspace, "cwd": payload.cwd, "tool_input": payload.tool_input,
            "tool_response": payload.tool_response, "ok": payload.ok, "error": payload.error,
            "status": payload.status,
        }), now_ms);
    }
    let mut events = normalize_generic_hook(&payload, now_ms);
    let emitted = events.len();
    for ev in &mut events {
        match ev {
            SwarmEvent::Dispatch {
                request_id,
                parent_request_id,
                orchestrator,
                agent_name,
                node,
                model,
                prompt_preview,
                trace_id,
                span_id,
                ..
            } => {
                if let Some((real_tid, real_sid)) = state.vendor_subagent_start(
                    VendorSubagentStartParams {
                        request_id: request_id.clone(),
                        parent_session_key: None,
                        parent_subagent_request_id: parent_request_id.clone(),
                        orchestrator: orchestrator.clone(),
                        harness: payload.orchestrator.clone(),
                        node: node.clone(),
                        model: model.clone(),
                        role: agent_name.clone().unwrap_or_else(|| model.clone()),
                        workspace: payload
                            .workspace
                            .as_deref()
                            .or(payload.cwd.as_deref())
                            .and_then(workspace_basename),
                        prompt: prompt_preview.clone(),
                    },
                    now_ms,
                ) {
                    *trace_id = Some(real_tid);
                    *span_id = Some(real_sid);
                }
            }
            SwarmEvent::Complete {
                request_id,
                ok,
                error,
                trace_id,
                ..
            } => {
                if let Some(real_tid) =
                    state.vendor_subagent_finish(request_id, *ok, error.clone(), now_ms)
                {
                    *trace_id = Some(real_tid);
                }
            }
            _ => {}
        }
    }
    record_events_and_sync_external_subagents(&state, "gen", events, now_ms);
    (
        StatusCode::OK,
        Json(json!({ "ok": true, "emitted": emitted })),
    )
}

// Only explicit vendor events animate these actions. In particular, do not display the
// permission payload or infer an approval from a request.
fn lifecycle_pulse(
    event: &str,
    orchestrator: &str,
    session_id: Option<&str>,
    now_ms: i64,
) -> Option<SwarmEvent> {
    let action = match event.trim().to_ascii_lowercase().replace(['-', '_'], "").as_str() {
        "precompact" | "contextcompaction" => "context_compaction",
        "permissionrequest" => "permission_request",
        _ => return None,
    };
    Some(SwarmEvent::OrchestratorPulse {
        ts_ms: now_ms,
        orchestrator: orchestrator.to_string(),
        status: "active".to_string(),
        goal: None,
        active_task: Some(action.to_string()),
        detail: None,
        session_id: session_id.map(str::to_owned),
    })
}

pub fn normalize_antigravity_hook(payload: &Value, now_ms: i64) -> Vec<SwarmEvent> {
    let hook_event = payload
        .get("hookEventName")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let session_id = non_empty_str(payload.get("conversationId"));
    let workspace = extract_workspace_from_payload(payload);
    let orchestrator = compose_orchestrator_id("Antigravity", workspace.as_deref(), None);
    let goal = non_empty_str(payload.get("lastUserInput"))
        .filter(|s| {
            let l = s.trim().to_ascii_lowercase();
            !(l.starts_with("log scanner (")
                || l.starts_with("issue fixer (")
                || l.starts_with("[5-min")
                || l.starts_with("[20-min")
                || l.contains("(iteration ")
                || l.contains("finished with result:"))
        })
        .map(|s| truncate_utf8(&s, 180));
    let model_name = non_empty_str(payload.get("modelName"));

    if let Some(pulse) = lifecycle_pulse(hook_event, &orchestrator, session_id.as_deref(), now_ms) {
        return vec![pulse];
    }
    let mut out = Vec::new();
    match hook_event {
        "SessionStart" => {
            out.push(SwarmEvent::OrchestratorPulse {
                ts_ms: now_ms,
                orchestrator,
                goal,
                status: "idle".to_string(),
                active_task: None,
                detail: Some("Session started".to_string()),
                session_id,
            });
        }
        "PreInvocation" => {
            out.push(SwarmEvent::OrchestratorPulse {
                ts_ms: now_ms,
                orchestrator,
                goal,
                status: "planning".to_string(),
                active_task: Some("Reasoning next step".to_string()),
                detail: model_name,
                session_id,
            });
        }
        "PostInvocation" => {
            out.push(SwarmEvent::OrchestratorPulse {
                ts_ms: now_ms,
                orchestrator,
                goal,
                status: "active".to_string(),
                active_task: None,
                detail: None,
                session_id,
            });
        }
        "PreToolUse" => {
            let tool_call = payload.get("toolCall");
            let tool_name =
                non_empty_str(tool_call.and_then(|t| t.get("name"))).unwrap_or_default();
            let tool_id = non_empty_str(tool_call.and_then(|t| t.get("id")));
            let args = tool_call.and_then(|t| t.get("args"));

            if is_antigravity_subagent_tool(&tool_name, args) {
                let (_, events) = build_antigravity_subagent_launches(
                    payload,
                    &tool_name,
                    tool_id.as_deref(),
                    args,
                    session_id.as_deref(),
                    None,
                    &orchestrator,
                    workspace.as_deref(),
                    now_ms,
                );
                out.extend(events);
            } else if !tool_name.is_empty() {
                let label = format_tool_label(&tool_name, args);
                let detail = extract_tool_detail(args, payload);
                let cmd_line = non_empty_str(args.and_then(|a| a.get("CommandLine")))
                    .unwrap_or_default();
                let status = if tool_name == "run_command" && looks_like_verify_cmd(&cmd_line) {
                    "verifying"
                } else {
                    "active"
                };
                out.push(SwarmEvent::OrchestratorPulse {
                    ts_ms: now_ms,
                    orchestrator,
                    goal,
                    status: status.to_string(),
                    active_task: Some(label),
                    detail,
                    session_id,
                });
            }
        }
        "PostToolUse" => {
            let tool_call = payload.get("toolCall");
            let tool_name =
                non_empty_str(tool_call.and_then(|t| t.get("name"))).unwrap_or_default();
            let tool_id = non_empty_str(tool_call.and_then(|t| t.get("id")));
            let args = tool_call.and_then(|t| t.get("args"));
            let error = non_empty_str(payload.get("error"));

            if is_antigravity_subagent_tool(&tool_name, args) {
                if let Some(err) = error
                    && let Some(tid) = tool_id
                {
                    out.push(SwarmEvent::Complete {
                        ts_ms: now_ms,
                        request_id: format!("agy-sub-{tid}"),
                        correlation_id: None,
                        node: "antigravity".to_string(),
                        model: "Antigravity Subagent".to_string(),
                        ok: false,
                        status_code: 500,
                        latency_ms: 0.0,
                        ttft_ms: None,
                        decode_tps: 0.0,
                        prompt_tokens: 0,
                        completion_tokens: 0,
                        reasoning_tokens: 0,
                        error: Some(truncate_utf8(&err, 512)),
                        trace_id: session_id,
                    });
                }
            } else if tool_name == "run_command" {
                let cmd_line = non_empty_str(args.and_then(|a| a.get("CommandLine")))
                    .unwrap_or_default();
                if looks_like_verify_cmd(&cmd_line) {
                    let ok = error.is_none();
                    let label = if ok { "verify pass" } else { "verify fail" };
                    out.push(SwarmEvent::OrchestratorPulse {
                        ts_ms: now_ms,
                        orchestrator,
                        goal,
                        status: if ok { "verifying" } else { "error" }.to_string(),
                        active_task: Some(label.to_string()),
                        detail: Some(truncate_utf8(&cmd_line, 140)),
                        session_id,
                    });
                } else if let Some(err) = error {
                    out.push(SwarmEvent::OrchestratorPulse {
                        ts_ms: now_ms,
                        orchestrator,
                        goal,
                        status: "error".to_string(),
                        active_task: Some("run_command".to_string()),
                        detail: Some(truncate_utf8(&err, 140)),
                        session_id,
                    });
                }
            }
        }
        "Stop" => {
            out.push(SwarmEvent::OrchestratorPulse {
                ts_ms: now_ms,
                orchestrator,
                goal: None,
                status: "idle".to_string(),
                active_task: None,
                detail: Some("Turn complete".to_string()),
                session_id,
            });
        }
        _ => {}
    }
    out
}

fn format_prefixed_id(prefix: &str, raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with(prefix) {
        trimmed.to_string()
    } else {
        format!("{prefix}{trimmed}")
    }
}

fn payload_event_name(payload: &Value) -> String {
    for key in ["hook_event_name", "hookEventName", "event", "hook_event"] {
        if let Some(s) = non_empty_str(payload.get(key)) {
            return s;
        }
    }
    String::new()
}

fn payload_tool_input(payload: &Value) -> Option<&Value> {
    payload
        .get("tool_input")
        .or_else(|| payload.get("toolInput"))
        .or_else(|| payload.get("args"))
        .or_else(|| payload.get("input"))
        .or_else(|| payload.get("toolCall").and_then(|t| t.get("args")))
}

fn payload_tool_name(payload: &Value) -> String {
    non_empty_str(payload.get("tool_name"))
        .or_else(|| non_empty_str(payload.get("toolName")))
        .or_else(|| non_empty_str(payload.get("toolCall").and_then(|t| t.get("name"))))
        .or_else(|| non_empty_str(payload.get("name")))
        .unwrap_or_default()
}

fn payload_run_in_background(tool_input: Option<&Value>, payload: &Value) -> bool {
    tool_input
        .and_then(|t| {
            t.get("run_in_background")
                .or_else(|| t.get("runInBackground"))
                .or_else(|| t.get("background"))
        })
        .or_else(|| {
            payload
                .get("run_in_background")
                .or_else(|| payload.get("runInBackground"))
        })
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

fn payload_parent_subagent_id(
    payload: &Value,
    tool_input: Option<&Value>,
    prefix: &str,
) -> Option<String> {
    let raw = non_empty_str(payload.get("parent_agent_id"))
        .or_else(|| non_empty_str(payload.get("parentAgentId")))
        .or_else(|| non_empty_str(payload.get("parent_id")))
        .or_else(|| non_empty_str(payload.get("parentId")))
        .or_else(|| non_empty_str(tool_input.and_then(|t| t.get("parent_agent_id"))))
        .or_else(|| non_empty_str(tool_input.and_then(|t| t.get("parent_id"))));
    raw.map(|pid| format_prefixed_id(prefix, &pid))
}

#[allow(clippy::too_many_arguments)]
fn emit_vendor_subagent_tool_event(
    out: &mut Vec<SwarmEvent>,
    now_ms: i64,
    req_id: String,
    node: String,
    model: String,
    tool_name: &str,
    tool_input: Option<&Value>,
    payload: &Value,
    is_post: bool,
    error: Option<&str>,
) {
    let label = format_tool_label(tool_name, tool_input);
    let detail = extract_tool_detail(tool_input, payload).unwrap_or_default();
    if is_post {
        let cmd = non_empty_str(tool_input.and_then(|t| t.get("command")))
            .or_else(|| non_empty_str(tool_input.and_then(|t| t.get("cmd"))))
            .or_else(|| non_empty_str(payload.get("command")))
            .unwrap_or_default();
        if is_shell_tool(tool_name) && looks_like_verify_cmd(&cmd) {
            let tag = if error.is_none() {
                "verify_pass"
            } else {
                "verify_fail"
            };
            out.push(SwarmEvent::Token {
                ts_ms: now_ms,
                request_id: req_id,
                correlation_id: None,
                node,
                model,
                token_kind: SwarmTokenKind::ToolCall,
                text: format!("{tag}({})", truncate_utf8(&cmd, 120)),
                decode_tps: 0.0,
            });
        } else if let Some(err) = error {
            out.push(SwarmEvent::Token {
                ts_ms: now_ms,
                request_id: req_id,
                correlation_id: None,
                node,
                model,
                token_kind: SwarmTokenKind::ToolCall,
                text: format!("verify_fail({})", truncate_utf8(err, 120)),
                decode_tps: 0.0,
            });
        }
    } else if !label.is_empty() {
        out.push(SwarmEvent::Token {
            ts_ms: now_ms,
            request_id: req_id,
            correlation_id: None,
            node,
            model,
            token_kind: SwarmTokenKind::ToolCall,
            text: format!("{label}({detail})"),
            decode_tps: 0.0,
        });
    }
}

pub fn normalize_claude_code_hook(payload: &Value, now_ms: i64) -> Vec<SwarmEvent> {
    let hook_event = payload_event_name(payload);
    let session_id = non_empty_str(payload.get("session_id"));
    let workspace = extract_workspace_from_payload(payload);
    let orchestrator = compose_orchestrator_id("Claude Code", workspace.as_deref(), None);
    let tool_name = payload_tool_name(payload);
    let tool_use_id = non_empty_str(payload.get("tool_use_id"));
    let tool_input = payload_tool_input(payload);
    let agent_id = non_empty_str(payload.get("agent_id"))
        .or_else(|| non_empty_str(payload.get("teammate_id")));
    let error = non_empty_str(payload.get("error"));

    if let Some(pulse) = lifecycle_pulse(&hook_event, &orchestrator, session_id.as_deref(), now_ms) {
        return vec![pulse];
    }
    let mut out = Vec::new();
    match hook_event.as_str() {
        "SessionStart" => {
            out.push(SwarmEvent::OrchestratorPulse {
                ts_ms: now_ms,
                orchestrator,
                goal: None,
                status: "idle".to_string(),
                active_task: None,
                detail: Some("Session started".to_string()),
                session_id,
            });
        }
        "SubagentStart" => {
            let sub_id = agent_id
                .clone()
                .or(tool_use_id)
                .unwrap_or_else(|| format!("{now_ms}"));
            let parent_req = payload_parent_subagent_id(payload, tool_input, "cc-sub-");
            let agent_name = non_empty_str(payload.get("agent_type"))
                .or_else(|| non_empty_str(payload.get("subagent_type")))
                .or_else(|| non_empty_str(payload.get("teammate_name")))
                .or_else(|| non_empty_str(tool_input.and_then(|t| t.get("subagent_type"))))
                .or_else(|| non_empty_str(tool_input.and_then(|t| t.get("name"))))
                .or_else(|| non_empty_str(tool_input.and_then(|t| t.get("description"))))
                .unwrap_or_else(|| "claude-subagent".to_string());
            let prompt = non_empty_str(payload.get("prompt"))
                .or_else(|| non_empty_str(tool_input.and_then(|t| t.get("prompt"))))
                .filter(|text| output::public(payload) && tool_input.is_none_or(output::public)
                    && !output::sensitive(text))
                .unwrap_or_default();
            let model = non_empty_str(payload.get("model"))
                .or_else(|| non_empty_str(tool_input.and_then(|t| t.get("model"))))
                .unwrap_or_else(|| "Claude Subagent".to_string());
            let node = infer_subagent_node("anthropic", &model);

            if parent_req.is_none() {
                out.push(SwarmEvent::OrchestratorPulse {
                    ts_ms: now_ms,
                    orchestrator: orchestrator.clone(),
                    goal: None,
                    status: "active".to_string(),
                    active_task: Some(format!("Spawned {agent_name}")),
                    detail: (!prompt.is_empty()).then(|| truncate_utf8(&prompt, 160)),
                    session_id: session_id.clone(),
                });
            }
            out.push(SwarmEvent::Dispatch {
                ts_ms: now_ms,
                request_id: format_prefixed_id("cc-sub-", &sub_id),
                correlation_id: None,
                parent_request_id: parent_req,
                orchestrator,
                agent_name: Some(agent_name),
                node,
                backend: BackendKind::Remote,
                model: model.clone(),
                asked_model: model,
                task_type: Some("subagent".to_string()),
                peer_access: None,
                route_reason: Some("Claude Code subagent".to_string()),
                attempt: Some(1),
                prompt_preview: truncate_utf8(&prompt, 1024),
                system_preview: None,
                stream: true,
                trace_id: session_id,
                span_id: Some(sub_id),
            });
        }
        "SubagentStop" => {
            let sub_id = agent_id
                .or(tool_use_id)
                .unwrap_or_else(|| format!("{now_ms}"));
            let ok = error.is_none();
            let model = non_empty_str(payload.get("model"))
                .unwrap_or_else(|| "Claude Subagent".to_string());
            let node = infer_subagent_node("anthropic", &model);
            out.push(SwarmEvent::Complete {
                ts_ms: now_ms,
                request_id: format_prefixed_id("cc-sub-", &sub_id),
                correlation_id: None,
                node,
                model,
                ok,
                status_code: if ok { 200 } else { 500 },
                latency_ms: 0.0,
                ttft_ms: None,
                decode_tps: 0.0,
                prompt_tokens: 0,
                completion_tokens: 0,
                reasoning_tokens: 0,
                error: error.map(|e| truncate_utf8(&e, 512)),
                trace_id: session_id,
            });
        }
        "TeammateIdle" => {
            let teammate = agent_id
                .or_else(|| non_empty_str(payload.get("teammate_name")))
                .unwrap_or_else(|| format!("{now_ms}"));
            out.push(SwarmEvent::Complete {
                ts_ms: now_ms,
                request_id: format_prefixed_id("cc-sub-", &teammate),
                correlation_id: None,
                node: "anthropic".to_string(),
                model: "Claude Subagent".to_string(),
                ok: true,
                status_code: 200,
                latency_ms: 0.0,
                ttft_ms: None,
                decode_tps: 0.0,
                prompt_tokens: 0,
                completion_tokens: 0,
                reasoning_tokens: 0,
                error: None,
                trace_id: session_id,
            });
        }
        "TaskCreated" => {
            let subject = non_empty_str(payload.get("task_subject"))
                .or_else(|| non_empty_str(payload.get("subject")))
                .or_else(|| non_empty_str(payload.get("description")))
                .unwrap_or_else(|| "Team task".to_string());
            out.push(SwarmEvent::OrchestratorPulse {
                ts_ms: now_ms,
                orchestrator,
                goal: None,
                status: "active".to_string(),
                active_task: Some("TaskCreated".to_string()),
                detail: Some(truncate_utf8(&subject, 140)),
                session_id,
            });
        }
        "PreToolUse" if tool_name == "Task" || tool_name == "Agent" => {
            // If an existing subagent (`agent_id`) invokes Task/Agent, chain it as multi-hop parent!
            let mut synth = payload.clone();
            if let Some(obj) = synth.as_object_mut() {
                if let Some(ref caller_aid) = agent_id
                    && obj.get("parent_agent_id").is_none()
                    && tool_use_id.is_some()
                {
                    obj.insert("parent_agent_id".to_string(), json!(caller_aid));
                    obj.remove("agent_id");
                }
                obj.insert("hook_event_name".to_string(), json!("SubagentStart"));
            }
            return normalize_claude_code_hook(&synth, now_ms);
        }
        "PostToolUse" if tool_name == "Task" || tool_name == "Agent" => {
            // Do NOT prematurely stop background subagents; wait for `SubagentStop` unless error!
            if payload_run_in_background(tool_input, payload) && error.is_none() {
                return out;
            }
            let mut synth = payload.clone();
            if let Some(obj) = synth.as_object_mut() {
                if tool_use_id.is_some() {
                    obj.remove("agent_id");
                }
                obj.insert("hook_event_name".to_string(), json!("SubagentStop"));
            }
            return normalize_claude_code_hook(&synth, now_ms);
        }
        "PreToolUse" if !tool_name.is_empty() => {
            if let Some(ref aid) = agent_id {
                let model = non_empty_str(payload.get("model"))
                    .unwrap_or_else(|| "Claude Subagent".to_string());
                let node = infer_subagent_node("anthropic", &model);
                emit_vendor_subagent_tool_event(
                    &mut out,
                    now_ms,
                    format_prefixed_id("cc-sub-", aid),
                    node,
                    model,
                    &tool_name,
                    tool_input,
                    payload,
                    false,
                    None,
                );
                return out;
            }

            let mapped_task = format_tool_label(&tool_name, tool_input);
            let detail = extract_tool_detail(tool_input, payload);
            let status = if is_shell_tool(&tool_name)
                && detail.as_deref().is_some_and(looks_like_verify_cmd)
            {
                "verifying"
            } else {
                "active"
            };
            out.push(SwarmEvent::OrchestratorPulse {
                ts_ms: now_ms,
                orchestrator,
                goal: None,
                status: status.to_string(),
                active_task: Some(mapped_task),
                detail,
                session_id,
            });
        }
        "PostToolUse" => {
            if let Some(ref aid) = agent_id {
                let model = non_empty_str(payload.get("model"))
                    .unwrap_or_else(|| "Claude Subagent".to_string());
                let node = infer_subagent_node("anthropic", &model);
                emit_vendor_subagent_tool_event(
                    &mut out,
                    now_ms,
                    format_prefixed_id("cc-sub-", aid),
                    node,
                    model,
                    &tool_name,
                    tool_input,
                    payload,
                    true,
                    error.as_deref(),
                );
                return out;
            }
            let cmd = non_empty_str(tool_input.and_then(|t| t.get("command")));
            if is_shell_tool(&tool_name) && cmd.as_deref().is_some_and(looks_like_verify_cmd) {
                let ok = error.is_none();
                out.push(SwarmEvent::OrchestratorPulse {
                    ts_ms: now_ms,
                    orchestrator,
                    goal: None,
                    status: if ok { "verifying" } else { "error" }.to_string(),
                    active_task: Some(if ok { "verify pass" } else { "verify fail" }.to_string()),
                    detail: cmd.map(|s| truncate_utf8(&s, 140)),
                    session_id,
                });
            } else if let Some(err) = error {
                out.push(SwarmEvent::OrchestratorPulse {
                    ts_ms: now_ms,
                    orchestrator,
                    goal: None,
                    status: "error".to_string(),
                    active_task: (!tool_name.is_empty())
                        .then(|| format_tool_label(&tool_name, tool_input)),
                    detail: Some(truncate_utf8(&err, 140)),
                    session_id,
                });
            }
        }
        "Stop" => {
            out.push(SwarmEvent::OrchestratorPulse {
                ts_ms: now_ms,
                orchestrator,
                goal: None,
                status: "idle".to_string(),
                active_task: None,
                detail: Some("Turn complete".to_string()),
                session_id,
            });
        }
        _ => {}
    }
    out
}

/// Shared normalizer for Kimi Code CLI, OpenAI Codex CLI, Nous Hermes, and Cursor hooks.
#[allow(clippy::too_many_arguments)]
fn normalize_vendor_hook_common(
    payload: &Value,
    now_ms: i64,
    harness_name: &str,
    default_node: &str,
    default_model: &str,
    id_prefix: &str,
    spawn_tools: &[&str],
    close_tools: &[&str],
) -> Vec<SwarmEvent> {
    let raw_event = payload_event_name(payload);
    let event_key = raw_event.to_ascii_lowercase().replace(['-', '_'], "");
    let session_id = non_empty_str(payload.get("session_id"))
        .or_else(|| non_empty_str(payload.get("sessionId")))
        .or_else(|| non_empty_str(payload.get("conversation_id")))
        .or_else(|| non_empty_str(payload.get("conversationId")));
    let workspace = extract_workspace_from_payload(payload);
    let orchestrator = compose_orchestrator_id(harness_name, workspace.as_deref(), None);
    let tool_name = payload_tool_name(payload);
    let tool_lower = tool_name.to_ascii_lowercase();
    let tool_use_id = non_empty_str(payload.get("tool_use_id"))
        .or_else(|| non_empty_str(payload.get("toolUseId")))
        .or_else(|| non_empty_str(payload.get("call_id")))
        .or_else(|| non_empty_str(payload.get("id")));
    let tool_input = payload_tool_input(payload);
    let agent_id = non_empty_str(payload.get("agent_id"))
        .or_else(|| non_empty_str(payload.get("agentId")))
        .or_else(|| non_empty_str(payload.get("subagent_id")))
        .or_else(|| non_empty_str(payload.get("subagentId")));
    let error = non_empty_str(payload.get("error"));
    let model = non_empty_str(payload.get("model"))
        .or_else(|| non_empty_str(tool_input.and_then(|t| t.get("model"))))
        .unwrap_or_else(|| default_model.to_string());
    let node = infer_subagent_node(default_node, &model);

    let is_spawn_tool = spawn_tools.iter().any(|t| *t == tool_lower);
    let is_close_tool = close_tools.iter().any(|t| *t == tool_lower);

    if let Some(pulse) = lifecycle_pulse(&event_key, &orchestrator, session_id.as_deref(), now_ms) {
        return vec![pulse];
    }
    let mut out = Vec::new();
    match event_key.as_str() {
        "sessionstart" | "beforesubmitprompt" => {
            let goal = non_empty_str(payload.get("prompt"))
                .or_else(|| non_empty_str(payload.get("goal")))
                .map(|s| truncate_utf8(&s, 180));
            out.push(SwarmEvent::OrchestratorPulse {
                ts_ms: now_ms,
                orchestrator,
                goal,
                status: if event_key == "beforesubmitprompt" {
                    "planning"
                } else {
                    "idle"
                }
                .to_string(),
                active_task: None,
                detail: Some(if event_key == "beforesubmitprompt" {
                    "Prompt submitted".to_string()
                } else {
                    "Session started".to_string()
                }),
                session_id,
            });
        }
        "subagentstart" => {
            let sub_id = agent_id
                .or(tool_use_id)
                .or_else(|| non_empty_str(payload.get("swarm_id")))
                .unwrap_or_else(|| format!("{now_ms}"));
            let parent_req = payload_parent_subagent_id(payload, tool_input, id_prefix);
            let role = non_empty_str(payload.get("agent_name"))
                .or_else(|| non_empty_str(payload.get("agent_type")))
                .or_else(|| non_empty_str(payload.get("subagent")))
                .or_else(|| non_empty_str(payload.get("role")))
                .or_else(|| non_empty_str(tool_input.and_then(|t| t.get("subagent"))))
                .or_else(|| non_empty_str(tool_input.and_then(|t| t.get("subagent_type"))))
                .or_else(|| non_empty_str(tool_input.and_then(|t| t.get("agent_type"))))
                .or_else(|| non_empty_str(tool_input.and_then(|t| t.get("role"))))
                .or_else(|| non_empty_str(tool_input.and_then(|t| t.get("name"))))
                .unwrap_or_else(|| format!("{default_node}-subagent"));
            let prompt = non_empty_str(payload.get("prompt"))
                .or_else(|| non_empty_str(payload.get("text")))
                .or_else(|| non_empty_str(tool_input.and_then(|t| t.get("prompt"))))
                .or_else(|| non_empty_str(tool_input.and_then(|t| t.get("message"))))
                .or_else(|| non_empty_str(tool_input.and_then(|t| t.get("task"))))
                .filter(|text| output::public(payload) && tool_input.is_none_or(output::public)
                    && !output::sensitive(text))
                .unwrap_or_default();

            if parent_req.is_none() {
                out.push(SwarmEvent::OrchestratorPulse {
                    ts_ms: now_ms,
                    orchestrator: orchestrator.clone(),
                    goal: None,
                    status: "active".to_string(),
                    active_task: Some(format!("Spawned {role}")),
                    detail: (!prompt.is_empty()).then(|| truncate_utf8(&prompt, 160)),
                    session_id: session_id.clone(),
                });
            }
            out.push(SwarmEvent::Dispatch {
                ts_ms: now_ms,
                request_id: format_prefixed_id(id_prefix, &sub_id),
                correlation_id: None,
                parent_request_id: parent_req,
                orchestrator,
                agent_name: Some(role),
                node,
                backend: BackendKind::Remote,
                model: model.clone(),
                asked_model: model,
                task_type: Some("subagent".to_string()),
                peer_access: None,
                route_reason: Some(format!("{harness_name} subagent")),
                attempt: Some(1),
                prompt_preview: truncate_utf8(&prompt, 1024),
                system_preview: None,
                stream: true,
                trace_id: session_id,
                span_id: Some(sub_id),
            });
        }
        "subagentstop" => {
            let sub_id = agent_id
                .or(tool_use_id)
                .or_else(|| non_empty_str(tool_input.and_then(|t| t.get("id"))))
                .or_else(|| non_empty_str(tool_input.and_then(|t| t.get("agent_id"))))
                .unwrap_or_else(|| format!("{now_ms}"));
            let ok = payload.get("ok").and_then(Value::as_bool).unwrap_or(error.is_none());
            out.push(SwarmEvent::Complete {
                ts_ms: now_ms,
                request_id: format_prefixed_id(id_prefix, &sub_id),
                correlation_id: None,
                node,
                model,
                ok,
                status_code: if ok { 200 } else { 500 },
                latency_ms: 0.0,
                ttft_ms: None,
                decode_tps: 0.0,
                prompt_tokens: 0,
                completion_tokens: 0,
                reasoning_tokens: 0,
                error: error.map(|e| truncate_utf8(&e, 512)),
                trace_id: session_id,
            });
        }
        "pretooluse" | "toolstart" if is_spawn_tool => {
            let mut synth = payload.clone();
            if let Some(obj) = synth.as_object_mut() {
                if let Some(ref caller_aid) = agent_id
                    && obj.get("parent_agent_id").is_none()
                    && obj.get("parent_id").is_none()
                    && tool_use_id.is_some()
                {
                    obj.insert("parent_agent_id".to_string(), json!(caller_aid));
                    obj.remove("agent_id");
                    obj.remove("agentId");
                }
                obj.insert("hook_event_name".to_string(), json!("SubagentStart"));
            }
            return normalize_vendor_hook_common(
                &synth,
                now_ms,
                harness_name,
                default_node,
                default_model,
                id_prefix,
                spawn_tools,
                close_tools,
            );
        }
        "posttooluse" | "toolend" if is_close_tool => {
            let mut synth = payload.clone();
            if let Some(obj) = synth.as_object_mut() {
                obj.insert("hook_event_name".to_string(), json!("SubagentStop"));
            }
            return normalize_vendor_hook_common(
                &synth,
                now_ms,
                harness_name,
                default_node,
                default_model,
                id_prefix,
                spawn_tools,
                close_tools,
            );
        }
        "posttooluse" | "toolend" if is_spawn_tool => {
            if payload_run_in_background(tool_input, payload) && error.is_none() {
                return out;
            }
            if error.is_none() && tool_lower == "spawn_agent" {
                // Codex `spawn_agent` is asynchronous; wait for `close_agent` or `SubagentStop`.
                return out;
            }
            let mut synth = payload.clone();
            if let Some(obj) = synth.as_object_mut() {
                if tool_use_id.is_some() {
                    obj.remove("agent_id");
                    obj.remove("agentId");
                }
                obj.insert("hook_event_name".to_string(), json!("SubagentStop"));
            }
            return normalize_vendor_hook_common(
                &synth,
                now_ms,
                harness_name,
                default_node,
                default_model,
                id_prefix,
                spawn_tools,
                close_tools,
            );
        }
        "beforeshellexecution" => {
            let cmd = non_empty_str(payload.get("command"))
                .or_else(|| non_empty_str(tool_input.and_then(|t| t.get("command"))))
                .unwrap_or_default();
            if let Some(ref aid) = agent_id {
                out.push(SwarmEvent::Token {
                    ts_ms: now_ms,
                    request_id: format_prefixed_id(id_prefix, aid),
                    correlation_id: None,
                    node,
                    model,
                    token_kind: SwarmTokenKind::ToolCall,
                    text: format!("Bash({})", truncate_utf8(&cmd, 120)),
                    decode_tps: 0.0,
                });
            } else {
                out.push(SwarmEvent::OrchestratorPulse {
                    ts_ms: now_ms,
                    orchestrator,
                    goal: None,
                    status: if looks_like_verify_cmd(&cmd) {
                        "verifying"
                    } else {
                        "active"
                    }
                    .to_string(),
                    active_task: Some("Bash".to_string()),
                    detail: (!cmd.is_empty()).then(|| truncate_utf8(&cmd, 140)),
                    session_id,
                });
            }
        }
        "aftershellexecution" => {
            let cmd = non_empty_str(payload.get("command"))
                .or_else(|| non_empty_str(tool_input.and_then(|t| t.get("command"))))
                .unwrap_or_default();
            let exit_bad = payload
                .get("exitCode")
                .or_else(|| payload.get("exit_code"))
                .and_then(Value::as_i64)
                .is_some_and(|c| c != 0);
            let ok = error.is_none() && !exit_bad;
            if looks_like_verify_cmd(&cmd) {
                if let Some(ref aid) = agent_id {
                    let tag = if ok { "verify_pass" } else { "verify_fail" };
                    out.push(SwarmEvent::Token {
                        ts_ms: now_ms,
                        request_id: format_prefixed_id(id_prefix, aid),
                        correlation_id: None,
                        node,
                        model,
                        token_kind: SwarmTokenKind::ToolCall,
                        text: format!("{tag}({})", truncate_utf8(&cmd, 120)),
                        decode_tps: 0.0,
                    });
                } else {
                    out.push(SwarmEvent::OrchestratorPulse {
                        ts_ms: now_ms,
                        orchestrator,
                        goal: None,
                        status: if ok { "verifying" } else { "error" }.to_string(),
                        active_task: Some(if ok { "verify pass" } else { "verify fail" }.to_string()),
                        detail: (!cmd.is_empty()).then(|| truncate_utf8(&cmd, 140)),
                        session_id,
                    });
                }
            }
        }
        "beforemcpexecution" => {
            let srv = non_empty_str(payload.get("server"))
                .or_else(|| non_empty_str(payload.get("server_name")));
            let mcp_tool = non_empty_str(payload.get("tool_name"))
                .or_else(|| non_empty_str(payload.get("toolName")))
                .unwrap_or_else(|| "mcp".to_string());
            let label = match srv {
                Some(s) => format!("mcp:{s}.{mcp_tool}"),
                None => format_tool_label(&mcp_tool, tool_input),
            };
            let detail = extract_tool_detail(tool_input, payload).unwrap_or_default();
            if let Some(ref aid) = agent_id {
                out.push(SwarmEvent::Token {
                    ts_ms: now_ms,
                    request_id: format_prefixed_id(id_prefix, aid),
                    correlation_id: None,
                    node,
                    model,
                    token_kind: SwarmTokenKind::ToolCall,
                    text: format!("{label}({detail})"),
                    decode_tps: 0.0,
                });
            } else {
                out.push(SwarmEvent::OrchestratorPulse {
                    ts_ms: now_ms,
                    orchestrator,
                    goal: None,
                    status: "active".to_string(),
                    active_task: Some(label),
                    detail: (!detail.is_empty()).then_some(detail),
                    session_id,
                });
            }
        }
        "pretooluse" | "toolstart" if !tool_name.is_empty() => {
            if let Some(ref aid) = agent_id {
                emit_vendor_subagent_tool_event(
                    &mut out,
                    now_ms,
                    format_prefixed_id(id_prefix, aid),
                    node,
                    model,
                    &tool_name,
                    tool_input,
                    payload,
                    false,
                    None,
                );
                return out;
            }
            let label = format_tool_label(&tool_name, tool_input);
            let detail = extract_tool_detail(tool_input, payload);
            let status = if is_shell_tool(&tool_name)
                && detail.as_deref().is_some_and(looks_like_verify_cmd)
            {
                "verifying"
            } else {
                "active"
            };
            out.push(SwarmEvent::OrchestratorPulse {
                ts_ms: now_ms,
                orchestrator,
                goal: None,
                status: status.to_string(),
                active_task: Some(label),
                detail,
                session_id,
            });
        }
        "posttooluse" | "toolend" | "aftermcpexecution" => {
            if let Some(ref aid) = agent_id {
                emit_vendor_subagent_tool_event(
                    &mut out,
                    now_ms,
                    format_prefixed_id(id_prefix, aid),
                    node,
                    model,
                    &tool_name,
                    tool_input,
                    payload,
                    true,
                    error.as_deref(),
                );
                return out;
            }
            let cmd = non_empty_str(tool_input.and_then(|t| t.get("command")))
                .or_else(|| non_empty_str(tool_input.and_then(|t| t.get("cmd"))));
            if is_shell_tool(&tool_name) && cmd.as_deref().is_some_and(looks_like_verify_cmd) {
                let ok = error.is_none();
                out.push(SwarmEvent::OrchestratorPulse {
                    ts_ms: now_ms,
                    orchestrator,
                    goal: None,
                    status: if ok { "verifying" } else { "error" }.to_string(),
                    active_task: Some(if ok { "verify pass" } else { "verify fail" }.to_string()),
                    detail: cmd.map(|s| truncate_utf8(&s, 140)),
                    session_id,
                });
            } else if let Some(err) = error {
                out.push(SwarmEvent::OrchestratorPulse {
                    ts_ms: now_ms,
                    orchestrator,
                    goal: None,
                    status: "error".to_string(),
                    active_task: (!tool_name.is_empty())
                        .then(|| format_tool_label(&tool_name, tool_input)),
                    detail: Some(truncate_utf8(&err, 140)),
                    session_id,
                });
            }
        }
        "stop" => {
            out.push(SwarmEvent::OrchestratorPulse {
                ts_ms: now_ms,
                orchestrator,
                goal: None,
                status: "idle".to_string(),
                active_task: None,
                detail: Some("Turn complete".to_string()),
                session_id,
            });
        }
        _ => {}
    }
    out
}

pub fn normalize_kimi_hook(payload: &Value, now_ms: i64) -> Vec<SwarmEvent> {
    normalize_vendor_hook_common(
        payload,
        now_ms,
        "Kimi Code",
        "kimi",
        "kimi-k2.5",
        "kimi-sub-",
        &["task", "agent", "createsubagent", "spawn_subagent"],
        &[],
    )
}

pub fn normalize_codex_hook(payload: &Value, now_ms: i64) -> Vec<SwarmEvent> {
    normalize_vendor_hook_common(
        payload,
        now_ms,
        "Codex",
        "openai",
        "codex",
        "codex-sub-",
        &["spawn_agent", "task", "agent"],
        &["close_agent"],
    )
}

// Normalize the native Hermes plugin payload once for task capture, trace spans and sparks.
// A parent session identifies the owning conversation, not a synthetic subagent request.
fn prepare_hermes_payload(payload: &mut Value) -> bool {
    let event = payload_event_name(payload);
    let child = non_empty_str(payload.pointer("/extra/child_session_id"));
    let parent = non_empty_str(payload.pointer("/extra/parent_session_id"));
    if payload.get("tool_use_id").is_none()
        && let Some(id) = non_empty_str(payload.pointer("/extra/tool_call_id"))
    {
        payload["tool_use_id"] = json!(id);
    }
    let canonical = match event.as_str() {
        "pre_tool_call" => "PreToolUse",
        "post_tool_call" => "PostToolUse",
        "on_session_start" => "SessionStart",
        "on_session_end" => "Stop",
        "subagent_start" if child.is_some() => "SubagentStart",
        "subagent_stop" if child.is_some() => "SubagentStop",
        _ => return false,
    };
    payload["hook_event_name"] = json!(canonical);
    if let Some(child) = child {
        payload["agent_id"] = json!(child);
    }
    if let Some(parent) = parent {
        payload["session_id"] = json!(parent);
    }
    for (source, target) in [
        ("tool_args", "tool_input"),
        ("tool_result", "tool_response"),
        ("tool_call_id", "tool_use_id"),
    ] {
        if payload.get(target).is_none() && let Some(value) = payload.get(source) {
            payload[target] = value.clone();
        }
    }
    true
}

pub fn normalize_hermes_hook(payload: &Value, now_ms: i64) -> Vec<SwarmEvent> {
    let mut payload = payload.clone();
    let native = prepare_hermes_payload(&mut payload);
    hermes_events(&payload, native, now_ms)
}

fn hermes_events(payload: &Value, native: bool, now_ms: i64) -> Vec<SwarmEvent> {
    // Support GenericHookPayload shape if caller sends `orchestrator` + `event`.
    if !native && payload.get("orchestrator").is_some()
        && let Ok(gen_payload) = serde_json::from_value::<GenericHookPayload>(payload.clone())
    {
        return normalize_generic_hook(&gen_payload, now_ms);
    }
    normalize_vendor_hook_common(
        payload,
        now_ms,
        "Hermes",
        "nous",
        "hermes",
        "hermes-sub-",
        // Native Hermes emits distinct child lifecycle events. A delegation tool call
        // may start several children, so do not synthesize an extra one from its call ID.
        if native { &[] } else { &["delegate_task", "coi_worker", "spawn_worker", "task", "agent"] },
        if native { &[] } else { &["stop_worker"] },
    )
}

pub fn normalize_cursor_hook(payload: &Value, now_ms: i64) -> Vec<SwarmEvent> {
    if payload.get("orchestrator").is_some()
        && let Ok(gen_payload) = serde_json::from_value::<GenericHookPayload>(payload.clone())
    {
        return normalize_generic_hook(&gen_payload, now_ms);
    }
    normalize_vendor_hook_common(
        payload,
        now_ms,
        "Cursor",
        "cursor",
        "Cursor Agent",
        "cursor-sub-",
        &["task", "agent", "subagent"],
        &[],
    )
}

pub fn normalize_generic_hook(payload: &GenericHookPayload, now_ms: i64) -> Vec<SwarmEvent> {
    let ws = payload
        .workspace
        .as_deref()
        .or(payload.cwd.as_deref())
        .and_then(workspace_basename);
    let orchestrator = compose_orchestrator_id(&payload.orchestrator, ws.as_deref(), None);
    let clean = |o: &Option<String>| {
        o.as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let session_id = clean(&payload.session_id);
    if let Some(pulse) = lifecycle_pulse(&payload.event, &orchestrator, session_id.as_deref(), now_ms) {
        return vec![pulse];
    }
    let id = clean(&payload.id);
    let parent_id = clean(&payload.parent_id);
    let agent_name = clean(&payload.agent_name);
    let node = clean(&payload.node).unwrap_or_else(|| "local".to_string());
    let model = clean(&payload.model).unwrap_or_else(|| orchestrator.clone());
    let goal = clean(&payload.goal).map(|s| truncate_utf8(&s, 180));
    let task = clean(&payload.task);
    let detail = clean(&payload.detail).map(|s| truncate_utf8(&s, 160));
    let text = clean(&payload.text);
    let error = clean(&payload.error);
    let decode_tps = payload.decode_tps.unwrap_or(0.0).max(0.0);

    match payload.event.trim().to_ascii_lowercase().as_str() {
        "session_start" => vec![SwarmEvent::OrchestratorPulse {
            ts_ms: now_ms,
            orchestrator,
            goal,
            status: "idle".to_string(),
            active_task: None,
            detail: detail.or_else(|| Some("Session started".to_string())),
            session_id,
        }],
        "pulse" | "tool_start" => vec![SwarmEvent::OrchestratorPulse {
            ts_ms: now_ms,
            orchestrator,
            goal,
            status: clean(&payload.status).unwrap_or_else(|| "active".to_string()),
            active_task: task,
            detail,
            session_id,
        }],
        "tool_end" => vec![SwarmEvent::OrchestratorPulse {
            ts_ms: now_ms,
            orchestrator,
            goal,
            status: if error.is_some() || payload.ok == Some(false) {
                "error".to_string()
            } else {
                clean(&payload.status).unwrap_or_else(|| "active".to_string())
            },
            active_task: task,
            detail: error.or(detail),
            session_id,
        }],
        "subagent_start" => {
            let request_id = id.clone().unwrap_or_else(|| format!("gen-sub-{now_ms}"));
            vec![
                SwarmEvent::OrchestratorPulse {
                    ts_ms: now_ms,
                    orchestrator: orchestrator.clone(),
                    goal,
                    status: "active".to_string(),
                    active_task: Some(format!(
                        "Spawned {}",
                        agent_name.as_deref().unwrap_or("subagent")
                    )),
                    detail,
                    session_id: session_id.clone(),
                },
                SwarmEvent::Dispatch {
                    ts_ms: now_ms,
                    request_id,
                    correlation_id: None,
                    parent_request_id: parent_id,
                    orchestrator,
                    agent_name,
                    node,
                    backend: BackendKind::Remote,
                    model: model.clone(),
                    asked_model: model,
                    task_type: task.or_else(|| Some("subagent".to_string())),
                    peer_access: None,
                    route_reason: Some("Agent lifecycle hook".to_string()),
                    attempt: Some(1),
                    prompt_preview: truncate_utf8(text.as_deref().filter(|t| !output::sensitive(t)).unwrap_or(""), 1024),
                    system_preview: None,
                    stream: true,
                    trace_id: session_id,
                    span_id: id,
                },
            ]
        }
        "subagent_token" => {
            let request_id = id.unwrap_or_else(|| format!("gen-sub-{now_ms}"));
            vec![SwarmEvent::Token {
                ts_ms: now_ms,
                request_id,
                correlation_id: None,
                node,
                model,
                token_kind: SwarmTokenKind::Output,
                text: truncate_utf8(text.as_deref().unwrap_or(""), 4096),
                decode_tps,
            }]
        }
        "subagent_stop" => {
            let request_id = id.unwrap_or_else(|| format!("gen-sub-{now_ms}"));
            let ok = payload.ok.unwrap_or(error.is_none());
            vec![SwarmEvent::Complete {
                ts_ms: now_ms,
                request_id,
                correlation_id: None,
                node,
                model,
                ok,
                status_code: if ok { 200 } else { 500 },
                latency_ms: 0.0,
                ttft_ms: None,
                decode_tps,
                prompt_tokens: 0,
                completion_tokens: 0,
                reasoning_tokens: 0,
                error: error.map(|e| truncate_utf8(&e, 512)),
                trace_id: session_id,
            }]
        }
        "stop" => vec![SwarmEvent::OrchestratorPulse {
            ts_ms: now_ms,
            orchestrator,
            goal: None,
            status: "idle".to_string(),
            active_task: None,
            detail: Some("Turn complete".to_string()),
            session_id,
        }],
        _ => Vec::new(),
    }
}

fn is_murmur_orchestrate_cmd(cmd_line: &str) -> bool {
    let lower = cmd_line.to_ascii_lowercase();
    lower.contains("murmur run ")
        || lower.contains("murmur batch ")
        || lower.contains("murmur orchestrate ")
        || lower.contains("murmur-cli run ")
        || lower.contains("local-orch run ")
        || lower.trim_end().ends_with("murmur run")
        || lower.trim_end().ends_with("murmur batch")
}

fn extract_shell_cmd_title(cmd_line: &str) -> String {
    let trimmed = cmd_line.trim();
    if trimmed.is_empty() {
        return "Shell Command".to_string();
    }
    // Skip leading `set -e`, `cd ... &&`, or `echo ...` lines to find the active command
    let candidate = trimmed
        .lines()
        .map(str::trim)
        .find(|line| {
            !line.is_empty()
                && !line.starts_with('#')
                && !line.starts_with("set ")
                && !line.starts_with("echo ")
        })
        .unwrap_or(trimmed);
    let without_cd = candidate
        .split("&&")
        .map(str::trim)
        .find(|seg| !seg.is_empty() && !seg.starts_with("cd ") && !seg.starts_with("echo "))
        .unwrap_or(candidate);
    truncate_utf8(without_cd, 44)
}

fn extract_shell_command_arg(args: Option<&Value>) -> Option<String> {
    non_empty_str(args.and_then(|a| a.get("CommandLine")))
        .or_else(|| non_empty_str(args.and_then(|a| a.get("command"))))
        .or_else(|| non_empty_str(args.and_then(|a| a.get("cmd"))))
}

fn capture_vendor_task_orb(
    state: &Arc<DaemonState>,
    delegate: &Delegation,
    harness_name: &str,
    sub_prefix: &str,
    payload: &Value,
    now_ms: i64,
) {
    let raw_event = payload_event_name(payload);
    let event_lower = raw_event.to_ascii_lowercase().replace(['-', '_'], "");
    let norm_event = match event_lower.as_str() {
        "pretooluse" | "toolstart" | "beforemcpexecution" => "PreToolUse",
        "posttooluse" | "toolend" | "aftermcpexecution" => "PostToolUse",
        "stop" => "Stop",
        _ => return,
    };
    let tool_name = if payload.get("task").is_some() && event_lower == "toolend" {
        non_empty_str(payload.get("task")).unwrap_or_default()
    } else {
        payload_tool_name(payload)
    };
    if norm_event != "Stop" && !is_shell_tool(&tool_name) && !schedules::is_schedule_tool(&tool_name) {
        return;
    }
    let tool_input = payload_tool_input(payload);
    let tool_id = non_empty_str(payload.get("tool_use_id"))
        .or_else(|| non_empty_str(payload.get("toolUseId")))
        .or_else(|| non_empty_str(payload.get("toolCall").and_then(|t| t.get("id"))))
        .or_else(|| non_empty_str(payload.get("call_id")));
    let ws_path = extract_workspace_path_from_payload(payload);
    let workspace = extract_workspace_from_payload(payload);
    let orchestrator = delegate.0.as_ref().map(|run| run.orchestrator.clone())
        .unwrap_or_else(|| compose_orchestrator_id(harness_name, workspace.as_deref(), None));
    if delegate.id().is_none() && let Some(ref p) = ws_path {
        state.note_orchestrator_workspace_path(&orchestrator, None, p);
    }
    let agent_id = non_empty_str(payload.get("agent_id"))
        .or_else(|| non_empty_str(payload.get("agentId")))
        .or_else(|| non_empty_str(payload.get("subagent_id")));
    let parent_req = agent_id.map(|aid| format_prefixed_id(sub_prefix, &aid));

    capture_external_task_orb(
        state,
        norm_event,
        &tool_name,
        tool_id.as_deref(),
        tool_input,
        payload,
        &orchestrator,
        ws_path.as_deref(),
        parent_req.as_deref().or(delegate.id()),
        now_ms,
    );
}

#[allow(clippy::too_many_arguments)]
fn capture_external_task_orb(
    state: &Arc<DaemonState>,
    hook_event: &str,
    tool_name: &str,
    tool_id: Option<&str>,
    args: Option<&Value>,
    payload: &Value,
    orchestrator: &str,
    workspace: Option<&str>,
    parent_request_id: Option<&str>,
    now_ms: i64,
) {
    use murmur_core::{ScheduledTaskRecord, TaskActionKind, TaskOrbState, TaskTriggerKind};

    let scope = schedules::scope_key(orchestrator, workspace, payload);
    let observation = schedules::Observation {
        orchestrator, workspace, parent: parent_request_id, scope: &scope, now_ms,
    };
    let result = ["result", "tool_response", "toolResponse"].iter()
        .find_map(|key| payload.get(key).filter(|v| !v.is_null()));
    if schedules::is_schedule_tool(tool_name) {
        if hook_event == "PostToolUse" && let (Some(input), Some(result)) = (args, result) {
            if tool_name == "manage_task" {
                observation.manage_commands(state, input, result, payload);
            }
            observation.apply(state, tool_name, input, result, payload);
        }
        return;
    }

    // A command can change the chat's folder, and so its project, before it ends. The scope of the
    // task's own project still proves that it belongs to this chat.
    let same_chat = |task: &ScheduledTaskRecord| observation.in_scope(task)
        || (task.is_external && schedules::has_session(payload)
            && task.parent_request_id.as_deref() == parent_request_id
            && murmur_core::split_orchestrator_id(&task.orchestrator).0
                == murmur_core::split_orchestrator_id(orchestrator).0
            && task.id.split('-').nth(2)
                == Some(&schedules::scope_key(&task.orchestrator, task.workspace.as_deref(), payload)));
    let tool_id = tool_id.map(str::trim).filter(|s| !s.is_empty());
    let suffix = tool_id
        .map(|s| format!("{scope}-{s}"))
        .unwrap_or_else(|| format!("{scope}-{now_ms}"));
    // Serialize observed updates with reconciliation and task deletion.
    let _guard = state.task_runs.lock().unwrap_or_else(|e| e.into_inner());
    if hook_event == "PreToolUse" {
        if is_shell_tool(tool_name) {
            // A delegated hook can have been accepted just before its worker
            // ended. Recheck under the lock used by retire_cli_commands.
            if let Some((owner, _)) = tool_id.and_then(|id| id.split_once('/'))
                && owner.strip_prefix("cli-").is_some_and(|n| n.parse::<u64>().is_ok())
                && parent_request_id.is_some()
                && !state.cli_run_active(owner)
            {
                return;
            }
            let is_daemon = args
                .and_then(|a| a.get("IsDaemon"))
                .and_then(Value::as_bool)
                == Some(true);
            let cmd_line = extract_shell_command_arg(args).unwrap_or_default();
            // `murmur run` / `murmur batch` already dispatch real Endpoint Pods + streaming wires
            // on the owning Core — never spawn duplicate `[CMD]` shell cards for them!
            if !is_daemon && is_murmur_orchestrate_cmd(&cmd_line) {
                return;
            }
            let summary = non_empty_str(args.and_then(|a| a.get("toolSummary")))
                .or_else(|| non_empty_str(args.and_then(|a| a.get("description"))));
            let name = summary
                .map(|s| truncate_utf8(&s, 48))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| {
                    if !cmd_line.is_empty() {
                        extract_shell_cmd_title(&cmd_line)
                    } else if is_daemon {
                        "Background Daemon".to_string()
                    } else {
                        "Shell Command".to_string()
                    }
                });
            let id = if is_daemon {
                format!("ext-daemon-{suffix}")
            } else {
                format!("ext-cmd-{suffix}")
            };
            if state.get_task(&id).is_some() {
                return;
            }
            let task = ScheduledTaskRecord {
                id,
                name,
                orchestrator: orchestrator.to_string(),
                workspace: workspace.map(ToString::to_string),
                parent_request_id: parent_request_id.map(ToString::to_string),
                trigger_kind: if is_daemon {
                    TaskTriggerKind::Daemon
                } else {
                    TaskTriggerKind::OneShot
                },
                action_kind: if is_daemon {
                    TaskActionKind::External
                } else {
                    TaskActionKind::Shell
                },
                state: TaskOrbState::Running,
                is_external: true,
                vendor_task_id: None,
                ephemeral_oneshot: !is_daemon,
                cron_expr: None,
                check_cmd: None,
                check_match_pattern: None,
                command: (!cmd_line.is_empty()).then(|| truncate_utf8(&cmd_line, 240)),
                prompt: None,
                model: None,
                target_file: None,
                timeout_secs: args
                    .and_then(|a| a.get("WaitMsBeforeAsync"))
                    .and_then(Value::as_u64)
                    .map(|ms| ms.div_ceil(1_000))
                    .unwrap_or(0),
                next_run_at_ms: None,
                last_run_at_ms: Some(now_ms),
                run_count: 1,
                last_ok: None,
                last_output: String::new(),
                created_at_ms: now_ms,
                updated_at_ms: now_ms,
            };
            state.upsert_scheduled_task(&task, true);
        }
    } else if hook_event == "PostToolUse" && is_shell_tool(tool_name) {
        let cmd_id = format!("ext-cmd-{suffix}");
        let daemon_id = format!("ext-daemon-{suffix}");
        let failed = schedules::failed(payload) || result.is_some_and(schedules::failed);
        let handoff = result.filter(|_| !failed).and_then(commands::handoff);
        let moved = || {
            let expected = tool_id?;
            state.list_all_tasks().into_iter().find(|task| {
                (task.id.starts_with("ext-cmd-") || task.id.starts_with("ext-daemon-"))
                    && task.id.splitn(4, '-').nth(3) == Some(expected) && same_chat(task)
            })
        };
        let Some(mut task) = state.get_task(&cmd_id).or_else(|| state.get_task(&daemon_id)).or_else(moved) else {
            // The daemon can restart between the shell request and its handoff.
            if let Some(remote) = handoff
                && !is_murmur_orchestrate_cmd(&extract_shell_command_arg(args).unwrap_or_default())
            {
                observation.command_update(state, remote, TaskOrbState::Running);
            }
            return;
        };
        if tool_id.is_some() && same_chat(&task)
            && task.state == TaskOrbState::Running && task.vendor_task_id.is_none()
        {
            let error = non_empty_str(payload.get("error"));
            if let Some(remote) = handoff {
                task.vendor_task_id = Some(remote.to_owned());
                task.last_output = "background".into();
                task.updated_at_ms = now_ms;
                state.upsert_scheduled_task(&task, true);
                return;
            }
            // An explicit process exit wins even at the async handoff deadline.
            if tool_name == "run_command" && let Some(exit) = result.and_then(commands::exit_status) {
                commands::finish(state, task, if failed { TaskOrbState::Failed } else { exit }, now_ms);
                return;
            }
            if task.id.starts_with("ext-daemon-") && !failed {
                return;
            }
            let wait_ms = args
                .and_then(|a| a.get("WaitMsBeforeAsync"))
                .and_then(Value::as_u64);
            let elapsed_ms = now_ms.saturating_sub(task.created_at_ms).max(0) as u64;
            let likely_backgrounded = !failed
                && wait_ms.is_some_and(|w| w > 0 && w <= 10_000 && elapsed_ms + 300 >= w);
            if likely_backgrounded {
                task.last_output = "background".to_string();
                task.updated_at_ms = now_ms;
                state.upsert_scheduled_task(&task, true);
            } else {
                let ok = !failed;
                task.state = if ok {
                    TaskOrbState::Done
                } else {
                    TaskOrbState::Failed
                };
                task.ephemeral_oneshot = true;
                task.last_ok = Some(ok);
                task.last_output = error
                    .map(|e| truncate_utf8(&e, 240))
                    .unwrap_or_else(|| format!("completed in {:.1}s", elapsed_ms as f64 / 1_000.0));
                task.updated_at_ms = now_ms;
                state.upsert_scheduled_task(&task, true);
            }
        }
    } else if hook_event == "Stop" {
        let fully_idle = payload
            .get("fullyIdle")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        for mut task in state.list_all_tasks() {
            if !same_chat(&task)
                || !task.id.starts_with("ext-cmd-")
                || task.state != TaskOrbState::Running
            {
                continue;
            }
            // Only a timing guess can be superseded by an explicit idle signal.
            if task.vendor_task_id.is_none() && (fully_idle || task.last_output != "background") {
                task.state = TaskOrbState::Done;
                task.last_ok = Some(true);
                task.updated_at_ms = now_ms;
                state.upsert_scheduled_task(&task, false);
            }
        }
    } else if matches!(hook_event, "PreInvocation" | "SessionStart") {
        let input_opt = non_empty_str(payload.get("lastUserInput"));
        let input_lower = input_opt
            .as_deref()
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        if let Some((remote, status)) = commands::notification(payload) {
            observation.command_update(state, remote, status);
        }

        for mut task in state.list_all_tasks() {
            if !observation.in_scope(&task) {
                continue;
            }
            let daemon = task.id.starts_with("ext-daemon-");
            if (task.id.starts_with("ext-cmd-") || daemon) && task.state == TaskOrbState::Running {
                let background = task.vendor_task_id.is_some() || task.last_output == "background";
                let ttl = if background {
                    12 * 60 * 60 * 1_000
                } else if daemon {
                    1_800_000
                } else {
                    180_000
                };
                if now_ms.saturating_sub(task.updated_at_ms) > ttl {
                    task.state = TaskOrbState::Done;
                    task.last_ok = None;
                    task.ephemeral_oneshot = true;
                    task.last_output = commands::STALE.into();
                    task.updated_at_ms = now_ms;
                    state.upsert_scheduled_task(&task, false);
                }
                continue;
            }
            if task.state != TaskOrbState::Armed || input_lower.is_empty() {
                continue;
            }
            let prompt_matches = task.prompt.as_deref().is_some_and(|p| {
                !p.trim().is_empty() && input_lower == p.trim().to_ascii_lowercase()
            });
            if prompt_matches {
                task.run_count = task.run_count.saturating_add(1);
                task.last_run_at_ms = Some(now_ms);
                task.last_ok = Some(true);
                task.last_output = "heartbeat observed".to_string();
                task.updated_at_ms = now_ms;
                if task.ephemeral_oneshot {
                    task.state = TaskOrbState::Done;
                    task.next_run_at_ms = None;
                } else if let Some(ref expr) = task.cron_expr {
                    task.next_run_at_ms = murmur_core::compute_next_run_ms(expr, now_ms).ok();
                }
                state.upsert_scheduled_task(&task, true);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use murmur_core::{AppConfig, SwarmPhase, TaskOrbState, TelemetryCollector, TelemetryStore};

    pub(super) fn test_state() -> Arc<DaemonState> {
        let store = TelemetryStore::open_in_memory().expect("in-memory sqlite");
        let collector = TelemetryCollector::new();
        Arc::new(DaemonState::new(AppConfig::default(), store, collector))
    }

    #[test]
    fn antigravity_hook_maps_subagent_mcp_tools_and_stop() {
        let start = json!({
            "hookEventName": "PreToolUse",
            "conversationId": "conv-1",
            "lastUserInput": "Build Murmur",
            "modelName": "Gemini Neon (High)",
            "toolCall": {
                "id": "call-7",
                "name": "invoke_subagent",
                "args": {
                    "Role": "GUI Engineer",
                    "Prompt": "Build multi-core swarm layout",
                    "Model": "Gemini Helium (Low)"
                }
            }
        });
        let evs = normalize_antigravity_hook(&start, 1000);
        assert_eq!(evs.len(), 2);
        match &evs[1] {
            SwarmEvent::Dispatch {
                request_id,
                orchestrator,
                node,
                agent_name,
                model,
                ..
            } => {
                assert_eq!(request_id, "agy-sub-call-7");
                assert_eq!(orchestrator, "Antigravity");
                assert_eq!(node, "google");
                assert_eq!(agent_name.as_deref(), Some("GUI Engineer"));
                assert_eq!(model, "Gemini Helium (Low)");
            }
            other => panic!("expected Dispatch, got {other:?}"),
        }

        assert!(matches!(&evs[1], SwarmEvent::Dispatch { prompt_preview, .. }
            if prompt_preview == "Build multi-core swarm layout"));
        let mut hidden = start.clone();
        hidden["toolCall"]["args"]["private"] = json!(true);
        let private = normalize_antigravity_hook(&hidden, 1000);
        assert!(matches!(&private[1], SwarmEvent::Dispatch { prompt_preview, .. }
            if prompt_preview.is_empty()));
        assert!(matches!(&private[0], SwarmEvent::OrchestratorPulse { detail: None, .. }));

        // Background PostToolUse without error does NOT prematurely close the subagent!
        let post_ok = json!({
            "hookEventName": "PostToolUse",
            "conversationId": "conv-1",
            "toolCall": { "id": "call-7", "name": "invoke_subagent", "args": {} }
        });
        assert!(normalize_antigravity_hook(&post_ok, 2000).is_empty());

        // PostToolUse WITH error closes immediately with ok=false.
        let post_err = json!({
            "hookEventName": "PostToolUse",
            "conversationId": "conv-1",
            "error": "Quota exceeded",
            "toolCall": { "id": "call-7", "name": "invoke_subagent", "args": {} }
        });
        let done = normalize_antigravity_hook(&post_err, 2100);
        assert!(matches!(
            &done[0],
            SwarmEvent::Complete { request_id, ok: false, .. } if request_id == "agy-sub-call-7"
        ));

        // MCP call formats cleanly as `mcp:<server>.<tool>`.
        let mcp = json!({
            "hookEventName": "PreToolUse",
            "toolCall": {
                "id": "call-mcp",
                "name": "call_mcp_tool",
                "args": { "ServerName": "murmur", "ToolName": "delegate" }
            }
        });
        let mcp_evs = normalize_antigravity_hook(&mcp, 2500);
        assert!(matches!(
            &mcp_evs[0],
            SwarmEvent::OrchestratorPulse { active_task: Some(t), .. } if t == "mcp:murmur.delegate"
        ));

        let verify = json!({
            "hookEventName": "PreToolUse",
            "toolCall": {
                "id": "call-8",
                "name": "run_command",
                "args": { "CommandLine": "cargo test --workspace" }
            }
        });
        let ver = normalize_antigravity_hook(&verify, 3000);
        assert!(matches!(
            &ver[0],
            SwarmEvent::OrchestratorPulse { status, .. } if status == "verifying"
        ));

        let stop = json!({ "hookEventName": "Stop", "conversationId": "conv-1" });
        let stopped = normalize_antigravity_hook(&stop, 4000);
        assert!(matches!(
            &stopped[0],
            SwarmEvent::OrchestratorPulse { status, .. } if status == "idle"
        ));
    }

    #[tokio::test]
    async fn antigravity_background_subagent_pairs_by_workspace_and_routes_nested_sparks() {
        let state = test_state();

        // Sibling parent tab already known in same workspace must NOT steal pending launch.
        let _ = antigravity_hook(
            State(Arc::clone(&state)),
            Delegation::default(),
            Json(json!({
                "hookEventName": "SessionStart",
                "conversationId": "parent-tab-2",
                "workspacePaths": ["/home/mario/Work/Local-AI-Dash"]
            })),
        )
        .await;

        // Parent tab 1 spawns a background Gemini Helium (Low) subagent.
        let _ = antigravity_hook(
            State(Arc::clone(&state)),
            Delegation::default(),
            Json(json!({
                "hookEventName": "PreToolUse",
                "conversationId": "parent-tab-1",
                "workspacePaths": ["/home/mario/Work/Local-AI-Dash"],
                "toolCall": {
                    "id": "call-sub-1",
                    "name": "invoke_subagent",
                    "args": {
                        "Role": "Hooks Auditor",
                        "Model": "Gemini Helium (Low)",
                        "Prompt": "Inspect hooks.rs and verify all 6 vendor routes work cleanly"
                    }
                }
            })),
        )
        .await;

        // Parent PostToolUse returns without `toolResult` (Antigravity behavior): Pod stays active!
        let _ = antigravity_hook(
            State(Arc::clone(&state)),
            Delegation::default(),
            Json(json!({
                "hookEventName": "PostToolUse",
                "conversationId": "parent-tab-1",
                "workspacePaths": ["/home/mario/Work/Local-AI-Dash"],
                "toolCall": { "id": "call-sub-1", "name": "invoke_subagent", "args": {} }
            })),
        )
        .await;

        // Sibling parent tab firing PreInvocation must NOT steal the launch.
        let _ = antigravity_hook(
            State(Arc::clone(&state)),
            Delegation::default(),
            Json(json!({
                "hookEventName": "PreInvocation",
                "conversationId": "parent-tab-2",
                "workspacePaths": ["/home/mario/Work/Local-AI-Dash"]
            })),
        )
        .await;
        assert!(state.lookup_subagent_conversation("parent-tab-2").is_none());

        // Spawned subagent starts its own new `conversationId = sub-conv-99`!
        let _ = antigravity_hook(
            State(Arc::clone(&state)),
            Delegation::default(),
            Json(json!({
                "hookEventName": "SessionStart",
                "conversationId": "sub-conv-99",
                "workspacePaths": ["/home/mario/Work/Local-AI-Dash"],
                "lastUserInput": "Inspect hooks.rs and verify all 6 vendor routes work cleanly"
            })),
        )
        .await;
        assert!(state.lookup_subagent_conversation("sub-conv-99").is_some());

        // Subagent runs a tool -> routed directly onto `agy-sub-call-sub-1`!
        let _ = antigravity_hook(
            State(Arc::clone(&state)),
            Delegation::default(),
            Json(json!({
                "hookEventName": "PreToolUse",
                "conversationId": "sub-conv-99",
                "workspacePaths": ["/home/mario/Work/Local-AI-Dash"],
                "toolCall": {
                    "id": "sub-tool-1",
                    "name": "read_file",
                    "args": { "Path": "crates/murmur-daemon/src/hooks.rs" }
                }
            })),
        )
        .await;

        // Multi-hop: subagent itself spawns a nested grandchild subagent!
        let _ = antigravity_hook(
            State(Arc::clone(&state)),
            Delegation::default(),
            Json(json!({
                "hookEventName": "PreToolUse",
                "conversationId": "sub-conv-99",
                "workspacePaths": ["/home/mario/Work/Local-AI-Dash"],
                "toolCall": {
                    "id": "grandchild-1",
                    "name": "invoke_subagent",
                    "args": {
                        "Role": "Grandchild Worker",
                        "Model": "Gemini Helium (Low)",
                        "Prompt": "Check clippy warnings"
                    }
                }
            })),
        )
        .await;

        let snap = state.swarm_snapshot();
        let sub_run = snap
            .runs
            .iter()
            .find(|r| r.request_id == "agy-sub-call-sub-1")
            .expect("subagent run exists");
        assert_eq!(sub_run.phase, SwarmPhase::ToolCalling);
        assert!(sub_run.tool_preview.contains("read_file("));
        let grand_run = snap
            .runs
            .iter()
            .find(|r| r.request_id == "agy-sub-grandchild-1")
            .expect("grandchild run exists");
        assert_eq!(
            grand_run.parent_request_id.as_deref(),
            Some("agy-sub-call-sub-1")
        );

        // Subagent finishes via `Stop` -> Pod transitions to Done cleanly!
        let _ = antigravity_hook(
            State(Arc::clone(&state)),
            Delegation::default(),
            Json(json!({
                "hookEventName": "Stop",
                "conversationId": "sub-conv-99",
                "workspacePaths": ["/home/mario/Work/Local-AI-Dash"]
            })),
        )
        .await;
        let snap2 = state.swarm_snapshot();
        let finished = snap2
            .runs
            .iter()
            .find(|r| r.request_id == "agy-sub-call-sub-1")
            .expect("finished run");
        assert_eq!(finished.phase, SwarmPhase::Done);
    }

    #[test]
    fn claude_code_hook_supports_background_subagents_teammates_and_tool_sparks() {
        let task = json!({
            "hook_event_name": "PreToolUse",
            "session_id": "cc-1",
            "tool_name": "Task",
            "tool_use_id": "tu-99",
            "tool_input": {
                "subagent_type": "Explore",
                "prompt": "Find MCP routes",
                "model": "claude-sonnet-4",
                "run_in_background": true
            }
        });
        let evs = normalize_claude_code_hook(&task, 100);
        assert_eq!(evs.len(), 2);
        assert!(matches!(
            &evs[1],
            SwarmEvent::Dispatch { request_id, node, model, .. }
                if request_id == "cc-sub-tu-99" && node == "anthropic" && model == "claude-sonnet-4"
        ));

        // Background PostToolUse must NOT close early!
        let bg_post = json!({
            "hook_event_name": "PostToolUse",
            "session_id": "cc-1",
            "tool_name": "Task",
            "tool_use_id": "tu-99",
            "tool_input": { "run_in_background": true }
        });
        assert!(normalize_claude_code_hook(&bg_post, 120).is_empty());

        // Subagent tool call with `agent_id` routes directly onto `cc-sub-tu-99`!
        let sub_tool = json!({
            "hook_event_name": "PreToolUse",
            "session_id": "cc-1",
            "agent_id": "tu-99",
            "tool_name": "mcp__murmur__delegate",
            "tool_input": { "prompt": "check" }
        });
        let sub_evs = normalize_claude_code_hook(&sub_tool, 150);
        assert!(matches!(
            &sub_evs[0],
            SwarmEvent::Token { request_id, token_kind: SwarmTokenKind::ToolCall, text, .. }
                if request_id == "cc-sub-tu-99" && text.starts_with("mcp:murmur.delegate(")
        ));

        // TeammateIdle closes teammate cleanly.
        let idle = json!({
            "hook_event_name": "TeammateIdle",
            "session_id": "cc-1",
            "agent_id": "tu-99"
        });
        assert!(matches!(
            &normalize_claude_code_hook(&idle, 200)[0],
            SwarmEvent::Complete { request_id, ok: true, .. } if request_id == "cc-sub-tu-99"
        ));
    }

    #[test]
    fn kimi_codex_cursor_hermes_hooks_support_nested_subagents_and_tool_sparks() {
        // Kimi Code CLI nested subagent + Shell tool spark
        let kimi_start = json!({
            "hookEventName": "SubagentStart",
            "cwd": "/home/mario/Work/Local-AI-Dash",
            "agent_id": "coder-2",
            "parent_agent_id": "plan-1",
            "subagent": "coder",
            "model": "kimi-k2.5",
            "prompt": "Implement feature"
        });
        let k_evs = normalize_kimi_hook(&kimi_start, 100);
        assert!(matches!(
            &k_evs[0],
            SwarmEvent::Dispatch {
                request_id,
                parent_request_id: Some(parent),
                orchestrator,
                node,
                ..
            } if request_id == "kimi-sub-coder-2"
                && parent == "kimi-sub-plan-1"
                && orchestrator == "Kimi Code · Local-AI-Dash"
                && node == "kimi"
        ));
        let kimi_tool = json!({
            "hookEventName": "PreToolUse",
            "agent_id": "coder-2",
            "tool_name": "Shell",
            "tool_input": { "command": "cargo test" }
        });
        assert!(matches!(
            &normalize_kimi_hook(&kimi_tool, 110)[0],
            SwarmEvent::Token { request_id, token_kind: SwarmTokenKind::ToolCall, text, .. }
                if request_id == "kimi-sub-coder-2" && text.starts_with("Shell(")
        ));

        // Codex CLI spawn_agent + close_agent
        let codex_spawn = json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "spawn_agent",
            "tool_use_id": "cx-1",
            "tool_input": { "role": "reviewer", "prompt": "Audit diff" }
        });
        let cx_evs = normalize_codex_hook(&codex_spawn, 200);
        assert!(matches!(
            &cx_evs[1],
            SwarmEvent::Dispatch { request_id, node, .. }
                if request_id == "codex-sub-cx-1" && node == "openai"
        ));
        let codex_close = json!({
            "hook_event_name": "PostToolUse",
            "tool_name": "close_agent",
            "tool_input": { "agent_id": "cx-1" }
        });
        assert!(matches!(
            &normalize_codex_hook(&codex_close, 250)[0],
            SwarmEvent::Complete { request_id, ok: true, .. } if request_id == "codex-sub-cx-1"
        ));

        // Cursor beforeMCPExecution + subagentStart
        let cursor_mcp = json!({
            "event": "beforeMCPExecution",
            "server": "murmur",
            "toolName": "list_fleet"
        });
        assert!(matches!(
            &normalize_cursor_hook(&cursor_mcp, 300)[0],
            SwarmEvent::OrchestratorPulse { active_task: Some(t), .. } if t == "mcp:murmur.list_fleet"
        ));

        // Hermes delegate_task
        let hermes_del = json!({
            "event": "PreToolUse",
            "tool_name": "delegate_task",
            "tool_use_id": "h-7",
            "tool_input": { "role": "re-worker", "prompt": "Analyze binary" }
        });
        let h_evs = normalize_hermes_hook(&hermes_del, 400);
        assert!(matches!(
            &h_evs[1],
            SwarmEvent::Dispatch { request_id, node, .. }
                if request_id == "hermes-sub-h-7" && node == "nous"
        ));
    }

    #[test]
    fn hermes_native_events_preserve_session_and_real_child_identity() {
        let mut payload = json!({
            "event":"on_session_start", "session_id":"parent", "orchestrator":"Hermes",
            "cwd":"/project"
        });
        for name in ["on_session_start", "on_session_end"] {
            payload["event"] = json!(name);
            assert!(matches!(normalize_hermes_hook(&payload, 1).as_slice(),
                [SwarmEvent::OrchestratorPulse { session_id: Some(id), status, .. }]
                    if id == "parent" && status == "idle"));
        }
        payload["event"] = json!("pre_tool_call");
        payload["tool_name"] = json!("delegate_task");
        payload["tool_call_id"] = json!("call");
        assert!(matches!(normalize_hermes_hook(&payload, 2).as_slice(),
            [SwarmEvent::OrchestratorPulse { active_task: Some(name), .. }] if name == "delegate_task"));
        payload["tool_name"] = json!("Bash");
        payload["tool_args"] = json!({"command":"cargo test"});
        payload["event"] = json!("post_tool_call");
        assert!(matches!(normalize_hermes_hook(&payload, 3).as_slice(),
            [SwarmEvent::OrchestratorPulse { active_task: Some(name), .. }] if name == "verify pass"));

        let mut child = json!({
            "event":"subagent_start", "session_id":"child", "orchestrator":"Hermes",
            "extra":{"child_session_id":"child","parent_session_id":"parent"}
        });
        let start = normalize_hermes_hook(&child, 4);
        assert!(matches!(&start[1], SwarmEvent::Dispatch {
            request_id, trace_id: Some(id), parent_request_id: None, ..
        } if request_id == "hermes-sub-child" && id == "parent"));
        child["event"] = json!("subagent_stop");
        assert!(matches!(normalize_hermes_hook(&child, 5).as_slice(),
            [SwarmEvent::Complete { request_id, .. }] if request_id == "hermes-sub-child"));
    }

    #[tokio::test]
    async fn stale_subagent_watchdog_closes_abandoned_subagents_cleanly() {
        let state = test_state();
        let now = now_epoch_ms();
        let _ = kimi_hook(
            State(Arc::clone(&state)),
            Json(json!({
                "hookEventName": "SubagentStart",
                "agent_id": "9",
                "subagent": "coder",
                "model": "kimi-k2.5",
                "prompt": "Abandoned worker"
            })),
        )
        .await;
        // Not stale yet at 2 minutes.
        assert_eq!(state.expire_stale_subagents(now + 120_000, 300_000), 0);
        // Stale at 6 minutes -> cleanly expires & emits Complete!
        assert_eq!(state.expire_stale_subagents(now + 360_000, 300_000), 1);
        let snap = state.swarm_snapshot();
        assert!(snap
            .runs
            .iter()
            .any(|r| r.request_id == "kimi-sub-9" && r.phase == SwarmPhase::Done));
    }

    #[test]
    fn explicit_lifecycle_events_emit_one_label_without_private_payload() {
        for (name, expected) in [("PreCompact", "context_compaction"), ("PermissionRequest", "permission_request")] {
            let raw = json!({
                "hookEventName":name, "event":name, "orchestrator":"Custom",
                "prompt":"irrelevant", "detail":"irrelevant", "tool_input":{"command":"irrelevant"}
            });
            let generic = serde_json::from_value(raw.clone()).unwrap();
            for events in [
                normalize_antigravity_hook(&raw, 123),
                normalize_claude_code_hook(&raw, 123),
                normalize_codex_hook(&raw, 123),
                normalize_generic_hook(&generic, 123),
            ] {
                assert!(matches!(events.as_slice(), [SwarmEvent::OrchestratorPulse {
                    active_task: Some(label), goal: None, detail: None, ..
                }] if label == expected));
            }
        }
    }

    #[test]
    fn generic_hook_supports_custom_orchestrator_chained_parent_and_tokens() {
        let start = GenericHookPayload {
            orchestrator: "Kimi".to_string(),
            event: "subagent_start".to_string(),
            session_id: Some("k-1".to_string()),
            workspace: None,
            cwd: None,
            id: Some("kimi-sub-1".to_string()),
            parent_id: Some("agy-req-1".to_string()),
            agent_name: Some("code-reviewer".to_string()),
            node: Some("kimi".to_string()),
            model: Some("kimi-k2.5".to_string()),
            goal: Some("Audit PR".to_string()),
            status: None,
            task: Some("review".to_string()),
            detail: None,
            text: Some("Check auth flows".to_string()),
            ok: None,
            error: None,
            decode_tps: None,
            tool_input: None,
            tool_response: None,
        };
        let evs = normalize_generic_hook(&start, 500);
        assert_eq!(evs.len(), 2);
        assert!(matches!(
            &evs[1],
            SwarmEvent::Dispatch {
                request_id,
                parent_request_id: Some(parent),
                orchestrator,
                ..
            } if request_id == "kimi-sub-1" && parent == "agy-req-1" && orchestrator == "Kimi"
        ));

        let tok = GenericHookPayload {
            event: "subagent_token".to_string(),
            text: Some("All checks look solid.".to_string()),
            decode_tps: Some(88.5),
            ..start.clone()
        };
        let toks = normalize_generic_hook(&tok, 600);
        assert!(matches!(
            &toks[0],
            SwarmEvent::Token { request_id, decode_tps, .. }
                if request_id == "kimi-sub-1" && *decode_tps > 88.0
        ));
    }

    async fn observe(state: &Arc<DaemonState>, payload: Value) {
        let _ = antigravity_hook(State(Arc::clone(state)), Delegation::default(), Json(payload)).await;
    }

    #[tokio::test]
    async fn antigravity_external_schedule_heartbeat_and_kill_lifecycle() {
        use murmur_core::TaskOrbState;
        let state = test_state();
        let remote = "6e1ed702-fbcd-43fb-b897-a45156e0b017/task-42";
        let mut schedule = json!({
            "hookEventName": "PreToolUse", "conversationId": "sched-parent-1",
            "workspacePaths": ["/one/project"],
            "toolCall": { "id": "call-9", "name": "schedule", "args": {
                "CronExpression": "*/5 * * * *", "Prompt": "[5-min watchdog] check build status"
            }}
        });
        observe(&state, schedule.clone()).await;
        assert!(state.list_all_tasks().is_empty());
        schedule["hookEventName"] = json!("PostToolUse");
        schedule["error"] = json!("schedule failed");
        schedule["result"] = json!(format!("Created schedule. Task ID: {remote}"));
        observe(&state, schedule.clone()).await;
        assert!(state.list_all_tasks().is_empty());
        schedule["error"] = Value::Null;
        observe(&state, schedule.clone()).await;
        let task = state.list_all_tasks().pop().unwrap();
        assert!(task.is_external);
        assert_eq!(task.state, TaskOrbState::Armed);
        assert_eq!(task.run_count, 0);
        let mut pulse = json!({
            "hookEventName": "PreInvocation", "conversationId": "sched-parent-1",
            "workspacePaths": ["/one/project"], "lastUserInput": "[5-min watchdog] different job"
        });
        observe(&state, pulse.clone()).await;
        assert_eq!(state.get_task(&task.id).unwrap().run_count, 0);
        pulse["lastUserInput"] = schedule["toolCall"]["args"]["Prompt"].clone();
        observe(&state, pulse).await;
        observe(&state, schedule.clone()).await;
        assert_eq!(state.get_task(&task.id).unwrap().run_count, 1);

        let mut kill = json!({
            "hookEventName": "PreToolUse", "conversationId": "sched-parent-1",
            "workspacePaths": ["/one/project"],
            "toolCall": { "id": "kill-1", "name": "manage_task", "args": {
                "Action": "kill", "TaskId": remote
            }}
        });
        observe(&state, kill.clone()).await;
        kill["hookEventName"] = json!("PostToolUse");
        observe(&state, kill.clone()).await;
        kill["result"] = json!("Task was not killed");
        observe(&state, kill.clone()).await;
        kill["result"] = json!("Task killed successfully");
        kill["error"] = json!("permission denied");
        observe(&state, kill.clone()).await;
        kill["error"] = Value::Null;
        for bad_id in ["task-42", "call-9", "other/task-42", ""] {
            let mut unrelated = kill.clone();
            unrelated["toolCall"]["args"]["TaskId"] = json!(bad_id);
            observe(&state, unrelated).await;
        }
        assert_eq!(state.get_task(&task.id).unwrap().state, TaskOrbState::Armed);
        schedule["workspacePaths"] = json!(["/two/project"]);
        observe(&state, schedule).await;
        assert_eq!(state.list_all_tasks().len(), 2);
        observe(&state, kill).await;
        let killed = state.get_task(&task.id).unwrap();
        assert_eq!(killed.state, TaskOrbState::Killed);
        assert!(killed.next_run_at_ms.is_none());
        let tasks = state.list_all_tasks();
        let survivor = tasks.iter().find(|t| t.state == TaskOrbState::Armed).unwrap();
        assert_eq!(survivor.workspace.as_deref(), Some("/two/project"));
    }

    #[tokio::test]
    async fn codex_child_tools_keep_their_parent_across_followups() {
        let state = test_state();
        let project = std::env::temp_dir().join("original");
        let other = std::env::temp_dir().join("other");
        for hook in [
            json!({"hook_event_name":"BeforeSubmitPrompt","session_id":"root","cwd":project}),
            json!({"hook_event_name":"SubagentStart","session_id":"root","agent_id":"worker","cwd":other}),
            json!({"hook_event_name":"SubagentStop","session_id":"root","agent_id":"worker","cwd":other}),
            json!({"hook_event_name":"BeforeSubmitPrompt","session_id":"second","cwd":other}),
            json!({"hook_event_name":"PreToolUse","session_id":"worker","cwd":other,"tool_name":"Read","tool_use_id":"id"}),
        ] {
            let _ = codex_hook(State(state.clone()), Delegation::default(), Json(hook)).await;
        }
        let snapshot = state.swarm_snapshot();
        assert_eq!(snapshot.orchestrators.len(), 2);
        assert!(snapshot.orchestrators.iter().all(|o| !o.active_sessions.iter().any(|id| id == "worker")));
        let run = snapshot.runs.iter().find(|r| r.request_id == "codex-sub-worker").unwrap();
        assert_eq!(run.orchestrator, "Codex · original");
        assert!(!run.phase.is_terminal());
        assert!(run.tool_preview.contains("Read"));
        let late = json!({"hook_event_name":"SubagentStop", "session_id":"second", "agent_id":"missing", "cwd":other});
        let _ = codex_hook(State(state.clone()), Delegation::default(), Json(late)).await;
        assert!(!state.swarm_snapshot().runs.iter().any(|r| r.request_id == "codex-sub-missing"));
    }

    #[tokio::test]
    async fn codex_tool_worktree_does_not_create_a_second_orchestrator() {
        let state = test_state();
        let project = std::env::temp_dir().join("project");
        let worktree = std::env::temp_dir().join("worktree");
        for event in ["BeforeSubmitPrompt", "PreToolUse", "PostToolUse", "Stop"] {
            let hook = json!({
                "hook_event_name":event, "session_id":"parent", "tool_name":"Bash",
                "cwd":if event == "BeforeSubmitPrompt" { &project } else { &worktree },
                "tool_input":{"command":"cargo check"}, "tool_use_id":"test-tool"
            });
            let _ = codex_hook(State(state.clone()), Delegation::default(), Json(hook)).await;
        }
        let snapshot = state.swarm_snapshot();
        assert_eq!(snapshot.orchestrators.len(), 1);
        let owner = &snapshot.orchestrators[0];
        assert_eq!(owner.name, "Codex · project");
        assert_eq!(owner.workspace_path.as_deref(), project.to_str());
        let other = json!({"event":"BeforeSubmitPrompt","session_id":"other","cwd":worktree});
        let _ = codex_hook(State(state.clone()), Delegation::default(), Json(other)).await;
        assert_eq!(state.swarm_snapshot().orchestrators.len(), 2);
    }

    #[tokio::test]
    async fn vendor_and_generic_schedules_require_matching_scope_and_success() {
        use murmur_core::TaskOrbState;
        let state = test_state();
        let create = json!({
            "hook_event_name":"PostToolUse", "session_id":"s", "cwd":"/project",
            "tool_name":"CronCreate", "tool_input":{"cron":"*/5 * * * *","prompt":"build"},
            "tool_response":{"id":"abc123"}
        });
        let _ = claude_code_hook(State(state.clone()), Delegation::default(), Json(create.clone())).await;
        let task = state.list_all_tasks().pop().unwrap();
        let mut delete = json!({
            "hook_event_name":"PostToolUse", "session_id":"s", "cwd":"/project",
            "tool_name":"CronDelete", "tool_input":{"id":"abc123"},
            "tool_response":{"id":"abc123", "success":false}
        });
        let _ = claude_code_hook(State(state.clone()), Delegation::default(), Json(delete.clone())).await;
        delete["tool_response"]["success"] = json!(true);
        let _ = codex_hook(State(state.clone()), Delegation::default(), Json(delete.clone())).await;
        assert_eq!(state.get_task(&task.id).unwrap().state, TaskOrbState::Armed);
        let _ = claude_code_hook(State(state.clone()), Delegation::default(), Json(delete)).await;
        assert_eq!(state.get_task(&task.id).unwrap().state, TaskOrbState::Killed);

        let generic = json!({
            "orchestrator":"Custom", "event":"tool_end", "session_id":"s", "cwd":"/project",
            "task":"schedule", "args":{"DurationSeconds":30},
            "result":"Created timer s/.system_generated/tasks/task-7"
        });
        let _ = generic_hook(State(state.clone()), Json(serde_json::from_value(generic).unwrap())).await;
        let timer = state.list_all_tasks().into_iter().find(|t| t.ephemeral_oneshot).unwrap();
        assert_eq!(timer.next_run_at_ms, Some(timer.created_at_ms + 30_000));
        let generic = json!({
            "orchestrator":"Custom", "event":"tool_end", "session_id":"s", "cwd":"/project",
            "task":"manage_task", "args":{"Action":"kill","TaskId":"s/.system_generated/tasks/task-7"},
            "result":{"success":true}
        });
        let _ = generic_hook(State(state.clone()), Json(serde_json::from_value(generic).unwrap())).await;
        assert_eq!(state.get_task(&timer.id).unwrap().state, TaskOrbState::Killed);
    }

    fn command_event(event: &str) -> Value {
        json!({"hookEventName": event, "conversationId": "conv-1", "workspacePaths": ["/work/project"]})
    }

    async fn background(state: &Arc<DaemonState>, n: u32, daemon: bool) -> String {
        let mut call = command_event("PreToolUse");
        call["toolCall"] = json!({
            "id": format!("rpc-{n}"), "name": "run_command",
            "args": {"CommandLine": "long build", "IsDaemon": daemon, "WaitMsBeforeAsync": 60000}
        });
        observe(state, call.clone()).await;
        let remote = format!("conv-1/task-{n}");
        call["hookEventName"] = json!("PostToolUse");
        match n % 3 {
            0 => call["result"] = json!(format!("Tool is running as a background task with task id: {remote}")),
            1 => call["tool_response"] = json!({"task_id":remote}),
            _ => call["toolResponse"] = json!({"text":format!("Tool is running as a background task with task id: {remote}")}),
        }
        observe(state, call).await;
        let task = state.list_all_tasks().into_iter()
            .find(|t| t.vendor_task_id.as_deref() == Some(&remote)).unwrap();
        assert_eq!(task.state, TaskOrbState::Running);
        assert_eq!(task.last_output, "background");
        task.id
    }

    fn manage(action: &str, id: &str, result: Value) -> Value {
        let mut event = command_event("PostToolUse");
        event["toolCall"] = json!({"id":"other-rpc","name":"manage_task","args":{"Action":action,"TaskId":id}});
        event["result"] = result;
        event
    }

    #[tokio::test]
    async fn claude_commands_end_even_if_they_fail_or_change_the_folder() {
        let state = test_state();
        let send = async |event: &str, session: &str, cwd: &str, more: Value| {
            let mut payload = json!({
                "hook_event_name": event, "session_id": session, "cwd": cwd,
                "tool_name": "Bash", "tool_input": {"command": "make"}
            });
            payload.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            let _ = claude_code_hook(State(Arc::clone(&state)), Delegation::default(), Json(payload)).await;
        };
        let of = |id: &str| state.list_all_tasks().into_iter().filter(|t| t.id.ends_with(id))
            .map(|t| (t.orchestrator, t.state)).collect::<Vec<_>>();
        let one = |state| vec![("Claude Code · one".to_string(), state)];

        send("PreToolUse", "a", "/work/one", json!({"tool_use_id": "t1"})).await;
        // The same id from another chat, or from a subagent, is another command.
        send("PostToolUse", "b", "/work/two", json!({"tool_use_id": "t1"})).await;
        send("PostToolUse", "a", "/work/two", json!({"tool_use_id": "t1", "agent_id": "x"})).await;
        assert_eq!(of("-t1"), one(TaskOrbState::Running));
        send("PostToolUse", "a", "/work/two", json!({"tool_use_id": "t1"})).await;
        assert_eq!(of("-t1"), one(TaskOrbState::Done));

        // The folder fallback must compare the whole tool ID, including hyphens.
        send("PreToolUse", "a", "/work/one", json!({"tool_use_id": "first-123"})).await;
        send("PostToolUse", "a", "/work/two", json!({"tool_use_id": "123"})).await;
        assert_eq!(of("-first-123"), one(TaskOrbState::Running));
        send("PostToolUse", "a", "/work/two", json!({"tool_use_id": "first-123"})).await;
        assert_eq!(of("-first-123"), one(TaskOrbState::Done));

        for (id, more) in [("t2", json!({"error": "Exit code 1"})), ("t3", json!({}))] {
            send("PreToolUse", "a", "/work/one", json!({"tool_use_id": id})).await;
            let mut more = more;
            more["tool_use_id"] = json!(id);
            send("PostToolUseFailure", "a", "/work/one", more).await;
            assert_eq!(of(&format!("-{id}")), one(TaskOrbState::Failed));
        }

        // The end of a turn also ends a command from the folder before, but only in the same chat.
        send("PreToolUse", "a", "/work/one", json!({"tool_use_id": "t4"})).await;
        send("Stop", "b", "/work/two", json!({})).await;
        assert_eq!(of("-t4"), one(TaskOrbState::Running));
        send("Stop", "a", "/work/two", json!({})).await;
        assert_eq!(of("-t4"), one(TaskOrbState::Done));
    }

    #[tokio::test]
    async fn an_unannounced_claude_subagent_gets_its_project_and_an_end() {
        let state = test_state();
        let send = async |payload: Value| {
            let _ = claude_code_hook(State(Arc::clone(&state)), Delegation::default(), Json(payload)).await;
        };
        let call = |event: &str| json!({
            "hook_event_name": event, "session_id": "a", "cwd": "/work/one", "agent_id": "helper",
            "agent_type": "reader", "tool_name": "WebFetch", "tool_input": {"url": "https://example.com"}
        });
        let runs = || state.swarm_snapshot().runs;
        let mut late = call("PostToolUseFailure");
        late["error"] = json!("timeout");
        send(late).await;
        assert!(runs().is_empty(), "a late message starts nothing");

        send(call("PreToolUse")).await;
        // Another project becomes the most recent one.
        send(json!({"hook_event_name": "UserPromptSubmit", "session_id": "b", "cwd": "/work/two"})).await;
        send(call("PreToolUse")).await;
        let run = runs().pop().unwrap();
        assert_eq!((runs().len(), run.request_id.as_str()), (1, "cc-sub-helper"));
        assert_eq!(run.orchestrator, "Claude Code · one");
        assert!(!run.phase.is_terminal());
        assert_eq!(state.expire_stale_subagents(now_epoch_ms() + 300_001, 300_000), 1);
        assert!(runs().iter().all(|run| run.phase.is_terminal()));
    }

    #[tokio::test]
    async fn background_command_survives_turn_and_600s_heartbeat_even_after_restart() {
        let state = test_state();
        let id = background(&state, 17367, false).await;
        for idle in [None, Some(false), Some(true)] {
            let mut stop = command_event("Stop");
            if let Some(idle) = idle {
                stop["fullyIdle"] = json!(idle);
            }
            observe(&state, stop).await;
            assert_eq!(state.get_task(&id).unwrap().state, TaskOrbState::Running);
        }
        let mut old = state.get_task(&id).unwrap();
        old.updated_at_ms -= 600_000;
        state.upsert_scheduled_task(&old, false);
        observe(&state, command_event("SessionStart")).await;
        assert_eq!(state.get_task(&id).unwrap(), old);
        let mut pulse = command_event("PreInvocation");
        pulse["lastUserInput"] = json!("[sender=conv-1/task-17367] Background command is still running after 600s: long build");
        let mut events = state.local_swarm_tx.subscribe();
        observe(&state, pulse.clone()).await;
        let live = state.get_task(&id).unwrap();
        assert_eq!(live.state, TaskOrbState::Running);
        assert!(live.updated_at_ms > old.updated_at_ms);
        assert_eq!(live.run_count, 1);
        assert!(std::iter::from_fn(|| events.try_recv().ok()).any(|event|
            matches!(event, SwarmEvent::TaskOrb { task, heartbeat: true, .. } if task.id == id)));
        let restarted = test_state();
        observe(&restarted, pulse.clone()).await;
        observe(&restarted, pulse).await;
        let tasks = restarted.list_all_tasks();
        assert_eq!(tasks.len(), 1);
        assert!(tasks[0].id.starts_with("ext-cmd-"));
        assert_eq!(tasks[0].vendor_task_id, old.vendor_task_id);
        assert_eq!(tasks[0].state, TaskOrbState::Running);
    }

    #[tokio::test]
    async fn manage_status_recovers_one_running_command_and_kill_is_confirmed() {
        let state = test_state();
        let id = background(&state, 17367, false).await;
        let remote = "conv-1/task-17367";
        let mut old = state.get_task(&id).unwrap();
        old.updated_at_ms -= 610_000;
        state.upsert_scheduled_task(&old, false);
        let status = manage("status", remote, json!("Status: RUNNING\nLog: arbitrary text"));
        observe(&state, status.clone()).await;
        assert!(state.get_task(&id).unwrap().updated_at_ms > old.updated_at_ms);
        assert_eq!(state.list_all_tasks().len(), 1);
        let restarted = test_state();
        observe(&restarted, status.clone()).await;
        let task = restarted.list_all_tasks().pop().unwrap();
        assert_eq!(task.state, TaskOrbState::Running);
        assert!(task.id.starts_with("ext-cmd-") && !task.id.contains('/'));
        assert!(!task.name.contains("arbitrary"));
        for result in [json!("not killed"), json!("Killed conv-1/task-17368"), json!({"success":false})] {
            observe(&restarted, manage("kill", remote, result)).await;
            assert_eq!(restarted.get_task(&task.id).unwrap().state, TaskOrbState::Running);
        }
        observe(&restarted, manage("kill", remote, json!("Task killed successfully"))).await;
        observe(&restarted, status).await;
        assert_eq!(restarted.get_task(&task.id).unwrap().state, TaskOrbState::Killed);
        let daemon = background(&state, 17368, true).await;
        observe(&state, manage("kill", "conv-1/task-17368", json!({"killed":true}))).await;
        assert_eq!(state.get_task(&daemon).unwrap().state, TaskOrbState::Killed);
        assert_eq!(state.get_task(&id).unwrap().state, TaskOrbState::Running);
    }

    #[tokio::test]
    async fn explicit_exit_beats_wait_boundary_and_daemon_failure_fades() {
        for (daemon, result, failed) in [(false, "Duration: 5s\nCommand exited with code 0.", false),
            (false, "Command exited with code 7.", true), (true, "", true)]
        {
            let state = test_state();
            let mut event = command_event("PreToolUse");
            event["toolCall"] = json!({"id":"rpc","name":"run_command",
                "args":{"CommandLine":"build", "WaitMsBeforeAsync":1, "IsDaemon":daemon}});
            observe(&state, event.clone()).await;
            event["hookEventName"] = json!("PostToolUse");
            event["result"] = json!(result);
            if daemon { event["error"] = json!("failed to start"); }
            observe(&state, event).await;
            let task = state.list_all_tasks().remove(0);
            assert!(task.state.is_terminal() && task.ephemeral_oneshot);
            assert_eq!(task.last_ok, Some(!failed));
            state.reconcile_external_scheduled_tasks(task.updated_at_ms + 61_000);
            assert!(state.get_task(&task.id).is_none());
        }
    }

    #[tokio::test]
    async fn canceled_notification_closes_only_the_matching_daemon() {
        let state = test_state();
        let id = background(&state, 42, true).await;
        let sibling = background(&state, 421, false).await;
        let mut event = command_event("PreInvocation");
        event["lastUserInput"] = json!("[sender=conv-1/task-42] Task id \"conv-1/task-42\" was canceled with result:\nTool execution was canceled");
        observe(&state, event).await;
        let task = state.get_task(&id).unwrap();
        assert_eq!(task.state, TaskOrbState::Killed);
        assert!(task.ephemeral_oneshot);
        assert_eq!(state.get_task(&sibling).unwrap().state, TaskOrbState::Running);
    }

    #[tokio::test]
    async fn background_completion_requires_exact_sender_and_preserves_siblings() {
        for (exit, expected) in [(0, TaskOrbState::Done), (1, TaskOrbState::Failed), (137, TaskOrbState::Failed)] {
            let state = test_state();
            let id = background(&state, 17367, false).await;
            let sibling = background(&state, 17368, false).await;
            let prefix = background(&state, 173670, false).await;
            let mut event = command_event("PreInvocation");
            for prompt in [
                "Why does it say Command exited with code 1?",
                "Task id \"conv-1/task-17367\" finished with result: Command exited with code 1. What went wrong?",
                "Explain Task id \"conv-1/task-17367\" finished with result: Command exited with code 0",
                "[sender=conv-1/task-17368] Task id \"conv-1/task-17367\" finished with result: Command exited with code 1",
                "Background command is still running after 600s: conv-1/task-17367",
            ] {
                event["lastUserInput"] = json!(prompt);
                observe(&state, event.clone()).await;
                assert_eq!(state.get_task(&id).unwrap().state, TaskOrbState::Running);
            }
            event["lastUserInput"] = json!(format!(
                "<notification sender=\"conv-1/task-17367\">Task id \"conv-1/task-17367\" finished with result:\nCommand exited with code {exit}</notification>"
            ));
            observe(&state, event).await;
            assert_eq!(state.get_task(&id).unwrap().state, expected);
            assert_eq!(state.get_task(&sibling).unwrap().state, TaskOrbState::Running);
            assert_eq!(state.get_task(&prefix).unwrap().state, TaskOrbState::Running);
        }
    }

    #[tokio::test]
    async fn manage_list_tracks_each_id_without_evicting_the_fifth_command() {
        let state = test_state();
        for n in 1..=5 {
            background(&state, n, false).await;
        }
        assert_eq!(state.list_all_tasks().iter().filter(|t| t.state == TaskOrbState::Running).count(), 5);
        observe(&state, manage("list", "", json!(
            "Task ID: conv-1/task-1\nStatus: DONE\nTask ID: conv-1/task-2\nStatus: FAILED\nTask ID: conv-1/task-6\nStatus: RUNNING"
        ))).await;
        observe(&state, manage("list", "", json!({"tasks":[
            {"task_id":"conv-1/task-3","status":"KILLED"},
            {"task_id":"conv-1/task-4","status":"COMPLETED"},
            {"task_id":"conv-1/task-7","status":"RUNNING"}
        ]}))).await;
        let state_of = |remote: &str| state.list_all_tasks().into_iter()
            .find(|t| t.vendor_task_id.as_deref() == Some(remote)).unwrap().state;
        assert_eq!(state_of("conv-1/task-1"), TaskOrbState::Done);
        assert_eq!(state_of("conv-1/task-2"), TaskOrbState::Failed);
        assert_eq!(state_of("conv-1/task-3"), TaskOrbState::Killed);
        assert_eq!(state_of("conv-1/task-4"), TaskOrbState::Done);
        assert_eq!(state_of("conv-1/task-5"), TaskOrbState::Running);
        assert_eq!(state_of("conv-1/task-6"), TaskOrbState::Running);
        background(&state, 78, false).await;
        let mut event = command_event("PreInvocation");
        event["lastUserInput"] = json!("sender=conv-1/task-7 Command exited with code 1");
        observe(&state, event).await;
        assert_eq!(state_of("conv-1/task-7"), TaskOrbState::Failed);
        assert_eq!(state_of("conv-1/task-78"), TaskOrbState::Running);
    }

    #[tokio::test]
    async fn restart_between_request_and_handoff_accepts_only_confirmed_evidence() {
        let state = test_state();
        let mut event = command_event("PostToolUse");
        event["toolCall"] = json!({"id":"missing","name":"run_command","args":{}});
        event["result"] = json!("Tool is running as a background task with task id: conv-1/task-9");
        event["error"] = json!("request failed");
        observe(&state, event.clone()).await;
        assert!(state.list_all_tasks().is_empty());
        event["error"] = Value::Null;
        observe(&state, event).await;
        let task = state.list_all_tasks().pop().unwrap();
        assert_eq!(task.state, TaskOrbState::Running);
        let mut end = command_event("PreInvocation");
        end["lastUserInput"] = json!("[System] Task id \"conv-1/task-9\" finished with result: success");
        observe(&state, end).await;
        assert_eq!(state.get_task(&task.id).unwrap().state, TaskOrbState::Done);
    }

    #[tokio::test]
    async fn only_foreground_commands_expire_after_three_minutes() {
        let state = test_state();
        let id = background(&state, 17367, false).await;
        let mut event = command_event("PreToolUse");
        event["toolCall"] = json!({"id":"fg","name":"run_command","args":{"CommandLine":"build"}});
        observe(&state, event).await;
        for mut task in state.list_all_tasks() {
            task.updated_at_ms -= 181_000;
            state.upsert_scheduled_task(&task, false);
        }
        observe(&state, command_event("PreInvocation")).await;
        let mut active = state.get_task(&id).unwrap();
        assert_eq!(active.state, TaskOrbState::Running);
        let other = state.list_all_tasks().into_iter().find(|t| t.id != id).unwrap();
        assert_eq!(other.state, TaskOrbState::Done);
        active.updated_at_ms -= 12 * 60 * 60 * 1_000;
        state.upsert_scheduled_task(&active, false);
        observe(&state, command_event("SessionStart")).await;
        assert_eq!(state.get_task(&id).unwrap().state, TaskOrbState::Done);
        assert_eq!(state.get_task(&id).unwrap().last_ok, None);
        observe(&state, manage("status", "conv-1/task-17367", json!("Status: RUNNING"))).await;
        assert_eq!(state.get_task(&id).unwrap().state, TaskOrbState::Running);
    }

    #[tokio::test]
    async fn mismatched_status_and_other_sessions_cannot_close_a_background_command() {
        let state = test_state();
        let id = background(&state, 17367, false).await;
        let remote = "conv-1/task-17367";
        let mut wrong_scope = manage("status", remote, json!("Status: DONE"));
        wrong_scope["conversationId"] = json!("conv-2");
        observe(&state, wrong_scope).await;
        observe(&state, manage("status", remote, json!("Task ID: conv-1/task-42\nStatus: FAILED"))).await;
        observe(&state, manage("status", remote, json!("Log: Status: FAILED"))).await;
        assert_eq!(state.get_task(&id).unwrap().state, TaskOrbState::Running);
        observe(&state, manage("status", remote, json!({"status":"FAILED","task_id":remote}))).await;
        assert_eq!(state.get_task(&id).unwrap().state, TaskOrbState::Failed);
    }

    #[tokio::test]
    async fn antigravity_running_shell_command_stays_live_while_backgrounded_and_closes_on_fully_idle_stop() {
        let state = test_state();

        // 1. PreToolUse(run_command) spawns a live Running [CMD] task anchored strictly to FuzzerLLM
        let _ = antigravity_hook(
            State(Arc::clone(&state)),
            Delegation::default(),
            Json(json!({
                "hookEventName": "PreToolUse",
                "conversationId": "fuzz-parent-1",
                "workspacePaths": ["/home/mario/Work/FuzzerLLM"],
                "toolCall": {
                    "id": "cmd-99",
                    "name": "run_command",
                    "args": {
                        "CommandLine": "timeout 38 colab new -s a100",
                        "toolSummary": "Provision Colab A100",
                        "WaitMsBeforeAsync": 500
                    }
                }
            })),
        )
        .await;

        let cmd_task = state
            .list_all_tasks().pop()
            .expect("running shell command task created");
        assert_eq!(cmd_task.state, murmur_core::TaskOrbState::Running);
        assert_eq!(cmd_task.orchestrator, "Antigravity · FuzzerLLM");
        assert_eq!(cmd_task.name, "Provision Colab A100");
        assert_eq!(cmd_task.action_kind, murmur_core::TaskActionKind::Shell);

        // 2. PostToolUse arriving at the WaitMsBeforeAsync boundary with no error -> stays Running (backgrounded)
        let mut aged = cmd_task.clone();
        aged.created_at_ms -= 600;
        state.upsert_scheduled_task(&aged, false);
        let _ = antigravity_hook(
            State(Arc::clone(&state)),
            Delegation::default(),
            Json(json!({
                "hookEventName": "PostToolUse",
                "conversationId": "fuzz-parent-1",
                "workspacePaths": ["/home/mario/Work/FuzzerLLM"],
                "toolCall": {
                    "id": "cmd-99",
                    "name": "run_command",
                    "args": {
                        "CommandLine": "timeout 38 colab new -s a100",
                        "WaitMsBeforeAsync": 500
                    }
                }
            })),
        )
        .await;
        let bg = state.get_task(&cmd_task.id).expect("task still present");
        assert_eq!(bg.state, murmur_core::TaskOrbState::Running);
        assert_eq!(bg.last_output, "background");

        observe(&state, json!({
            "hookEventName": "Stop", "conversationId": "fuzz-parent-1",
            "workspacePaths": ["/home/mario/Work/FuzzerLLM"]
        })).await;
        assert_eq!(state.get_task(&cmd_task.id).unwrap().state, TaskOrbState::Running);

        // 3. Stop(fullyIdle: false) keeps background command Running
        let _ = antigravity_hook(
            State(Arc::clone(&state)),
            Delegation::default(),
            Json(json!({
                "hookEventName": "Stop",
                "conversationId": "fuzz-parent-1",
                "workspacePaths": ["/home/mario/Work/FuzzerLLM"],
                "fullyIdle": false
            })),
        )
        .await;
        assert_eq!(
            state.get_task(&cmd_task.id).unwrap().state,
            murmur_core::TaskOrbState::Running
        );

        // 4. Stop(fullyIdle: true) marks background command Done cleanly
        let _ = antigravity_hook(
            State(Arc::clone(&state)),
            Delegation::default(),
            Json(json!({
                "hookEventName": "Stop",
                "conversationId": "fuzz-parent-1",
                "workspacePaths": ["/home/mario/Work/FuzzerLLM"],
                "fullyIdle": true
            })),
        )
        .await;
        assert_eq!(
            state.get_task(&cmd_task.id).unwrap().state,
            murmur_core::TaskOrbState::Done
        );
    }

    #[tokio::test]
    async fn murmur_run_shell_command_does_not_spawn_duplicate_cmd_task_orb() {
        let state = test_state();
        let _ = antigravity_hook(
            State(Arc::clone(&state)),
            Delegation::default(),
            Json(json!({
                "hookEventName": "PreToolUse",
                "conversationId": "fuzz-parent-2",
                "workspacePaths": ["/home/mario/Work/FuzzerLLM"],
                "toolCall": {
                    "id": "cmd-murmur-1",
                    "name": "run_command",
                    "args": {
                        "CommandLine": "murmur run --workspace /home/mario/Work/FuzzerLLM --model NYX/gemma-4-12B --target foo.rs",
                        "toolSummary": "M413a liquidGlass.ts via NYX",
                        "WaitMsBeforeAsync": 500
                    }
                }
            })),
        )
        .await;
        assert!(
            state.list_all_tasks().is_empty(),
            "murmur run already emits real Swarm Endpoint Pods and must not create duplicate [CMD] cards"
        );
    }

    #[tokio::test]
    async fn unrelated_kill_or_unknown_shell_completion_never_closes_running_shell() {
        let state = test_state();
        let mut shell = json!({
            "hookEventName":"PreToolUse", "conversationId":"s", "workspace":"/project",
            "toolCall":{"id":"run-1","name":"run_command","args":{"CommandLine":"build"}}
        });
        observe(&state, shell.clone()).await;
        let task = state.list_all_tasks().pop().unwrap();
        shell["hookEventName"] = json!("PostToolUse");
        shell["toolCall"]["id"] = json!("run-2");
        observe(&state, shell).await;
        observe(&state, json!({
            "hookEventName":"PostToolUse", "conversationId":"s", "workspace":"/project",
            "toolCall":{"id":"kill-1","name":"manage_task","args":{"Action":"kill","TaskId":"s/task-9"}},
            "result":"Task killed"
        })).await;
        assert_eq!(state.get_task(&task.id).unwrap().state, murmur_core::TaskOrbState::Running);
    }
}
