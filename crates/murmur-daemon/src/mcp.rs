#![forbid(unsafe_code)]

mod attribution;

use std::sync::Arc;

use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use futures_util::{StreamExt, stream};
use murmur_core::{
    AgentAccount, ApiAccount, BackendKind, DashboardSnapshot, MURMUR_HDR_AGENT, MURMUR_HDR_ORCHESTRATOR, MURMUR_HDR_PARENT,
    MURMUR_HDR_REASON, MURMUR_HDR_SESSION, MURMUR_HDR_TASK, MURMUR_HDR_WORKSPACE,
    OrchestrateBatchRequest, OrchestrateFileRequest, OrchestrateSpawnResponse, OrchestratorMode,
    OrchestratorModeResponse, OrchestratorModeUpdateRequest, ProfileSetRequest, RoutingScope,
    ScheduledTaskRecord, SlotResidencyStatus, SubscriptionBridgeKind, SwarmEvent, TaskActionKind, TaskActionResponse,
    TaskKind, TaskOrbState, TaskTriggerKind, compose_orchestrator_id, normalize_harness_name,
    truncate_utf8,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
use std::ffi::OsStr;
use std::path::Path;
use std::time::{Duration, Instant};
use tokio::time::timeout;

use crate::api::{OptionalPeerAddr, ensure_no_cross_origin};
use crate::orchestrator::signatures::{extract_code_from_response, resolve_workspace_root};
use crate::cli_bridge::CliBridge;
use crate::router::SwarmRunGuard;
use crate::orchestrator::worker::{
    DEFAULT_RETRIES, VERIFY_FAIL_HEAD_BYTES, VERIFY_FAIL_TAIL_BYTES, call_cli_bridge, cli_bridge_kind, run_verify_cmd,
    truncate_head_tail,
};
use crate::state::{DaemonState, now_epoch_ms};

/// Returns all MCP tool definitions with JSON Schema `inputSchema`.
pub fn mcp_tool_definitions() -> Vec<Value> {
    let batch_task_schema = json!({
        "type": "object",
        "properties": {
            "workspace": { "type": "string", "description": "Optional override; inherits batch workspace if omitted." },
            "exact_workspace": { "type": "boolean", "default": false, "description": "Use this task's workspace as given instead of the top of its git repository." },
            "target": { "type": "string", "description": "Target file path inside workspace." },
            "spec": { "type": "string", "description": "Detailed implementation spec for this single file." },
            "task_type": { "type": "string", "enum": ["code", "fix", "test", "markdown", "architecture", "security"], "default": "code" },
            "routing_scope": { "type": "string", "enum": ["local_only", "all", "cloud_only"] },
            "node": { "type": "string" },
            "model": { "type": "string" },
            "api_from": { "type": "array", "items": { "type": "string" } },
            "context_files": { "type": "array", "items": { "type": "string" } },
            "post_write_cmd": { "type": "string", "description": "Optional non-fatal auto-formatter/linter (aliases: auto_format_cmd, pre_verify_cmd) run after write and before verify_cmd." },
            "auto_format": { "type": "boolean", "default": false, "description": "Auto-run ruff check --fix (.py) or rustfmt (.rs) before verify_cmd." },
            "verify_cmd": { "type": "string" },
            "verify_timeout_secs": { "type": "integer", "description": "Time limit for verify_cmd in seconds (1..=1800, default 120)." },
            "require_nonzero_tests": { "type": "boolean", "default": false, "description": "Fail verify if cargo test / pytest exits 0 with 0 matched tests." },
            "retries": { "type": "integer", "default": 2 },
            "no_think": { "type": "boolean" },
            "markdown": { "type": "boolean", "default": false },
            "max_tokens": { "type": "integer" },
            "timeout_secs": { "type": "integer", "description": "Per-attempt timeout in seconds (15..=600, default 150)." },
            "edit_mode": { "type": "string", "enum": ["full", "patch"], "default": "full", "description": "'patch' emits compact SEARCH/REPLACE hunks for surgical edits on large existing files." },
            "target_lines": { "type": "array", "items": { "type": "integer" }, "minItems": 2, "maxItems": 2, "description": "Optional 1-indexed inclusive [start_line, end_line] slice edit window (feeds only header/imports + slice and splices back cleanly)." },
            "allow_shrink": { "type": "boolean", "default": false, "description": "Set true to allow intentionally shrinking an existing >100-line file by >60%." },
            "rollback_on_fail": { "type": "boolean", "default": true, "description": "If all attempts fail, restore the target file, or remove it if this job created it (default true)." },
            "orchestrator": { "type": "string" },
            "session_id": { "type": "string" },
            "agent_name": { "type": "string" },
            "parent_request_id": { "type": "string" }
        },
        "required": ["target", "spec"]
    });

    vec![
        json!({
            "name": "list_fleet",
            "description": "Discover live local engines, LAN/ephemeral GPU nodes, and cloud BYOK models connected to Murmur. Defaults to compact=true (filters auxiliary/batch models and caps large cloud catalogs to save tokens).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "stay_home": { "type": "boolean", "description":"Do not discover shared models." },
                    "workspace": { "type": "string", "description": "Absolute project directory. Local clients receive project_accounts for named CLI, ACP and provider API delegation. Choose an eligible account when asked to delegate, honoring an explicit name." },
                    "caller_account": { "type": "string", "description": "Your own Murmur account name (MURMUR_ACCOUNT), to exclude from project_accounts." },
                    "task_type": { "type": "string", "description": "Limit historical coding outcomes, including counts and last_run, to this task type (e.g. 'fix', 'review'). Availability and speed are independent." },
                    "online_only": { "type": "boolean", "default": true, "description": "Only include online engines." },
                    "compact": { "type": "boolean", "default": true, "description": "Compact token-saving view (default true). Set false for full raw model lists." },
                    "limit_per_node": { "type": "integer", "default": 20, "description": "Max models listed per large cloud node when compact=true (1..=500)." }
                },
                "additionalProperties": false
            }
        }),
        json!({
            "name": "delegate",
            "description": "Delegate a prompt to a model. On loopback only, codex-cli/<model>, antigravity-cli/<model> and claude-cli/<model> start local coding agents. Use default for the CLI’s configured model.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "prompt": { "type": "string", "description": "The user prompt to send." },
                    "model": { "type": "string", "default": "auto", "description": "Model ID or auto. For shared hardware, use a peer_models ID or thisbe/auto for a project-approved automatic choice. Requires an absolute workspace." },
                    "stay_home": { "type": "boolean", "description":"Prohibit Thisbe delegation." },
                    "account": { "type": "string", "description": "Named agent or API account from list_fleet.project_accounts. Pass its explicit model target and absolute workspace." },
                    "caller_account": { "type": "string", "description": "Your Murmur account name to prevent self-delegation." },
                    "system": { "type": "string", "description": "Optional system message." },
                    "orchestrator": { "type": "string", "description": "Orchestrator name for tracing." },
                    "workspace": { "type": "string", "description": "Project label for attribution. For CLI agents use an absolute working directory or omit for a new empty directory." },
                    "session_id": { "type": "string", "description": "Optional conversation/tab session ID." },
                    "agent_name": { "type": "string", "description": "Agent name for tracing." },
                    "parent_request_id": { "type": "string", "description": "Parent request ID for nested calls." },
                    "task_type": { "type": "string", "description": "Task type for routing." },
                    "route_reason": { "type": "string", "description": "Reason for this routing decision." },
                    "max_tokens": { "type": "integer", "description": "Maximum tokens to generate. An answer cut off at this limit comes back with ok=false and the text so far." },
                    "temperature": { "type": "number", "description": "Sampling temperature." },
                    "no_think": { "type": "boolean", "description": "Request non-thinking mode where supported." },
                    "timeout_secs": { "type": "integer", "description": "Timeout per attempt in seconds (1..=600 for CLI agents, 10..=600 otherwise). Defaults to 260 for Antigravity CLI and 120 otherwise." },
                    "include_reasoning": { "type": "boolean", "default": false, "description": "Include raw reasoning_content in the reply (default false to save tokens)." },
                    "verify_cmd": { "type": "string", "description": "Optional shell command that checks the answer. It runs in a temporary folder holding only the answer. If it fails, the model gets its output and tries again; the reply then has verified, attempts and verify_output." },
                    "verify_file": { "type": "string", "default": "answer.txt", "description": "File name to save the answer under for verify_cmd, such as answer.py. Only the longest code block is saved, or the whole answer if it has none or the name ends in .md." },
                    "verify_timeout_secs": { "type": "integer", "description": "Time limit for verify_cmd in seconds (1..=1800, default 120)." },
                    "retries": { "type": "integer", "default": 2, "description": "More tries after verify_cmd fails (0..=5). timeout_secs applies to each try." }
                },
                "required": ["prompt"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "delegate_parallel",
            "description": "Run all tasks in order of submission with up to 16 in flight. Named accounts, CLI workers and verify_cmd require loopback.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "stay_home": { "type": "boolean", "description":"Prohibit Thisbe delegation in all tasks." },
                    "caller_account": { "type": "string", "description": "Your Murmur account name to exclude in every task." },
                    "tasks": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "prompt": { "type": "string" },
                                "model": { "type": "string" },
                                "stay_home": { "type": "boolean" },
                                "account": { "type": "string", "description": "Named agent or API account from list_fleet.project_accounts. Use its explicit model target." },
                                "system": { "type": "string" },
                                "workspace": { "type": "string", "description": "Overrides the batch workspace. CLI models require an absolute directory if supplied." },
                                "agent_name": { "type": "string" },
                                "task_type": { "type": "string" },
                                "route_reason": { "type": "string" },
                                "max_tokens": { "type": "integer" },
                                "temperature": { "type": "number" },
                                "no_think": { "type": "boolean" },
                                "timeout_secs": { "type": "integer" },
                                "include_reasoning": { "type": "boolean" },
                                "verify_cmd": { "type": "string", "description": "Same as in delegate, like the fields below." },
                                "verify_file": { "type": "string" },
                                "verify_timeout_secs": { "type": "integer" },
                                "retries": { "type": "integer" }
                            },
                            "required": ["prompt"]
                        }
                    },
                    "orchestrator": { "type": "string" },
                    "workspace": { "type": "string" },
                    "session_id": { "type": "string" },
                    "parent_request_id": { "type": "string" }
                },
                "required": ["tasks"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "report_status",
            "description": "Emit orchestrator status, goal, tool, or cloud-subagent lifecycle events.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "orchestrator": { "type": "string", "description": "Orchestrator name." },
                    "workspace": { "type": "string", "description": "Optional project/workspace folder name." },
                    "status": { "type": "string", "enum": ["active", "planning", "verifying", "triage", "idle", "error"] },
                    "goal": { "type": "string" },
                    "active_task": { "type": "string" },
                    "detail": { "type": "string" },
                    "session_id": { "type": "string" },
                    "subagent_event": { "type": "string", "enum": ["start", "complete"] },
                    "subagent_id": { "type": "string" },
                    "subagent_name": { "type": "string" },
                    "model": { "type": "string" },
                    "node": { "type": "string" },
                    "ok": { "type": "boolean" },
                    "error": { "type": "string" }
                },
                "required": ["orchestrator"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "route_task",
            "description": "Recommend the best online models per physical node using Murmur's self-learning First-try pass router.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "task_type": { "type": "string", "enum": ["code", "fix", "test", "markdown", "architecture", "security"], "default": "code" },
                    "routing_scope": { "type": "string", "enum": ["local_only", "all", "cloud_only"], "default": "local_only" },
                    "node": { "type": "string" },
                    "model": { "type": "string" },
                    "limit": { "type": "integer", "default": 12, "description": "Max ranked candidates returned (1..=500, default 12 to save tokens)." }
                },
                "additionalProperties": false
            }
        }),
        json!({
            "name": "orchestrate_file",
            "description": "Generate or update one workspace file via a routed local/remote/BYOK worker with automatic API signature extraction, verify command, fail-fast retries, reasoning circuit breaker, and live Swarm sparks. For 2+ parallel files across the fleet, prefer orchestrate_batch (or set background=true and await with orchestrate_jobs) so all GPUs/nodes execute concurrently instead of serializing in the MCP client.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "workspace": { "type": "string", "description": "Absolute path to the project workspace root." },
                    "exact_workspace": { "type": "boolean", "default": false, "description": "Use workspace as given. By default, a folder inside a git repository means the top of that repository." },
                    "target": { "type": "string", "description": "Target file path inside workspace." },
                    "spec": { "type": "string", "description": "Detailed implementation spec for this single file." },
                    "task_type": { "type": "string", "enum": ["code", "fix", "test", "markdown", "architecture", "security"], "default": "code" },
                    "routing_scope": { "type": "string", "enum": ["local_only", "all", "cloud_only"] },
                    "node": { "type": "string" },
                    "model": { "type": "string", "description": "Name only the model to allow another machine if one is off; '<node>/<model>' stays on that machine." },
                    "api_from": { "type": "array", "items": { "type": "string" } },
                    "context_files": { "type": "array", "items": { "type": "string" } },
                    "post_write_cmd": { "type": "string", "description": "Optional non-fatal formatter/auto-fixer (aliases: auto_format_cmd, pre_verify_cmd) run after write and before verify_cmd." },
                    "auto_format": { "type": "boolean", "default": false, "description": "Auto-run ruff check --fix (.py) or rustfmt (.rs) before verify_cmd." },
                    "verify_cmd": { "type": "string" },
                    "verify_timeout_secs": { "type": "integer", "description": "Time limit for verify_cmd in seconds (1..=1800, default 120). For long ones, also set background=true." },
                    "require_nonzero_tests": { "type": "boolean", "default": false, "description": "Fail verify if cargo test / pytest exits 0 with 0 matched tests." },
                    "retries": { "type": "integer", "default": 2 },
                    "no_think": { "type": "boolean" },
                    "markdown": { "type": "boolean", "default": false },
                    "max_tokens": { "type": "integer" },
                    "timeout_secs": { "type": "integer", "description": "Per-attempt timeout in seconds (15..=600, default 150)." },
                    "edit_mode": { "type": "string", "enum": ["full", "patch"], "default": "full", "description": "'patch' emits compact SEARCH/REPLACE hunks on existing large files instead of full rewrites." },
                    "target_lines": { "type": "array", "items": { "type": "integer" }, "minItems": 2, "maxItems": 2, "description": "Optional 1-indexed inclusive [start_line, end_line] slice edit window on an existing large file (feeds header/imports + slice and splices cleanly)." },
                    "allow_shrink": { "type": "boolean", "default": false, "description": "Set true to bypass the destructive stub-truncation guard on >100-line files." },
                    "rollback_on_fail": { "type": "boolean", "default": true, "description": "If all attempts fail, restore the target file, or remove it if this job created it (default true)." },
                    "background": { "type": "boolean", "default": false, "description": "If true, return job_id immediately so you can launch multiple workers and await them via orchestrate_jobs(action='wait')." },
                    "orchestrator": { "type": "string" },
                    "session_id": { "type": "string" },
                    "agent_name": { "type": "string" },
                    "parent_request_id": { "type": "string" }
                },
                "required": ["workspace", "target", "spec"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "orchestrate_batch",
            "description": "Run multiple file-generation tasks in parallel across all distinct physical GPU nodes (1 per physical GPU, concurrent cloud APIs) with live Swarm bloom, verify/retry, optional batch_verify_cmd, and optional background=true async job handles.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "workspace": { "type": "string" },
                    "exact_workspace": { "type": "boolean", "default": false, "description": "Use workspace as given instead of the top of its git repository, for batch_verify_cmd and for tasks that inherit it." },
                    "max_parallel": { "type": "integer", "default": 6, "description": "Max concurrent workers across fleet (1..=16, default 6)." },
                    "background": { "type": "boolean", "default": false, "description": "If true, spawn all workers immediately and return job_ids for orchestrate_jobs(action='wait')." },
                    "batch_verify_cmd": { "type": "string", "description": "Optional verification command executed ONCE after all parallel tasks finish." },
                    "batch_verify_timeout_secs": { "type": "integer", "description": "Time limit for batch_verify_cmd in seconds (1..=1800, default 120)." },
                    "compact": { "type": "boolean", "default": true, "description": "For synchronous batches: omit per-task history and cap verify_output to save tokens (default true)." },
                    "tasks": { "type": "array", "items": batch_task_schema }
                },
                "required": ["workspace", "tasks"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "orchestrate_jobs",
            "description": "Await, inspect, list, or cancel asynchronous orchestration jobs spawned with background=true. Defaults to compact=true (omits full history/verify_output blobs to save tokens; pass compact=false or action='status' on one job_id for full logs).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["wait", "status", "cancel", "list"], "default": "wait" },
                    "job_ids": { "type": "array", "items": { "type": "string" }, "description": "Job IDs to wait on, inspect, or cancel. Defaults to active jobs if omitted." },
                    "job_id": { "type": "string", "description": "Convenience single job ID." },
                    "wait_mode": { "type": "string", "enum": ["any", "all"], "default": "any", "description": "For action='wait': return on first completion ('any') or all completions ('all')." },
                    "timeout_secs": { "type": "integer", "default": 55, "description": "Wait timeout in seconds (1..=120, default 55)." },
                    "compact": { "type": "boolean", "description": "Omit verbose result/history/verify_output blobs (default true for wait/list/cancel and multi-job status; false for single-job status)." }
                },
                "required": ["action"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "orchestrator_mode",
            "description": "Read or update Murmur's per-workspace orchestrator mode (off, orchestrate, triage), silent flag, routing scope (local_only, all, cloud_only), and optional Stop verification gate.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "workspace": { "type": "string" },
                    "mode": { "type": "string", "enum": ["off", "orchestrate", "triage"] },
                    "silent": { "type": "boolean" },
                    "routing_scope": { "type": "string", "enum": ["local_only", "all", "cloud_only"] },
                    "stop_gate": { "type": "boolean" },
                    "gate_cmd": { "type": "string" }
                },
                "additionalProperties": false
            }
        }),
        json!({
            "name": "profile_model",
            "description": "List, set, or delete learned capability priors for any model in Murmur's SQLite router.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["list", "set", "delete"], "default": "list" },
                    "model_key": { "type": "string" },
                    "aliases": { "type": "array", "items": { "type": "string" } },
                    "scores": { "type": "object" },
                    "prefer_no_think": { "type": "boolean" },
                    "notes": { "type": "string" },
                    "source": { "type": "string" }
                },
                "additionalProperties": false
            }
        }),
        json!({
            "name": "schedule_task",
            "description": "Create a persistent native Murmur scheduled Task Orb (cron, one-shot timer, file/command watcher, or daemon) attached to an Orchestrator Core.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Short human-readable task name." },
                    "orchestrator": { "type": "string", "description": "Target Orchestrator Core name." },
                    "workspace": { "type": "string", "description": "Optional workspace folder or path." },
                    "parent_request_id": { "type": "string" },
                    "trigger_kind": { "type": "string", "enum": ["cron", "one_shot", "condition", "daemon", "external"], "description": "Defaults to cron with cron_expr and one_shot otherwise." },
                    "action_kind": { "type": "string", "enum": ["shell", "prompt", "orchestrate_file", "external"], "default": "shell" },
                    "cron_expr": { "type": "string", "description": "Five-field UTC cron expression or interval. Required for cron tasks." },
                    "check_cmd": { "type": "string" },
                    "check_match_pattern": { "type": "string" },
                    "command": { "type": "string" },
                    "prompt": { "type": "string" },
                    "model": { "type": "string" },
                    "target_file": { "type": "string" },
                    "timeout_secs": { "type": "integer" },
                    "delay_secs": { "type": "integer" },
                    "ephemeral_oneshot": { "type": "boolean" }
                },
                "required": ["name"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "manage_scheduled_task",
            "description": "List, run now, pause, resume, kill, delete, or globally pause/resume Murmur scheduled Task Orbs.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["list", "run_now", "pause", "resume", "kill", "delete", "pause_all", "resume_all"] },
                    "task_id": { "type": "string", "description": "Task ID (required for run_now/pause/resume/kill/delete)." }
                },
                "required": ["action"],
                "additionalProperties": false
            }
        }),
    ]
}

