#![forbid(unsafe_code)]

//! Native Rust single-file and parallel-batch coding worker engine.
//!
//! Builds prompts, calls Murmur's loopback or CLI bridges via SSE streaming with
//! live reasoning circuit-breakers and timeouts, extracts code, runs verification,
//! and records results.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use tokio::process::Command;
use tokio::sync::{Mutex, OwnedMutexGuard, OwnedSemaphorePermit, Semaphore};
use tokio::time::{Duration, timeout};

use super::router::{LiveModelOffer, recommend_routes, select_anti_thrash_per_node};
use super::signatures::{
    apply_search_replace_blocks, build_line_slice_sections, detect_destructive_stub_overwrite,
    detect_refusal_prose, extract_api_signatures, extract_code_from_response, resolve_jailed_path,
    resolve_workspace_root, splice_line_slice,
};
use crate::cli_bridge::{CliBridge, CliBridgeResult};
use crate::router::{SwarmRunGuard, resolve_remote_node, with_sanitized_header};
use crate::state::{DaemonState, now_epoch_ms};
use murmur_core::{
    BackendKind, CodingEvalRecord, MURMUR_HDR_AGENT, MURMUR_HDR_ATTEMPT, MURMUR_HDR_GOAL,
    MURMUR_HDR_ORCHESTRATOR, MURMUR_HDR_PARENT, MURMUR_HDR_REASON, MURMUR_HDR_TASK,
    MURMUR_HDR_WORKSPACE, OrchestrateAttemptSummary, OrchestrateBatchRequest,
    OrchestrateBatchResponse, OrchestrateEditMode, OrchestrateFileRequest, OrchestrateFileResponse,
    RouteCandidate, RouteRecommendationResponse, RoutingScope, SubscriptionBridgeKind, SwarmEvent,
    SwarmTokenKind, TaskKind,
};

/// Maximum size (in bytes) for a single context or API signature file.
const MAX_FILE_BYTES: usize = 16 * 1024;

/// Maximum size (in bytes) for an existing target file included verbatim in the worker prompt.
/// Never silently truncate the target file; larger files fail fast with guidance to use patch mode.
const MAX_TARGET_FILE_BYTES: usize = 128 * 1024;

/// Maximum size (in bytes) for an existing target file in surgical `edit_mode="patch"`.
const MAX_PATCH_TARGET_FILE_BYTES: usize = 256 * 1024;

/// Maximum total attempts per file (including first try).
const MAX_ATTEMPTS: u32 = 5;

/// Default and longest time limit for verification commands (seconds).
const VERIFY_TIMEOUT_SECS: u64 = 120;
const MAX_VERIFY_TIMEOUT_SECS: u64 = 1800;

/// Default retries if not specified.
pub(crate) const DEFAULT_RETRIES: u32 = 2;

/// Default per-attempt wall-clock cap (kept under 180s MCP client timeouts).
const DEFAULT_ATTEMPT_TIMEOUT_SECS: u64 = 150;
const MIN_ATTEMPT_TIMEOUT_SECS: u64 = 15;
const MAX_ATTEMPT_TIMEOUT_SECS: u64 = 600;

/// Max wait for HTTP response headers / model swap (e.g. NYX llama-server router reload)
/// and inter-chunk SSE stalls once tokens begin flowing.
const MAX_TTFT_TIMEOUT_SECS: u64 = 120;
const MAX_FIRST_CHUNK_TIMEOUT_SECS: u64 = 120;
const LOCAL_VRAM_CONTENTION_PREFILL_TIMEOUT_SECS: u64 = 45;
const MAX_CHUNK_STALL_SECS: u64 = 45;

/// Timeout for post-write auto-formatter/linter commands (seconds).
const POST_WRITE_TIMEOUT_SECS: u64 = 30;

/// Reasoning circuit-breaker thresholds when zero visible output has been emitted.
const NO_THINK_REASONING_ABORT_CHARS: usize = 3_600;
const REPETITIVE_LOOP_MIN_CHARS: usize = 6_000;
const THINK_BUDGET_MIN_CHARS: usize = 16_200;
const THINK_BUDGET_MAX_CHARS: usize = 24_000;
const CHARS_PER_TOKEN_EST: f64 = 3.6;

/// Verification output caps to avoid bloating retry prompts or orchestrator context.
pub(crate) const VERIFY_FAIL_HEAD_BYTES: usize = 1_024;
pub(crate) const VERIFY_FAIL_TAIL_BYTES: usize = 2_048;
const VERIFY_PASS_HEAD_BYTES: usize = 200;
const VERIFY_PASS_TAIL_BYTES: usize = 200;

/// Batch concurrency defaults.
pub const DEFAULT_BATCH_PARALLEL: usize = 6;
pub const MAX_BATCH_PARALLEL: usize = 16;

/// Returns `true` if the URL indicates a cloud endpoint.
fn is_cloud_url(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    if lower.starts_with("https://") {
        if lower.contains("127.0.0.1")
            || lower.contains("localhost")
            || lower.contains("::1")
            || lower.contains("10.")
            || lower.contains("172.16.")
            || lower.contains("192.168.")
            || lower.contains("100.")
        {
            return false;
        }
        return true;
    }
    false
}

/// Returns `true` for a single-GPU tunnel (e.g. Colab via trycloudflare) that should be
/// locked 1-at-a-time like a physical GPU node rather than fanned out concurrently.
fn is_single_gpu_tunnel_url(url: &str) -> bool {
    url.trim().to_ascii_lowercase().contains(".trycloudflare.com")
}

/// Returns `true` if the node name corresponds to a subscription CLI bridge.
fn is_cli_bridge_node(node: &str) -> bool {
    cli_bridge_kind(node).is_some()
}

/// Returns the `SubscriptionBridgeKind` for a CLI bridge node, if applicable.
pub(crate) fn cli_bridge_kind(node: &str) -> Option<SubscriptionBridgeKind> {
    match node {
        "claude-cli" => Some(SubscriptionBridgeKind::ClaudeCli),
        "codex-cli" => Some(SubscriptionBridgeKind::CodexCli),
        "antigravity-cli" => Some(SubscriptionBridgeKind::AntigravityCli),
        _ => None,
    }
}

/// UTF-8-safe head+tail truncation so error messages retain both the root cause and final summary.
pub(crate) fn truncate_head_tail(input: &str, head_bytes: usize, tail_bytes: usize) -> String {
    let max_total = head_bytes.saturating_add(tail_bytes);
    if input.len() <= max_total {
        return input.to_string();
    }
    let mut head_end = head_bytes.min(input.len());
    while head_end > 0 && !input.is_char_boundary(head_end) {
        head_end -= 1;
    }
    let mut tail_start = input.len().saturating_sub(tail_bytes);
    while tail_start < input.len() && !input.is_char_boundary(tail_start) {
        tail_start += 1;
    }
    if head_end >= tail_start {
        return input.to_string();
    }
    let omitted = tail_start.saturating_sub(head_end);
    format!(
        "{}\n... [{omitted} bytes omitted] ...\n{}",
        &input[..head_end],
        &input[tail_start..]
    )
}

/// Returns `true` for thinking-native models where flipping `no_think=true` automatically on
/// retries hurts completion rates (they either ignore `no_think` or need reasoning to emit code).
fn is_thinking_native_model(model: &str) -> bool {
    let lower = model.to_ascii_lowercase();
    lower.contains("kimi")
        || lower.contains("/k3")
        || lower.starts_with("k3")
        || lower.contains("qwen3.5")
        || lower.contains("qwen3.8")
        || lower.contains("gemma4")
        || lower.contains("deepseek-r1")
        || lower.contains("qwq")
}

/// Resolve an automatic non-fatal formatter command when `auto_format: true` is requested.
fn resolve_auto_format_cmd(workspace_root: &Path, target_path: &Path) -> Option<Vec<String>> {
    let ext = target_path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)?;
    let target_str = target_path.to_string_lossy().into_owned();
    match ext.as_str() {
        "py" | "pyi" => {
            let venv_ruff = workspace_root.join(".venv/bin/ruff");
            let ruff_bin = if venv_ruff.is_file() {
                venv_ruff.to_string_lossy().into_owned()
            } else {
                "ruff".to_string()
            };
            Some(vec![
                ruff_bin,
                "check".to_string(),
                "--fix".to_string(),
                target_str,
            ])
        }
        "rs" => Some(vec!["rustfmt".to_string(), target_str]),
        _ => None,
    }
}

/// Detect when `cargo test` or `pytest` exited 0 without actually executing any tests
/// (e.g. a new Rust module was never declared in `lib.rs` so `cargo test <filter>` matched 0).
fn detect_zero_tests_matched(cmd: &str, output: &str) -> bool {
    let cmd_l = cmd.to_ascii_lowercase();
    if cmd_l.contains("cargo test") {
        let mut saw_result = false;
        let mut total_passed = 0u64;
        for line in output.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("test result:") {
                saw_result = true;
                for token_pair in rest.split(';') {
                    let parts: Vec<&str> = token_pair.split_whitespace().collect();
                    if let Some(pos) = parts.iter().position(|&p| p == "passed")
                        && pos > 0
                        && let Ok(n) = parts[pos - 1].parse::<u64>()
                    {
                        total_passed += n;
                    }
                }
            }
        }
        return saw_result && total_passed == 0;
    }
    if cmd_l.contains("pytest") {
        let out_l = output.to_ascii_lowercase();
        return out_l.contains("collected 0 items") || out_l.contains("no tests ran");
    }
    false
}

/// Read a file, returning its content truncated to `MAX_FILE_BYTES`.
fn read_file_capped(path: &Path) -> String {
    match std::fs::read_to_string(path) {
        Ok(content) => {
            if content.len() > MAX_FILE_BYTES {
                let mut end = MAX_FILE_BYTES;
                while !content.is_char_boundary(end) {
                    end -= 1;
                }
                let mut truncated = content[..end].to_string();
                truncated.push_str("\n\n[... truncated ...]");
                truncated
            } else {
                content
            }
        }
        Err(_) => String::new(),
    }
}

/// Auto-scale default per-attempt timeout from measured node/model tok/s when the caller
/// did not pass an explicit `timeout_secs`. Slow LAN/ephemeral GPUs (`NYX`, `1070`, `colab`
/// at ~12-25 tok/s) automatically receive 240-300s while fast cloud nodes stay at 120s.
fn auto_attempt_timeout_secs(
    explicit: Option<u64>,
    is_cloud: bool,
    measured_tok_s: Option<f64>,
    max_tokens: u64,
) -> u64 {
    if let Some(t) = explicit {
        return t.clamp(MIN_ATTEMPT_TIMEOUT_SECS, MAX_ATTEMPT_TIMEOUT_SECS);
    }
    if let Some(tps) = measured_tok_s
        && tps.is_finite()
        && tps > 0.5
    {
        let est_gen_secs = (max_tokens.min(6_144) as f64) / tps + 45.0;
        if is_cloud && tps >= 80.0 {
            return (est_gen_secs.round() as u64).clamp(90, 150);
        }
        if tps < 35.0 {
            return (est_gen_secs.round() as u64).clamp(180, 300);
        }
        return (est_gen_secs.round() as u64).clamp(120, 240);
    }
    if is_cloud {
        120
    } else {
        DEFAULT_ATTEMPT_TIMEOUT_SECS
    }
}

/// Combines online local backend models, live remote/ephemeral/cloud nodes (including runtime
/// mutations in `effective_config()`), and logged-in official CLI subscription bridges.
/// Populates measured throughput (`bench_tok_s`) and prefers currently warm local GPU engines
/// over cold competing engines sharing `"local"`.
pub async fn collect_live_offers(state: &DaemonState) -> Vec<LiveModelOffer> {
    let mut offers: Vec<LiveModelOffer> = Vec::new();
    let eff_cfg = state.effective_config();

    // Load trailing-10m decode tok/s + historical coding eval tok/s for auto-timeout scaling.
    let (recent_node_tps, recent_model_tps) = {
        let since_ms = now_epoch_ms().saturating_sub(600_000);
        state
            .store
            .lock()
            .ok()
            .and_then(|s| s.recent_decode_tps_by_node_and_model(since_ms).ok())
            .unwrap_or_default()
    };
    let eval_tps_by_canon: HashMap<String, f64> = state
        .coding_evals_response()
        .summaries
        .into_iter()
        .filter(|s| s.avg_effective_tok_s > 0.5)
        .map(|s| {
            (
                murmur_core::canonical_model_key(&s.model_id),
                s.avg_effective_tok_s,
            )
        })
        .collect();
    let lookup_tps = |node: &str, model: &str| -> Option<f64> {
        let canon = murmur_core::canonical_model_key(model);
        recent_model_tps
            .get(&canon)
            .copied()
            .or_else(|| recent_node_tps.get(&node.to_ascii_lowercase()).copied())
            .or_else(|| eval_tps_by_canon.get(&canon).copied())
    };

    // Inspect currently Hot/Warm local GPU slots so auto-routing prefers the already-loaded
    // local engine (`strata` vs `unsloth` vs `ollama`) instead of triggering a VRAM swap.
    let warm_local_backends: HashSet<murmur_core::BackendKind> = {
        let guard = state.latest_snapshot.read().await;
        guard
            .as_ref()
            .map(|snap| {
                snap.slots
                    .iter()
                    .filter(|sl| {
                        sl.backend != murmur_core::BackendKind::Remote
                            && matches!(
                                sl.status,
                                murmur_core::SlotResidencyStatus::Hot
                                    | murmur_core::SlotResidencyStatus::Warm
                            )
                    })
                    .map(|sl| sl.backend)
                    .collect()
            })
            .unwrap_or_default()
    };

    // 1. Local backends from prober snapshot
    let local_snap = state.prober.probe_all(&eff_cfg, false).await;
    let local_backends = [
        (murmur_core::BackendKind::Ollama, "ollama"),
        (murmur_core::BackendKind::LmStudio, "lmstudio"),
        (murmur_core::BackendKind::LlamaServer, "llama_server"),
        (murmur_core::BackendKind::Vllm, "vllm"),
        (murmur_core::BackendKind::Sglang, "sglang"),
        (murmur_core::BackendKind::Mlx, "mlx"),
        (murmur_core::BackendKind::Unsloth, "unsloth"),
        (murmur_core::BackendKind::Strata, "strata"),
    ];
    for (backend, prefix) in local_backends {
        let probe = local_snap.probes.get(backend);
        if !probe.online {
            continue;
        }
        // If another local engine is currently Hot/Warm on the GPU, mark competing cold engines
        // `loaded: false` so auto-routing avoids unnecessary VRAM swaps.
        let is_warm = warm_local_backends.is_empty() || warm_local_backends.contains(&backend);
        for m in &probe.models {
            offers.push(LiveModelOffer {
                node: "local".to_string(),
                model: m.clone(),
                asked_model: format!("{prefix}/{m}"),
                is_cloud: false,
                ephemeral: false,
                loaded: is_warm,
                bench_tok_s: lookup_tps("local", m),
            });
        }
    }

    // 2. Remote / ephemeral / cloud nodes (using live effective_config so newly added or updated
    //    runtime nodes like angjelo-3090ti and refreshed Colab URLs are always visible).
    let remote_nodes = state.remote_prober.probe_all(&eff_cfg, false).await;
    for node in remote_nodes {
        if !node.online {
            continue;
        }
        let is_cloud = is_cloud_url(&node.url);
        for m in &node.models {
            if state.is_model_forbidden(&node.name, m) {
                continue;
            }
            offers.push(LiveModelOffer {
                node: node.name.clone(),
                model: m.clone(),
                asked_model: format!("{}/{m}", node.name),
                is_cloud,
                ephemeral: node.ephemeral,
                loaded: true,
                bench_tok_s: lookup_tps(&node.name, m),
            });
        }
    }

    // 3. Logged-in subscription CLI bridges
    let bridges = crate::cli_bridge::probe_subscription_bridges();
    for bridge in &bridges {
        if !bridge.logged_in {
            continue;
        }
        for model in &bridge.default_models {
            offers.push(LiveModelOffer {
                node: bridge.node_name.clone(),
                model: model.clone(),
                asked_model: model.clone(),
                is_cloud: true,
                ephemeral: false,
                loaded: true,
                bench_tok_s: None,
            });
        }
    }

    // Deduplicate by (node, asked_model) keeping first occurrence
    let mut seen = HashSet::new();
    offers.retain(|o| seen.insert((o.node.clone(), o.asked_model.clone())));
    offers
}