/// Selects the best model for `"auto"` routing: loaded local first, then online local, then remote.
pub fn select_auto_model(snapshot: &murmur_core::DashboardSnapshot) -> Option<String> {
    // Prefer loaded local models (status == Hot or Warm)
    for slot in &snapshot.slots {
        if slot.backend != BackendKind::Remote
            && matches!(
                slot.status,
                murmur_core::SlotResidencyStatus::Hot | murmur_core::SlotResidencyStatus::Warm
            )
        {
            return Some(slot.id.clone());
        }
    }
    // Then any online local model
    for m in &snapshot.models {
        if m.backend != BackendKind::Remote && m.backend_online {
            return Some(m.id.clone());
        }
    }
    // Then any online local slot
    for slot in &snapshot.slots {
        if slot.backend != BackendKind::Remote {
            return Some(slot.id.clone());
        }
    }
    // Then any online remote model
    for node in &snapshot.remote_nodes {
        if node.online
            && let Some(model) = node.models.first()
        {
            return Some(format!("{}/{}", node.name, model));
        }
    }
    None
}

/// GET /mcp — health/info JSON.
pub async fn mcp_get_handler(State(state): State<Arc<DaemonState>>) -> impl IntoResponse {
    let body = json!({
        "name": "murmur",
        "version": env!("CARGO_PKG_VERSION"),
        "protocolVersion": "2025-03-26",
        "transport": "streamable-http",
        "endpoint": format!("http://127.0.0.1:{}/mcp", state.config.port),
        "tools": [
            "list_fleet",
            "delegate",
            "delegate_parallel",
            "report_status",
            "route_task",
            "orchestrate_file",
            "orchestrate_batch",
            "orchestrate_jobs",
            "orchestrator_mode",
            "profile_model",
            "schedule_task",
            "manage_scheduled_task"
        ],
    });
    (StatusCode::OK, Json(body))
}

/// Tools that callers on other machines may use when the daemon listens beyond loopback.
///
/// Every other tool can run shell commands, write files, or change daemon settings, so it is
/// limited to loopback like its REST counterpart. This is an allowlist so that new tools are
/// local-only until someone decides otherwise.
const REMOTE_SAFE_TOOLS: &[&str] = &[
    "list_fleet",
    "delegate",
    "delegate_parallel",
    "report_status",
    "route_task",
];

fn delegate_timeout(args: &Value, kind: Option<SubscriptionBridgeKind>) -> u64 {
    let default = if kind == Some(SubscriptionBridgeKind::AntigravityCli) { 260 } else { 120 };
    args.get("timeout_secs").and_then(Value::as_u64).unwrap_or(default)
        .clamp(if kind.is_some() { 1 } else { 10 }, 600)
}

#[test]
fn antigravity_gets_more_startup_time_but_respects_explicit_deadlines() {
    let agy = Some(SubscriptionBridgeKind::AntigravityCli);
    assert_eq!(delegate_timeout(&json!({}), agy), 260);
    assert_eq!(delegate_timeout(&json!({"timeout_secs":85}), agy), 85);
    assert_eq!(delegate_timeout(&json!({}), Some(SubscriptionBridgeKind::CodexCli)), 120);
    assert_eq!(delegate_timeout(&json!({}), None), 120);
}

/// Only an explicit CLI target can start an agent. Never interpret an auto-selected
/// model name from a provider as a request to run a local process.
fn delegate_cli(args: &Value) -> Option<(SubscriptionBridgeKind, &str)> {
    let (node, model) = args.get("model")?.as_str()?.split_once('/')?;
    Some((cli_bridge_kind(&node.trim().to_ascii_lowercase())?, model.trim()))
}

/// Validate the entire batch before any task starts.
fn any_delegate(args: &Value, check: fn(&Value) -> bool) -> bool {
    check(args) || args.get("tasks").and_then(Value::as_array).is_some_and(|t| t.iter().any(check))
}

// Local ACP supplies these hints for this session. They can narrow the selection,
// never authorize a remote worker or enable an unregistered profile.
fn caller_profile(headers: &HeaderMap) -> Result<Option<AgentAccount>, String> {
    const FIELDS: [&str; 3] = ["x-murmur-caller-account", "x-murmur-caller-vendor", "x-murmur-caller-project"];
    if !FIELDS.iter().any(|key| headers.contains_key(*key)) {
        return Ok(None);
    }
    let [name, vendor, raw] = FIELDS.map(|key| headers.get(key).and_then(|v| v.to_str().ok()).unwrap_or(""));
    let project = percent_encoding::percent_decode_str(raw).decode_utf8().map_err(|_| "Invalid project.")?;
    AgentAccount::resolve(Path::new(project.as_ref()), vendor, name).map(Some)
}

fn bind_caller(args: &mut Value, caller: &AgentAccount) -> Result<(), String> {
    let obj = args.as_object_mut().ok_or("Expected tool arguments.")?;
    if let Some(path) = obj.get("workspace") {
        let path = Path::new(path.as_str().ok_or("Invalid project.")?);
        if !path.is_absolute() || path.canonicalize().ok().as_ref() != Some(&caller.project) {
            return Err("This chat can only delegate in its registered project.".into());
        }
    }
    obj.insert("workspace".into(), json!(caller.project));
    obj.insert("caller_account".into(), json!(caller.name));
    obj.insert("orchestrator".into(), json!(caller.harness()));
    if let Some(tasks) = obj.get_mut("tasks").and_then(Value::as_array_mut) {
        for task in tasks {
            if task.get("tasks").is_some() { return Err("Nested batches are unsupported.".into()); }
            bind_caller(task, caller)?;
        }
    }
    Ok(())
}

/// POST /mcp — JSON-RPC 2.0 MCP handler.
///
/// Rejects cross-origin browser requests, and limits non-loopback peers to
/// [`REMOTE_SAFE_TOOLS`].
pub(crate) async fn mcp_post_handler(
    State(state): State<Arc<DaemonState>>,
    peer: OptionalPeerAddr,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if let Err(resp) = ensure_no_cross_origin(&headers) {
        return resp;
    }
    let id = body.get("id").cloned();
    let method = body["method"].as_str().unwrap_or("").to_string();
    let params = body
        .get("params")
        .cloned()
        .unwrap_or_else(|| json!({}));

    // Extract optional client orchestrator hint
    let _client_hint = headers
        .get("x-murmur-orchestrator")
        .or_else(|| headers.get("user-agent"))
        .or_else(|| headers.get("mcp-session-id"))
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());

    let (status, reply) = match method.as_str() {
        "initialize" => {
            let raw_client = params
                .get("clientInfo")
                .and_then(|ci| ci.get("name"))
                .and_then(|n| n.as_str())
                .unwrap_or("MCP Client");
            let client_name = if peer.is_loopback() && let Ok(Some(caller)) = caller_profile(&headers) {
                compose_orchestrator_id(caller.harness(), caller.project.to_str(), None)
            } else {
                normalize_harness_name(raw_client)
            };
            let pulse = SwarmEvent::OrchestratorPulse {
                ts_ms: now_epoch_ms(),
                orchestrator: client_name,
                goal: None,
                status: "idle".to_string(),
                active_task: None,
                detail: Some("MCP client connected".to_string()),
                session_id: None,
            };
            state.record_swarm_event(pulse);

            let result = json!({
                "protocolVersion": "2025-03-26",
                "capabilities": { "tools": { "listChanged": false } },
                "serverInfo": { "name": "murmur", "version": env!("CARGO_PKG_VERSION") },
            });
            (StatusCode::OK, Json(jsonrpc_result(id, result)))
        }
        "notifications/initialized" | "notifications/cancelled" => {
            (StatusCode::ACCEPTED, Json(json!({})))
        }
        "ping" => (StatusCode::OK, Json(jsonrpc_result(id, json!({})))),
        "tools/list" => {
            let result = json!({ "tools": mcp_tool_definitions() });
            (StatusCode::OK, Json(jsonrpc_result(id, result)))
        }
        "tools/call" => {
            let tool_name = params["name"].as_str().unwrap_or("");
            let mut args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));

            if peer.is_loopback() && matches!(tool_name, "delegate" | "delegate_parallel" | "list_fleet") {
                let binding = caller_profile(&headers).and_then(|account| match account {
                    Some(a) => bind_caller(&mut args, &a),
                    None => Ok(()),
                });
                if let Err(error) = binding {
                    let reply = wrap_tool_json(json!({"ok":false, "error":error}));
                    return (StatusCode::OK, Json(jsonrpc_result(id, reply))).into_response();
                }
            }
            let tool_res = match tool_name {
                "delegate" | "delegate_parallel"
                    if (!peer.is_loopback() || headers.contains_key("origin")
                        || headers.contains_key("x-murmur-stay-home") || args["stay_home"] == true)
                    && any_delegate(&args, |a| a["model"].as_str().is_some_and(|m| m.starts_with("thisbe/"))) =>
                    wrap_tool_json(json!({"ok":false,"error":"Peer delegation is disabled for this request."})),
                name if peer.is_remote() && !REMOTE_SAFE_TOOLS.contains(&name) => json!({
                    "isError": true,
                    "content": [{
                        "type": "text",
                        "text": format!("Tool '{name}' is restricted to loopback (127.0.0.1 / ::1)")
                    }]
                }),
                "delegate" | "delegate_parallel"
                    if !peer.is_loopback() && any_delegate(&args, |a| delegate_cli(a).is_some() || a.get("account").is_some() || a["model"].as_str().and_then(acp_target).is_some()) => json!({
                        "isError": true,
                        "content": [{
                            "type": "text",
                            "text": "CLI delegation is restricted to loopback (127.0.0.1 / ::1)"
                        }]
                    }),
                "delegate" | "delegate_parallel"
                    if peer.is_remote() && any_delegate(&args, |a| !a["verify_cmd"].is_null()) => json!({
                        "isError": true,
                        "content": [{
                            "type": "text",
                            "text": "verify_cmd is restricted to loopback (127.0.0.1 / ::1)"
                        }]
                    }),
                "list_fleet" => handle_list_fleet(&state, &args, peer.is_loopback()).await,
                "delegate" => wrap_tool_json(handle_delegate(&state, &args, peer.is_loopback()).await),
                "delegate_parallel" => wrap_tool_json(handle_delegate_parallel(&state, &args, peer.is_loopback()).await),
                "report_status" => wrap_tool_json(handle_report_status(&state, &args, peer.is_loopback()).await),
                "route_task" => wrap_tool_json(handle_route_task(&state, &args).await),
                "orchestrate_file" => wrap_tool_json(handle_orchestrate_file(&state, &args, peer.is_loopback()).await),
                "orchestrate_batch" => {
                    wrap_tool_json(handle_orchestrate_batch(&state, &args, peer.is_loopback()).await)
                }
                "orchestrate_jobs" => wrap_tool_json(handle_orchestrate_jobs(&state, &args).await),
                "orchestrator_mode" => wrap_tool_json(handle_orchestrator_mode(&state, &args)),
                "profile_model" => wrap_tool_json(handle_profile_model(&state, &args)),
                "schedule_task" => wrap_tool_json(handle_schedule_task(&state, &args)),
                "manage_scheduled_task" => {
                    wrap_tool_json(handle_manage_scheduled_task(&state, &args).await)
                }
                _ => json!({
                    "isError": true,
                    "content": [{ "type": "text", "text": format!("Unknown tool: {tool_name}") }]
                }),
            };
            (StatusCode::OK, Json(jsonrpc_result(id, tool_res)))
        }
        _ => {
            let err = json!({
                "code": -32601,
                "message": "Method not found"
            });
            (StatusCode::OK, Json(jsonrpc_error(id, err)))
        }
    };
    (status, reply).into_response()
}

fn wrap_tool_json(val: Value) -> Value {
    if val.get("content").is_some_and(Value::is_array) {
        return val;
    }
    let is_err = val.get("isError").and_then(Value::as_bool).unwrap_or(false)
        || val.get("ok").and_then(Value::as_bool) == Some(false);
    let compact = serde_json::to_string(&val).unwrap_or_else(|_| val.to_string());
    json!({
        "content": [{ "type": "text", "text": compact }],
        "isError": is_err,
    })
}

fn jsonrpc_result(id: Option<Value>, result: Value) -> Value {
    let mut obj = json!({ "jsonrpc": "2.0", "result": result });
    if let Some(id_val) = id {
        obj["id"] = id_val;
    }
    obj
}

fn jsonrpc_error(id: Option<Value>, error: Value) -> Value {
    let mut obj = json!({ "jsonrpc": "2.0", "error": error });
    if let Some(id_val) = id {
        obj["id"] = id_val;
    }
    obj
}

const FLEET_AUX_MARKERS: &[&str] = &[
    ":batch",
    "embed",
    "embedding",
    "rerank",
    "whisper",
    "tts",
    "image",
    "flux",
    "vae",
    "nano-banana",
];

fn is_auxiliary_fleet_model(model: &str) -> bool {
    let lower = model.to_ascii_lowercase();
    FLEET_AUX_MARKERS.iter().any(|m| lower.contains(m))
}

fn compact_node_models(
    raw_models: &[String],
    limit: usize,
    known_keys: &HashSet<String>,
) -> (Vec<String>, bool) {
    let filtered: Vec<&String> = raw_models
        .iter()
        .filter(|m| !is_auxiliary_fleet_model(m))
        .collect();
    if filtered.len() <= limit {
        return (filtered.into_iter().cloned().collect(), false);
    }

    let mut ranked: Vec<(u8, &String)> = filtered
        .into_iter()
        .map(|m| {
            let canon = murmur_core::canonical_model_key(m);
            let lower = m.to_ascii_lowercase();
            let priority = if known_keys.contains(&canon) {
                0
            } else if lower.contains("coder")
                || lower.contains("claude")
                || lower.contains("deepseek")
                || lower.contains("qwen")
                || lower.contains("kimi")
                || lower.contains("ornith")
                || lower.contains("gemini")
                || lower.contains("gpt")
                || lower.contains("glm")
            {
                if lower.ends_with(":tee") || lower.ends_with(":us") {
                    2
                } else {
                    1
                }
            } else {
                3
            };
            (priority, m)
        })
        .collect();
    ranked.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)));
    let kept: Vec<String> = ranked.into_iter().take(limit).map(|(_, m)| m.clone()).collect();
    (kept, true)
}

fn build_local_engine_fleet_entries(
    snapshot: &DashboardSnapshot,
    online_only: bool,
    compact: bool,
) -> Vec<Value> {
    let mut loaded_by_engine: BTreeMap<String, (Vec<String>, f64, u32)> = BTreeMap::new();
    for sl in &snapshot.slots {
        if sl.backend == BackendKind::Remote
            || !matches!(
                sl.status,
                SlotResidencyStatus::Hot | SlotResidencyStatus::Warm
            )
        {
            continue;
        }
        let engine_id = sl.backend.to_string();
        let entry = loaded_by_engine.entry(engine_id).or_default();
        if !entry.0.contains(&sl.id) {
            entry.0.push(sl.id.clone());
        }
        let mem = if sl.vram_gb > 0.0 {
            sl.vram_gb
        } else {
            sl.size_gb
        };
        entry.1 += mem;
        entry.2 = entry.2.saturating_add(sl.active_requests);
    }

    let warm_engines: Vec<String> = loaded_by_engine.keys().cloned().collect();

    snapshot
        .local_engines
        .iter()
        .filter(|e| !online_only || e.online)
        .map(|e| {
            let models: Vec<String> = if compact {
                e.models
                    .iter()
                    .filter(|m| !is_auxiliary_fleet_model(m))
                    .cloned()
                    .collect()
            } else {
                e.models.clone()
            };
            let (loaded_models, vram_gb, active_requests) = loaded_by_engine
                .get(&e.id)
                .cloned()
                .unwrap_or_default();
            let warm = !loaded_models.is_empty();
            let mut obj = json!({
                "id": e.id,
                "label": e.label,
                "online": e.online,
                "latency_ms": e.latency_ms,
                "warm": warm,
                "loaded_models": loaded_models,
                "models": models,
            });
            if vram_gb > 0.0 {
                obj["vram_gb"] = json!((vram_gb * 10.0).round() / 10.0);
            }
            if active_requests > 0 {
                obj["active_requests"] = json!(active_requests);
            }
            if e.online && !warm && !warm_engines.is_empty() {
                obj["vram_contention_warning"] = json!(format!(
                    "local GPU VRAM currently held by {}; dispatching here may stall in prefill during VRAM swap",
                    warm_engines.join(", ")
                ));
            }
            obj
        })
        .collect()
}

// Project grants apply only to local named workers. Do not publish profile
// paths, grant lists or account labels in general fleet or LAN discovery.
pub(crate) fn api_available(account: &ApiAccount, config: &murmur_core::AppConfig) -> bool {
    let mut matches = config.remote_nodes.iter().filter(|n| n.name.eq_ignore_ascii_case(&account.connection));
    let Some(node) = matches.next() else { return false };
    let Some(key) = node.api_key_env.as_deref().map(str::trim) else { return false };
    matches.next().is_none() && !node.url.trim().is_empty() && !key.is_empty()
        && !key.eq_ignore_ascii_case(murmur_core::GCLOUD_ADC_ENV_MARKER)
        && config.resolve_env_secret(key).is_some()
}

fn project_accounts(args: &Value, workers: &[String], state: &DaemonState) -> Vec<Value> {
    let Some(path) = args["workspace"].as_str().map(Path::new).filter(|p| p.is_absolute() && p.is_dir()) else {
        return Vec::new();
    };
    let Ok(project) = path.canonicalize() else { return Vec::new() };
    let config = state.effective_config();
    let caller = args["caller_account"].as_str().unwrap_or_default();
    let mut result = Vec::new();
    let Ok((agents, api)) = AgentAccount::for_project(&project) else { return result };
    for a in agents {
        if a.name.eq_ignore_ascii_case(caller) { continue; }
        let target = match a.vendor.as_str() {
            "codex" | "claude" => {
                let id = format!("{}-cli/default", a.vendor);
                if !workers.contains(&id) { continue; }
                id
            }
            vendor if crate::agents::named_worker_installed(vendor, &config) => format!("{vendor}-acp/default"),
            _ => continue,
        };
        result.push(json!({"name":a.name, "vendor":a.vendor, "model":target, "kind":"agent"}));
    }
    for a in api {
        if !a.name.eq_ignore_ascii_case(caller) && api_available(&a, &config)
            && !state.is_model_forbidden(&a.connection, &a.model)
        {
            result.push(json!({"name":a.name, "vendor":a.connection, "model":a.target(), "kind":"api"}));
        }
    }
    result
}

fn acp_target(model: &str) -> Option<(&str, &str)> {
    let (node, choice) = model.split_once('/')?;
    let vendor = node.strip_suffix("-acp")?;
    murmur_core::ACCOUNT_VENDORS.iter().any(|v| v.0 == vendor).then_some((vendor, choice))
}

enum NamedWorker {
    Native(AgentAccount),
    Api(ApiAccount),
}

fn named_worker(state: &DaemonState, args: &Value) -> Result<Option<NamedWorker>, String> {
    let model = args["model"].as_str().unwrap_or("");
    let acp = acp_target(model);
    let Some(value) = args.get("account") else {
        if acp.is_some() || (delegate_cli(args).is_some() && args.get("caller_account").is_some()) {
            return Err("Choose a project account from list_fleet.".into());
        }
        return Ok(None);
    };
    let name = value.as_str().ok_or("Specify a project account name.")?;
    if let Some(caller) = args.get("caller_account") {
        let caller = caller.as_str().ok_or("Invalid caller account.")?;
        if caller.eq_ignore_ascii_case(name) {
            return Err("Choose a worker other than the current account.".into());
        }
    }
    let project = Path::new(args["workspace"].as_str().ok_or("Specify the full project folder for this account.")?);
    let vendor = match (delegate_cli(args), acp) {
        (Some((SubscriptionBridgeKind::ClaudeCli, _)), _) => "claude",
        (Some((SubscriptionBridgeKind::CodexCli, _)), _) => "codex",
        (Some((SubscriptionBridgeKind::AntigravityCli, _)), _) => "antigravity",
        (_, Some((vendor, "default"))) => vendor,
        (_, Some(_)) => return Err("Use the model configured in the selected ACP profile.".into()),
        _ => {
            let account = ApiAccount::resolve(project, name, model)?;
            if !api_available(&account, &state.effective_config())
                || state.is_model_forbidden(&account.connection, &account.model)
            {
                return Err("This provider connection or key is unavailable for this model.".into());
            }
            return Ok(Some(NamedWorker::Api(account)));
        }
    };
    AgentAccount::resolve(project, vendor, name).map(|a| Some(NamedWorker::Native(a)))
}