/// Loads SQLite priors & coding eval summaries from state and delegates to
/// `recommend_routes`.
pub async fn recommend_for_state(
    state: &DaemonState,
    task_type: TaskKind,
    routing_scope: RoutingScope,
    preferred_node: Option<&str>,
    preferred_model: Option<&str>,
) -> RouteRecommendationResponse {
    let offers = collect_live_offers(state).await;
    let priors = state.list_orch_profiles();
    let evals = state.coding_evals_response().summaries;

    recommend_routes(
        &offers,
        &priors,
        &evals,
        task_type,
        routing_scope,
        preferred_node,
        preferred_model,
    )
}

/// Orchestrates a single file synchronously (without background job tracking).
pub async fn run_orchestrate_file(
    state: Arc<DaemonState>,
    req: OrchestrateFileRequest,
) -> OrchestrateFileResponse {
    run_orchestrate_file_tracked(state, req, None).await
}

/// Orchestrates a single file, optionally updating live progress for `job_id`.
pub async fn run_orchestrate_file_tracked(
    state: Arc<DaemonState>,
    req: OrchestrateFileRequest,
    job_id: Option<String>,
) -> OrchestrateFileResponse {
    let start = Instant::now();

    let update_job = |node: &str,
                      model: &str,
                      attempt: u32,
                      phase: &str,
                      content_chars: usize,
                      reasoning_chars: usize| {
        if let Some(ref jid) = job_id {
            state.orchestrate_jobs.update_progress(
                jid,
                node,
                model,
                attempt,
                phase,
                content_chars,
                reasoning_chars,
            );
        }
    };

    update_job("", "", 0, "routing", 0, 0);

    let workspace_root = match resolve_workspace_root(&req.workspace, req.exact_workspace) {
        Ok(p) => p,
        Err(e) => {
            return error_file_response(req.target, start, e);
        }
    };

    let target_path = match resolve_jailed_path(&workspace_root, &req.target) {
        Ok(p) => p,
        Err(e) => {
            return error_file_response(req.target, start, e);
        }
    };

    let policy = state.get_workspace_policy(Some(&req.workspace));
    let has_explicit_pin = req
        .model
        .as_deref()
        .map(str::trim)
        .is_some_and(|m| !m.is_empty() && !m.eq_ignore_ascii_case("auto"))
        || req
            .node
            .as_deref()
            .map(str::trim)
            .is_some_and(|n| !n.is_empty() && !n.eq_ignore_ascii_case("auto"));

    // When a caller explicitly pins a model or node without passing `routing_scope`, widen to
    // `All` so an explicit remote/cloud pin (e.g. `colab/...`, `nous/...`, `angjelo-3090ti/...`)
    // is never silently dropped by a workspace's default `local_only` policy.
    let routing_scope = req.routing_scope.unwrap_or(if has_explicit_pin {
        RoutingScope::All
    } else {
        policy.routing_scope
    });

    let eff_cfg = state.effective_config();
    let eff_nodes = eff_cfg.effective_remote_nodes();
    // Auto-infer `node` from an explicit `<node>/<model>` prefix when `req.node` is omitted.
    let effective_node: Option<String> = req
        .node
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty() && !n.eq_ignore_ascii_case("auto"))
        .map(str::to_string)
        .or_else(|| {
            let model = req.model.as_deref()?.trim();
            resolve_remote_node(&eff_nodes, model).map(|(rn, _)| rn.name.clone())
        });

    let recommendation = recommend_for_state(
        &state,
        req.task_type,
        routing_scope,
        effective_node.as_deref(),
        req.model.as_deref(),
    )
    .await;

    let mut candidates = select_anti_thrash_per_node(&recommendation.candidates);

    // If an explicit model pin matched a configured remote node whose probe cache missed or is
    // still warming up, synthesize a direct candidate rather than falling back to bogus "default".
    if candidates.is_empty()
        && let Some(explicit_model) = req
            .model
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty() && !m.eq_ignore_ascii_case("auto"))
        && let Some((rn, stripped)) = resolve_remote_node(&eff_nodes, explicit_model)
    {
        candidates.push(RouteCandidate {
            node: rn.name.clone(),
            model: stripped.to_string(),
            asked_model: format!("{}/{stripped}", rn.name),
            is_cloud: is_cloud_url(&rn.url),
            ephemeral: rn.ephemeral,
            loaded: true,
            prior_score: 0.5,
            empirical_score: None,
            blended_score: 0.5,
            first_try_pass_rate: None,
            final_pass_rate: None,
            runs: 0,
            prefer_no_think: false,
            avg_tok_s: None,
            route_reason: "direct remote pin".to_string(),
        });
    }

    if let Some(ref node) = effective_node
        && let Some(pos) = candidates
            .iter()
            .position(|c| c.node.eq_ignore_ascii_case(node))
    {
        let exact = candidates.remove(pos);
        candidates.insert(0, exact);
    }
    if let Some(ref model) = req.model
        && let Some(pos) = candidates.iter().position(|c| {
            c.asked_model.eq_ignore_ascii_case(model) || c.model.eq_ignore_ascii_case(model)
        })
    {
        let exact = candidates.remove(pos);
        candidates.insert(0, exact);
    }

    if candidates.is_empty() {
        let requested_desc = match (req.node.as_deref(), req.model.as_deref()) {
            (Some(n), Some(m)) => format!("node='{n}', model='{m}'"),
            (None, Some(m)) => format!("model='{m}'"),
            (Some(n), None) => format!("node='{n}'"),
            (None, None) => format!("routing_scope='{}'", routing_scope.as_str()),
        };
        return error_file_response(
            req.target,
            start,
            format!("No online model matched {requested_desc}. Call list_fleet to inspect online nodes."),
        );
    }

    let target_is_new = !target_path.exists();
    let original_existing_bytes: Option<Vec<u8>> = if !target_is_new {
        std::fs::read(&target_path).ok()
    } else {
        None
    };
    let original_existing_content: Option<String> = original_existing_bytes
        .as_deref()
        .and_then(|b| std::str::from_utf8(b).ok())
        .map(str::to_string);
    let target_slice = req.target_lines;
    if target_slice.is_some() && original_existing_content.is_none() {
        return error_file_response(
            req.target,
            start,
            "target_lines requires an existing target file on disk".to_string(),
        );
    }
    let slice_sections: Option<(String, String)> = if let (Some([s_line, e_line]), Some(orig)) =
        (target_slice, &original_existing_content)
    {
        match build_line_slice_sections(orig, s_line, e_line) {
            Ok(pair) => Some(pair),
            Err(e) => return error_file_response(req.target, start, e),
        }
    } else {
        None
    };

    let use_patch_mode = target_slice.is_none()
        && req.edit_mode == OrchestrateEditMode::Patch
        && original_existing_content.is_some();

    // Never silently truncate the target file in the prompt: workers that receive half a file
    // drop bottom functions or refuse to edit. Enforce generous verbatim caps instead (skipped
    // when target_lines is active because only the header + target slice is sent).
    if target_slice.is_none()
        && let Some(ref orig) = original_existing_content
    {
        let cap = if use_patch_mode {
            MAX_PATCH_TARGET_FILE_BYTES
        } else {
            MAX_TARGET_FILE_BYTES
        };
        if orig.len() > cap {
            return error_file_response(
                req.target,
                start,
                format!(
                    "target file is {} bytes (exceeds {}-byte verbatim limit); split the file or use edit_mode='patch' / target_lines",
                    orig.len(),
                    cap
                ),
            );
        }
    }

    let base_system_prompt =
        build_system_prompt(&req, &workspace_root, use_patch_mode, target_slice);
    let base_user_prompt = build_user_prompt(
        &req,
        &workspace_root,
        original_existing_content.as_deref(),
        use_patch_mode,
        slice_sections.as_ref(),
        target_slice,
    );

    let max_attempts = (req.retries.unwrap_or(DEFAULT_RETRIES) + 1).min(MAX_ATTEMPTS);

    let mut history: Vec<OrchestrateAttemptSummary> = Vec::new();
    let mut final_ok = false;
    let mut final_node = String::new();
    let mut final_model = String::new();
    let mut final_verify_output = String::new();
    let mut final_error: Option<String> = None;
    let mut lines_written: usize = 0;
    let mut total_completion_tokens: u64 = 0;
    let mut evals = HashMap::new();
    let mut wrote_target = false;

    let verify_cmd = req
        .verify_cmd
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            if policy.gate_cmd.trim().is_empty() {
                None
            } else {
                Some(policy.gate_cmd.clone())
            }
        });
    let post_write_cmd = req
        .post_write_cmd
        .clone()
        .filter(|s| !s.trim().is_empty());

    emit_pulse(
        &state,
        &req,
        Some(format!("dispatch:{}", req.target)),
        Some(format!(
            "dispatching · {} across {} candidates",
            req.target,
            candidates.len()
        )),
    );

    let mut current_user_prompt = base_user_prompt.clone();
    let mut blacklisted_nodes: HashSet<String> = HashSet::new();
    let mut blacklisted_models: HashSet<(String, String)> = HashSet::new();
    let mut forced_no_think: HashSet<(String, String)> = HashSet::new();
    let mut allow_think_fallback: HashSet<(String, String)> = HashSet::new();
    let mut observed_reasoning: HashSet<(String, String)> = HashSet::new();
    let mut stall_counts: HashMap<(String, String), u32> = HashMap::new();
    let mut current_max_tokens = req.max_tokens.unwrap_or(4096);
    let mut rr_cursor: usize = 0;

    for attempt in 0..max_attempts {
        let Some(candidate_idx) = pick_next_candidate(
            &candidates,
            rr_cursor,
            &blacklisted_nodes,
            &blacklisted_models,
        ) else {
            if final_error.is_none() {
                final_error = Some("all candidate models failed or were blacklisted".to_string());
            }
            break;
        };
        rr_cursor = (candidate_idx + 1) % candidates.len();
        let candidate = &candidates[candidate_idx];

        let node = candidate.node.clone();
        let model = candidate.asked_model.clone();
        let model_key = (node.to_ascii_lowercase(), model.to_ascii_lowercase());
        // Respect explicit caller `no_think: false` strictly (never coerce false -> true).
        // For thinking-native models with omitted `no_think`, default to thinking enabled (`false`).
        let effective_no_think =
            if req.no_think == Some(false) || allow_think_fallback.contains(&model_key) {
                false
            } else if forced_no_think.contains(&model_key) {
                true
            } else {
            req.no_think.unwrap_or_else(|| {
                if is_thinking_native_model(&model) {
                    false
                } else {
                    candidate.prefer_no_think
                }
            })
        };

        let max_tokens = current_max_tokens;
        let attempt_timeout_secs = auto_attempt_timeout_secs(
            req.timeout_secs,
            candidate.is_cloud,
            candidate.avg_tok_s,
            max_tokens,
        );
        let system_prompt = if !effective_no_think && max_tokens <= 8192 {
            format!(
                "{base_system_prompt}\n\nKeep internal reasoning concise (<25% of token budget) so you always emit the complete final code block."
            )
        } else {
            base_system_prompt.clone()
        };

        update_job(&node, &model, attempt + 1, "streaming", 0, 0);
        emit_pulse(
            &state,
            &req,
            Some(format!("attempt:{node}:{model}")),
            Some(format!(
                "attempt {}/{} · {} on {node}/{model}",
                attempt + 1,
                max_attempts,
                req.target
            )),
        );

        let attempt_start = Instant::now();
        let call_result = if let Some(kind) = cli_bridge_kind(&node) {
            let (request_id, mut run) =
                CliWorkerRun::start(&state, &req, kind, &model, attempt + 1);
            let result = call_cli_bridge(
                kind,
                &model,
                &system_prompt,
                &current_user_prompt,
                CliBridge {
                    workspace: Some(&workspace_root),
                    account: None,
                    delegate_id: Some(&request_id),
                    timeout_secs: attempt_timeout_secs,
                    secrets_env: Some(&state.config.secrets_env_path),
                },
                |token, text| {
                    if let Some(chars) = run.observe(token, text) {
                        update_job(&node, &model, attempt + 1, "streaming", chars, 0);
                    }
                },
            )
            .await;
            run.complete(&result);
            result
                .map(|out| ModelCallResult {
                    content: out.content,
                    prompt_tokens: out.prompt_tokens,
                    completion_tokens: out.completion_tokens,
                    reasoning_chars: out.reasoning.chars().count(),
                    finish_reason: None,
                })
                .map_err(CallError::Transient)
        } else {
            call_loopback(
                &state,
                &node,
                &model,
                &system_prompt,
                &current_user_prompt,
                &req,
                attempt,
                max_tokens,
                effective_no_think,
                attempt_timeout_secs,
                job_id.as_deref(),
            )
            .await
        };

        let attempt_elapsed = attempt_start.elapsed().as_millis() as u64;

        match call_result {
            Ok(response) => {
                if response.reasoning_chars > 0 {
                    observed_reasoning.insert(model_key.clone());
                }
                total_completion_tokens += response.completion_tokens;

                // Never write truncated mid-function output when the backend hit max_tokens
                // (`finish_reason == "length"`): auto-bump max_tokens (up to 16384) and retry cleanly.
                if response
                    .finish_reason
                    .as_deref()
                    .is_some_and(|r| r.eq_ignore_ascii_case("length"))
                {
                    let err_msg = format!(
                        "output truncated at max_tokens={max_tokens} (finish_reason='length'); raise max_tokens or use edit_mode='patch' / target_lines"
                    );
                    history.push(OrchestrateAttemptSummary {
                        attempt: attempt + 1,
                        node: node.clone(),
                        model: model.clone(),
                        ok: false,
                        verify_passed: false,
                        elapsed_ms: attempt_elapsed,
                        prompt_tokens: response.prompt_tokens,
                        completion_tokens: response.completion_tokens,
                        effective_tok_s: tok_s(response.completion_tokens, attempt_elapsed),
                        error: Some(err_msg.clone()),
                    });
                    final_error = Some(err_msg);
                    final_node = node;
                    final_model = model;
                    if current_max_tokens < 16_384 {
                        current_max_tokens = (current_max_tokens.saturating_mul(2)).min(16_384);
                    } else {
                        blacklisted_models.insert(model_key);
                    }
                    continue;
                }

                let code_result: Result<String, String> =
                    if let Some([s_line, e_line]) = target_slice {
                        extract_non_empty_code(&response.content, req.markdown).and_then(|piece| {
                            if let Some(refusal) =
                                detect_refusal_prose(&response.content, &piece, req.markdown)
                            {
                                return Err(refusal);
                            }
                            let orig = original_existing_content.as_deref().unwrap_or("");
                            splice_line_slice(orig, s_line, e_line, &piece)
                        })
                    } else if use_patch_mode {
                        let orig = original_existing_content.as_deref().unwrap_or("");
                        apply_search_replace_blocks(orig, &response.content)
                    } else {
                        extract_non_empty_code(&response.content, req.markdown).and_then(|c| {
                            if let Some(refusal) =
                                detect_refusal_prose(&response.content, &c, req.markdown)
                            {
                                return Err(refusal);
                            }
                            if !req.allow_shrink
                                && let Some(ref orig) = original_existing_content
                                && let Some(refusal) = detect_destructive_stub_overwrite(orig, &c)
                            {
                                return Err(refusal);
                            }
                            Ok(c)
                        })
                    };

                let code = match code_result {
                    Ok(c) => c,
                    Err(err_msg) => {
                        history.push(OrchestrateAttemptSummary {
                            attempt: attempt + 1,
                            node: node.clone(),
                            model: model.clone(),
                            ok: false,
                            verify_passed: false,
                            elapsed_ms: attempt_elapsed,
                            prompt_tokens: response.prompt_tokens,
                            completion_tokens: response.completion_tokens,
                            effective_tok_s: tok_s(response.completion_tokens, attempt_elapsed),
                            error: Some(err_msg.clone()),
                        });
                        final_error = Some(err_msg.clone());
                        final_node = node;
                        final_model = model;
                        if err_msg == "model returned empty code output" {
                            if !effective_no_think
                                && req.no_think != Some(false)
                                && !is_thinking_native_model(&final_model)
                                && !observed_reasoning.contains(&model_key)
                                && !allow_think_fallback.contains(&model_key)
                            {
                                forced_no_think.insert(model_key);
                            } else {
                                blacklisted_models.insert(model_key);
                            }
                        } else {
                            // Patch mismatch, refusal prose, or destructive stub refusal: guide retry cleanly without touching disk!
                            current_user_prompt = format!(
                                "{base_user_prompt}\n\n# Previous attempt rejected (attempt {})\n{err_msg}\nFix this and try again.",
                                attempt + 1
                            );
                        }
                        continue;
                    }
                };
                if let Err(e) = write_atomic(&target_path, &code) {
                    let err_msg = format!("atomic write failed: {e}");
                    history.push(OrchestrateAttemptSummary {
                        attempt: attempt + 1,
                        node: node.clone(),
                        model: model.clone(),
                        ok: false,
                        verify_passed: false,
                        elapsed_ms: attempt_elapsed,
                        prompt_tokens: response.prompt_tokens,
                        completion_tokens: response.completion_tokens,
                        effective_tok_s: tok_s(response.completion_tokens, attempt_elapsed),
                        error: Some(err_msg.clone()),
                    });
                    final_error = Some(err_msg);
                    final_node = node;
                    final_model = model;
                    break;
                }
                wrote_target = true;
                lines_written = code.lines().count();

                // Optional non-fatal formatter / auto-fixer (explicit post_write_cmd or auto_format) BEFORE verify_cmd.
                if let Some(ref fmt_cmd) = post_write_cmd {
                    let _ = run_cmd_with_timeout(fmt_cmd, &workspace_root, POST_WRITE_TIMEOUT_SECS)
                        .await;
                    if let Ok(formatted) = std::fs::read_to_string(&target_path) {
                        lines_written = formatted.lines().count();
                    }
                } else if req.auto_format
                    && let Some(argv) = resolve_auto_format_cmd(&workspace_root, &target_path)
                    && let Some((prog, args)) = argv.split_first()
                {
                    let fut = Command::new(prog)
                        .args(args)
                        .current_dir(&workspace_root)
                        .output();
                    let _ = timeout(Duration::from_secs(POST_WRITE_TIMEOUT_SECS), fut).await;
                    if let Ok(formatted) = std::fs::read_to_string(&target_path) {
                        lines_written = formatted.lines().count();
                    }
                }

                let (mut verify_passed, mut verify_output) = if let Some(ref cmd) = verify_cmd {
                    update_job(&node, &model, attempt + 1, "verifying", code.len(), 0);
                    emit_pulse(
                        &state,
                        &req,
                        Some(format!("verify:{node}:{model}")),
                        Some(format!(
                            "verifying · {} via `{cmd}` on {node}/{model}",
                            req.target
                        )),
                    );
                    run_verify_cmd(cmd, &workspace_root, req.verify_timeout_secs).await
                } else {
                    (true, String::new())
                };

                let mut checked_by = verify_cmd.as_deref();
                if verify_passed
                    && let Some(ref cmd) = verify_cmd
                    && detect_zero_tests_matched(cmd, &verify_output)
                {
                    if req.require_nonzero_tests {
                        verify_passed = false;
                        verify_output.push_str(
                            "\nverify failed: test command exited 0 but matched 0 tests (require_nonzero_tests=true); check module declarations or test filter",
                        );
                    } else {
                        checked_by = None;
                        verify_output
                            .push_str("\n[warning: verify_cmd exited 0 but ran 0 matching tests]");
                    }
                }

                let (head, tail) = if verify_passed {
                    (VERIFY_PASS_HEAD_BYTES, VERIFY_PASS_TAIL_BYTES)
                } else {
                    (VERIFY_FAIL_HEAD_BYTES, VERIFY_FAIL_TAIL_BYTES)
                };
                final_verify_output = truncate_head_tail(verify_output.trim(), head, tail);
                final_error = (!verify_passed).then(|| format!("verify failed: {final_verify_output}"));
                final_node = node.clone();
                final_model = model.clone();
                let summary = OrchestrateAttemptSummary {
                    attempt: attempt + 1,
                    node: node.clone(),
                    model: model.clone(),
                    ok: true,
                    verify_passed: verify_passed && checked_by.is_some(),
                    elapsed_ms: attempt_elapsed,
                    prompt_tokens: response.prompt_tokens,
                    completion_tokens: response.completion_tokens,
                    effective_tok_s: tok_s(response.completion_tokens, attempt_elapsed),
                    error: final_error.clone(),
                };
                score_checked_attempt(&mut evals, &summary, checked_by, req.task_type, effective_no_think);
                history.push(summary);

                if verify_passed {
                    final_ok = true;
                    let label = if checked_by.is_some() { "verify PASS" } else { "written, unverified" };
                    emit_pulse(
                        &state,
                        &req,
                        Some(format!("verify:{node}:{model}")),
                        Some(format!("{label} · {} on {node}/{model}", req.target)),
                    );
                    break;
                }

                // Replace previous verification failure instead of stacking unbounded logs.
                current_user_prompt = format!(
                    "{base_user_prompt}\n\n# Previous verification failure (attempt {})\n{final_verify_output}\nFix all reported errors.",
                    attempt + 1
                );
                emit_pulse(
                    &state,
                    &req,
                    Some(format!("verify:{node}:{model}")),
                    Some(format!("verify FAIL · {} on {node}/{model}", req.target)),
                );
            }
            Err(err) => {
                let (pt, ct, err_msg) = match &err {
                    CallError::PermanentModel { status, msg } => {
                        if *status == 403 {
                            state.mark_model_forbidden(&node, &model);
                        }
                        blacklisted_models.insert(model_key.clone());
                        (0, 0, msg.clone())
                    }
                    CallError::NodeOffline(msg) => {
                        blacklisted_nodes.insert(node.to_ascii_lowercase());
                        (0, 0, msg.clone())
                    }
                    CallError::ReasoningBudgetExhausted {
                        msg,
                        prompt_tokens,
                        completion_tokens,
                    } => {
                        if effective_no_think {
                            // Backend ignored no_think (e.g. Ollama thinking GGUF): allow 1 retry
                            // with full thinking budget before blacklisting.
                            if !allow_think_fallback.contains(&model_key)
                                && !forced_no_think.contains(&model_key)
                            {
                                allow_think_fallback.insert(model_key.clone());
                            } else {
                                blacklisted_models.insert(model_key.clone());
                            }
                        } else if req.no_think != Some(false)
                            && !is_thinking_native_model(&model)
                            && !observed_reasoning.contains(&model_key)
                            && !forced_no_think.contains(&model_key)
                            && !allow_think_fallback.contains(&model_key)
                        {
                            forced_no_think.insert(model_key.clone());
                        } else {
                            blacklisted_models.insert(model_key.clone());
                        }
                        (*prompt_tokens, *completion_tokens, msg.clone())
                    }
                    CallError::StallOrTimeout {
                        msg,
                        prompt_tokens,
                        completion_tokens,
                        fail_fast,
                    } => {
                        let count = stall_counts.entry(model_key.clone()).or_insert(0);
                        *count += 1;
                        if *fail_fast || candidates.len() > 1 || *count >= 2 {
                            blacklisted_models.insert(model_key.clone());
                        }
                        (*prompt_tokens, *completion_tokens, msg.clone())
                    }
                    CallError::Transient(msg) => (0, 0, msg.clone()),
                };

                total_completion_tokens += ct;
                let summary_err = format!("call error: {err_msg}");
                history.push(OrchestrateAttemptSummary {
                    attempt: attempt + 1,
                    node: node.clone(),
                    model: model.clone(),
                    ok: false,
                    verify_passed: false,
                    elapsed_ms: attempt_elapsed,
                    prompt_tokens: pt,
                    completion_tokens: ct,
                    effective_tok_s: tok_s(ct, attempt_elapsed),
                    error: Some(summary_err.clone()),
                });
                final_error = Some(summary_err);
                final_node = node;
                final_model = model;
            }
        }
    }

    // Atomic rollback: if all attempts failed after modifying a pre-existing file, restore its
    // original bytes so failed runs never leave a working file corrupted on disk. A file the job
    // created itself is removed.
    let mut rolled_back = false;
    if !final_ok
        && req.rollback_on_fail
        && wrote_target
    {
        rolled_back = match original_existing_bytes {
            Some(ref orig_bytes) => write_atomic_bytes(&target_path, orig_bytes).is_ok(),
            None => target_is_new && std::fs::remove_file(&target_path).is_ok(),
        };
    }

    let elapsed_ms = start.elapsed().as_millis() as u64;
    let effective_tok_s = tok_s(total_completion_tokens, elapsed_ms);
    let attempt_1_pass = history
        .first()
        .map(|h| h.ok && h.verify_passed)
        .unwrap_or(false);

    for record in evals.into_values() {
        state.record_coding_eval(&record);
    }

    OrchestrateFileResponse {
        ok: final_ok,
        target: req.target,
        node: final_node,
        model: final_model,
        attempts: history.len() as u32,
        attempt_1_pass,
        final_pass: history.last().is_some_and(|h| h.verify_passed),
        lines_written,
        elapsed_ms,
        effective_tok_s,
        verify_output: final_verify_output,
        error: final_error,
        rolled_back,
        history,
    }
}