// Only expose measured outcomes. Profile notes, suggested scores, commands
// and raw benchmark diagnostics have no place in the fleet response.
fn fleet_evals(evals: &murmur_core::CodingEvalsResponse, task: Option<&str>, compact: bool) -> Value {
    let mut results = json!({
        "total_records": evals.total_records,
        "task_type": task,
        "basis": "Historical outcomes. Native workers require a verification command. Imported results are as reported.",
    });
    let mut rows = Vec::new();
    let rate = |p: f64| if compact { (p * 1000.0).round() / 1000.0 } else { p };
    for s in evals.summaries.iter().filter(|s| s.runs > 0) {
        let mut row = json!({
            "model_id": s.model_id,
            "runs": s.runs,
            "attempt_1_pass_rate": rate(s.attempt_1_pass_rate),
            "final_pass_rate": rate(s.final_pass_rate),
            "last_run": s.last_run,
        });
        if compact {
            if s.avg_effective_tok_s > 0.0 {
                row["avg_tok_s"] = json!((s.avg_effective_tok_s * 10.0).round() / 10.0);
            }
        } else {
            row["avg_attempts"] = json!(s.avg_attempts);
            row["total_output_tokens"] = json!(s.total_output_tokens);
            if s.avg_effective_tok_s > 0.0 {
                row["avg_effective_tok_s"] = json!(s.avg_effective_tok_s);
            }
            let by_task: BTreeMap<_, _> = s.by_task.iter().filter(|(_, t)| t.runs > 0)
                .map(|(kind, t)| (kind, json!({
                    "runs": t.runs,
                    "attempt_1_pass_rate": t.attempt_1_pass_rate,
                    "final_pass_rate": t.final_pass_rate,
                    "avg_attempts": t.avg_attempts,
                }))).collect();
            row["by_task"] = json!(by_task);
        }
        rows.push(row);
        if compact && rows.len() == 15 { break; }
    }
    results[if compact { "top_models" } else { "summaries" }] = Value::Array(rows);
    results
}

fn fleet_benchmarks(records: Vec<murmur_core::BenchmarkRecord>, compact: bool) -> Vec<Value> {
    let mut measured: Vec<_> = records.into_iter().filter(|b| {
        !b.tags.iter().any(|tag| tag == "CHUNK_RATE") && b.status.eq_ignore_ascii_case("passed") && b.decode_tok_s.is_finite() && b.decode_tok_s > 0.0
    }).filter_map(|b| Some((murmur_core::store::observation_time(&b.last_tested)?, b))).collect();
    measured.sort_by_key(|row| std::cmp::Reverse(row.0));
    if compact { measured.truncate(10); }
    measured.into_iter().map(|(ts, b)| json!({
        "engine": b.engine,
        "model_id": b.model_id,
        "decode_tok_s": (b.decode_tok_s * 10.0).round() / 10.0,
        "last_tested": ts.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true),
    })).collect()
}

async fn handle_list_fleet(state: &Arc<DaemonState>, args: &Value, local: bool) -> Value {
    let snapshot = state.current_snapshot().await;
    let task = args["task_type"].as_str().map(str::trim)
        .filter(|s| !s.is_empty()).map(str::to_ascii_lowercase);
    let coding_evals = state.coding_evals_for_task(task.as_deref());

    let online_only = args
        .get("online_only")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let compact = args
        .get("compact")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let limit_per_node = args
        .get("limit_per_node")
        .and_then(|v| v.as_u64())
        .unwrap_or(20)
        .clamp(1, 500) as usize;

    let mut known_keys: HashSet<String> = HashSet::new();
    if compact {
        for p in state.list_orch_profiles() {
            known_keys.insert(murmur_core::canonical_model_key(&p.model_key));
            for a in p.aliases {
                known_keys.insert(murmur_core::canonical_model_key(&a));
            }
        }
        for s in &coding_evals.summaries {
            known_keys.insert(murmur_core::canonical_model_key(&s.model_id));
        }
    }

    let local_engines = build_local_engine_fleet_entries(&snapshot, online_only, compact);
    // CLI workers are opt-in, never part of automatic model routing.
    let local_cli_workers: Vec<_> = [
        ("codex", SubscriptionBridgeKind::CodexCli),
        ("claude", SubscriptionBridgeKind::ClaudeCli),
        ("agy", SubscriptionBridgeKind::AntigravityCli),
    ].into_iter().filter(|(binary, _)| crate::cli_bridge::find_in_path(binary).is_some())
        .map(|(_, kind)| format!("{}/default", kind.node_name())).collect();

    let since_ms = now_epoch_ms().saturating_sub(600_000);
    let ((recent_node_tps, recent_model_tps), benchmarks) = state.store.lock().ok()
        .map(|store| (
            store.recent_decode_tps_by_node_and_model(since_ms).unwrap_or_default(),
            store.list_benchmarks().unwrap_or_default(),
        )).unwrap_or_default();

    let remote_nodes: Vec<Value> = snapshot
        .remote_nodes
        .iter()
        .filter(|n| !online_only || n.online)
        .map(|n| {
            if compact {
                let allowed_models: Vec<String> = n
                    .models
                    .iter()
                    .filter(|m| !state.is_model_forbidden(&n.name, m))
                    .cloned()
                    .collect();
                let (models, truncated) =
                    compact_node_models(&allowed_models, limit_per_node, &known_keys);
                let mut entry = json!({
                    "name": n.name,
                    "online": n.online,
                    "health": n.health_label(),
                    "last_success_ms": n.last_success_ms,
                    "checked_at_ms": n.checked_at_ms,
                    "ephemeral": n.ephemeral,
                    "latency_ms": n.latency_ms,
                    "active_requests": n.active_requests,
                    "total_models": allowed_models.len(),
                    "models": models,
                });
                if let Some(rtps) = recent_node_tps.get(&n.name.to_ascii_lowercase()) {
                    entry["recent_tok_s"] = json!((rtps * 10.0).round() / 10.0);
                }
                if truncated {
                    entry["truncated"] = json!(true);
                }
                entry
            } else {
                json!({
                    "name": n.name,
                    "url": n.url,
                    "online": n.online,
                    "health": n.health_label(),
                    "last_success_ms": n.last_success_ms,
                    "checked_at_ms": n.checked_at_ms,
                    "ephemeral": n.ephemeral,
                    "latency_ms": n.latency_ms,
                    "models": n.models,
                    "active_requests": n.active_requests,
                })
            }
        })
        .collect();

    let mut summary = if compact {
        json!({
            "compact": true,
            "model_id_format": "<engine_or_node>/<model>",
            "local_engines": local_engines,
            "local_cli_workers": local_cli_workers,
            "remote_nodes": remote_nodes,
        })
    } else {
        let available_models: Vec<String> = {
            let mut models: Vec<String> = Vec::new();
            for m in &snapshot.models {
                if m.backend != BackendKind::Remote
                    && m.backend_online
                    && !models.contains(&m.id)
                {
                    models.push(m.id.clone());
                }
            }
            for slot in &snapshot.slots {
                if slot.backend != BackendKind::Remote && !models.contains(&slot.id) {
                    models.push(slot.id.clone());
                }
            }
            for node in &snapshot.remote_nodes {
                if node.online {
                    for m in &node.models {
                        let full = format!("{}/{}", node.name, m);
                        if !models.contains(&full) {
                            models.push(full);
                        }
                    }
                }
            }
            models
        };
        json!({
            "compact": false,
            "local_engines": local_engines,
            "local_cli_workers": local_cli_workers,
            "remote_nodes": remote_nodes,
            "available_models": available_models,
        })
    };

    summary["coding_evals"] = fleet_evals(&coding_evals, task.as_deref(), compact);
    let benchmarks = fleet_benchmarks(benchmarks, compact);
    if !benchmarks.is_empty() { summary["benchmarks"] = Value::Array(benchmarks); }
    if !recent_model_tps.is_empty() {
        let all: BTreeMap<_, _> = recent_model_tps.into_iter()
            .map(|(key, speed)| (key, (speed * 10.0).round() / 10.0)).collect();
        let count = all.len();
        let by_model: BTreeMap<_, _> = all.into_iter().take(if compact { 20 } else { count }).collect();
        summary["recent_decode"] = json!({
            "window_seconds": 600,
            "total_models": count,
            "basis": "Mean observed decode speed across successful traces, all tasks and nodes",
            "tok_s_by_model": by_model,
        });
    }

    if local && args.get("workspace").is_some() {
        summary["project_accounts"] = json!(project_accounts(args, &local_cli_workers, state));
        if let Some(folder) = args["workspace"].as_str() && args["stay_home"] != true {
            let peers = crate::thisbe::models(Path::new(folder)).await;
            summary["peer_models"] = Value::Array(peers.iter().map(|p| json!({
                "model":p.route(), "person":p.person, "place":"peer",
                "available":p.available, "auto":p.auto,
            })).collect());
        }
    }
    let text = serde_json::to_string(&summary).unwrap_or_else(|_| summary.to_string());
    json!({
        "content": [{ "type": "text", "text": text }],
        "isError": false,
    })
}

/// Sends one prompt and, if `verify_cmd` is set, checks the answer and retries with the errors.
async fn handle_delegate(state: &Arc<DaemonState>, args: &Value, local: bool) -> Value {
    let fail = |text: String| json!({ "isError": true, "content": [{ "type": "text", "text": text }] });
    let display = attribution::owner(state, args, local).await;
    let cmd = match args.get("verify_cmd") {
        None | Some(Value::Null) => return delegate_once(state, args, "", display.as_ref()).await,
        Some(v) => match v.as_str().map(str::trim).filter(|c| !c.is_empty()) {
            Some(cmd) => cmd,
            // Never report an unchecked answer as if it had been checked.
            None => return fail("verify_cmd must be a non-empty string".to_string()),
        },
    };
    let file = args.get("verify_file").and_then(Value::as_str).unwrap_or("answer.txt");
    if Path::new(file).file_name() != Some(OsStr::new(file)) {
        return fail(format!("verify_file must be a plain file name: {file}"));
    }
    let limit = args.get("verify_timeout_secs").and_then(Value::as_u64);
    let retries = args
        .get("retries")
        .and_then(Value::as_u64)
        .unwrap_or(u64::from(DEFAULT_RETRIES))
        .min(5);

    let mut feedback = String::new();
    let mut attempt = 1;
    loop {
        let mut out = delegate_once(state, args, &feedback, display.as_ref()).await;
        let cut_off = out["finish_reason"] == "length";
        if out.get("ok") != Some(&json!(true)) && !cut_off {
            return out;
        }
        if cut_off {
            // Not checked: half an answer can pass a check that only looks at part of it.
            if attempt > retries {
                out["verified"] = json!(false);
                out["attempts"] = json!(attempt);
                return out;
            }
            feedback = "\n\nAn earlier answer was cut off at the length limit. Give a complete, shorter answer.".into();
            attempt += 1;
            continue;
        }
        let content = out["content"].as_str().unwrap_or("");
        let mut answer = extract_code_from_response(content, file.ends_with(".md"));
        answer.push('\n');
        // A new folder each time, so nothing is left over from the last attempt.
        let saved = tempfile::tempdir()
            .and_then(|dir| std::fs::write(dir.path().join(file), answer).map(|()| dir));
        let dir = match saved {
            Ok(dir) => dir,
            Err(e) => return fail(format!("could not save the answer for verify_cmd: {e}")),
        };
        let (passed, output) = run_verify_cmd(cmd, dir.path(), limit).await;
        let output = truncate_head_tail(output.trim(), VERIFY_FAIL_HEAD_BYTES, VERIFY_FAIL_TAIL_BYTES);

        if passed || attempt > retries {
            out["ok"] = json!(passed);
            out["verified"] = json!(passed);
            out["attempts"] = json!(attempt);
            out["verify_output"] = json!(output);
            return out;
        }
        // The failed answer is left out: small models tend to repeat it when they see it.
        feedback = format!(
            "\n\nAn earlier answer, saved as {file}, failed this check:\n{cmd}\n\nOutput:\n{output}\n\nFix all reported errors."
        );
        attempt += 1;
    }
}

/// Sends the prompt with `feedback` added to its end, and collects the answer.
async fn delegate_once(
    state: &Arc<DaemonState>, args: &Value, feedback: &str, display: Option<&attribution::Owner>,
) -> Value {
    let prompt = match args.get("prompt").and_then(|v| v.as_str()) {
        Some(p) => p.to_string(),
        None => {
            return json!({
                "isError": true,
                "content": [{ "type": "text", "text": "Missing required field: prompt" }],
            })
        }
    };

    let (account, api_account) = match named_worker(state, args) {
        Ok(Some(NamedWorker::Native(a))) => (Some(a), None),
        Ok(Some(NamedWorker::Api(a))) => (None, Some(a)),
        Ok(None) => (None, None),
        Err(error) => return json!({"ok":false, "error":error}),
    };
    let asked_model = args
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or("auto")
        .to_string();

    let model = if asked_model == "auto" {
        let snapshot = state.current_snapshot().await;
        match select_auto_model(&snapshot) {
            Some(m) => m,
            None => {
                return json!({
                    "isError": true,
                    "content": [{ "type": "text", "text": "No online models available for auto routing." }],
                })
            }
        }
    } else {
        asked_model
    };

    let system = args.get("system").and_then(|v| v.as_str()).map(|s| s.to_string());
    let workspace = args
        .get("workspace")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let session_id = args
        .get("session_id")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    // Only the Swarm label follows the parent chat. Execution, account matching
    // and Thisbe grants must still use the caller's exact workspace.
    let display_workspace = display.map(|o| o.workspace.as_str()).or(workspace.as_deref());
    let explicit_orch = display.map(|o| o.name.clone()).or_else(|| {
        args["orchestrator"].as_str()
            .map(|s| compose_orchestrator_id(s, workspace.as_deref(), session_id.as_deref()))
    });
    let orchestrator = explicit_orch.or_else(|| state.recent_active_orchestrator(5_000));
    let agent_name = args
        .get("agent_name")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let parent_request_id = args
        .get("parent_request_id")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let task_type = args
        .get("task_type")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let route_reason = args
        .get("route_reason")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let (agent_name, task_type) = if let Some(a) = &api_account {
        let label = agent_name.map_or_else(|| a.name.clone(), |label| format!("{} · {label}", a.name));
        (Some(label), Some("subagent".into()))
    } else {
        (agent_name, task_type)
    };
    let max_tokens = args.get("max_tokens").and_then(|v| v.as_u64());
    let temperature = args.get("temperature").and_then(|v| v.as_f64());
    let no_think = args.get("no_think").and_then(|v| v.as_bool());
    let cli = delegate_cli(args);
    let timeout_secs = delegate_timeout(args, cli.map(|(kind, _)| kind));
    let include_reasoning = args
        .get("include_reasoning")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    if cli.is_some() || account.is_some() {
        let (node, cli_model) = match (cli, account.as_ref()) {
            (Some((kind, model)), _) => (kind.node_name(), model),
            (None, Some(_)) => model.split_once('/').expect("validated ACP target"),
            _ => return json!({"ok":false, "error":"Unknown agent target."}),
        };
        if cli_model.is_empty() {
            return json!({"ok": false, "error": "Specify a CLI model name or default"});
        }
        let folder = match workspace.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            None => None,
            Some(path) if !Path::new(path).is_absolute() => {
                return json!({"ok": false, "error": "CLI workspace must be an absolute directory"});
            }
            Some(path) => match resolve_workspace_root(path, true) {
                Ok(folder) => Some(folder),
                Err(error) => return json!({"ok": false, "error": error}),
            },
        };
        if let Some(a) = &account && folder.as_deref() != Some(a.project.as_path()) {
            return json!({"ok":false,"error":"Account project does not match the working directory."});
        }
        let request_id = format!("cli-{}", state.next_request_id());
        let mut run = SwarmRunGuard::new(
            Arc::clone(state),
            request_id.clone(),
            request_id.clone(),
            node.into(),
            cli_model.into(),
            None,
            Instant::now(),
        );
        state.record_swarm_event(SwarmEvent::Dispatch {
            ts_ms: now_epoch_ms(),
            request_id: request_id.clone(),
            correlation_id: Some(request_id.clone()),
            parent_request_id,
            orchestrator: orchestrator.unwrap_or_else(|| "MCP Client".into()),
            agent_name: match &account {
                Some(a) => Some(match agent_name {
                    Some(label) => format!("{} · {label}", a.name),
                    None => a.name.clone(),
                }),
                None => agent_name,
            },
            node: node.into(),
            backend: BackendKind::Remote,
            model: cli_model.into(),
            asked_model: model.clone(),
            task_type: if account.is_some() { Some("subagent".into()) } else { task_type.or_else(|| Some("subagent".into())) },
            peer_access: None,
            route_reason,
            attempt: None,
            prompt_preview: truncate_utf8(&prompt, 4096),
            system_preview: system.as_deref().map(|s| truncate_utf8(s, 1024)),
            stream: true,
            trace_id: None,
            span_id: None,
        });
        let result = if let Some((kind, _)) = cli {
            call_cli_bridge(
                kind,
                cli_model,
                system.as_deref().unwrap_or_default(),
                &format!("{prompt}{feedback}"),
                CliBridge {
                    workspace: folder.as_deref(),
                    account: account.as_ref(),
                    delegate_id: Some(&request_id),
                    timeout_secs,
                    secrets_env: Some(&state.config.secrets_env_path),
                },
                |token, text| run.record_token(token, text, 0.0),
            )
            .await
        } else if let Some(profile) = account.as_ref() {
            let input = match system {
                Some(s) => format!("{s}\n\n{prompt}{feedback}"),
                None => format!("{prompt}{feedback}"),
            };
            let worker = crate::agents::run_worker(&state.config, profile, &input, &request_id, |chunk| {
                run.record_token(murmur_core::SwarmTokenKind::Output, chunk, 0.0);
            });
            match timeout(Duration::from_secs(timeout_secs), worker).await {
                Ok(answer) => answer.map(|content| crate::cli_bridge::CliBridgeResult {
                    ok: true, content, reasoning: String::new(), prompt_tokens: 0,
                    completion_tokens: 0, error: None,
                }),
                Err(_) => Err("ACP worker timed out.".into()),
            }
        } else {
            Err("Missing ACP account.".into())
        };
        let reply = match result {
            Ok(reply) => reply,
            Err(error) => {
                run.set_error(Some(500), &error);
                return json!({"ok": false, "model": model, "request_id": request_id, "error": error});
            }
        };
        run.set_status(200);
        run.set_usage(Some(reply.prompt_tokens), Some(reply.completion_tokens), None);
        let mut out = json!({
            "ok": true,
            "model": model,
            "request_id": request_id,
            "content": reply.content,
            "account": account.as_ref().map(|a| &a.name),
            "usage": {
                "prompt_tokens": reply.prompt_tokens,
                "completion_tokens": reply.completion_tokens,
                "total_tokens": reply.prompt_tokens.saturating_add(reply.completion_tokens),
            },
        });
        if include_reasoning && !reply.reasoning.is_empty() {
            out["reasoning_content"] = json!(reply.reasoning);
        }
        return out;
    }

    let mut messages = Vec::new();
    if let Some(ref sys) = system {
        messages.push(json!({ "role": "system", "content": sys }));
    }
    messages.push(json!({ "role": "user", "content": format!("{prompt}{feedback}") }));

    let mut body = json!({
        "model": model,
        "messages": messages,
        "stream": true,
    });
    if let Some(mt) = max_tokens {
        body["max_tokens"] = json!(mt);
    }
    if let Some(t) = temperature {
        body["temperature"] = json!(t);
    }
    if let Some(nt) = no_think {
        body["no_think"] = json!(nt);
        if nt {
            body["chat_template_kwargs"] = json!({ "enable_thinking": false });
        }
    }

    let url = format!(
        "http://127.0.0.1:{}/v1/chat/completions",
        state.config.port
    );

    let borrowed = model.starts_with("thisbe/");
    let mut req = state.client.post(&url).json(&body);
    if let Some(a) = &api_account {
        let Some(folder) = a.project.to_str() else {
            return json!({"ok":false, "error":"This account requires a UTF-8 project path."});
        };
        let encoded = percent_encoding::utf8_percent_encode(folder, percent_encoding::NON_ALPHANUMERIC);
        req = req.header("x-murmur-api-account", &a.name)
            .header("x-murmur-api-project", encoded.to_string());
    }
    if borrowed {
        let Some(folder) = workspace.as_deref().filter(|s| Path::new(s).is_absolute()) else {
            return json!({"ok":false, "error":"Peer delegation requires the full project directory."});
        };
        if args.get("stay_home").is_some_and(|flag| flag != false) || args["model"].as_str() != Some(model.as_str()) {
            return json!({"ok":false, "error":"Use a peer model or thisbe/auto in an enabled project."});
        }
        let encoded = percent_encoding::utf8_percent_encode(folder, percent_encoding::NON_ALPHANUMERIC);
        req = req.header("x-thisbe-folder", encoded.to_string());
    }
    if let Some(ref orch) = orchestrator {
        req = crate::router::with_sanitized_header(
            req,
            axum::http::HeaderName::from_static(MURMUR_HDR_ORCHESTRATOR),
            orch,
            128,
        );
    }
    if let Some(ws) = display_workspace {
        req = crate::router::with_sanitized_header(
            req,
            axum::http::HeaderName::from_static(MURMUR_HDR_WORKSPACE),
            ws,
            128,
        );
    }
    if let Some(ref sid) = session_id {
        req = crate::router::with_sanitized_header(
            req,
            axum::http::HeaderName::from_static(MURMUR_HDR_SESSION),
            sid,
            128,
        );
    }
    if let Some(ref agent) = agent_name {
        req = crate::router::with_sanitized_header(
            req,
            axum::http::HeaderName::from_static(MURMUR_HDR_AGENT),
            agent,
            128,
        );
    }
    if let Some(ref parent) = parent_request_id {
        req = crate::router::with_sanitized_header(
            req,
            axum::http::HeaderName::from_static(MURMUR_HDR_PARENT),
            parent,
            128,
        );
    }
    if let Some(ref task) = task_type {
        req = crate::router::with_sanitized_header(
            req,
            axum::http::HeaderName::from_static(MURMUR_HDR_TASK),
            task,
            128,
        );
    }
    if let Some(ref reason) = route_reason {
        req = crate::router::with_sanitized_header(
            req,
            axum::http::HeaderName::from_static(MURMUR_HDR_REASON),
            reason,
            256,
        );
    }

    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    let ttft_wait = Duration::from_secs(90.min(timeout_secs));
    let mut resp = match timeout(ttft_wait, req.send()).await {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => {
            return json!({
                "isError": true,
                "content": [{ "type": "text", "text": format!("Request failed: {e}") }],
            });
        }
        Err(_) => {
            return json!({
                "isError": true,
                "content": [{ "type": "text", "text": format!("Delegate timed out waiting for headers ({}s)", ttft_wait.as_secs()) }],
            });
        }
    };

    let status = resp.status();
    if !status.is_success() {
        let text = resp.text().await.unwrap_or_default();
        return json!({
            "isError": true,
            "content": [{ "type": "text", "text": format!("Gateway error ({}): {}", status.as_u16(), truncate_utf8(&text, 512)) }],
        });
    }

    let peer_info = if borrowed {
        let label = |key: &str| {
            let value = resp.headers().get(key)?.to_str().ok()?;
            Some(percent_encoding::percent_decode_str(value).decode_utf8().ok()?.into_owned())
        };
        match (label("x-thisbe-person"), label("x-thisbe-id"), label("x-thisbe-model")) {
            (Some(person), Some(id), Some(name)) => Some((person, format!("thisbe/{id}/{name}"))),
            _ => return json!({"ok":false,"error":"Missing peer attribution."}),
        }
    } else { None };
    let is_sse = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.to_ascii_lowercase().contains("text/event-stream"));

    let mut content = String::new();
    let mut reasoning_content = String::new();
    let mut usage = json!({});
    let mut request_id = String::new();
    let mut finish_reason = String::new();

    if is_sse {
        let mut complete = false;
        let mut pending: Vec<u8> = Vec::new();
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return json!({
                    "isError": true,
                    "content": [{ "type": "text", "text": format!("Delegate timed out after {timeout_secs}s") }],
                });
            }
            let chunk_wait = remaining.min(Duration::from_secs(45.min(timeout_secs)));
            let chunk_opt = match timeout(chunk_wait, resp.chunk()).await {
                Ok(Ok(opt)) => opt,
                Ok(Err(e)) => {
                    return json!({
                        "isError": true,
                        "content": [{ "type": "text", "text": format!("Delegate stream error: {e}") }],
                    });
                }
                Err(_) => {
                    return json!({
                        "isError": true,
                        "content": [{ "type": "text", "text": format!("Delegate stream stalled for {}s", chunk_wait.as_secs()) }],
                    });
                }
            };
            let Some(chunk) = chunk_opt else {
                break;
            };
            pending.extend_from_slice(&chunk);
            while let Some(pos) = pending.iter().position(|&b| b == b'\n') {
                let line_bytes: Vec<u8> = pending.drain(..=pos).collect();
                let line = String::from_utf8_lossy(&line_bytes);
                complete |= line.trim() == "data: [DONE]";
                accumulate_delegate_sse_line(
                    &line,
                    &mut content,
                    &mut reasoning_content,
                    &mut usage,
                    &mut request_id,
                    &mut finish_reason,
                );
            }
        }
        if !pending.is_empty() {
            let line = String::from_utf8_lossy(&pending);
            complete |= line.trim() == "data: [DONE]";
            accumulate_delegate_sse_line(
                &line,
                &mut content,
                &mut reasoning_content,
                &mut usage,
                &mut request_id,
                &mut finish_reason,
            );
        }
        if borrowed && !complete {
            return json!({"ok":false, "error":"Peer stream ended before completion."});
        }
        // Servers end an answer with a finish reason, [DONE] or both.
        if !complete && finish_reason.is_empty() {
            return json!({
                "ok": false,
                "error": "The answer broke off before it was finished. The model or its machine may have stopped.",
                "model": model,
                "content": content,
                "request_id": request_id,
            });
        }
    } else {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let text = match timeout(remaining.max(Duration::from_secs(1)), resp.text()).await {
            Ok(Ok(t)) => t,
            Ok(Err(e)) => {
                return json!({
                    "isError": true,
                    "content": [{ "type": "text", "text": format!("Delegate read failed: {e}") }],
                });
            }
            Err(_) => {
                return json!({
                    "isError": true,
                    "content": [{ "type": "text", "text": format!("Delegate timed out after {timeout_secs}s") }],
                });
            }
        };
        if text.lines().any(|l| l.trim_start().starts_with("data:")) {
            for line in text.lines() {
                accumulate_delegate_sse_line(
                    line,
                    &mut content,
                    &mut reasoning_content,
                    &mut usage,
                    &mut request_id,
                    &mut finish_reason,
                );
            }
        } else {
            let parsed: Value = serde_json::from_str(&text).unwrap_or(json!({}));
            if borrowed && !parsed["choices"][0]["message"].is_object() {
                return json!({"ok":false, "error":"Invalid peer response."});
            }
            content = parsed
                .get("choices")
                .and_then(|c| c.get(0))
                .and_then(|c0| c0.get("message"))
                .and_then(|m| m.get("content"))
                .and_then(|c| c.as_str())
                .unwrap_or("")
                .to_string();
            reasoning_content = parsed
                .get("choices")
                .and_then(|c| c.get(0))
                .and_then(|c0| c0.get("message"))
                .and_then(|m| m.get("reasoning_content"))
                .and_then(|c| c.as_str())
                .unwrap_or("")
                .to_string();
            usage = parsed.get("usage").cloned().unwrap_or(json!({}));
            finish_reason = parsed["choices"][0]["finish_reason"].as_str().unwrap_or("").to_string();
            request_id = parsed
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
        }
    }

    let mut out = json!({
        "ok": true,
        "model": model,
        "content": content,
        "usage": usage,
        "request_id": request_id,
    });
    if let Some(a) = api_account {
        out["account"] = json!(a.name);
    }
    if let Some((person, route)) = peer_info {
        out["person"] = json!(person);
        out["model"] = json!(route);
    }
    if include_reasoning && !reasoning_content.is_empty() {
        out["reasoning_content"] = json!(reasoning_content);
    }
    if finish_reason.eq_ignore_ascii_case("length") {
        out["ok"] = json!(false);
        out["finish_reason"] = json!("length");
        out["error"] = json!("The answer was cut off at the length limit. Raise max_tokens or ask for less at once.");
    }
    out
}