/// One score per model on each node in this job. Count only attempts that reached
/// a real check. Routing, transport and write failures remain in the job history.
fn score_checked_attempt(
    records: &mut HashMap<(String, String), CodingEvalRecord>,
    attempt: &OrchestrateAttemptSummary,
    command: Option<&str>,
    task: TaskKind,
    no_think: bool,
) {
    let Some(command) = command.filter(|cmd| !cmd.trim().is_empty()) else { return };
    if !attempt.ok || attempt.model.trim().is_empty() || attempt.model.eq_ignore_ascii_case("default") {
        return;
    }
    let key = (attempt.node.clone(), attempt.model.clone());
    let row = records.entry(key).or_insert_with_key(|(node, model)| CodingEvalRecord {
        node: node.clone(),
        model_id: model.clone(),
        backend: if is_cli_bridge_node(node) { "cli_bridge" } else { "loopback" }.into(),
        task_type: task.as_str().into(),
        attempt_1_pass: attempt.verify_passed,
        verify_cmd: command.into(),
        ..Default::default()
    });
    row.ts = chrono::Utc::now().to_rfc3339();
    row.no_think = no_think;
    row.attempts += 1;
    row.final_pass = attempt.verify_passed;
    row.elapsed_s += attempt.elapsed_ms as f64 / 1000.0;
    row.prompt_tokens += attempt.prompt_tokens;
    row.completion_tokens += attempt.completion_tokens;
    if row.elapsed_s > 0.0 {
        row.effective_tok_s = row.completion_tokens as f64 / row.elapsed_s;
    }
}