fn accumulate_delegate_sse_line(
    line: &str,
    content: &mut String,
    reasoning: &mut String,
    usage: &mut Value,
    request_id: &mut String,
    finish_reason: &mut String,
) {
    let trimmed = line.trim();
    let Some(payload) = trimmed.strip_prefix("data:") else {
        return;
    };
    let payload = payload.trim();
    if payload.is_empty() || payload == "[DONE]" {
        return;
    }
    let Ok(val) = serde_json::from_str::<Value>(payload) else {
        return;
    };
    if request_id.is_empty()
        && let Some(id) = val.get("id").and_then(Value::as_str)
    {
        *request_id = id.to_string();
    }
    if let Some(choice) = val.get("choices").and_then(|c| c.get(0)) {
        if let Some(reason) = choice["finish_reason"].as_str().filter(|reason| !reason.is_empty()) {
            *finish_reason = reason.to_string();
        }
        if let Some(delta) = choice.get("delta") {
            if let Some(piece) = delta.get("content").and_then(Value::as_str) {
                content.push_str(piece);
            }
            if let Some(reas) = delta
                .get("reasoning_content")
                .or_else(|| delta.get("reasoning"))
                .and_then(Value::as_str)
            {
                reasoning.push_str(reas);
            }
        } else if let Some(msg) = choice.get("message") {
            if let Some(piece) = msg.get("content").and_then(Value::as_str) {
                content.push_str(piece);
            }
            if let Some(reas) = msg
                .get("reasoning_content")
                .or_else(|| msg.get("reasoning"))
                .and_then(Value::as_str)
            {
                reasoning.push_str(reas);
            }
        }
    }
    if let Some(u) = val.get("usage")
        && u.is_object()
    {
        *usage = u.clone();
    }
}

async fn handle_delegate_parallel(state: &Arc<DaemonState>, args: &Value, local: bool) -> Value {
    let tasks = match args.get("tasks").and_then(|v| v.as_array()) {
        Some(t) => t,
        None => {
            return json!({
                "isError": true,
                "content": [{ "type": "text", "text": "Missing required field: tasks" }],
            })
        }
    };

    if args.get("account").is_some() {
        return json!({"ok":false,"error":"Specify account on each task in delegate_parallel."});
    }
    let top_orch = args.get("orchestrator").and_then(|v| v.as_str());
    let top_ws = args.get("workspace").and_then(|v| v.as_str());
    let top_sid = args.get("session_id").and_then(|v| v.as_str());
    let top_parent = args.get("parent_request_id").and_then(|v| v.as_str());

    let total = tasks.len();
    let queued = tasks.iter()
        .map(|t: &Value| {
            let mut item = t.clone();
            if let Some(obj) = item.as_object_mut() {
                if let Some(caller) = args.get("caller_account") {
                    obj.insert("caller_account".into(), caller.clone());
                }
                if !obj.contains_key("orchestrator")
                    && let Some(o) = top_orch
                {
                    obj.insert("orchestrator".to_string(), json!(o));
                }
                if !obj.contains_key("workspace")
                    && let Some(w) = top_ws
                {
                    obj.insert("workspace".to_string(), json!(w));
                }
                if !obj.contains_key("session_id")
                    && let Some(s) = top_sid
                {
                    obj.insert("session_id".to_string(), json!(s));
                }
                if !obj.contains_key("parent_request_id")
                    && let Some(p) = top_parent
                {
                    obj.insert("parent_request_id".to_string(), json!(p));
                }
            }
            item
        }).collect::<Vec<_>>();
    // Bound simultaneous work without dropping later accounts. Preserve request order.
    let results: Vec<Value> = stream::iter(queued)
        .map(|task| async move { handle_delegate(state, &task, local).await })
        .buffered(16)
        .collect().await;
    let succeeded = results
        .iter()
        .filter(|r| r.get("ok").and_then(|v| v.as_bool()).unwrap_or(false))
        .count();

    json!({
        "ok": succeeded == total,
        "total": total,
        "succeeded": succeeded,
        "results": results,
    })
}

async fn handle_report_status(state: &Arc<DaemonState>, args: &Value, local: bool) -> Value {
    let raw_orch = match args.get("orchestrator").and_then(|v| v.as_str()) {
        Some(o) => o.to_string(),
        None => {
            return json!({
                "isError": true,
                "content": [{ "type": "text", "text": "Missing required field: orchestrator" }],
            })
        }
    };
    let workspace = args.get("workspace").and_then(|v| v.as_str());
    let session_id = args
        .get("session_id")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let orchestrator = attribution::owner(state, args, local).await
        .map(|owner| owner.name)
        .unwrap_or_else(|| compose_orchestrator_id(&raw_orch, workspace, session_id.as_deref()));

    let status = args
        .get("status")
        .and_then(|v| v.as_str())
        .unwrap_or("active")
        .to_string();
    let goal = args.get("goal").and_then(|v| v.as_str()).map(|s| s.to_string());
    let active_task = args
        .get("active_task")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let detail = args.get("detail").and_then(|v| v.as_str()).map(|s| s.to_string());
    let subagent_event = args
        .get("subagent_event")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let subagent_id = args
        .get("subagent_id")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let subagent_name = args
        .get("subagent_name")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let model = args.get("model").and_then(|v| v.as_str()).map(|s| s.to_string());
    let node = args
        .get("node")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .unwrap_or_else(|| "local".to_string());
    let ok = args.get("ok").and_then(|v| v.as_bool()).unwrap_or(true);
    let error = args.get("error").and_then(|v| v.as_str()).map(|s| s.to_string());

    let ts_ms = now_epoch_ms();

    // Emit OrchestratorPulse
    let pulse = SwarmEvent::OrchestratorPulse {
        ts_ms,
        orchestrator: orchestrator.clone(),
        goal: goal.clone(),
        status: status.clone(),
        active_task: active_task.clone(),
        detail: detail.clone(),
        session_id: session_id.clone(),
    };
    state.record_swarm_event(pulse);

    // When an orchestrator explicitly reports `idle`, reconcile any stale in-flight
    // external shell commands (and daemon shell cards older than 5m) anchored to it
    // without touching armed recurring crons.
    if status.eq_ignore_ascii_case("idle") {
        state.reconcile_idle_mcp_subagents(&orchestrator, ts_ms);
        let _guard = state.task_runs.lock().unwrap_or_else(|e| e.into_inner());
        for mut task in state.list_all_tasks() {
            if !task.is_external
                || task.state != murmur_core::TaskOrbState::Running
                || task.vendor_task_id.is_some() || task.last_output == "background"
                || !task.orchestrator.eq_ignore_ascii_case(&orchestrator)
            {
                continue;
            }
            let is_cmd = task.id.starts_with("ext-cmd-");
            let is_stale_daemon = task.id.starts_with("ext-daemon-")
                && ts_ms.saturating_sub(task.updated_at_ms) > 300_000;
            if is_cmd || is_stale_daemon {
                task.state = murmur_core::TaskOrbState::Done;
                task.ephemeral_oneshot = true;
                task.last_ok = Some(true);
                task.updated_at_ms = ts_ms;
                state.upsert_scheduled_task(&task, false);
            }
        }
    }

    // Emit subagent lifecycle events (and register in external_subagents watchdog so abandoned
    // report_status starts expire cleanly instead of haunting Swarm for hours).
    if let Some(ref event) = subagent_event {
        let sub_id = subagent_id.clone().unwrap_or_else(|| "sub-unknown".to_string());
        let sub_key = format!("mcp-sub:{sub_id}");
        match event.as_str() {
            "start" => {
                let model_val = model.clone().unwrap_or_else(|| "unknown".to_string());
                state.register_external_subagent(
                    sub_key,
                    crate::state::ExternalSubagentEntry {
                        request_id: sub_id.clone(),
                        node: node.clone(),
                        model: model_val.clone(),
                        parent_orch: orchestrator.clone(),
                        started_at_ms: ts_ms,
                        last_activity_ms: ts_ms,
                    },
                );
                let dispatch = SwarmEvent::Dispatch {
                    ts_ms,
                    request_id: sub_id.clone(),
                    correlation_id: None,
                    parent_request_id: None,
                    orchestrator: orchestrator.clone(),
                    agent_name: subagent_name.clone(),
                    node: node.clone(),
                    backend: BackendKind::Remote,
                    model: model_val.clone(),
                    asked_model: model_val,
                    task_type: None,
                    peer_access: None,
                    route_reason: None,
                    attempt: None,
                    prompt_preview: String::new(),
                    system_preview: None,
                    stream: false,
                    trace_id: None,
                    span_id: None,
                };
                state.record_swarm_event(dispatch);
            }
            "complete" => {
                state.complete_external_subagent(&sub_key);
                let complete = SwarmEvent::Complete {
                    ts_ms,
                    request_id: sub_id.clone(),
                    correlation_id: None,
                    node: node.clone(),
                    model: model.clone().unwrap_or_else(|| "unknown".to_string()),
                    ok,
                    status_code: if ok { 200 } else { 500 },
                    latency_ms: 0.0,
                    ttft_ms: None,
                    decode_tps: 0.0,
                    prompt_tokens: 0,
                    completion_tokens: 0,
                    reasoning_tokens: 0,
                    error: error.clone(),
                    trace_id: None,
                };
                state.record_swarm_event(complete);
            }
            _ => {}
        }
    }

    json!({
        "ok": true,
        "emitted": true,
    })
}

async fn handle_route_task(state: &Arc<DaemonState>, args: &Value) -> Value {
    let task_type = args
        .get("task_type")
        .and_then(Value::as_str)
        .and_then(TaskKind::parse)
        .unwrap_or(TaskKind::Code);
    let routing_scope = args
        .get("routing_scope")
        .and_then(Value::as_str)
        .and_then(RoutingScope::parse)
        .unwrap_or(RoutingScope::LocalOnly);
    let node = args.get("node").and_then(Value::as_str);
    let model = args.get("model").and_then(Value::as_str);
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(12)
        .clamp(1, 500) as usize;
    let mut resp =
        crate::orchestrator::worker::recommend_for_state(state, task_type, routing_scope, node, model)
            .await;
    let total_candidates = resp.candidates.len();
    let total_unprofiled = resp.unprofiled_models.len();
    resp.candidates.truncate(limit);
    resp.unprofiled_models.truncate(limit);
    let mut val = serde_json::to_value(resp)
        .unwrap_or_else(|e| json!({ "ok": false, "error": e.to_string() }));
    if let Some(obj) = val.as_object_mut() {
        if total_candidates > limit {
            obj.insert("total_candidates".to_string(), json!(total_candidates));
        }
        if total_unprofiled > limit {
            obj.insert("total_unprofiled".to_string(), json!(total_unprofiled));
        }
    }
    val
}

async fn handle_orchestrate_file(state: &Arc<DaemonState>, args: &Value, local: bool) -> Value {
    if let Some(obj) = args.as_object() {
        for req_key in ["workspace", "target", "spec"] {
            if obj
                .get(req_key)
                .and_then(Value::as_str)
                .map(str::trim)
                .is_none_or(str::is_empty)
            {
                return json!({
                    "ok": false,
                    "error": format!("missing required non-empty field '{req_key}' in orchestrate_file")
                });
            }
        }
    }
    let mut req: OrchestrateFileRequest = match serde_json::from_value(args.clone()) {
        Ok(r) => r,
        Err(e) => {
            return json!({ "ok": false, "error": format!("Invalid orchestrate_file args: {e}") });
        }
    };
    if let Some(owner) = attribution::owner(state, args, local).await {
        req.orchestrator = Some(owner.name);
    }
    if req.background {
        let target = req.target.clone();
        let job_id = state.orchestrate_jobs.spawn_file_job(Arc::clone(state), req);
        let resp = OrchestrateSpawnResponse {
            ok: true,
            background: true,
            job_id: Some(job_id.clone()),
            job_ids: vec![job_id],
            target: Some(target),
            count: 1,
            hint: "Call orchestrate_jobs(action='wait', job_ids=[...], wait_mode='any') to collect completions with zero polling.".to_string(),
        };
        return serde_json::to_value(resp)
            .unwrap_or_else(|e| json!({ "ok": false, "error": e.to_string() }));
    }
    let resp = crate::orchestrator::worker::run_orchestrate_file(Arc::clone(state), req).await;
    serde_json::to_value(resp).unwrap_or_else(|e| json!({ "ok": false, "error": e.to_string() }))
}