fn error_file_response(target: String, start: Instant, error: String) -> OrchestrateFileResponse {
    OrchestrateFileResponse {
        ok: false,
        target,
        node: String::new(),
        model: String::new(),
        attempts: 0,
        attempt_1_pass: false,
        final_pass: false,
        lines_written: 0,
        elapsed_ms: start.elapsed().as_millis() as u64,
        effective_tok_s: 0.0,
        verify_output: String::new(),
        error: Some(error),
        rolled_back: false,
        history: Vec::new(),
    }
}

/// Select the next non-blacklisted candidate starting at `cursor`.
fn pick_next_candidate(
    candidates: &[RouteCandidate],
    cursor: usize,
    blacklisted_nodes: &HashSet<String>,
    blacklisted_models: &HashSet<(String, String)>,
) -> Option<usize> {
    let n = candidates.len();
    for offset in 0..n {
        let idx = (cursor + offset) % n;
        let c = &candidates[idx];
        let node_l = c.node.to_ascii_lowercase();
        let model_l = c.asked_model.to_ascii_lowercase();
        if !blacklisted_nodes.contains(&node_l) && !blacklisted_models.contains(&(node_l, model_l)) {
            return Some(idx);
        }
    }
    None
}

/// Concurrency limiter for parallel batch orchestration:
/// - Caps total concurrent workers via a global semaphore (`max_parallel`).
/// - Serializes physical GPU / single-GPU tunnel nodes 1-at-a-time to prevent VRAM thrashing.
/// - Allows concurrent calls on multi-tenant cloud APIs (`nous`, `kimi`, CLI bridges).
pub struct BatchConcurrencyLimiter {
    semaphore: Arc<Semaphore>,
    node_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    /// Map of lowercase remote node name -> `should_serialize` (true for LAN/single-GPU tunnel, false for cloud APIs).
    remote_serialize_map: HashMap<String, bool>,
}

pub struct BatchTaskGuard {
    _permit: OwnedSemaphorePermit,
    _node_guard: Option<OwnedMutexGuard<()>>,
}

impl BatchConcurrencyLimiter {
    pub async fn from_state(state: &DaemonState, max_parallel: usize) -> Self {
        let eff_cfg = state.effective_config();
        let mut remote_serialize_map = HashMap::new();
        for rn in eff_cfg.effective_remote_nodes() {
            let serialize = !is_cloud_url(&rn.url) || is_single_gpu_tunnel_url(&rn.url);
            remote_serialize_map.insert(rn.name.to_ascii_lowercase(), serialize);
        }
        Self {
            semaphore: Arc::new(Semaphore::new(max_parallel.clamp(1, MAX_BATCH_PARALLEL))),
            node_locks: Mutex::new(HashMap::new()),
            remote_serialize_map,
        }
    }

    #[cfg(test)]
    fn for_test(max_parallel: usize, remote_serialize_map: HashMap<String, bool>) -> Self {
        Self {
            semaphore: Arc::new(Semaphore::new(max_parallel.clamp(1, MAX_BATCH_PARALLEL))),
            node_locks: Mutex::new(HashMap::new()),
            remote_serialize_map,
        }
    }

    /// Infer which physical node lock (if any) a batch task should acquire.
    /// Returns `None` for concurrent cloud APIs (`nous`, `kimi`, CLI bridges).
    pub fn infer_lock_key(&self, task: &OrchestrateFileRequest) -> Option<String> {
        let resolved_node = task
            .node
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty() && !n.eq_ignore_ascii_case("auto"))
            .map(|n| n.to_ascii_lowercase())
            .or_else(|| {
                let model = task.model.as_deref()?.trim();
                let (prefix, _) = model.split_once('/')?;
                let p_lower = prefix.trim().to_ascii_lowercase();
                if self.remote_serialize_map.contains_key(&p_lower) || is_cli_bridge_node(&p_lower)
                {
                    return Some(p_lower);
                }
                if matches!(
                    p_lower.as_str(),
                    "local"
                        | "ollama"
                        | "lmstudio"
                        | "llama_server"
                        | "vllm"
                        | "sglang"
                        | "mlx"
                        | "unsloth"
                        | "strata"
                ) {
                    return Some("local".to_string());
                }
                None
            });

        match resolved_node {
            Some(ref n) if is_cli_bridge_node(n) => None,
            Some(ref n) if n == "local" => Some("local".to_string()),
            Some(n) => {
                let should_serialize = self.remote_serialize_map.get(&n).copied().unwrap_or(true);
                if should_serialize { Some(n) } else { None }
            }
            None => {
                // Auto-routed cloud-only tasks don't need a local GPU mutex.
                if task.routing_scope == Some(RoutingScope::CloudOnly) {
                    None
                } else {
                    Some("local".to_string())
                }
            }
        }
    }

    pub async fn acquire_for_task(&self, task: &OrchestrateFileRequest) -> BatchTaskGuard {
        let permit = Arc::clone(&self.semaphore)
            .acquire_owned()
            .await
            .expect("batch semaphore closed");
        let node_guard = if let Some(lock_key) = self.infer_lock_key(task) {
            let mutex = {
                let mut map = self.node_locks.lock().await;
                map.entry(lock_key)
                    .or_insert_with(|| Arc::new(Mutex::new(())))
                    .clone()
            };
            Some(mutex.lock_owned().await)
        } else {
            None
        };
        BatchTaskGuard {
            _permit: permit,
            _node_guard: node_guard,
        }
    }
}

/// Dispatches tasks in parallel across physical nodes (1 per physical GPU, concurrent cloud).
/// Also registers every task in `state.orchestrate_jobs` so callers can inspect or cancel runs
/// even if a synchronous MCP client call times out.
pub async fn run_orchestrate_batch(
    state: Arc<DaemonState>,
    req: OrchestrateBatchRequest,
) -> OrchestrateBatchResponse {
    let workspace_default = req.workspace.clone();
    let (_job_ids, handles) = state
        .orchestrate_jobs
        .spawn_batch_jobs_with_handles(Arc::clone(&state), &req)
        .await;

    let mut results = Vec::with_capacity(handles.len());
    for handle in handles {
        match handle.await {
            Ok(resp) => results.push(resp),
            Err(e) => results.push(OrchestrateFileResponse {
                ok: false,
                target: String::new(),
                node: String::new(),
                model: String::new(),
                attempts: 0,
                attempt_1_pass: false,
                final_pass: false,
                lines_written: 0,
                elapsed_ms: 0,
                effective_tok_s: 0.0,
                verify_output: String::new(),
                error: Some(format!("task panicked: {e}")),
                rolled_back: false,
                history: Vec::new(),
            }),
        }
    }

    let passed = results.iter().filter(|r| r.ok).count();
    let failed = results.len() - passed;

    let (batch_verify_passed, batch_verify_output) =
        if let Some(cmd) = req.batch_verify_cmd.as_deref().map(str::trim).filter(|c| !c.is_empty())
        {
            match resolve_workspace_root(&workspace_default, req.exact_workspace) {
                Ok(root) => {
                    let (ok, out) = run_verify_cmd(cmd, &root, req.batch_verify_timeout_secs).await;
                    let capped = if ok {
                        truncate_head_tail(out.trim(), VERIFY_PASS_HEAD_BYTES, VERIFY_PASS_TAIL_BYTES)
                    } else {
                        truncate_head_tail(out.trim(), VERIFY_FAIL_HEAD_BYTES, VERIFY_FAIL_TAIL_BYTES)
                    };
                    (Some(ok), capped)
                }
                Err(e) => (Some(false), format!("invalid batch workspace: {e}")),
            }
        } else {
            (None, String::new())
        };

    OrchestrateBatchResponse {
        ok: failed == 0 && batch_verify_passed.unwrap_or(true),
        passed,
        failed,
        results,
        batch_verify_passed,
        batch_verify_output,
    }
}

fn tok_s(completion_tokens: u64, elapsed_ms: u64) -> f64 {
    if elapsed_ms == 0 {
        0.0
    } else {
        completion_tokens as f64 / (elapsed_ms as f64 / 1000.0)
    }
}

/// Build the system prompt for a coding task.
fn build_system_prompt(
    req: &OrchestrateFileRequest,
    workspace_root: &Path,
    use_patch_mode: bool,
    target_slice: Option<[usize; 2]>,
) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some([s_line, e_line]) = target_slice {
        parts.push(format!(
            "You are an expert software engineer. Edit ONLY lines {s_line}..={e_line} of the target file. Output ONLY the replacement code for that line range inside one fenced code block; untouched lines outside that range are preserved verbatim."
        ));
    } else if use_patch_mode {
        parts.push(
            "You are an expert software engineer. Emit ONLY surgical SEARCH/REPLACE patch blocks for the requested edits. Never rewrite unchanged code."
                .to_string(),
        );
    } else {
        parts.push(
            "You are an expert software engineer. Generate the complete requested file content without placeholders or omitted sections."
                .to_string(),
        );
    }

    if !req.spec.is_empty() {
        parts.push(format!("# Specification\n{}", req.spec));
    }

    for api_path in &req.api_from {
        if let Ok(jailed) = resolve_jailed_path(workspace_root, api_path) {
            let content = read_file_capped(&jailed);
            if !content.is_empty() {
                let sigs = extract_api_signatures(&jailed, &content, MAX_FILE_BYTES);
                if !sigs.is_empty() {
                    parts.push(format!("# API signatures from {api_path}\n{sigs}"));
                }
            }
        }
    }

    parts.join("\n\n")
}

/// Build the user prompt including context files and complete verbatim existing target content
/// (or header + target slice when `target_lines` is set).
fn build_user_prompt(
    req: &OrchestrateFileRequest,
    workspace_root: &Path,
    existing_target_content: Option<&str>,
    use_patch_mode: bool,
    slice_sections: Option<&(String, String)>,
    target_slice: Option<[usize; 2]>,
) -> String {
    let mut parts: Vec<String> = Vec::new();

    for ctx_path in &req.context_files {
        if let Ok(jailed) = resolve_jailed_path(workspace_root, ctx_path) {
            let content = read_file_capped(&jailed);
            if !content.is_empty() {
                parts.push(format!("# Context from {ctx_path}\n{content}"));
            }
        }
    }

    if let Some((header, slice_body)) = slice_sections {
        if !header.is_empty() {
            parts.push(format!(
                "# File header / imports from {} (read-only)\n{header}",
                req.target
            ));
        }
        parts.push(format!("# Target slice in {}\n{slice_body}", req.target));
    } else if let Some(content) = existing_target_content
        && !content.is_empty()
    {
        parts.push(format!("# Current file: {}\n{content}", req.target));
    }

    let task_instruction = match req.task_type {
        TaskKind::Code => "Write the code for the specified file.",
        TaskKind::Fix => "Fix the bugs in the specified file.",
        TaskKind::Test => "Write tests for the specified file.",
        TaskKind::Markdown => "Write documentation in Markdown.",
        TaskKind::Architecture => "Write an architecture document.",
        TaskKind::Security => "Write a security analysis.",
    };
    parts.push(format!("# Task\n{task_instruction}"));
    if let Some([s_line, e_line]) = target_slice {
        parts.push(format!(
            "Output ONLY the replacement lines for lines {s_line}..={e_line} inside a single fenced code block (do NOT repeat read-only header or context lines)."
        ));
    } else if use_patch_mode {
        parts.push(
            "Output ONLY one or more SEARCH/REPLACE blocks using exact verbatim lines from the current file:\n<<<<<<< SEARCH\n<exact existing lines>\n=======\n<replacement lines>\n>>>>>>> REPLACE"
                .to_string(),
        );
    } else {
        let mut output_hint = "Output the complete file content inside a single fenced code block with the appropriate language tag. Do not abbreviate or omit existing code.".to_string();
        if req.target.ends_with(".py")
            && matches!(req.task_type, TaskKind::Code | TaskKind::Fix)
            && !req.spec.contains("__main__")
        {
            output_hint.push_str(
                " Do not add example/demo `if __name__ == \"__main__\":` blocks unless requested.",
            );
        }
        parts.push(output_hint);
    }

    parts.join("\n\n")
}

struct ModelCallResult {
    content: String,
    prompt_tokens: u64,
    completion_tokens: u64,
    reasoning_chars: usize,
    finish_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CallError {
    PermanentModel {
        status: u16,
        msg: String,
    },
    NodeOffline(String),
    ReasoningBudgetExhausted {
        msg: String,
        prompt_tokens: u64,
        completion_tokens: u64,
    },
    StallOrTimeout {
        msg: String,
        prompt_tokens: u64,
        completion_tokens: u64,
        fail_fast: bool,
    },
    Transient(String),
}

fn parse_local_backend_prefix(model: &str) -> Option<murmur_core::BackendKind> {
    let (prefix, _) = model.split_once('/')?;
    match prefix.trim().to_ascii_lowercase().as_str() {
        "ollama" => Some(murmur_core::BackendKind::Ollama),
        "lmstudio" => Some(murmur_core::BackendKind::LmStudio),
        "llama-server" | "llama_server" => Some(murmur_core::BackendKind::LlamaServer),
        "vllm" => Some(murmur_core::BackendKind::Vllm),
        "sglang" => Some(murmur_core::BackendKind::Sglang),
        "mlx" => Some(murmur_core::BackendKind::Mlx),
        "unsloth" => Some(murmur_core::BackendKind::Unsloth),
        "strata" => Some(murmur_core::BackendKind::Strata),
        _ => None,
    }
}

/// Detects when a request targets a cold local GPU engine (`unsloth`, `ollama`, etc.) while
/// another local engine (`strata`, etc.) currently holds Hot/Warm VRAM on `"local"`.
fn local_engine_vram_contention_holder(
    snapshot: Option<&murmur_core::DashboardSnapshot>,
    node: &str,
    model: &str,
) -> Option<String> {
    if !node.eq_ignore_ascii_case("local") {
        return None;
    }
    let target_backend = parse_local_backend_prefix(model)?;
    let snap = snapshot?;
    let mut target_warm = false;
    let mut other_holders: Vec<String> = Vec::new();
    for sl in &snap.slots {
        if sl.backend == murmur_core::BackendKind::Remote
            || !matches!(
                sl.status,
                murmur_core::SlotResidencyStatus::Hot | murmur_core::SlotResidencyStatus::Warm
            )
        {
            continue;
        }
        if sl.backend == target_backend {
            target_warm = true;
        } else {
            let name = sl.backend.to_string();
            if !other_holders.contains(&name) {
                other_holders.push(name);
            }
        }
    }
    if target_warm || other_holders.is_empty() {
        None
    } else {
        other_holders.sort();
        Some(other_holders.join(", "))
    }
}

fn classify_http_status(status: reqwest::StatusCode, body: &str) -> CallError {
    let code = status.as_u16();
    let snippet = truncate_head_tail(body.trim(), 256, 256);
    let msg = format!("loopback returned {status}: {snippet}");
    match code {
        401 | 403 | 404 | 422 | 429 => CallError::PermanentModel { status: code, msg },
        502..=504 => CallError::NodeOffline(msg),
        _ => CallError::Transient(msg),
    }
}

/// Prefix `model` with `"{node}/"` when routing to a non-local node so Murmur's
/// gateway dispatches to that remote/cloud node instead of returning 404.
fn resolve_gateway_model(node: &str, model: &str) -> String {
    let trimmed_node = node.trim();
    if trimmed_node.is_empty() || trimmed_node.eq_ignore_ascii_case("local") {
        return model.to_string();
    }
    let prefix = format!("{trimmed_node}/");
    if model.len() >= prefix.len() && model[..prefix.len()].eq_ignore_ascii_case(&prefix) {
        model.to_string()
    } else {
        format!("{trimmed_node}/{model}")
    }
}

/// Build the JSON request body for Murmur's loopback `/v1/chat/completions`.
/// Always requests SSE streaming (`"stream": true`) so intermediate NAT/Cloudflare/Tailscale
/// connections stay active during long generations and Murmur Swarm displays live tok/s & peek.
fn build_loopback_body(
    node: &str,
    model: &str,
    system: &str,
    user: &str,
    max_tokens: u64,
    no_think: bool,
) -> serde_json::Value {
    let gateway_model = resolve_gateway_model(node, model);
    let mut body = serde_json::json!({
        "model": gateway_model,
        "messages": [
            {"role": "system", "content": system},
            {"role": "user", "content": user}
        ],
        "max_tokens": max_tokens,
        "stream": true,
        "no_think": no_think,
    });
    if no_think && let Some(obj) = body.as_object_mut() {
        obj.insert(
            "chat_template_kwargs".to_string(),
            serde_json::json!({ "enable_thinking": false }),
        );
    }
    body
}

/// Streaming accumulator tracking both visible output and reasoning tokens (structured fields +
/// inline `<think>...</think>` blocks) so runaway reasoning loops abort before burning `max_tokens`.
#[derive(Default)]
struct SseStreamTracker {
    content: String,
    visible_content_chars: usize,
    reasoning_chars: usize,
    reasoning_tail: String,
    in_inline_think: bool,
    tag_tail: String,
    prompt_tokens: u64,
    completion_tokens: u64,
    finish_reason: Option<String>,
    done: bool,
}

impl SseStreamTracker {
    fn push_reasoning(&mut self, text: &str) {
        self.reasoning_chars += text.len();
        self.reasoning_tail.push_str(text);
        const MAX_TAIL_BYTES: usize = 2_048;
        if self.reasoning_tail.len() > MAX_TAIL_BYTES {
            let mut start = self.reasoning_tail.len() - MAX_TAIL_BYTES;
            while start < self.reasoning_tail.len() && !self.reasoning_tail.is_char_boundary(start)
            {
                start += 1;
            }
            self.reasoning_tail.drain(..start);
        }
    }

    /// Detect degenerate repetitive reasoning loops (e.g. repeating the same sentence >=4x)
    /// without interrupting healthy multi-step planning.
    fn has_repetitive_reasoning_loop(&self) -> bool {
        if self.reasoning_chars < REPETITIVE_LOOP_MIN_CHARS || self.reasoning_tail.len() < 320 {
            return false;
        }
        // Sample non-whitespace 48-byte windows near the tail and count non-overlapping repeats.
        let tail = self.reasoning_tail.as_str();
        let bytes = tail.as_bytes();
        let win = 48usize;
        if bytes.len() < win * 4 {
            return false;
        }
        for offset in (0..bytes.len().saturating_sub(win * 4)).step_by(64) {
            if !tail.is_char_boundary(offset) || !tail.is_char_boundary(offset + win) {
                continue;
            }
            let needle = &tail[offset..offset + win];
            if needle.trim().len() < 16 {
                continue;
            }
            if tail.matches(needle).count() >= 4 {
                return true;
            }
        }
        false
    }

    fn push_content_piece(&mut self, piece: &str) {
        self.content.push_str(piece);
        self.visit_visible_content(piece, |_| {});
    }

    fn visit_visible_content(&mut self, piece: &str, mut visible: impl FnMut(&str)) {
        // Track inline `<think>...</think>` across chunk boundaries using a small rolling window.
        let mut combined = String::with_capacity(self.tag_tail.len() + piece.len());
        combined.push_str(&self.tag_tail);
        combined.push_str(piece);
        self.tag_tail.clear();

        let lower = combined.to_ascii_lowercase();
        let bytes = combined.as_bytes();
        let mut pos = 0usize;
        while pos < bytes.len() {
            if !self.in_inline_think {
                if let Some(rel) = lower[pos..].find("<think>") {
                    let seg = &combined[pos..pos + rel];
                    visible(seg);
                    self.visible_content_chars += seg.chars().filter(|c| !c.is_whitespace()).count();
                    self.in_inline_think = true;
                    pos += rel + "<think>".len();
                    continue;
                }
                // Hold trailing partial `<think` prefix across chunk boundary.
                let hold = trailing_tag_prefix_len(&lower[pos..], "<think>");
                let emit_end = bytes.len() - hold;
                let seg = &combined[pos..emit_end];
                visible(seg);
                self.visible_content_chars += seg.chars().filter(|c| !c.is_whitespace()).count();
                if hold > 0 {
                    self.tag_tail.push_str(&combined[emit_end..]);
                }
                break;
            } else {
                if let Some(rel) = lower[pos..].find("</think>") {
                    self.push_reasoning(&combined[pos..pos + rel]);
                    self.in_inline_think = false;
                    pos += rel + "</think>".len();
                    continue;
                }
                let hold = trailing_tag_prefix_len(&lower[pos..], "</think>");
                let emit_end = bytes.len() - hold;
                self.push_reasoning(&combined[pos..emit_end]);
                if hold > 0 {
                    self.tag_tail.push_str(&combined[emit_end..]);
                }
                break;
            }
        }
    }

    fn accumulate_sse_line(&mut self, line: &str) {
        let trimmed = line.trim();
        let Some(payload) = trimmed.strip_prefix("data:") else {
            return;
        };
        let payload = payload.trim();
        self.done |= payload == "[DONE]";
        if payload.is_empty() || payload == "[DONE]" {
            return;
        }
        let Ok(val) = serde_json::from_str::<serde_json::Value>(payload) else {
            return;
        };
        if let Some(choice) = val.get("choices").and_then(|c| c.get(0)) {
            if let Some(delta) = choice.get("delta") {
                if let Some(reas) = delta
                    .get("reasoning_content")
                    .or_else(|| delta.get("reasoning"))
                    .and_then(|r| r.as_str())
                {
                    self.push_reasoning(reas);
                }
                if let Some(piece) = delta.get("content").and_then(|c| c.as_str()) {
                    self.push_content_piece(piece);
                }
            } else if let Some(msg) = choice.get("message") {
                if let Some(reas) = msg
                    .get("reasoning_content")
                    .or_else(|| msg.get("reasoning"))
                    .and_then(|r| r.as_str())
                {
                    self.push_reasoning(reas);
                }
                if let Some(piece) = msg.get("content").and_then(|c| c.as_str()) {
                    self.push_content_piece(piece);
                }
            }
            if let Some(fr) = choice.get("finish_reason").and_then(|v| v.as_str())
                && !fr.is_empty()
            {
                self.finish_reason = Some(fr.to_string());
            }
        }
        if let Some(usage) = val.get("usage") {
            if let Some(pt) = usage.get("prompt_tokens").and_then(|v| v.as_u64())
                && pt > 0
            {
                self.prompt_tokens = pt;
            }
            if let Some(ct) = usage.get("completion_tokens").and_then(|v| v.as_u64())
                && ct > 0
            {
                self.completion_tokens = ct;
            }
        }
    }

    fn estimated_completion_tokens(&self) -> u64 {
        if self.completion_tokens > 0 {
            self.completion_tokens
        } else {
            let total_chars = self.content.len().max(self.reasoning_chars);
            if total_chars == 0 {
                0
            } else {
                ((total_chars as f64) / CHARS_PER_TOKEN_EST).ceil() as u64
            }
        }
    }