async fn handle_orchestrate_batch(state: &Arc<DaemonState>, args: &Value, local: bool) -> Value {
    const ALLOWED_BATCH_KEYS: &[&str] = &[
        "workspace",
        "exact_workspace",
        "tasks",
        "max_parallel",
        "background",
        "batch_verify_cmd",
        "batch_verify_timeout_secs",
        "compact",
    ];
    if let Some(obj) = args.as_object() {
        let unknown: Vec<&String> = obj
            .keys()
            .filter(|k| !ALLOWED_BATCH_KEYS.contains(&k.as_str()))
            .collect();
        if !unknown.is_empty() {
            let names: Vec<&str> = unknown.iter().map(|s| s.as_str()).collect();
            let hint = if names.contains(&"jobs") && !obj.contains_key("tasks") {
                " (did you mean 'tasks'?)"
            } else {
                ""
            };
            return json!({
                "ok": false,
                "error": format!(
                    "unknown field(s) {} in orchestrate_batch{hint}; expected keys: {}",
                    names.join(", "),
                    ALLOWED_BATCH_KEYS.join(", ")
                )
            });
        }
        match obj.get("tasks").and_then(Value::as_array) {
            None => {
                return json!({
                    "ok": false,
                    "error": "missing required 'tasks' array in orchestrate_batch"
                });
            }
            Some(arr) if arr.is_empty() => {
                return json!({
                    "ok": false,
                    "error": "'tasks' array in orchestrate_batch must not be empty"
                });
            }
            _ => {}
        }
    }
    let mut req: OrchestrateBatchRequest = match serde_json::from_value(args.clone()) {
        Ok(r) => r,
        Err(e) => {
            return json!({ "ok": false, "error": format!("Invalid orchestrate_batch args: {e}") });
        }
    };
    for task in &mut req.tasks {
        if task.orchestrator.is_none() { continue; }
        let folder = if task.workspace.trim().is_empty() { &req.workspace } else { &task.workspace };
        let scope = json!({"workspace":folder, "orchestrator":task.orchestrator, "session_id":task.session_id});
        if let Some(owner) = attribution::owner(state, &scope, local).await {
            task.orchestrator = Some(owner.name);
        }
    }
    if req.background {
        let job_ids = state
            .orchestrate_jobs
            .spawn_batch_jobs(Arc::clone(state), req)
            .await;
        let count = job_ids.len();
        let resp = OrchestrateSpawnResponse {
            ok: true,
            background: true,
            job_id: None,
            job_ids,
            target: None,
            count,
            hint: "Call orchestrate_jobs(action='wait', job_ids=[...], wait_mode='any') to collect results as each worker finishes with zero polling.".to_string(),
        };
        return serde_json::to_value(resp)
            .unwrap_or_else(|e| json!({ "ok": false, "error": e.to_string() }));
    }
    let compact = req.compact.unwrap_or(true);
    let mut resp = crate::orchestrator::worker::run_orchestrate_batch(Arc::clone(state), req).await;
    if compact {
        for r in &mut resp.results {
            r.history.clear();
            if r.ok {
                r.verify_output.clear();
            } else {
                r.verify_output = truncate_utf8(r.verify_output.trim(), 240);
                if let Some(ref e) = r.error {
                    r.error = Some(truncate_utf8(e, 240));
                }
            }
        }
    }
    serde_json::to_value(resp).unwrap_or_else(|e| json!({ "ok": false, "error": e.to_string() }))
}

async fn handle_orchestrate_jobs(state: &Arc<DaemonState>, args: &Value) -> Value {
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("wait");
    let mut job_ids: Vec<String> = args
        .get("job_ids")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    if let Some(single) = args.get("job_id").and_then(Value::as_str)
        && !single.trim().is_empty()
    {
        job_ids.push(single.to_string());
    }
    // Default compact=true for wait/list/cancel and multi-job status to save 5k-15k tokens per wave;
    // default compact=false when inspecting a single specific job via action="status".
    let default_compact = !(action == "status" && job_ids.len() == 1);
    let compact = args
        .get("compact")
        .and_then(Value::as_bool)
        .unwrap_or(default_compact);
    let resp = match action {
        "wait" => {
            let wait_all = args
                .get("wait_mode")
                .and_then(Value::as_str)
                .is_some_and(|m| m.eq_ignore_ascii_case("all"));
            let timeout_secs = args.get("timeout_secs").and_then(Value::as_u64);
            state
                .orchestrate_jobs
                .wait(&job_ids, wait_all, timeout_secs, compact)
                .await
        }
        "status" => state.orchestrate_jobs.status(&job_ids, compact),
        "cancel" => state.orchestrate_jobs.cancel(&job_ids, compact),
        "list" => state.orchestrate_jobs.list(compact),
        other => return json!({ "ok": false, "error": format!("unsupported action: {other}") }),
    };
    serde_json::to_value(resp).unwrap_or_else(|e| json!({ "ok": false, "error": e.to_string() }))
}

fn handle_orchestrator_mode(state: &Arc<DaemonState>, args: &Value) -> Value {
    let has_mutation = args.get("mode").is_some()
        || args.get("silent").is_some()
        || args.get("routing_scope").is_some()
        || args.get("stop_gate").is_some()
        || args.get("gate_cmd").is_some();
    let workspace = args
        .get("workspace")
        .and_then(Value::as_str)
        .map(str::to_string);
    let policy = if has_mutation {
        let req = OrchestratorModeUpdateRequest {
            workspace,
            mode: args
                .get("mode")
                .and_then(Value::as_str)
                .and_then(OrchestratorMode::parse),
            silent: args.get("silent").and_then(Value::as_bool),
            routing_scope: args
                .get("routing_scope")
                .and_then(Value::as_str)
                .and_then(RoutingScope::parse),
            stop_gate: args.get("stop_gate").and_then(Value::as_bool),
            gate_cmd: args
                .get("gate_cmd")
                .and_then(Value::as_str)
                .map(str::to_string),
        };
        state.update_workspace_policy(&req)
    } else {
        state.get_workspace_policy(workspace.as_deref())
    };
    let resp = OrchestratorModeResponse {
        policy,
        all_policies: state.list_workspace_policies(),
    };
    serde_json::to_value(resp).unwrap_or_else(|e| json!({ "ok": false, "error": e.to_string() }))
}

fn handle_profile_model(state: &Arc<DaemonState>, args: &Value) -> Value {
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("list");
    match action {
        "set" => match serde_json::from_value::<ProfileSetRequest>(args.clone()) {
            Ok(req) if !req.model_key.trim().is_empty() => {
                let p = state.upsert_orch_profile(&req);
                json!({ "ok": true, "profile": p })
            }
            Ok(_) => json!({ "ok": false, "error": "model_key is required" }),
            Err(e) => json!({ "ok": false, "error": format!("Invalid profile_model args: {e}") }),
        },
        "delete" | "rm" => {
            let key = args.get("model_key").and_then(Value::as_str).unwrap_or("");
            if key.trim().is_empty() {
                return json!({ "ok": false, "error": "model_key is required" });
            }
            let deleted = state.delete_orch_profile(key);
            json!({ "ok": deleted, "model_key": key })
        }
        _ => json!({ "ok": true, "profiles": state.list_orch_profiles() }),
    }
}

fn handle_schedule_task(state: &Arc<DaemonState>, args: &Value) -> Value {
    let name = args["name"].as_str().unwrap_or("").trim();
    if name.is_empty() {
        return json!({ "ok": false, "error": "name is required" });
    }
    let now_ms = now_epoch_ms();
    let seq = format!("task-{}-{}", now_ms, state.next_request_id());
    let trigger_kind = match args.get("trigger_kind") {
        None if args["cron_expr"].is_string() => TaskTriggerKind::Cron,
        None => TaskTriggerKind::OneShot,
        Some(v) => match v.as_str().and_then(TaskTriggerKind::parse) {
            Some(kind) => kind,
            None => return json!({"ok":false,"error":"invalid trigger_kind"}),
        },
    };
    let action_kind = match args.get("action_kind") {
        None => TaskActionKind::Shell,
        Some(v) => match v.as_str().and_then(TaskActionKind::parse) {
            Some(kind) => kind,
            None => return json!({"ok":false,"error":"invalid action_kind"}),
        },
    };
    let orchestrator = args
        .get("orchestrator")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| state.recent_active_orchestrator(30 * 60 * 1_000))
        .unwrap_or_else(|| "Murmur".to_string());
    if args.get("delay_secs").is_some_and(|v| !v.is_u64())
        || args.get("cron_expr").is_some_and(|v| !v.is_string())
    {
        return json!({"ok":false,"error":"expected a nonnegative delay or a schedule string"});
    }
    let cron_expr = args["cron_expr"].as_str().map(str::trim).map(String::from);
    let next_run_at_ms = match crate::task_runner::initial_run_ms(
        trigger_kind, cron_expr.as_deref(), args["delay_secs"].as_u64(), now_ms,
    ) {
        Ok(at) => Some(at),
        Err(error) => return json!({"ok":false,"error":error}),
    };
    let ephemeral_oneshot = args
        .get("ephemeral_oneshot")
        .and_then(Value::as_bool)
        .unwrap_or(trigger_kind == TaskTriggerKind::OneShot);

    let rec = ScheduledTaskRecord {
        id: seq,
        name: truncate_utf8(name, 120),
        orchestrator,
        workspace: args
            .get("workspace")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string),
        parent_request_id: args
            .get("parent_request_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string),
        trigger_kind,
        action_kind,
        state: TaskOrbState::Armed,
        is_external: false,
        vendor_task_id: None,
        ephemeral_oneshot,
        cron_expr,
        check_cmd: args
            .get("check_cmd")
            .and_then(Value::as_str)
            .map(ToString::to_string),
        check_match_pattern: args
            .get("check_match_pattern")
            .and_then(Value::as_str)
            .map(ToString::to_string),
        command: args
            .get("command")
            .and_then(Value::as_str)
            .map(ToString::to_string),
        prompt: args
            .get("prompt")
            .and_then(Value::as_str)
            .map(ToString::to_string),
        model: args
            .get("model")
            .and_then(Value::as_str)
            .map(ToString::to_string),
        target_file: args
            .get("target_file")
            .and_then(Value::as_str)
            .map(ToString::to_string),
        timeout_secs: args.get("timeout_secs").and_then(Value::as_u64).unwrap_or(60),
        next_run_at_ms,
        last_run_at_ms: None,
        run_count: 0,
        last_ok: None,
        last_output: String::new(),
        created_at_ms: now_ms,
        updated_at_ms: now_ms,
    };
    state.upsert_scheduled_task(&rec, true);
    serde_json::to_value(TaskActionResponse {
        ok: true,
        task: Some(rec),
        message: "scheduled task created".to_string(),
    })
    .unwrap_or_else(|e| json!({ "ok": false, "error": e.to_string() }))
}