    fn check_reasoning_breaker(&self, no_think: bool, max_tokens: u64) -> Option<String> {
        if self.visible_content_chars > 0 {
            return None;
        }
        if no_think {
            if self.reasoning_chars >= NO_THINK_REASONING_ABORT_CHARS {
                return Some(format!(
                    "aborted runaway reasoning ({} chars reasoning, 0 chars output, no_think=true)",
                    self.reasoning_chars
                ));
            }
            return None;
        }
        // In thinking mode: abort early on genuine repetitive thought loops (>=6000 chars),
        // while allowing healthy non-repetitive planning up to 16,200..=24,000 chars.
        if self.has_repetitive_reasoning_loop() {
            return Some(format!(
                "aborted runaway reasoning repetitive loop ({} chars reasoning, 0 chars output, no_think=false)",
                self.reasoning_chars
            ));
        }
        let scaled = (((max_tokens.saturating_mul(75) / 100) as f64) * CHARS_PER_TOKEN_EST) as usize;
        let threshold_chars = scaled.clamp(THINK_BUDGET_MIN_CHARS, THINK_BUDGET_MAX_CHARS);
        if self.reasoning_chars >= threshold_chars {
            Some(format!(
                "aborted runaway reasoning ({} chars reasoning, 0 chars output, no_think=false)",
                self.reasoning_chars
            ))
        } else {
            None
        }
    }
}

fn trailing_tag_prefix_len(s: &str, tag: &str) -> usize {
    let max_k = s.len().min(tag.len().saturating_sub(1));
    for k in (1..=max_k).rev() {
        if s.ends_with(&tag[..k]) {
            return k;
        }
    }
    0
}

/// Parse a non-streaming JSON response (or fallback SSE payload) into `ModelCallResult`.
fn parse_loopback_text_response(text: &str) -> Result<ModelCallResult, String> {
    if text.lines().any(|l| l.trim_start().starts_with("data:")) {
        let mut tracker = SseStreamTracker::default();
        for line in text.lines() {
            tracker.accumulate_sse_line(line);
        }
        let completion_tokens = tracker.estimated_completion_tokens();
        return Ok(ModelCallResult {
            content: tracker.content,
            prompt_tokens: tracker.prompt_tokens,
            completion_tokens,
            reasoning_chars: tracker.reasoning_chars,
            finish_reason: tracker.finish_reason,
        });
    }

    let json: serde_json::Value =
        serde_json::from_str(text).map_err(|e| format!("invalid JSON from loopback: {e}"))?;

    let content = json["choices"][0]["message"]["content"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let reasoning_chars = json["choices"][0]["message"]["reasoning_content"]
        .as_str()
        .or_else(|| json["choices"][0]["message"]["reasoning"].as_str())
        .map(str::len)
        .unwrap_or(0);
    let finish_reason = json["choices"][0]["finish_reason"]
        .as_str()
        .map(str::to_string);
    let prompt_tokens = json["usage"]["prompt_tokens"].as_u64().unwrap_or(0);
    let completion_tokens = json["usage"]["completion_tokens"].as_u64().unwrap_or(0);

    Ok(ModelCallResult {
        content,
        prompt_tokens,
        completion_tokens,
        reasoning_chars,
        finish_reason,
    })
}

/// Strip fences/`<think>` blocks and reject empty output so the retry/failover loop continues.
fn extract_non_empty_code(raw_content: &str, markdown: bool) -> Result<String, String> {
    let cleaned = extract_code_from_response(raw_content, markdown);
    if cleaned.trim().is_empty() {
        Err("model returned empty code output".to_string())
    } else {
        Ok(cleaned)
    }
}

/// Call Murmur's loopback `/v1/chat/completions` endpoint with TTFT, inter-chunk stall,
/// total attempt deadline, and live reasoning-runaway circuit breaking.
#[allow(clippy::too_many_arguments)]
async fn call_loopback(
    state: &DaemonState,
    node: &str,
    model: &str,
    system: &str,
    user: &str,
    req: &OrchestrateFileRequest,
    attempt: u32,
    max_tokens: u64,
    no_think: bool,
    attempt_timeout_secs: u64,
    job_id: Option<&str>,
) -> Result<ModelCallResult, CallError> {
    let body = build_loopback_body(node, model, system, user, max_tokens, no_think);

    let url = format!("http://127.0.0.1:{}/v1/chat/completions", state.config.port);
    let orch_name =
        state.resolve_workspace_orchestrator(&req.workspace, req.orchestrator.as_deref());
    let mut rb = state.client.post(&url).json(&body);
    rb = with_sanitized_header(
        rb,
        reqwest::header::HeaderName::from_static(MURMUR_HDR_ORCHESTRATOR),
        &orch_name,
        128,
    );
    // The owner can be a parent chat while file edits run in a linked checkout.
    let (_, display_folder) = murmur_core::split_orchestrator_id(&orch_name);
    rb = with_sanitized_header(
        rb,
        reqwest::header::HeaderName::from_static(MURMUR_HDR_WORKSPACE),
        display_folder.as_deref().unwrap_or(&req.workspace),
        512,
    );
    if let Some(ref agent) = req.agent_name {
        rb = with_sanitized_header(
            rb,
            reqwest::header::HeaderName::from_static(MURMUR_HDR_AGENT),
            agent,
            128,
        );
    }
    rb = with_sanitized_header(
        rb,
        reqwest::header::HeaderName::from_static(MURMUR_HDR_TASK),
        &req.target,
        256,
    );
    rb = with_sanitized_header(
        rb,
        reqwest::header::HeaderName::from_static(MURMUR_HDR_GOAL),
        &req.spec,
        512,
    );
    rb = with_sanitized_header(
        rb,
        reqwest::header::HeaderName::from_static(MURMUR_HDR_REASON),
        &format!("orchestrate:{node}"),
        256,
    );
    rb = with_sanitized_header(
        rb,
        reqwest::header::HeaderName::from_static(MURMUR_HDR_ATTEMPT),
        &(attempt + 1).to_string(),
        16,
    );
    if let Some(ref parent) = req.parent_request_id {
        rb = with_sanitized_header(
            rb,
            reqwest::header::HeaderName::from_static(MURMUR_HDR_PARENT),
            parent,
            128,
        );
    }

    let vram_holder = {
        let guard = state.latest_snapshot.read().await;
        local_engine_vram_contention_holder(guard.as_ref(), node, model)
    };

    let attempt_start = Instant::now();
    let deadline = attempt_start + Duration::from_secs(attempt_timeout_secs);
    let ttft_cap_secs = if vram_holder.is_some() {
        LOCAL_VRAM_CONTENTION_PREFILL_TIMEOUT_SECS
    } else {
        MAX_TTFT_TIMEOUT_SECS
    };
    let ttft_wait = Duration::from_secs(ttft_cap_secs.min(attempt_timeout_secs));
    let mut resp = match timeout(ttft_wait, rb.send()).await {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => {
            if e.is_connect() {
                return Err(CallError::NodeOffline(format!(
                    "loopback connect failed: {e}"
                )));
            }
            return Err(CallError::Transient(format!("loopback request failed: {e}")));
        }
        Err(_) => {
            let (msg, fail_fast) = if let Some(ref holder) = vram_holder {
                (
                    format!(
                        "local engine VRAM contention timeout after {}s waiting for headers (VRAM currently held by {holder}); route to warm engine `{holder}` or unload it first",
                        ttft_wait.as_secs()
                    ),
                    true,
                )
            } else {
                (
                    format!(
                        "TTFT timed out after {}s waiting for headers",
                        ttft_wait.as_secs()
                    ),
                    false,
                )
            };
            return Err(CallError::StallOrTimeout {
                msg,
                prompt_tokens: 0,
                completion_tokens: 0,
                fail_fast,
            });
        }
    };

    let status = resp.status();
    if !status.is_success() {
        let text = resp
            .text()
            .await
            .unwrap_or_else(|e| format!("failed reading error body: {e}"));
        return Err(classify_http_status(status, &text));
    }

    let is_sse = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.to_ascii_lowercase().contains("text/event-stream"));

    if is_sse {
        let mut tracker = SseStreamTracker::default();
        let mut pending: Vec<u8> = Vec::new();
        let mut last_progress_push = Instant::now();
        let mut received_first_data = false;

        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                let ct = tracker.estimated_completion_tokens();
                let tps = tok_s(ct, attempt_start.elapsed().as_millis() as u64);
                let msg = if ct > 0 {
                    format!(
                        "attempt timed out after {attempt_timeout_secs}s while streaming ({ct} tokens, {tps:.1} tok/s); increase timeout_secs or use edit_mode='patch'/target_lines"
                    )
                } else {
                    format!("attempt exceeded {attempt_timeout_secs}s wall-clock timeout (0 tokens)")
                };
                return Err(CallError::StallOrTimeout {
                    msg,
                    prompt_tokens: tracker.prompt_tokens,
                    completion_tokens: ct,
                    fail_fast: false,
                });
            }
            // Before the first real SSE data line arrives (e.g. while NYX llama-server loads a
            // swapped GGUF into VRAM/GTT), allow a wider first-chunk window; when a competing
            // local engine already holds GPU VRAM, fail fast at 45s instead of hanging 188s.
            let first_chunk_cap_secs = if vram_holder.is_some() {
                LOCAL_VRAM_CONTENTION_PREFILL_TIMEOUT_SECS
            } else {
                MAX_FIRST_CHUNK_TIMEOUT_SECS
            };
            let stall_secs = if received_first_data {
                MAX_CHUNK_STALL_SECS.min(attempt_timeout_secs)
            } else {
                first_chunk_cap_secs.min(attempt_timeout_secs)
            };
            let stall_limit = Duration::from_secs(stall_secs.max(1));
            let hit_wall_clock = remaining <= stall_limit;
            let chunk_wait = remaining.min(stall_limit);
            let chunk_opt = match timeout(chunk_wait, resp.chunk()).await {
                Ok(Ok(opt)) => opt,
                Ok(Err(e)) => {
                    return Err(CallError::Transient(format!(
                        "failed reading loopback SSE chunk: {e}"
                    )));
                }
                Err(_) => {
                    let ct = tracker.estimated_completion_tokens();
                    let tps = tok_s(ct, attempt_start.elapsed().as_millis() as u64);
                    let mut fail_fast = false;
                    let msg = if hit_wall_clock {
                        if ct > 0 {
                            format!(
                                "attempt timed out after {attempt_timeout_secs}s while streaming ({ct} tokens, {tps:.1} tok/s); increase timeout_secs or use edit_mode='patch'/target_lines"
                            )
                        } else {
                            format!(
                                "attempt exceeded {attempt_timeout_secs}s wall-clock timeout (0 tokens)"
                            )
                        }
                    } else if received_first_data {
                        format!(
                            "SSE stream stalled for {stall_secs}s without chunks (after {ct} tokens)"
                        )
                    } else if let Some(ref holder) = vram_holder {
                        fail_fast = true;
                        format!(
                            "local engine VRAM contention timeout after {stall_secs}s in prefill (VRAM currently held by {holder}); route to warm engine `{holder}` or unload it first"
                        )
                    } else {
                        format!(
                            "timed out waiting {stall_secs}s for first SSE token (model load/prefill)"
                        )
                    };
                    return Err(CallError::StallOrTimeout {
                        msg,
                        prompt_tokens: tracker.prompt_tokens,
                        completion_tokens: ct,
                        fail_fast,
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
                if !received_first_data && line.trim_start().starts_with("data:") {
                    received_first_data = true;
                }
                tracker.accumulate_sse_line(&line);
                if let Some(reason) = tracker.check_reasoning_breaker(no_think, max_tokens) {
                    return Err(CallError::ReasoningBudgetExhausted {
                        msg: reason,
                        prompt_tokens: tracker.prompt_tokens,
                        completion_tokens: tracker.estimated_completion_tokens(),
                    });
                }
            }

            if let Some(jid) = job_id
                && last_progress_push.elapsed() >= Duration::from_millis(800)
            {
                last_progress_push = Instant::now();
                let phase = if tracker.visible_content_chars > 0 {
                    "streaming"
                } else if tracker.reasoning_chars > 0 {
                    "thinking"
                } else {
                    "prefill"
                };
                state.orchestrate_jobs.update_progress(
                    jid,
                    node,
                    model,
                    attempt + 1,
                    phase,
                    tracker.visible_content_chars,
                    tracker.reasoning_chars,
                );
            }
        }
        if !pending.is_empty() {
            let line = String::from_utf8_lossy(&pending);
            tracker.accumulate_sse_line(&line);
        }
        // Servers end an answer with a finish reason, [DONE] or both. Never write half a file.
        if !tracker.done && tracker.finish_reason.is_none() {
            return Err(CallError::Transient("the answer broke off before it was finished".into()));
        }
        let completion_tokens = tracker.estimated_completion_tokens();
        return Ok(ModelCallResult {
            content: tracker.content,
            prompt_tokens: tracker.prompt_tokens,
            completion_tokens,
            reasoning_chars: tracker.reasoning_chars,
            finish_reason: tracker.finish_reason,
        });
    }

    let remaining = deadline.saturating_duration_since(Instant::now());
    let text = match timeout(remaining.max(Duration::from_secs(1)), resp.text()).await {
        Ok(Ok(t)) => t,
        Ok(Err(e)) => {
            return Err(CallError::Transient(format!(
                "failed to read loopback response body: {e}"
            )));
        }
        Err(_) => {
            return Err(CallError::StallOrTimeout {
                msg: format!("response body timed out after {attempt_timeout_secs}s"),
                prompt_tokens: 0,
                completion_tokens: 0,
                fail_fast: false,
            });
        }
    };
    parse_loopback_text_response(&text).map_err(CallError::Transient)
}

/// One attempt per file, including parallel batch entries and retries. Publish the
/// dispatch before spawning so even the first vendor hook can resolve its owner.
struct CliWorkerRun {
    guard: SwarmRunGuard,
    filter: SseStreamTracker,
}

impl CliWorkerRun {
    fn start(
        state: &Arc<DaemonState>,
        req: &OrchestrateFileRequest,
        kind: SubscriptionBridgeKind,
        model: &str,
        attempt: u32,
    ) -> (String, Self) {
        let node = kind.node_name();
        let id = format!("cli-{}", state.next_request_id());
        let guard = SwarmRunGuard::new(
            Arc::clone(state),
            id.clone(),
            id.clone(),
            node.into(),
            model.into(),
            None,
            Instant::now(),
        );
        let ts_ms = now_epoch_ms();
        state.record_swarm_event(SwarmEvent::Dispatch {
            ts_ms,
            request_id: id.clone(),
            correlation_id: Some(id.clone()),
            parent_request_id: req.parent_request_id.clone(),
            orchestrator: state
                .resolve_workspace_orchestrator(&req.workspace, req.orchestrator.as_deref()),
            agent_name: req.agent_name.clone(),
            node: node.into(),
            backend: BackendKind::Remote,
            model: model.into(),
            asked_model: format!("{node}/{model}"),
            task_type: Some("subagent".into()),
            peer_access: None,
            route_reason: Some(format!("orchestrate:{node}")),
            attempt: Some(attempt),
            prompt_preview: String::new(),
            system_preview: None,
            stream: true,
            trace_id: None,
            span_id: None,
        });
        // Show the task the user gave us, excluding assembled files and CLI instructions.
        crate::hooks::local_prompt(state, &id, ts_ms, &req.spec);
        (id, Self { guard, filter: SseStreamTracker::default() })
    }

    fn observe(&mut self, token: SwarmTokenKind, text: &str) -> Option<usize> {
        if token != SwarmTokenKind::Output || text.is_empty() {
            return None;
        }
        // Some CLIs put inline reasoning in the output channel, even across chunks.
        let before = self.filter.visible_content_chars;
        self.filter.visit_visible_content(text, |piece| {
            self.guard.record_token(token, piece, 0.0);
        });
        let after = self.filter.visible_content_chars;
        (after > before).then_some(after)
    }

    // Consume the guard once. Dropping the future earlier reports cancellation.
    fn complete(mut self, result: &Result<CliBridgeResult, String>) {
        if !self.filter.in_inline_think && !self.filter.tag_tail.is_empty() {
            self.guard.record_token(SwarmTokenKind::Output, &self.filter.tag_tail, 0.0);
        }
        match result {
            Ok(out) => {
                self.guard.set_status(200);
                self.guard.set_usage(Some(out.prompt_tokens), Some(out.completion_tokens), None);
            }
            // CLI diagnostics may include the original prompt or private tool input.
            Err(_) => self.guard.set_error(Some(500), "CLI worker failed"),
        }
    }
}

/// Call a logged-in subscription CLI bridge.
pub(crate) async fn call_cli_bridge(
    kind: SubscriptionBridgeKind,
    model: &str,
    system: &str,
    user: &str,
    bridge: CliBridge<'_>,
    on_event: impl FnMut(murmur_core::SwarmTokenKind, &str),
) -> Result<CliBridgeResult, String> {
    let out = bridge
        .run_cli_bridge_prompt(kind, Some(model), (!system.is_empty()).then_some(system), user, on_event)
        .await?;
    if !out.ok {
        return Err(out.error.unwrap_or_else(|| format!("{} failed", kind.display_name())));
    }
    Ok(out)
}

/// Write raw `bytes` to `target_path` atomically via a temp sibling + rename.
fn write_atomic_bytes(target_path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = target_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp_name = format!(
        ".{}.{}.tmp",
        target_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file"),
        std::process::id()
    );
    let tmp_path: PathBuf = target_path.with_file_name(tmp_name);
    std::fs::write(&tmp_path, bytes)?;
    std::fs::rename(&tmp_path, target_path)?;
    Ok(())
}

/// Write `content` to `target_path` atomically via a temp sibling + rename.
fn write_atomic(target_path: &Path, content: &str) -> std::io::Result<()> {
    write_atomic_bytes(target_path, content.as_bytes())
}

/// Kills a shell command and everything it started, unless it finished first. Dropping it covers
/// both timeouts and cancelled jobs.
#[cfg(unix)]
pub(crate) struct KillGroup(pub(crate) Option<rustix::process::Pid>);

#[cfg(unix)]
impl Drop for KillGroup {
    fn drop(&mut self) {
        if let Some(group) = self.0 {
            let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
        }
    }
}

/// Run a shell command inside `workspace_root` with timeout.
pub(crate) async fn run_cmd_with_timeout(
    cmd: &str,
    workspace_root: &Path,
    timeout_secs: u64,
) -> (bool, String) {
    let mut command = Command::new("sh");
    command
        .arg("-c")
        .arg(cmd)
        .current_dir(workspace_root)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
    let child = match command.spawn() {
        Ok(child) => child,
        Err(e) => return (false, format!("failed to spawn command: {e}")),
    };
    #[cfg(unix)]
    let mut group = KillGroup(
        child
            .id()
            .and_then(|id| rustix::process::Pid::from_raw(id as i32)),
    );

    let result = timeout(Duration::from_secs(timeout_secs), child.wait_with_output()).await;
    #[cfg(unix)]
    if result.is_ok() {
        group.0 = None;
    }
    match result {
        Ok(Ok(output)) => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            let mut combined = String::new();
            if !stdout.is_empty() {
                combined.push_str(&stdout);
            }
            if !stderr.is_empty() {
                if !combined.is_empty() && !combined.ends_with('\n') {
                    combined.push('\n');
                }
                combined.push_str(&stderr);
            }
            (output.status.success(), combined)
        }
        Ok(Err(e)) => (false, format!("failed to run command: {e}")),
        Err(_) => (false, format!("command timed out after {timeout_secs}s")),
    }
}

/// Run a verification shell command inside `workspace_root` with timeout.
pub(crate) async fn run_verify_cmd(
    cmd: &str,
    workspace_root: &Path,
    timeout_secs: Option<u64>,
) -> (bool, String) {
    let limit = timeout_secs
        .unwrap_or(VERIFY_TIMEOUT_SECS)
        .clamp(1, MAX_VERIFY_TIMEOUT_SECS);
    run_cmd_with_timeout(cmd, workspace_root, limit).await
}

/// Emit an `OrchestratorPulse` swarm event for UI telemetry.
fn emit_pulse(
    state: &DaemonState,
    req: &OrchestrateFileRequest,
    active_task: Option<String>,
    detail: Option<String>,
) {
    let orchestrator =
        state.resolve_workspace_orchestrator(&req.workspace, req.orchestrator.as_deref());
    state.record_swarm_event(SwarmEvent::OrchestratorPulse {
        ts_ms: now_epoch_ms(),
        orchestrator,
        goal: None,
        status: "running".to_string(),
        active_task,
        detail,
        session_id: req.session_id.clone(),
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checked_attempt(attempt: u32, node: &str, model: &str, passed: bool) -> OrchestrateAttemptSummary {
        OrchestrateAttemptSummary {
            attempt,
            node: node.into(),
            model: model.into(),
            ok: true,
            verify_passed: passed,
            elapsed_ms: 1000,
            prompt_tokens: 50,
            completion_tokens: 10,
            effective_tok_s: 10.0,
            error: None,
        }
    }

    #[test]
    fn unchecked_writes_and_failed_calls_are_not_coding_scores() {
        let mut scores = HashMap::new();
        let mut attempt = checked_attempt(1, "local", "small", true);
        for cmd in [None, Some("   ")] {
            score_checked_attempt(&mut scores, &attempt, cmd, TaskKind::Fix, false);
        }
        attempt.ok = false;
        score_checked_attempt(&mut scores, &attempt, Some("check"), TaskKind::Fix, false);
        let unknown = checked_attempt(2, "codex-cli", "default", true);
        score_checked_attempt(&mut scores, &unknown, Some("check"), TaskKind::Fix, false);
        assert!(scores.is_empty());
    }

    #[test]
    fn verified_retries_and_fallbacks_have_independent_scores() {
        let mut scores = HashMap::new();
        let history = [
            checked_attempt(1, "one", "small", false),
            checked_attempt(2, "two", "small", false),
            checked_attempt(3, "one", "small", false),
            checked_attempt(4, "one", "large", true),
        ];
        for attempt in &history {
            score_checked_attempt(&mut scores, attempt, Some("check"), TaskKind::Fix, attempt.attempt == 3);
        }
        assert_eq!(scores.len(), 3);
        let retried = &scores[&("one".into(), "small".into())];
        assert_eq!(retried.attempts, 2);
        assert!(!retried.attempt_1_pass && !retried.final_pass && retried.no_think);
        assert_eq!((retried.prompt_tokens, retried.completion_tokens), (100, 20));
        assert_eq!((retried.elapsed_s, retried.effective_tok_s), (2.0, 10.0));
        let other = &scores[&("two".into(), "small".into())];
        assert_eq!(other.attempts, 1);
        assert!(!other.final_pass && !other.no_think);
        let winner = &scores[&("one".into(), "large".into())];
        assert_eq!(winner.attempts, 1);
        assert!(winner.attempt_1_pass && winner.final_pass);
        assert_eq!((winner.prompt_tokens, winner.completion_tokens), (50, 10));
        assert_eq!(winner.verify_cmd, "check");

        let mut scores = HashMap::new();
        let retry = checked_attempt(2, "one", "small", true);
        for attempt in [&history[0], &retry] {
            score_checked_attempt(&mut scores, attempt, Some("check"), TaskKind::Fix, false);
        }
        let recovered = &scores[&("one".into(), "small".into())];
        assert_eq!(recovered.attempts, 2);
        assert!(!recovered.attempt_1_pass && recovered.final_pass);
    }

    fn cli_worker_fixture() -> (Arc<DaemonState>, OrchestrateFileRequest) {
        use murmur_core::{AppConfig, TelemetryCollector, TelemetryStore};

        let state = Arc::new(DaemonState::new(
            AppConfig::default(),
            TelemetryStore::open_in_memory().unwrap(),
            TelemetryCollector::new(),
        ));
        let req = OrchestrateFileRequest {
            workspace: "/work/Murmur".into(),
            orchestrator: Some("Codex".into()),
            agent_name: Some("reviewer".into()),
            parent_request_id: Some("parent".into()),
            spec: "private spec".into(),
            ..Default::default()
        };
        (state, req)
    }

    #[test]
    fn cli_worker_attaches_parallel_attempts_and_streams_public_output_once() {
        let (state, req) = cli_worker_fixture();
        let kind = SubscriptionBridgeKind::AntigravityCli;
        let (id, mut first) = CliWorkerRun::start(&state, &req, kind, "gemini", 1);
        let (other_id, _other) = CliWorkerRun::start(&state, &req, kind, "gemini", 2);
        assert_ne!(id, other_id);
        let open = state.open_cli_run(&id, kind.node_name()).unwrap();
        assert_eq!(
            open.orchestrator,
            state.resolve_workspace_orchestrator(&req.workspace, Some("Codex"))
        );
        assert_eq!(open.parent_request_id, req.parent_request_id);
        assert_eq!(open.agent_name, req.agent_name);
        assert_eq!(open.task_type.as_deref(), Some("subagent"));
        assert_eq!(open.attempt, Some(1));
        assert!(open.prompt_preview.is_empty() && open.system_preview.is_none());
        // Opening the desktop mid-run recovers the original assignment, even without a live subscriber.
        let preview = || state.owner_swarm_snapshot().runs.into_iter()
            .find(|r| r.request_id == id).unwrap().prompt_preview;
        assert_eq!(preview(), req.spec);
        assert!(state.swarm_snapshot().runs.iter().all(|r| r.prompt_preview.is_empty()));

        assert_eq!(first.observe(SwarmTokenKind::Thinking, "private"), None);
        assert_eq!(first.observe(SwarmTokenKind::ToolCall, "private"), None);
        assert_eq!(first.observe(SwarmTokenKind::Output, "<thi"), None);
        assert_eq!(first.observe(SwarmTokenKind::Output, "nk>private</th"), None);
        assert_eq!(first.observe(SwarmTokenKind::Output, "ink>café"), Some(4));
        let live = state.open_cli_run(&id, kind.node_name()).unwrap();
        assert_eq!(live.output_preview, "café");
        assert!(live.thinking_preview.is_empty() && live.tool_preview.is_empty());
        first.complete(&Ok(CliBridgeResult {
            ok: true,
            content: "café".into(),
            reasoning: "private".into(),
            prompt_tokens: 12,
            completion_tokens: 5,
            error: None,
        }));
        assert!(state.open_cli_run(&id, kind.node_name()).is_none());
        let done = state
            .swarm_snapshot()
            .runs
            .into_iter()
            .find(|r| r.request_id == id)
            .unwrap();
        assert_eq!(done.status_code, 200);
        assert_eq!(done.output_preview, "café");
        assert!(preview().is_empty());
        assert_eq!((done.prompt_tokens, done.completion_tokens), (12, 5));
        let other = state.open_cli_run(&other_id, kind.node_name()).unwrap();
        assert_eq!(other.attempt, Some(2));
        assert!(other.output_preview.is_empty());
    }

    #[test]
    fn cli_worker_failure_and_cancellation_close_once_without_diagnostics() {
        let (state, req) = cli_worker_fixture();
        let mut rx = state.events_tx.subscribe();
        let kind = SubscriptionBridgeKind::CodexCli;
        let (id, failed) = CliWorkerRun::start(&state, &req, kind, "model", 1);
        failed.complete(&Err("private diagnostics".into()));
        let (other_id, cancelled) = CliWorkerRun::start(&state, &req, kind, "model", 2);
        drop(cancelled);

        let mut closed = Vec::new();
        while let Ok(event) = rx.try_recv() {
            if let murmur_core::StreamEvent::Swarm {
                event: SwarmEvent::Complete { request_id, ok, error, .. },
            } = event
            {
                assert!(!ok);
                closed.push((request_id, error.unwrap()));
            }
        }
        assert_eq!(closed, vec![
            (id, "CLI worker failed".to_owned()),
            (other_id, "request cancelled".to_owned()),
        ]);
    }

    #[tokio::test]
    async fn test_run_verify_cmd_pass_and_fail() {
        let dir = std::env::temp_dir();
        let (ok, out) = run_verify_cmd("echo hello-verify", &dir, None).await;
        assert!(ok);
        assert!(out.contains("hello-verify"));

        let (ok2, out2) = run_verify_cmd("echo bad-verify >&2; exit 2", &dir, None).await;
        assert!(!ok2);
        assert!(out2.contains("bad-verify"));
        let (ok3, out3) = run_verify_cmd("sleep 5", &dir, Some(1)).await;
        assert!(!ok3);
        assert_eq!(out3, "command timed out after 1s");
    }

    #[tokio::test]
    async fn timed_out_commands_stop_with_their_children() {
        let dir = std::env::temp_dir().join(format!("murmur_timeout_{}", now_epoch_ms()));
        std::fs::create_dir_all(&dir).unwrap();
        // The subshell stands in for a test program started by the command.
        let (ok, out) = run_cmd_with_timeout("(sleep 2; touch survived); true", &dir, 1).await;
        assert!(!ok);
        assert_eq!(out, "command timed out after 1s");
        tokio::time::sleep(Duration::from_millis(1800)).await;
        assert!(!dir.join("survived").exists(), "the command kept running");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn test_is_cloud_url() {
        assert!(!is_cloud_url("http://127.0.0.1:8080"));
        assert!(!is_cloud_url("https://localhost:8443"));
        assert!(!is_cloud_url("https://192.168.1.10:8080"));
        assert!(!is_cloud_url("https://100.91.142.4:11434"));
        assert!(is_cloud_url("https://api.example.com/v1"));
        assert!(is_single_gpu_tunnel_url(
            "https://wage-aviation-python-earn.trycloudflare.com"
        ));
    }

    #[test]
    fn test_cli_bridge_helpers() {
        assert!(is_cli_bridge_node("claude-cli"));
        assert!(is_cli_bridge_node("codex-cli"));
        assert_eq!(cli_bridge_kind("antigravity-cli"), Some(SubscriptionBridgeKind::AntigravityCli));
        assert!(!is_cli_bridge_node("ananke"));
        assert!(matches!(
            cli_bridge_kind("claude-cli"),
            Some(SubscriptionBridgeKind::ClaudeCli)
        ));
        assert!(matches!(
            cli_bridge_kind("codex-cli"),
            Some(SubscriptionBridgeKind::CodexCli)
        ));
        assert!(cli_bridge_kind("nyx").is_none());
    }

    #[test]
    fn test_build_prompts_include_spec_and_task() {
        let req = OrchestrateFileRequest {
            workspace: "/tmp".to_string(),
            target: "src/lib.rs".to_string(),
            spec: "Add greet helper".to_string(),
            task_type: TaskKind::Code,
            ..Default::default()
        };
        let root = std::env::temp_dir();
        let sys = build_system_prompt(&req, &root, false, None);
        let usr = build_user_prompt(&req, &root, None, false, None, None);
        assert!(sys.contains("Add greet helper"));
        assert!(usr.contains("Write the code for the specified file."));

        let sys_patch = build_system_prompt(&req, &root, true, None);
        let usr_patch = build_user_prompt(&req, &root, Some("fn old() {}\n"), true, None, None);
        assert!(sys_patch.contains("SEARCH/REPLACE"));
        assert!(usr_patch.contains("<<<<<<< SEARCH"));
        assert!(usr_patch.contains("fn old() {}"));
    }

    #[test]
    fn test_anti_thrash_node_locking_per_node_map() {
        let mut map: HashMap<String, Arc<Mutex<()>>> = HashMap::new();
        let a1 = map
            .entry("node-a".to_string())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone();
        let a2 = map
            .entry("node-a".to_string())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone();
        let b1 = map
            .entry("node-b".to_string())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone();
        assert!(Arc::ptr_eq(&a1, &a2));
        assert!(!Arc::ptr_eq(&a1, &b1));
    }

    #[test]
    fn test_batch_limiter_infers_nodes_and_allows_cloud_concurrency() {
        let mut remote_map = HashMap::new();
        remote_map.insert("nyx".to_string(), true);
        remote_map.insert("angjelo-3090ti".to_string(), true);
        remote_map.insert("1070".to_string(), true);
        remote_map.insert("colab".to_string(), true);
        remote_map.insert("nous".to_string(), false);
        remote_map.insert("kimi".to_string(), false);
        let limiter = BatchConcurrencyLimiter::for_test(8, remote_map);

        let mk = |node: Option<&str>, model: Option<&str>| OrchestrateFileRequest {
            node: node.map(str::to_string),
            model: model.map(str::to_string),
            ..Default::default()
        };

        assert_eq!(
            limiter.infer_lock_key(&mk(None, Some("NYX/ornith"))),
            Some("nyx".to_string())
        );
        assert_eq!(
            limiter.infer_lock_key(&mk(None, Some("angjelo-3090ti/qwen3.8-27b-coder390:latest"))),
            Some("angjelo-3090ti".to_string())
        );
        assert_eq!(
            limiter.infer_lock_key(&mk(None, Some("colab/Qwen3.8-27B-Coder390"))),
            Some("colab".to_string())
        );
        assert_eq!(
            limiter.infer_lock_key(&mk(None, Some("unsloth/Ornith-1.5-35B-A3B"))),
            Some("local".to_string())
        );
        // Cloud APIs run concurrently with no per-node 1-at-a-time mutex!
        assert_eq!(
            limiter.infer_lock_key(&mk(None, Some("nous/~anthropic/claude-haiku-latest"))),
            None
        );
        assert_eq!(
            limiter.infer_lock_key(&mk(None, Some("kimi/k3.2-flash"))),
            None
        );
        assert_eq!(limiter.infer_lock_key(&mk(Some("claude-cli"), None)), None);
    }

    #[test]
    fn test_resolve_gateway_model_prefixing() {
        assert_eq!(
            resolve_gateway_model("nous", "deepseek/deepseek-v4-flash"),
            "nous/deepseek/deepseek-v4-flash"
        );
        assert_eq!(
            resolve_gateway_model("nous", "nous/deepseek/deepseek-v4-flash"),
            "nous/deepseek/deepseek-v4-flash"
        );
        assert_eq!(
            resolve_gateway_model("NOUS", "nous/deepseek/deepseek-v4-flash"),
            "nous/deepseek/deepseek-v4-flash"
        );
        assert_eq!(
            resolve_gateway_model("local", "qwen3-coder"),
            "qwen3-coder"
        );
        assert_eq!(
            resolve_gateway_model("LOCAL", "ollama/qwen3-coder"),
            "ollama/qwen3-coder"
        );
    }

    #[test]
    fn test_build_loopback_body_no_think_kwargs() {
        let with_no_think =
            build_loopback_body("nous", "deepseek/deepseek-v4-flash", "sys", "usr", 512, true);
        assert_eq!(with_no_think["model"], "nous/deepseek/deepseek-v4-flash");
        assert_eq!(with_no_think["stream"], true);
        assert_eq!(with_no_think["no_think"], true);
        assert_eq!(
            with_no_think["chat_template_kwargs"]["enable_thinking"],
            false
        );

        let with_think = build_loopback_body("local", "qwen3-coder", "sys", "usr", 512, false);
        assert_eq!(with_think["model"], "qwen3-coder");
        assert_eq!(with_think["stream"], true);
        assert_eq!(with_think["no_think"], false);
        assert!(with_think.get("chat_template_kwargs").is_none());
    }

    #[test]
    fn test_parse_loopback_sse_and_json_responses() {
        let sse = concat!(
            ": keepalive\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"fn hi() \"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"{ println!(\\\"ok\\\"); }\"}}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":42,\"completion_tokens\":9}}\n\n",
            "data: [DONE]\n"
        );
        let parsed = parse_loopback_text_response(sse).unwrap();
        assert_eq!(parsed.content, "fn hi() { println!(\"ok\"); }");
        assert_eq!(parsed.prompt_tokens, 42);
        assert_eq!(parsed.completion_tokens, 9);

        let json = r#"{"choices":[{"message":{"content":"plain json"}}],"usage":{"prompt_tokens":10,"completion_tokens":3}}"#;
        let parsed_json = parse_loopback_text_response(json).unwrap();
        assert_eq!(parsed_json.content, "plain json");
        assert_eq!(parsed_json.prompt_tokens, 10);
        assert_eq!(parsed_json.completion_tokens, 3);
    }

    #[test]
    fn test_sse_reasoning_circuit_breaker_structured_and_inline() {
        // 1. Structured delta.reasoning_content runaway under no_think=true aborts at 3600 chars
        let mut t = SseStreamTracker::default();
        let big = "r".repeat(3700);
        t.accumulate_sse_line(&format!(
            "data: {{\"choices\":[{{\"delta\":{{\"reasoning_content\":\"{big}\"}}}}]}}"
        ));
        assert_eq!(t.visible_content_chars, 0);
        assert!(t.check_reasoning_breaker(true, 4096).is_some());

        // 2. Once visible output begins, breaker does NOT fire
        t.accumulate_sse_line(r#"data: {"choices":[{"delta":{"content":"fn main() {}"}}]}"#);
        assert!(t.visible_content_chars > 0);
        assert!(t.check_reasoning_breaker(true, 4096).is_none());

        // 3. Inline <think> split across chunks: repetitive loop aborts at >=6000 chars,
        //    while non-repetitive 12,000-char planning stays allowed under thinking mode!
        let mut t2 = SseStreamTracker::default();
        t2.push_content_piece("<thi");
        t2.push_content_piece("nk>");
        t2.push_content_piece(&"x".repeat(7_000));
        assert_eq!(t2.visible_content_chars, 0);
        let loop_reason = t2.check_reasoning_breaker(false, 4096).unwrap();
        assert!(loop_reason.contains("repetitive loop"), "{loop_reason}");
        t2.push_content_piece("</thi");
        t2.push_content_piece("nk>pub fn ok() {}");
        assert!(t2.visible_content_chars > 0);
        assert!(t2.check_reasoning_breaker(false, 4096).is_none());

        // 4. Non-repetitive 13,000-char planning does NOT abort prematurely when no_think=false
        let mut t3 = SseStreamTracker::default();
        let mut diverse = String::new();
        for i in 0..220 {
            diverse.push_str(&format!(
                "Step {i:03}: analyze symbol_{i} dependency graph and edge case {}.\n",
                i * 17
            ));
        }
        assert!(diverse.len() > 12_000 && diverse.len() < THINK_BUDGET_MIN_CHARS);
        t3.push_reasoning(&diverse);
        assert!(
            t3.check_reasoning_breaker(false, 4096).is_none(),
            "healthy non-repetitive planning must not abort before 16,200 chars"
        );
    }

    #[test]
    fn test_pick_next_candidate_respects_blacklists() {
        let mk = |node: &str, model: &str| RouteCandidate {
            node: node.to_string(),
            model: model.to_string(),
            asked_model: model.to_string(),
            is_cloud: false,
            ephemeral: false,
            loaded: true,
            prior_score: 0.8,
            empirical_score: None,
            blended_score: 0.8,
            first_try_pass_rate: None,
            final_pass_rate: None,
            runs: 0,
            prefer_no_think: false,
            avg_tok_s: None,
            route_reason: String::new(),
        };
        let cands = vec![mk("kimi", "kimi/bad"), mk("nyx", "nyx/ok")];
        let mut bl_nodes = HashSet::new();
        let mut bl_models = HashSet::new();
        bl_models.insert(("kimi".to_string(), "kimi/bad".to_string()));
        assert_eq!(pick_next_candidate(&cands, 0, &bl_nodes, &bl_models), Some(1));
        bl_nodes.insert("nyx".to_string());
        assert_eq!(pick_next_candidate(&cands, 0, &bl_nodes, &bl_models), None);
    }

    #[test]
    fn test_truncate_head_tail_utf8_safe() {
        let s = format!("{}€{}", "a".repeat(600), "b".repeat(600));
        let out = truncate_head_tail(&s, 200, 200);
        assert!(out.contains("bytes omitted"));
        assert!(out.len() < 460);
    }

    #[test]
    fn test_extract_non_empty_code_empty_fails() {
        assert_eq!(
            extract_non_empty_code("", false),
            Err("model returned empty code output".to_string())
        );
        assert_eq!(
            extract_non_empty_code("   \n\t  ", false),
            Err("model returned empty code output".to_string())
        );
        assert_eq!(
            extract_non_empty_code("<think>still thinking...</think>\n", false),
            Err("model returned empty code output".to_string())
        );
        let ok = extract_non_empty_code("```rust\npub fn hi() {}\n```", false).unwrap();
        assert_eq!(ok.trim(), "pub fn hi() {}");
    }

    #[test]
    fn test_is_thinking_native_model() {
        assert!(is_thinking_native_model("kimi/k3.2-flash"));
        assert!(is_thinking_native_model("kimi/kimi-for-coding"));
        assert!(is_thinking_native_model(
            "angjelo-3090ti/qwen3.8-27b-coder390:latest"
        ));
        assert!(is_thinking_native_model("1070/qwen3.5:9b"));
        assert!(is_thinking_native_model("1070/gemma4:e4b"));
        assert!(!is_thinking_native_model("unsloth/Ornith-1.5-35B-A3B"));
        assert!(!is_thinking_native_model("NYX/gemma-4-26B-A4B-it"));
    }

    #[test]
    fn test_detect_zero_tests_matched() {
        let cargo_zero = "running 0 tests\ntest result: ok. 0 passed; 0 failed; 0 ignored; 195 filtered out; finished in 0.00s\n";
        assert!(detect_zero_tests_matched("cargo test -p arena-runner foo", cargo_zero));

        let cargo_nonzero = "running 3 tests\ntest result: ok. 3 passed; 0 failed; 0 ignored; 0 filtered out;\n";
        assert!(!detect_zero_tests_matched("cargo test -p arena-runner foo", cargo_nonzero));

        assert!(detect_zero_tests_matched("pytest -k missing", "collected 0 items\nno tests ran in 0.01s"));
        assert!(!detect_zero_tests_matched("echo ok", cargo_zero));
    }

    #[test]
    fn test_resolve_auto_format_cmd_and_py_main_hint() {
        let root = std::env::temp_dir();
        let py = root.join("sample.py");
        let py_cmd = resolve_auto_format_cmd(&root, &py).expect("py formatter");
        assert!(py_cmd[0].ends_with("ruff"));
        assert_eq!(&py_cmd[1..3], &["check", "--fix"]);

        let rs = root.join("sample.rs");
        let rs_cmd = resolve_auto_format_cmd(&root, &rs).expect("rs formatter");
        assert_eq!(rs_cmd[0], "rustfmt");

        assert!(resolve_auto_format_cmd(&root, &root.join("README.md")).is_none());

        let req = OrchestrateFileRequest {
            workspace: "/tmp".to_string(),
            target: "mod.py".to_string(),
            spec: "Implement helper".to_string(),
            task_type: TaskKind::Code,
            ..Default::default()
        };
        let usr = build_user_prompt(&req, &root, None, false, None, None);
        assert!(usr.contains("__main__"));
    }

    #[test]
    fn test_auto_attempt_timeout_secs_scales_by_speed() {
        // Explicit override always wins (clamped 15..=600)
        assert_eq!(auto_attempt_timeout_secs(Some(240), true, Some(200.0), 4096), 240);
        // Fast cloud model (nous ~220 tok/s) -> concise 90-120s timeout
        let fast_cloud = auto_attempt_timeout_secs(None, true, Some(220.0), 4096);
        assert!((90..=150).contains(&fast_cloud), "fast_cloud={fast_cloud}");
        // Slow LAN GPU (NYX ~18 tok/s) -> auto-scaled ~240-300s (no 150s cliff!)
        let nyx = auto_attempt_timeout_secs(None, false, Some(18.0), 4096);
        assert!((220..=300).contains(&nyx), "nyx={nyx}");
        // Throttled Colab (~10 tok/s) -> capped at 300s
        let colab = auto_attempt_timeout_secs(None, true, Some(10.0), 4096);
        assert_eq!(colab, 300);
    }

    #[test]
    fn test_local_engine_vram_contention_holder_detects_cold_competing_engine() {
        let mut collector = murmur_core::TelemetryCollector::new();
        let host = collector.host_profile().clone();
        let hardware = collector.sample();
        let headroom = murmur_core::MemoryHeadroom::from_hardware(&hardware);
        let snap = murmur_core::DashboardSnapshot {
            ts_epoch: 1_700_000_000.0,
            host,
            hardware,
            headroom,
            inference: murmur_core::InferenceMetrics::default(),
            wake_lock: murmur_core::WakeLockStatus {
                mode: murmur_core::WakeLockMode::Off,
                active: false,
                inhibitor_who: String::new(),
                error: None,
            },
            backends: std::collections::BTreeMap::new(),
            slots: vec![murmur_core::ModelSlotInfo {
                id: "qwen4-35b-a3b-ultra".to_string(),
                display_name: "qwen4-35b-a3b-ultra".to_string(),
                backend: murmur_core::BackendKind::Strata,
                status: murmur_core::SlotResidencyStatus::Warm,
                vram_gb: 22.0,
                size_gb: 22.0,
                context_length: Some(65536),
                decode_tps: 75.0,
                prefill_tps: 400.0,
                active_requests: 0,
                node: None,
                ephemeral: false,
            }],
            models: Vec::new(),
            remote_nodes: Vec::new(),
            local_engines: Vec::new(),
        };

        // Cold unsloth while strata holds VRAM -> flags "strata"
        assert_eq!(
            local_engine_vram_contention_holder(Some(&snap), "local", "unsloth/Ornith-1.5-35B-A3B"),
            Some("strata".to_string())
        );
        // Warm strata itself -> no contention
        assert_eq!(
            local_engine_vram_contention_holder(Some(&snap), "local", "strata/qwen4-35b-a3b-ultra"),
            None
        );
        // Remote node -> never flagged for local GPU contention
        assert_eq!(
            local_engine_vram_contention_holder(Some(&snap), "NYX", "unsloth/Ornith-1.5-35B-A3B"),
            None
        );
    }
}