async fn handle_manage_scheduled_task(state: &Arc<DaemonState>, args: &Value) -> Value {
    let action = args["action"].as_str().unwrap_or("").trim().to_ascii_lowercase();
    let task_id = args
        .get("task_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    match action.as_str() {
        "list" => json!({
            "ok": true,
            "global_paused": state.tasks_global_paused(),
            "tasks": state.list_all_tasks(),
        }),
        "pause_all" => {
            state.set_tasks_global_paused(true);
            json!({
                "ok": true,
                "global_paused": true,
                "tasks": state.list_all_tasks(),
            })
        }
        "resume_all" => {
            state.set_tasks_global_paused(false);
            json!({
                "ok": true,
                "global_paused": false,
                "tasks": state.list_all_tasks(),
            })
        }
        "run_now" => {
            let Some(id) = task_id else {
                return json!({ "ok": false, "error": "task_id is required for run_now" });
            };
            match crate::task_runner::execute_task_now(Arc::clone(state), id).await {
                Ok(updated) => serde_json::to_value(TaskActionResponse {
                    ok: updated.last_ok.unwrap_or(true),
                    task: Some(updated),
                    message: "executed".to_string(),
                })
                .unwrap_or_else(|e| json!({ "ok": false, "error": e.to_string() })),
                Err(err) => json!({ "ok": false, "error": err }),
            }
        }
        "pause" | "resume" | "kill" => {
            let Some(id) = task_id else {
                return json!({ "ok": false, "error": format!("task_id is required for {action}") });
            };
            let next = match action.as_str() {
                "pause" => TaskOrbState::Paused,
                "resume" => TaskOrbState::Armed,
                _ => TaskOrbState::Killed,
            };
            let Some(task) = state.set_task_state(id, next) else {
                return json!({ "ok": false, "error": format!("task not found: {id}") });
            };
            serde_json::to_value(TaskActionResponse {
                ok: true,
                task: Some(task),
                message: format!("task {action}d"),
            })
            .unwrap_or_else(|e| json!({ "ok": false, "error": e.to_string() }))
        }
        "delete" => {
            let Some(id) = task_id else {
                return json!({ "ok": false, "error": "task_id is required for delete" });
            };
            let deleted = state.delete_task(id);
            serde_json::to_value(TaskActionResponse {
                ok: deleted,
                task: None,
                message: if deleted {
                    "task deleted".to_string()
                } else {
                    format!("task not found: {id}")
                },
            })
            .unwrap_or_else(|e| json!({ "ok": false, "error": e.to_string() }))
        }
        other => json!({ "ok": false, "error": format!("unsupported action: {other}") }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use murmur_core::{
        InferenceMetrics, LocalEngineStatus, MemoryHeadroom, ModelSlotInfo, RemoteNodeStatus,
        TelemetryCollector, WakeLockMode, WakeLockStatus,
    };

    #[tokio::test]
    async fn idle_report_preserves_hooks_background_commands() {
        let state = Arc::new(DaemonState::new(murmur_core::AppConfig::default(),
            murmur_core::TelemetryStore::open_in_memory().unwrap(), TelemetryCollector::new()));
        for (id, output) in [("ext-cmd-fg", ""), ("ext-cmd-bg", "background")] {
            state.upsert_scheduled_task(&ScheduledTaskRecord {
                id: id.into(),
                last_output: output.into(),
                orchestrator: "Antigravity".into(),
                is_external: true,
                state: TaskOrbState::Running,
                updated_at_ms: now_epoch_ms(),
                ..Default::default()
            }, false);
        }
        handle_report_status(&state, &json!({"orchestrator":"Antigravity","status":"idle"}), false).await;
        assert_eq!(state.get_task("ext-cmd-fg").unwrap().state, TaskOrbState::Done);
        assert_eq!(state.get_task("ext-cmd-bg").unwrap().state, TaskOrbState::Running);
    }

    #[test]
    fn invalid_schedules_never_create_ghost_tasks() {
        let state = Arc::new(DaemonState::new(murmur_core::AppConfig::default(),
            murmur_core::TelemetryStore::open_in_memory().unwrap(), TelemetryCollector::new()));
        for args in [
            json!({"name":"empty","trigger_kind":"cron"}),
            json!({"name":"typo","cron_expr":"every Monday"}),
            json!({"name":"delay","delay_secs":-1}),
        ] {
            assert_eq!(handle_schedule_task(&state, &args)["ok"], false);
        }
        assert!(state.list_all_tasks().is_empty());
        let ok = handle_schedule_task(&state, &json!({"name":"valid","cron_expr":"1m"}));
        assert_eq!(ok["task"]["trigger_kind"], "cron");
        assert_eq!(ok["task"]["ephemeral_oneshot"], false);
    }

    #[test]
    fn fleet_evals_filter_before_aggregation_and_do_not_pollute_the_shared_cache() {
        use murmur_core::{AppConfig, CodingEvalRecord, TelemetryStore};
        let dir = tempfile::tempdir().unwrap();
        let mut config = AppConfig::default();
        config.storage.coding_evals_path = dir.path().join("evals.jsonl");
        config.storage.model_profiles_path = dir.path().join("profiles.json");
        config.wake_lock = Some(WakeLockMode::Off);
        let store = TelemetryStore::open_in_memory().unwrap();
        for model in ["demo", "no-runs"] {
            store.upsert_orch_profile(model, &[], &BTreeMap::from([("test".into(), 0.8)]),
                false, "private notes", "private source", 0).unwrap();
        }
        for (task, backend, verify, ts, pass) in [
            ("fix", "loopback", "private command", "1704067200000", false),
            ("FIX", "cli_bridge", "private command", "1704067200123", true),
            ("fix", "cli_bridge", "", "1704067201000", true),
            ("fix", "loopback", "  ", "1704067202000", true),
            ("", "external", "", "2025-01-01T00:00:00Z", true),
        ] {
            store.insert_coding_eval(&CodingEvalRecord {
                ts: ts.into(), model_id: "demo".into(), backend: backend.into(),
                task_type: task.into(), verify_cmd: verify.into(),
                attempts: 1, attempt_1_pass: pass, final_pass: pass, ..Default::default()
            }).unwrap();
        }
        let state = DaemonState::new(config, store, TelemetryCollector::new());
        let all = state.coding_evals_response();
        assert_eq!(all.total_records, 3);
        let fixes = state.coding_evals_for_task(Some("fix"));
        assert_eq!(fixes.total_records, 2);
        for (compact, key) in [(true, "top_models"), (false, "summaries")] {
            let view = fleet_evals(&fixes, Some("fix"), compact);
            assert!(!view.to_string().contains("private"));
            assert_eq!(view[key].as_array().unwrap().len(), 1);
            let row = &view[key][0];
            assert_eq!(row["runs"], 2);
            assert_eq!(row["attempt_1_pass_rate"], 0.5);
            assert_eq!(row["final_pass_rate"], 0.5);
            assert_eq!(row["last_run"], "2024-01-01T00:00:00.123Z");
            assert!(row.get("recent_tok_s").is_none());
            if !compact {
                assert_eq!(row["by_task"]["fix"]["runs"], 2);
                assert!(row["by_task"].get("test").is_none());
            }
        }
        assert_eq!(state.coding_evals_for_task(Some("code")).total_records, 1);
        let empty = state.coding_evals_for_task(Some("test"));
        assert_eq!(fleet_evals(&empty, Some("test"), true)["top_models"], json!([]));
        assert_eq!(state.coding_evals_response().total_records, 3);
    }

    #[test]
    fn fleet_benchmarks_require_dated_successes_and_exclude_diagnostics() {
        let records = [
            ("FAILED", "2026-01-01T00:00:00Z"), ("PASSED", "unknown"),
            ("PASSED", "2024-01-01T01:00:00+01:00"), ("PASSED", "1704067200123"),
        ].into_iter().map(|(status, ts)| serde_json::from_value(json!({
            "model_id": "model", "engine": "local", "status": status,
            "decode_tok_s": 21.5, "last_tested": ts, "error": "private error",
        })).unwrap()).collect();
        let rows = fleet_benchmarks(records, true);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["last_tested"], "2024-01-01T00:00:00.123Z");
        assert_eq!(rows[0]["decode_tok_s"], 21.5);
        assert!(rows[0].get("error").is_none());
    }

    fn make_snapshot() -> DashboardSnapshot {
        let mut collector = TelemetryCollector::new();
        let host = collector.host_profile().clone();
        let hardware = collector.sample();
        let headroom = MemoryHeadroom::from_hardware(&hardware);
        DashboardSnapshot {
            ts_epoch: 1_700_000_000.0,
            host,
            hardware,
            headroom,
            inference: InferenceMetrics::default(),
            wake_lock: WakeLockStatus {
                mode: WakeLockMode::Off,
                active: false,
                inhibitor_who: String::new(),
                error: None,
            },
            backends: BTreeMap::new(),
            slots: vec![
                ModelSlotInfo {
                    id: "llama-3-8b".to_string(),
                    display_name: "Llama 3 8B".to_string(),
                    backend: BackendKind::Ollama,
                    status: SlotResidencyStatus::Hot,
                    vram_gb: 6.0,
                    size_gb: 4.9,
                    context_length: Some(8192),
                    decode_tps: 45.0,
                    prefill_tps: 200.0,
                    active_requests: 1,
                    node: None,
                    ephemeral: false,
                },
                ModelSlotInfo {
                    id: "gemma-2-9b".to_string(),
                    display_name: "Gemma 2 9B".to_string(),
                    backend: BackendKind::LmStudio,
                    status: SlotResidencyStatus::Idle,
                    vram_gb: 0.0,
                    size_gb: 5.5,
                    context_length: Some(8192),
                    decode_tps: 0.0,
                    prefill_tps: 0.0,
                    active_requests: 0,
                    node: None,
                    ephemeral: false,
                },
            ],
            models: Vec::new(),
            remote_nodes: vec![RemoteNodeStatus {
                checked_at_ms: None, last_success_ms: None, consecutive_failures: 0,
                name: "colab".to_string(),
                url: "http://10.0.0.1:8080".to_string(),
                ephemeral: false,
                dynamic: false,
                online: true,
                latency_ms: 12.5,
                models: vec!["Qwen3.8-27B-Coder390".to_string()],
                active_requests: 0,
                decode_tps: 0.0,
                error: None,
            }],
            local_engines: Vec::new(),
        }
    }

    #[test]
    fn mcp_tool_definitions_exposes_all_four_core_tools_with_valid_schemas() {
        let tools = mcp_tool_definitions();
        assert_eq!(tools.len(), 12);

        let names: Vec<&str> = tools
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            vec![
                "list_fleet",
                "delegate",
                "delegate_parallel",
                "report_status",
                "route_task",
                "orchestrate_file",
                "orchestrate_batch",
                "orchestrate_jobs",
                "orchestrator_mode",
                "profile_model",
                "schedule_task",
                "manage_scheduled_task",
            ]
        );

        for tool in &tools {
            let schema = &tool["inputSchema"];
            assert_eq!(schema["type"].as_str().unwrap(), "object");
            assert!(schema.get("properties").is_some());
        }

        // delegate requires "prompt"
        let delegate = &tools[1];
        let required: Vec<&str> = delegate["inputSchema"]["required"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(required, vec!["prompt"]);

        // delegate_parallel requires "tasks"
        let parallel = &tools[2];
        let required: Vec<&str> = parallel["inputSchema"]["required"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(required, vec!["tasks"]);

        // report_status requires "orchestrator"
        let report = &tools[3];
        let required: Vec<&str> = report["inputSchema"]["required"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(required, vec!["orchestrator"]);
    }

    #[test]
    fn select_auto_model_prefers_loaded_local_then_online_local_then_remote() {
        let snapshot = make_snapshot();

        // Hot local model exists -> should pick it
        let selected = select_auto_model(&snapshot).expect("should find a model");
        assert_eq!(selected, "llama-3-8b");

        // Remove hot status -> should pick idle local
        let mut snapshot2 = snapshot.clone();
        snapshot2.slots[0].status = SlotResidencyStatus::Idle;
        let selected2 = select_auto_model(&snapshot2).expect("should find a model");
        assert_eq!(selected2, "llama-3-8b");

        // Remove all local slots -> should pick remote
        let mut snapshot3 = snapshot.clone();
        snapshot3.slots.clear();
        let selected3 = select_auto_model(&snapshot3).expect("should find remote");
        assert_eq!(selected3, "colab/Qwen3.8-27B-Coder390");

        // No local, remote offline -> None
        let mut snapshot4 = snapshot.clone();
        snapshot4.slots.clear();
        snapshot4.remote_nodes[0].online = false;
        assert!(select_auto_model(&snapshot4).is_none());
    }

    #[test]
    fn jsonrpc_helpers_format_result_and_error_envelopes() {
        let id = Some(json!(42));
        let result = jsonrpc_result(id.clone(), json!({"ok": true}));
        assert_eq!(result["jsonrpc"], "2.0");
        assert_eq!(result["id"], 42);
        assert_eq!(result["result"]["ok"], true);
        assert!(result.get("error").is_none());

        let err = jsonrpc_error(id.clone(), json!({"code": -32601, "message": "Method not found"}));
        assert_eq!(err["jsonrpc"], "2.0");
        assert_eq!(err["id"], 42);
        assert_eq!(err["error"]["code"], -32601);
        assert_eq!(err["error"]["message"], "Method not found");
        assert!(err.get("result").is_none());

        // Notification (no id)
        let no_id: Option<Value> = None;
        let result_no_id = jsonrpc_result(no_id, json!({}));
        assert!(result_no_id.get("id").is_none());
        assert_eq!(result_no_id["jsonrpc"], "2.0");
    }

    #[test]
    fn compact_node_models_filters_auxiliary_and_prioritizes_known_coding_models() {
        let mut raw = vec![
            "anthropic/claude-opus-5.6:batch".to_string(),
            "text-embedding-3-large".to_string(),
            "whisper-large-v3".to_string(),
            "flux-1-dev-image".to_string(),
            "random/misc-chat-v1".to_string(),
            "deepseek/deepseek-v4-flash".to_string(),
            "qwen/qwen3.8-27b".to_string(),
            "custom/eval-winner".to_string(),
        ];
        for i in 0..30 {
            raw.push(format!("vendor/generic-model-{i}"));
        }
        let mut known = HashSet::new();
        known.insert(murmur_core::canonical_model_key("custom/eval-winner"));

        let (kept, truncated) = compact_node_models(&raw, 5, &known);
        assert!(truncated);
        assert_eq!(kept.len(), 5);
        assert_eq!(kept[0], "custom/eval-winner");
        assert!(kept.iter().any(|m| m.contains("deepseek")));
        assert!(kept.iter().any(|m| m.contains("qwen")));
        assert!(kept.iter().all(|m| !is_auxiliary_fleet_model(m)));
    }

    #[test]
    fn accumulate_delegate_sse_line_collects_content_reasoning_and_usage() {
        let mut content = String::new();
        let mut reasoning = String::new();
        let mut usage = json!({});
        let mut req_id = String::new();
        let mut finish = String::new();

        accumulate_delegate_sse_line(
            r#"data: {"id":"cmpl-1","choices":[{"delta":{"reasoning_content":"step 1"}}]}"#,
            &mut content,
            &mut reasoning,
            &mut usage,
            &mut req_id,
            &mut finish,
        );
        accumulate_delegate_sse_line(
            r#"data: {"id":"cmpl-1","choices":[{"delta":{"content":"hello world"}}],"usage":{"prompt_tokens":12,"completion_tokens":5}}"#,
            &mut content,
            &mut reasoning,
            &mut usage,
            &mut req_id,
            &mut finish,
        );
        assert_eq!(req_id, "cmpl-1");
        assert_eq!(reasoning, "step 1");
        assert_eq!(content, "hello world");
        assert_eq!(usage["completion_tokens"], 5);
        assert_eq!(finish, "");
        // Later parts repeat the field as null.
        for line in [r#"data: {"choices":[{"delta":{},"finish_reason":"length"}]}"#, r#"data: {"choices":[{"delta":{},"finish_reason":null}]}"#] {
            accumulate_delegate_sse_line(line, &mut content, &mut reasoning, &mut usage, &mut req_id, &mut finish);
        }
        assert_eq!(finish, "length");
    }

    #[test]
    fn build_local_engine_fleet_entries_surfaces_warm_vram_and_contention_warning() {
        let mut snap = make_snapshot();
        snap.slots = vec![ModelSlotInfo {
            id: "qwen4-35b-a3b-ultra".to_string(),
            display_name: "qwen4-35b-a3b-ultra".to_string(),
            backend: BackendKind::Strata,
            status: SlotResidencyStatus::Warm,
            vram_gb: 22.4,
            size_gb: 22.4,
            context_length: Some(65536),
            decode_tps: 78.0,
            prefill_tps: 500.0,
            active_requests: 0,
            node: None,
            ephemeral: false,
        }];
        snap.local_engines = vec![
            LocalEngineStatus {
                id: "strata".to_string(),
                label: "Strata Engine".to_string(),
                url: "http://127.0.0.1:11436".to_string(),
                install_url: String::new(),
                category: "Local Runtime".to_string(),
                description: String::new(),
                online: true,
                latency_ms: 1.0,
                models: vec!["qwen4-35b-a3b-ultra".to_string()],
            },
            LocalEngineStatus {
                id: "unsloth".to_string(),
                label: "Unsloth Studio".to_string(),
                url: "http://127.0.0.1:8888".to_string(),
                install_url: String::new(),
                category: "Local Runtime".to_string(),
                description: String::new(),
                online: true,
                latency_ms: 1.4,
                models: vec!["Ornith-1.5-35B-A3B".to_string()],
            },
        ];

        let entries = build_local_engine_fleet_entries(&snap, true, true);
        assert_eq!(entries.len(), 2);

        let strata = &entries[0];
        assert_eq!(strata["id"], "strata");
        assert_eq!(strata["warm"], true);
        assert_eq!(strata["loaded_models"], json!(["qwen4-35b-a3b-ultra"]));
        assert_eq!(strata["vram_gb"], json!(22.4));
        assert!(strata.get("vram_contention_warning").is_none());

        let unsloth = &entries[1];
        assert_eq!(unsloth["id"], "unsloth");
        assert_eq!(unsloth["warm"], false);
        assert_eq!(unsloth["loaded_models"], json!([]));
        let warn = unsloth["vram_contention_warning"]
            .as_str()
            .expect("cold competing local engine must warn about VRAM holder");
        assert!(warn.contains("strata"));
    }
}
