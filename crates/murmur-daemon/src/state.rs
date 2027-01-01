#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock as StdRwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use murmur_core::{
    AppConfig, BackendKind, CodingEvalRecord, CodingEvalsResponse, DashboardSnapshot,
    HardwareSnapshot, HostProfile, InferenceMetrics, LlmSpanRecord, MemoryHeadroom,
    ModelCapabilityPrior, ModelProfileEntry, ModelRegistry, OrchestratorMode,
    OrchestratorModeUpdateRequest, ProfileSetRequest, RemoteNode, RoutingScope,
    ScheduledTaskRecord, StreamEvent, SwarmEvent, SwarmOrchestratorState, SwarmPhase,
    SwarmRunSummary, SwarmSnapshotResponse, SwarmTokenKind, TaskOrbState, TaskTriggerKind,
    TelemetryCollector, TelemetryStore, WorkspacePolicy, aggregate_coding_evals_with_profiles,
    compose_orchestrator_id, compute_next_run_ms, load_model_profiles, split_orchestrator_id,
    truncate_utf8,
};
use tokio::sync::{RwLock, broadcast, mpsc, watch};
use tracing::{info, warn};

use crate::backends::{
    BackendProber, ProbeSnapshot, RemoteNodeProber, build_remote_unified_models,
};
use crate::wakelock::WakeLockManager;

/// Clean gateway User-Agent sent on all outbound upstream requests so caller-side HTTP
/// client signatures (e.g. `Python-urllib/3.12`) are never forwarded to cloud WAFs.
pub const GATEWAY_USER_AGENT: &str = concat!("murmur-gateway/", env!("CARGO_PKG_VERSION"));

const EVENT_CHANNEL_CAPACITY: usize = 1024;
const SAMPLE_INTERVAL: Duration = Duration::from_secs(1);
const ROLLUP_INTERVAL_TICKS: u64 = 60;
const PRUNE_INTERVAL_TICKS: u64 = 3600;
const TPS_IDLE_TIMEOUT: Duration = Duration::from_secs(4);
const TPS_SLIDING_WINDOW: Duration = Duration::from_secs(2);
const TPS_MIN_SPAN_SECS: f64 = 0.04;
const TPS_MAX_WINDOW_SAMPLES: usize = 1024;
const TPS_MAX_SANITY_CAP: f64 = 2000.0;
const BYTES_PER_TOKEN_ESTIMATE: f64 = 3.6;
const HIVE_MAX_RUNS: usize = 64;
const HIVE_TERMINAL_TTL_MS: i64 = 120_000;
const HIVE_ORCH_STALE_IDLE_MS: i64 = 90_000;
const HIVE_STALE_SILENT_RUN_TTL_MS: i64 = 1_800_000;
const HIVE_PREVIEW_TAIL_BYTES: usize = 6000;
const HIVE_PROMPT_PREVIEW_BYTES: usize = 4096;
const HIVE_SYSTEM_PREVIEW_BYTES: usize = 2048;
const HIVE_ERROR_PREVIEW_BYTES: usize = 1024;

#[derive(Debug, Default)]
pub struct RuntimeMetrics {
    local_waiters: usize,
    private_stop: Option<tokio::sync::oneshot::Sender<()>>,
    pub active_requests: HashMap<(BackendKind, String), u32>,
    pub total_active_requests: u32,
    pub decode_tps: f64,
    pub prefill_tps: f64,
    pub strata_decode_tps: f64,
    pub ollama_decode_tps: f64,
    pub model_decode_tps: HashMap<String, f64>,
    pub model_prefill_tps: HashMap<String, f64>,
    last_token_ts: Option<Instant>,
    model_last_token_ts: HashMap<String, Instant>,
    model_token_windows: HashMap<String, VecDeque<(Instant, f64)>>,
    req_last_token_ts: HashMap<String, Instant>,
    req_token_windows: HashMap<String, VecDeque<(Instant, f64)>>,
    req_decode_tps: HashMap<String, f64>,
    req_models: HashMap<String, (BackendKind, String)>,
}

/// Estimates fractional token weight for a streamed SSE text chunk using UTF-8 byte length
/// (`bytes / 3.6`). Because weights sum linearly, this is invariant to whether an upstream
/// emits 1 BPE token per SSE chunk (Unsloth/llama.cpp) or multi-token speculative/batched
/// chunks (vLLM/SGLang/cloud APIs).
pub fn estimate_stream_token_weight(text: &str) -> f64 {
    if text.is_empty() {
        1.0
    } else {
        (text.len() as f64 / BYTES_PER_TOKEN_ESTIMATE).min(512.0)
    }
}

/// Computes an unbiased sliding-window token rate (`sum(weights[1..]) / span`) over the last 2s.
/// Unlike `EMA(1 / dt)`, this is immune to Jensen's inequality spikes when TCP coalesces
/// multiple SSE chunks into the same read buffer, and handles multi-token SSE chunks accurately.
fn push_sliding_window_tps(
    window: &mut VecDeque<(Instant, f64)>,
    now: Instant,
    token_weight: f64,
) -> Option<f64> {
    if let Some(&(last, _)) = window.back()
        && now.duration_since(last) >= Duration::from_secs(5)
    {
        window.clear();
    }
    window.push_back((now, token_weight.max(0.0)));
    while window.len() > TPS_MAX_WINDOW_SAMPLES {
        window.pop_front();
    }
    while window.len() > 2 {
        let Some(&(oldest, _)) = window.front() else {
            break;
        };
        if now.duration_since(oldest) > TPS_SLIDING_WINDOW {
            window.pop_front();
        } else {
            break;
        }
    }
    if window.len() < 2 {
        return None;
    }
    let (oldest, _) = *window.front()?;
    let span = now.duration_since(oldest).as_secs_f64();
    if span < TPS_MIN_SPAN_SECS {
        return None;
    }
    let total_tokens: f64 = window.iter().skip(1).map(|(_, w)| *w).sum();
    if total_tokens <= 0.0 {
        return None;
    }
    let tps = (total_tokens / span).min(TPS_MAX_SANITY_CAP);
    Some(tps)
}

impl RuntimeMetrics {
    pub fn record_token(&mut self, backend: BackendKind, model: &str, now: Instant) -> f64 {
        self.record_token_weighted(backend, model, now, 1.0)
    }

    pub fn record_token_weighted(
        &mut self,
        backend: BackendKind,
        model: &str,
        now: Instant,
        token_weight: f64,
    ) -> f64 {
        let key = format!("{backend}:{model}");
        self.model_last_token_ts.insert(key.clone(), now);
        let window = self.model_token_windows.entry(key.clone()).or_default();
        let model_tps = if let Some(tps) = push_sliding_window_tps(window, now, token_weight) {
            self.model_decode_tps.insert(key, tps);
            tps
        } else {
            self.model_decode_tps.get(&key).copied().unwrap_or(0.0)
        };

        self.last_token_ts = Some(now);
        if model_tps > 0.0 {
            self.decode_tps = model_tps;
            match backend {
                BackendKind::Strata => self.strata_decode_tps = model_tps,
                BackendKind::Ollama => self.ollama_decode_tps = model_tps,
                BackendKind::Unsloth
                | BackendKind::LlamaServer
                | BackendKind::LmStudio
                | BackendKind::Vllm
                | BackendKind::Sglang
                | BackendKind::Mlx
                | BackendKind::Remote => {}
            }
        }
        model_tps
    }

    /// Records a token for a specific concurrent request using a 2-second sliding window
    /// so parallel calls and TCP-coalesced SSE bursts compute honest per-stream tok/s.
    pub fn record_request_token(
        &mut self,
        backend: BackendKind,
        model: &str,
        request_id: &str,
        now: Instant,
    ) -> f64 {
        self.record_request_token_weighted(backend, model, request_id, now, 1.0)
    }

    pub fn record_request_token_weighted(
        &mut self,
        backend: BackendKind,
        model: &str,
        request_id: &str,
        now: Instant,
        token_weight: f64,
    ) -> f64 {
        self.req_models
            .entry(request_id.to_string())
            .or_insert_with(|| (backend, model.to_string()));
        self.req_last_token_ts.insert(request_id.to_string(), now);

        let window = self
            .req_token_windows
            .entry(request_id.to_string())
            .or_default();
        let req_tps = if let Some(tps) = push_sliding_window_tps(window, now, token_weight) {
            self.req_decode_tps.insert(request_id.to_string(), tps);
            tps
        } else {
            self.req_decode_tps.get(request_id).copied().unwrap_or(0.0)
        };

        self.last_token_ts = Some(now);
        let model_key = format!("{backend}:{model}");
        self.model_last_token_ts.insert(model_key.clone(), now);

        // Aggregate active per-request sliding-window rates for the model & global decode_tps readouts.
        let model_sum: f64 = self
            .req_models
            .iter()
            .filter(|(_, (b, m))| *b == backend && m == model)
            .filter_map(|(rid, _)| self.req_decode_tps.get(rid).copied())
            .filter(|&v| v > 0.0)
            .sum();
        if model_sum > 0.0 {
            self.model_decode_tps.insert(model_key, model_sum);
        }
        let global_sum: f64 = self
            .req_decode_tps
            .values()
            .copied()
            .filter(|&v| v > 0.0)
            .sum();
        if global_sum > 0.0 {
            self.decode_tps = global_sum;
            match backend {
                BackendKind::Strata => {
                    if model_sum > 0.0 {
                        self.strata_decode_tps = model_sum;
                    }
                }
                BackendKind::Ollama => {
                    if model_sum > 0.0 {
                        self.ollama_decode_tps = model_sum;
                    }
                }
                BackendKind::Unsloth
                | BackendKind::LlamaServer
                | BackendKind::LmStudio
                | BackendKind::Vllm
                | BackendKind::Sglang
                | BackendKind::Mlx
                | BackendKind::Remote => {}
            }
        }
        req_tps
    }

    pub fn finish_request(&mut self, request_id: &str) {
        self.req_last_token_ts.remove(request_id);
        self.req_token_windows.remove(request_id);
        self.req_decode_tps.remove(request_id);
        if let Some((backend, model)) = self.req_models.remove(request_id) {
            let model_key = format!("{backend}:{model}");
            let model_sum: f64 = self
                .req_models
                .iter()
                .filter(|(_, (b, m))| *b == backend && *m == model)
                .filter_map(|(rid, _)| self.req_decode_tps.get(rid).copied())
                .filter(|&v| v > 0.0)
                .sum();
            if model_sum > 0.0 {
                self.model_decode_tps.insert(model_key, model_sum);
            } else {
                self.model_decode_tps.remove(&model_key);
            }

            let global_sum: f64 = self
                .req_decode_tps
                .values()
                .copied()
                .filter(|&v| v > 0.0)
                .sum();
            self.decode_tps = global_sum;
            match backend {
                BackendKind::Strata => self.strata_decode_tps = model_sum,
                BackendKind::Ollama => self.ollama_decode_tps = model_sum,
                BackendKind::Unsloth
                | BackendKind::LlamaServer
                | BackendKind::LmStudio
                | BackendKind::Vllm
                | BackendKind::Sglang
                | BackendKind::Mlx
                | BackendKind::Remote => {}
            }
        }
    }

    pub fn decay_if_idle(&mut self, now: Instant) {
        if let Some(last) = self.last_token_ts
            && now.duration_since(last) > TPS_IDLE_TIMEOUT
            && self.total_active_requests == 0
        {
            self.decode_tps = 0.0;
            self.prefill_tps = 0.0;
            self.strata_decode_tps = 0.0;
            self.ollama_decode_tps = 0.0;
        }

        // Decay stale per-model decode/prefill readouts so idle slots never stay stuck at
        // historical speeds (e.g. 203.7 tok/s / 854.2 prefill with active_requests == 0).
        let active_keys: std::collections::HashSet<String> = self
            .active_requests
            .iter()
            .filter(|(_, cnt)| **cnt > 0)
            .map(|((b, m), _)| format!("{b}:{m}"))
            .collect();
        let expired: Vec<String> = self
            .model_last_token_ts
            .iter()
            .filter(|(k, ts)| {
                !active_keys.contains(*k) && now.duration_since(**ts) > TPS_IDLE_TIMEOUT
            })
            .map(|(k, _)| k.clone())
            .collect();
        for k in expired {
            self.model_last_token_ts.remove(&k);
            self.model_token_windows.remove(&k);
            self.model_decode_tps.remove(&k);
            self.model_prefill_tps.remove(&k);
        }
        // Also prune orphaned entries that lack a timestamp and have no active request.
        self.model_decode_tps
            .retain(|k, _| active_keys.contains(k) || self.model_last_token_ts.contains_key(k));
        self.model_prefill_tps
            .retain(|k, _| active_keys.contains(k) || self.model_last_token_ts.contains_key(k));
        self.model_token_windows
            .retain(|k, _| active_keys.contains(k) || self.model_last_token_ts.contains_key(k));
    }
}

/// Dropping the receiver releases the reservation even on a disconnected client.
pub(crate) struct PrivateSlot(tokio::sync::oneshot::Receiver<()>);

impl PrivateSlot {
    pub(crate) async fn cancelled(&mut self) {
        let _ = (&mut self.0).await;
    }
}

pub(crate) struct WaitingOwner(Arc<Mutex<RuntimeMetrics>>);

impl Drop for WaitingOwner {
    fn drop(&mut self) {
        if let Ok(mut rt) = self.0.lock() {
            rt.local_waiters = rt.local_waiters.saturating_sub(1);
        }
    }
}

pub struct ActiveRequestGuard {
    runtime: Arc<Mutex<RuntimeMetrics>>,
    key: (BackendKind, String),
    request_id: Option<String>,
}

impl Drop for ActiveRequestGuard {
    fn drop(&mut self) {
        if let Ok(mut rt) = self.runtime.lock() {
            rt.total_active_requests = rt.total_active_requests.saturating_sub(1);
            if let Some(count) = rt.active_requests.get_mut(&self.key) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    rt.active_requests.remove(&self.key);
                }
            }
            if let Some(ref rid) = self.request_id {
                rt.finish_request(rid);
            }
        }
    }
}

#[derive(Debug, Default)]
struct CodingEvalCache {
    evals_sig: Option<(u64, u64)>,
    profiles_sig: Option<(u64, u64)>,
    db_eval_count: usize,
    db_profile_count: usize,
    cached: Option<CodingEvalsResponse>,
}

fn append_tail_utf8(buf: &mut String, piece: &str, max_bytes: usize) {
    if piece.is_empty() || max_bytes == 0 {
        return;
    }
    if piece.len() >= max_bytes {
        let mut start = piece.len() - max_bytes;
        while start < piece.len() && !piece.is_char_boundary(start) {
            start += 1;
        }
        buf.clear();
        buf.push_str(&piece[start..]);
        return;
    }
    buf.push_str(piece);
    if buf.len() > max_bytes {
        let mut start = buf.len() - max_bytes;
        while start < buf.len() && !buf.is_char_boundary(start) {
            start += 1;
        }
        buf.drain(..start);
    }
}

/// Transport/CLI clients that carry no true orchestrator identity (e.g. `curl`, Python
/// `urllib`/`httpx`/`requests`, generic `Local Client`). When a real Orchestrator Core
/// (Antigravity, Claude Code, Codex, Hermes, etc.) is active, these attach to it rather
/// than spawning noisy separate `"curl"` or `"Local Client"` Cores.
pub(crate) fn is_generic_transport_client(name: &str) -> bool {
    matches!(
        name.trim().to_ascii_lowercase().as_str(),
        "" | "orchestrator"
            | "mcp"
            | "mcp client"
            | "mcp-client"
            | "fastmcp"
            | "python-mcp"
            | "local client"
            | "murmur"
            | "murmur-daemon"
            | "murmur-cli"
            | "local-orch"
            | "local-orchestrator"
            | "curl"
            | "http client"
            | "python"
            | "wget"
            | "httpie"
            | "postman"
            | "insomnia"
    )
}

/// Bounded in-memory tracker for the live Swarm topology visualizer.
#[derive(Debug, Default)]
pub struct SwarmTracker {
    orchestrator: SwarmOrchestratorState,
    /// Distinct active/recent orchestrators keyed by canonical lowercase `(harness · workspace)` for Multi-Core.
    orchestrators: BTreeMap<String, SwarmOrchestratorState>,
    /// Maps active `session_id` / `conversationId` -> canonical orchestrator key so hooks and MCP
    /// events from the same chat tab ALWAYS merge into the exact same Project Core.
    session_to_orch: HashMap<String, String>,
    runs: HashMap<String, SwarmRunSummary>,
    /// Assignments missing from public dispatches. Only for the local owner, while active.
    local_prompts: HashMap<String, (i64, String)>,
    /// Live fractional `(completion_tokens_est, reasoning_tokens_est)` accumulators
    /// for active streaming runs so `/api/v1/swarm/state` exposes real-time token counts
    /// before `SwarmEvent::Complete` delivers exact server `usage`.
    live_token_acc: HashMap<String, (f64, f64)>,
    /// Active & recently-completed scheduled Task Orbs keyed by task ID.
    tasks: BTreeMap<String, ScheduledTaskRecord>,
}

impl SwarmTracker {
    fn resolve_canonical_orch(
        &mut self,
        raw_name: &str,
        session_id: Option<&str>,
        now_ms: i64,
    ) -> (String, String, Option<String>) {
        // A Thisbe contact is a display name, never a workspace owner.
        // Keep the full name so contacts with long common prefixes stay distinct.
        if murmur_core::swarm::is_thisbe_peer(raw_name) {
            return (raw_name.trim().to_ascii_lowercase(), raw_name.trim().to_string(), None);
        }
        let composed = if raw_name.trim().is_empty() {
            self.orchestrator.name.clone()
        } else {
            compose_orchestrator_id(raw_name, None, None)
        };
        let (harness, ws) = split_orchestrator_id(&composed);
        let candidate_key = composed.to_ascii_lowercase();

        if let Some(sid) = session_id.map(str::trim).filter(|s| !s.is_empty()) {
            if let Some(prev_key) = self.session_to_orch.get(sid).cloned() {
                if ws.is_none() && prev_key != candidate_key {
                    // Event without workspace arrived for a session already bound to a
                    // workspace-qualified Core (e.g. MCP/hook without cwd): reuse the rich Core!
                    if let Some(prev_st) = self.orchestrators.get(&prev_key) {
                        return (prev_key, prev_st.name.clone(), prev_st.workspace.clone());
                    }
                } else if ws.is_some() && prev_key != candidate_key {
                    // Promote bare harness Core into the workspace-qualified Core cleanly.
                    if let Some(prev_st) = self.orchestrators.get(&prev_key)
                        && prev_st.workspace.is_none()
                        && prev_st.name.eq_ignore_ascii_case(&harness)
                    {
                        let old = self.orchestrators.remove(&prev_key);
                        if let Some(mut old_st) = old {
                            old_st.name = composed.clone();
                            old_st.workspace = ws.clone();
                            self.orchestrators.entry(candidate_key.clone()).or_insert(old_st);
                        }
                    }
                    self.session_to_orch.insert(sid.to_string(), candidate_key.clone());
                }
            } else {
                self.session_to_orch.insert(sid.to_string(), candidate_key.clone());
            }
        }

        // When an MCP call omits harness or workspace (e.g. `orchestrator: "FuzzerLLM"` OR
        // bare `orchestrator: "Antigravity"` OR `"FuzzerLLM Agent"`), match against an already
        // tracked workspace-qualified Core so a single tab NEVER spawns a second Core!
        if ws.is_none() {
            let norm_raw = composed
                .to_ascii_lowercase()
                .chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .collect::<String>();

            // 1. Direct workspace match (e.g. "FuzzerLLM", "fuzzer-llm", "FuzzerLLM Orchestrator" -> "Antigravity · FuzzerLLM")
            if !norm_raw.is_empty() {
                let ws_match = self
                    .orchestrators
                    .iter()
                    .filter(|(_, o)| {
                        o.workspace.as_deref().is_some_and(|w| {
                            let nw: String = w
                                .to_ascii_lowercase()
                                .chars()
                                .filter(|c| c.is_ascii_alphanumeric())
                                .collect();
                            !nw.is_empty()
                                && (nw == norm_raw
                                    || (nw.len() >= 4 && norm_raw.contains(&nw)))
                        })
                    })
                    .max_by_key(|(_, o)| (!o.status.eq_ignore_ascii_case("idle"), o.updated_at_ms))
                    .map(|(k, o)| (k.clone(), o.name.clone(), o.workspace.clone()));
                if let Some((mk, mn, mws)) = ws_match {
                    if let Some(sid) = session_id.map(str::trim).filter(|s| !s.is_empty()) {
                        self.session_to_orch.insert(sid.to_string(), mk.clone());
                    }
                    return (mk, mn, mws);
                }
            }

            // 2. Bare harness match (e.g. MCP sent `orchestrator: "Antigravity"` with no workspace
            //    while `Antigravity · FuzzerLLM` / `Antigravity · Local-AI-Dash` is active).
            let same_harness_match = self
                .orchestrators
                .iter()
                .filter(|(_, o)| {
                    o.workspace.is_some()
                        && split_orchestrator_id(&o.name)
                            .0
                            .eq_ignore_ascii_case(&harness)
                        && now_ms.saturating_sub(o.updated_at_ms) <= 10 * 60 * 1_000
                })
                .max_by_key(|(_, o)| (!o.status.eq_ignore_ascii_case("idle"), o.updated_at_ms))
                .map(|(k, o)| (k.clone(), o.name.clone(), o.workspace.clone()));
            if let Some((mk, mn, mws)) = same_harness_match {
                if let Some(sid) = session_id.map(str::trim).filter(|s| !s.is_empty()) {
                    self.session_to_orch.insert(sid.to_string(), mk.clone());
                }
                return (mk, mn, mws);
            }

            // 3. Generic unattributed transport clients ("Orchestrator", "MCP Client",
            //    "Local Client", "curl", etc.) -> attach cleanly to the active/most-recent
            //    real Orchestrator Core so curl / Python scripts never spawn fake Cores!
            if is_generic_transport_client(&harness)
                && let Some(recent_name) =
                    self.recent_active_orchestrator(now_ms, 30 * 60 * 1_000)
            {
                let rk = recent_name.to_ascii_lowercase();
                if let Some(ro) = self.orchestrators.get(&rk) {
                    return (rk, ro.name.clone(), ro.workspace.clone());
                }
            }
        }

        // If a generic daemon/CLI runner (`murmur-daemon · FuzzerLLM`) arrives for a workspace
        // already owned by a real harness (`Antigravity · FuzzerLLM`, `Claude Code · FuzzerLLM`),
        // merge straight into that owning Core instead of spawning a duplicate Project Core!
        if let Some(ref ws_name) = ws
            && is_generic_transport_client(&harness)
            && let Some((mk, mn, mws)) = self
                .orchestrators
                .iter()
                .filter(|(_, o)| {
                    !is_generic_transport_client(&split_orchestrator_id(&o.name).0)
                        && o.workspace
                            .as_deref()
                            .is_some_and(|w| w.eq_ignore_ascii_case(ws_name))
                })
                .max_by_key(|(_, o)| (!o.status.eq_ignore_ascii_case("idle"), o.updated_at_ms))
                .map(|(k, o)| (k.clone(), o.name.clone(), o.workspace.clone()))
        {
            if let Some(sid) = session_id.map(str::trim).filter(|s| !s.is_empty()) {
                self.session_to_orch.insert(sid.to_string(), mk.clone());
            }
            return (mk, mn, mws);
        }

        // If a real Orchestrator Core arrives, drop any stale generic transport Core
        // ("curl", "Local Client", "Orchestrator", "murmur-daemon") that has no active in-flight runs,
        // and absorb any generic-harness Core owning the EXACT same workspace (`murmur-daemon · FuzzerLLM`).
        if !is_generic_transport_client(&harness) {
            if let Some(ref ws_name) = ws {
                let dup_generic_ws: Vec<(String, String)> = self
                    .orchestrators
                    .iter()
                    .filter(|(k, o)| {
                        *k != &candidate_key
                            && is_generic_transport_client(&split_orchestrator_id(&o.name).0)
                            && o.workspace
                                .as_deref()
                                .is_some_and(|w| w.eq_ignore_ascii_case(ws_name))
                    })
                    .map(|(k, o)| (k.clone(), o.name.clone()))
                    .collect();
                for (gk, gname) in dup_generic_ws {
                    self.orchestrators.remove(&gk);
                    for run in self.runs.values_mut() {
                        if run.orchestrator.eq_ignore_ascii_case(&gname) {
                            run.orchestrator = composed.clone();
                        }
                    }
                }
            }
            let stale_generics: Vec<String> = self
                .orchestrators
                .iter()
                .filter(|(k, o)| {
                    *k != &candidate_key
                        && is_generic_transport_client(&split_orchestrator_id(&o.name).0)
                        && !self.runs.values().any(|r| {
                            !r.phase.is_terminal() && r.orchestrator.eq_ignore_ascii_case(&o.name)
                        })
                })
                .map(|(k, _)| k.clone())
                .collect();
            for gk in stale_generics {
                self.orchestrators.remove(&gk);
            }
        }

        // If a workspace-qualified Core now exists for this harness (e.g. `Antigravity · FuzzerLLM`),
        // ALWAYS dissolve any bare harness entry (`Antigravity`) and migrate its runs cleanly so a
        // bare harness Core can NEVER coexist alongside workspace-qualified Cores of the same harness!
        if ws.is_some() {
            let bare_key = harness.to_ascii_lowercase();
            if bare_key != candidate_key
                && let Some(bare) = self.orchestrators.get(&bare_key)
                && bare.workspace.is_none()
            {
                let bare_name = bare.name.clone();
                self.orchestrators.remove(&bare_key);
                for run in self.runs.values_mut() {
                    if run.orchestrator.eq_ignore_ascii_case(&bare_name)
                        || split_orchestrator_id(&run.orchestrator)
                            .0
                            .eq_ignore_ascii_case(&harness)
                            && split_orchestrator_id(&run.orchestrator).1.is_none()
                    {
                        run.orchestrator = composed.clone();
                    }
                }
            }
        }

        (candidate_key, composed, ws)
    }

    fn mcp_chat_owners(
        &self, harness: &str, session: Option<&str>, now_ms: i64,
    ) -> Vec<SwarmOrchestratorState> {
        self.orchestrators.iter().filter_map(|(key, owner)| {
            if owner.workspace.is_none() || owner.updated_at_ms <= 0
                || !split_orchestrator_id(&owner.name).0.eq_ignore_ascii_case(harness)
            {
                return None;
            }
            let active = now_ms.saturating_sub(owner.updated_at_ms) <= HIVE_ORCH_STALE_IDLE_MS
                || self.runs.values().any(|run| !run.phase.is_terminal()
                    && run.orchestrator.eq_ignore_ascii_case(&owner.name));
            let matches = owner.active_sessions.iter().any(|id| {
                session.is_none_or(|sid| sid == id)
                    && self.session_to_orch.get(id) == Some(key)
            });
            (active && matches).then(|| owner.clone())
        }).collect()
    }

    pub fn recent_active_orchestrator(&self, now_ms: i64, max_age_ms: i64) -> Option<String> {
        let mut best: Option<&SwarmOrchestratorState> = None;
        for orch in self.orchestrators.values() {
            if orch.updated_at_ms <= 0
                || now_ms.saturating_sub(orch.updated_at_ms) > max_age_ms
            {
                continue;
            }
            if is_generic_transport_client(&orch.name) || murmur_core::swarm::is_thisbe_peer(&orch.name) {
                continue;
            }
            // Prefer workspace-qualified active orchestrators over bare idle ones.
            let rank = |o: &SwarmOrchestratorState| {
                (
                    o.workspace.is_some(),
                    !o.status.eq_ignore_ascii_case("idle"),
                    o.updated_at_ms,
                )
            };
            if best.is_none_or(|b| rank(orch) > rank(b)) {
                best = Some(orch);
            }
        }
        best.map(|o| o.name.clone())
    }

    /// Context-aware correlation for unattributed proxy calls (e.g. `Python-urllib` or legacy
    /// `local-coder` retries lacking explicit `X-Murmur-Workspace`):
    /// 1. If the prompt/system/goal mentions an active Core's workspace name (alphanumeric
    ///    normalized, e.g. `fuzzer_llm` -> `fuzzerllm` matches `Antigravity · FuzzerLLM`),
    ///    prefer matching Cores first.
    /// 2. Otherwise prefer whichever Core already owns active or recent (<= 3m) LLM runs on
    ///    the same `(node, model)`, then same `node`, then any active/recent LLM runs, BEFORE
    ///    falling back to `updated_at_ms` — so a sibling tab that is only editing files NEVER
    ///    steals another tab's LLM dispatches or retries.
    pub fn correlate_unattributed_orchestrator(
        &self,
        now_ms: i64,
        max_age_ms: i64,
        node: &str,
        model: &str,
        prompt_preview: &str,
        system_preview: Option<&str>,
    ) -> Option<String> {
        let candidates: Vec<&SwarmOrchestratorState> = self
            .orchestrators
            .values()
            .filter(|orch| {
                orch.updated_at_ms > 0
                    && now_ms.saturating_sub(orch.updated_at_ms) <= max_age_ms
                    && !is_generic_transport_client(&orch.name)
                    && !murmur_core::swarm::is_thisbe_peer(&orch.name)
            })
            .collect();
        if candidates.is_empty() {
            return None;
        }

        const RECENT_LLM_WINDOW_MS: i64 = 3 * 60 * 1_000;
        let score_llm_ownership = |o: &SwarmOrchestratorState| {
            let mut active_same_nm = false;
            let mut active_same_node = false;
            let mut active_any = false;
            let mut recent_same_nm_ts: i64 = 0;
            let mut recent_same_node_ts: i64 = 0;
            let mut recent_any_ts: i64 = 0;

            for run in self.runs.values() {
                if !run.orchestrator.eq_ignore_ascii_case(&o.name) {
                    continue;
                }
                let same_node = !node.is_empty() && run.node.eq_ignore_ascii_case(node);
                let same_model = !model.is_empty() && run.model.eq_ignore_ascii_case(model);
                let is_active = !run.phase.is_terminal();
                let run_ts = run.ended_at_ms.unwrap_or(run.started_at_ms);
                let is_recent = now_ms.saturating_sub(run_ts) <= RECENT_LLM_WINDOW_MS;

                if is_active {
                    active_any = true;
                    if same_node {
                        active_same_node = true;
                        if same_model {
                            active_same_nm = true;
                        }
                    }
                }
                if is_recent {
                    recent_any_ts = recent_any_ts.max(run_ts);
                    if same_node {
                        recent_same_node_ts = recent_same_node_ts.max(run_ts);
                        if same_model {
                            recent_same_nm_ts = recent_same_nm_ts.max(run_ts);
                        }
                    }
                }
            }

            (
                active_same_nm,
                active_same_node,
                recent_same_nm_ts > 0,
                active_any,
                recent_same_node_ts > 0,
                recent_any_ts > 0,
                recent_same_nm_ts,
                recent_any_ts,
                o.workspace.is_some(),
                !o.status.eq_ignore_ascii_case("idle"),
                o.updated_at_ms,
            )
        };

        // 1. Direct workspace mention inside prompt / system prompt / goal.
        let mut norm_haystack = String::new();
        for src in [Some(prompt_preview), system_preview].into_iter().flatten() {
            for ch in src.chars() {
                if ch.is_ascii_alphanumeric() {
                    norm_haystack.push(ch.to_ascii_lowercase());
                }
            }
        }
        if !norm_haystack.is_empty() {
            let ws_matches: Vec<&SwarmOrchestratorState> = candidates
                .iter()
                .copied()
                .filter(|o| {
                    o.workspace.as_deref().is_some_and(|w| {
                        let nw: String = w
                            .to_ascii_lowercase()
                            .chars()
                            .filter(|c| c.is_ascii_alphanumeric())
                            .collect();
                        nw.len() >= 4 && norm_haystack.contains(&nw)
                    })
                })
                .collect();
            if !ws_matches.is_empty() {
                return ws_matches
                    .into_iter()
                    .max_by_key(|o| score_llm_ownership(o))
                    .map(|o| o.name.clone());
            }
        }

        // 2. Otherwise pick the Core with active/recent LLM ownership (same node/model first),
        //    falling back to workspace-qualified recency when no Core has active/recent runs.
        candidates
            .into_iter()
            .max_by_key(|o| score_llm_ownership(o))
            .map(|o| o.name.clone())
    }

    /// Applies a Swarm event and returns the canonicalized event to broadcast over `/api/v1/stream`
    /// (or `None` when suppressing a bare MCP-init phantom pulse).
    pub fn apply(&mut self, event: &SwarmEvent, now_ms: i64) -> Option<SwarmEvent> {
        match event {
            // Private progress is live-only and never part of the shared feed.
            SwarmEvent::WorkerPrompt { .. } | SwarmEvent::PrivateProgress { .. } => return None,
            SwarmEvent::OrchestratorPulse {
                ts_ms,
                orchestrator,
                goal,
                status,
                active_task,
                detail,
                session_id,
            } => {
                let effective_ts = if *ts_ms > 0 { *ts_ms } else { now_ms };

                // A transport handshake does not establish an active agent. At startup
                // the task list may be the only source of workspace ownership.
                if status.eq_ignore_ascii_case("idle")
                    && detail.as_deref() == Some("MCP client connected")
                    && split_orchestrator_id(orchestrator).1.is_none()
                {
                    return None;
                }

                let (orch_key, clean_name, ws) =
                    self.resolve_canonical_orch(orchestrator, session_id.as_deref(), now_ms);

                let entry = self
                    .orchestrators
                    .entry(orch_key)
                    .or_insert_with(|| SwarmOrchestratorState {
                        name: clean_name.clone(),
                        workspace: ws.clone(),
                        ..Default::default()
                    });
                entry.name = clean_name.clone();
                if ws.is_some() {
                    entry.workspace = ws.clone();
                }
                if !status.trim().is_empty() {
                    entry.status = status.trim().to_string();
                }
                if let Some(g) = goal
                    && !g.trim().is_empty()
                {
                    entry.goal = Some(truncate_utf8(g.trim(), 512));
                }
                let is_idle = entry.status.eq_ignore_ascii_case("idle");
                if let Some(t) = active_task
                    && !t.trim().is_empty()
                {
                    entry.active_task = Some(truncate_utf8(t.trim(), 256));
                } else if is_idle {
                    entry.active_task = None;
                }
                if let Some(d) = detail
                    && !d.trim().is_empty()
                {
                    entry.detail = Some(truncate_utf8(d.trim(), 512));
                } else if is_idle {
                    entry.detail = None;
                }
                if let Some(sid) = session_id
                    && !sid.trim().is_empty()
                {
                    let clean_sid = truncate_utf8(sid.trim(), 128);
                    entry.session_id = Some(clean_sid.clone());
                    if !entry.active_sessions.iter().any(|s| s == &clean_sid) {
                        entry.active_sessions.push(clean_sid);
                        if entry.active_sessions.len() > 16 {
                            entry.active_sessions.remove(0);
                        }
                    }
                }
                entry.record_pulse_subtitle(
                    effective_ts,
                    goal.as_deref(),
                    active_task.as_deref(),
                    detail.as_deref(),
                );
                entry.updated_at_ms = entry.updated_at_ms.max(effective_ts);
                // Mirror the exact canonical Core cleanly so legacy `self.orchestrator` NEVER mixes
                // `active_sessions` across different projects!
                self.orchestrator = entry.clone();

                let mut out = event.clone();
                if let SwarmEvent::OrchestratorPulse {
                    orchestrator: ref mut o,
                    ..
                } = out
                {
                    *o = clean_name;
                }
                self.prune(now_ms);
                return Some(out);
            }
            SwarmEvent::Dispatch {
                ts_ms,
                request_id,
                correlation_id,
                parent_request_id,
                orchestrator,
                agent_name,
                node,
                backend,
                model,
                asked_model,
                task_type,
                peer_access,
                route_reason,
                attempt,
                prompt_preview,
                system_preview,
                trace_id,
                ..
            } => {
                let effective_ts = if *ts_ms > 0 { *ts_ms } else { now_ms };
                let resolved_orch = if !orchestrator.trim().is_empty() {
                    let effective_raw = if is_generic_transport_client(orchestrator) {
                        self.correlate_unattributed_orchestrator(
                            now_ms,
                            30 * 60 * 1_000,
                            node,
                            model,
                            prompt_preview,
                            system_preview.as_deref(),
                        )
                        .unwrap_or_else(|| orchestrator.clone())
                    } else {
                        orchestrator.clone()
                    };
                    let (orch_key, clean_name, ws) =
                        self.resolve_canonical_orch(&effective_raw, trace_id.as_deref(), now_ms);
                    let entry = self
                        .orchestrators
                        .entry(orch_key)
                        .or_insert_with(|| SwarmOrchestratorState {
                            name: clean_name.clone(),
                            workspace: ws.clone(),
                            ..Default::default()
                        });
                    entry.updated_at_ms = entry.updated_at_ms.max(effective_ts);
                    if entry.status.eq_ignore_ascii_case("idle") {
                        entry.status = "active".to_string();
                    }
                    // Keep unlabelled local events attached to the local default.
                    if !murmur_core::swarm::is_thisbe_peer(&clean_name) {
                        self.orchestrator = entry.clone();
                    }
                    clean_name
                } else {
                    if self.orchestrator.updated_at_ms == 0 {
                        self.orchestrator.updated_at_ms = effective_ts;
                    }
                    if self.orchestrator.status.eq_ignore_ascii_case("idle") {
                        self.orchestrator.status = "active".to_string();
                    }
                    self.orchestrator.name.clone()
                };

                let summary = SwarmRunSummary {
                    request_id: request_id.clone(),
                    correlation_id: correlation_id.clone(),
                    parent_request_id: parent_request_id.clone(),
                    orchestrator: resolved_orch.clone(),
                    agent_name: agent_name.clone(),
                    node: if node.trim().is_empty() {
                        "local".to_string()
                    } else {
                        node.clone()
                    },
                    backend: *backend,
                    model: model.clone(),
                    asked_model: asked_model.clone(),
                    task_type: task_type.clone(),
                    peer_access: *peer_access,
                    route_reason: route_reason.clone(),
                    attempt: *attempt,
                    phase: SwarmPhase::Prompting,
                    started_at_ms: effective_ts,
                    ended_at_ms: None,
                    prompt_preview: truncate_utf8(prompt_preview, HIVE_PROMPT_PREVIEW_BYTES),
                    system_preview: system_preview
                        .as_deref()
                        .map(|s| truncate_utf8(s, HIVE_SYSTEM_PREVIEW_BYTES)),
                    thinking_preview: String::new(),
                    output_preview: String::new(),
                    tool_preview: String::new(),
                    decode_tps: 0.0,
                    latency_ms: 0.0,
                    ttft_ms: None,
                    prompt_tokens: 0,
                    completion_tokens: 0,
                    reasoning_tokens: 0,
                    status_code: 0,
                    error: None,
                    trace_id: trace_id.clone(),
                };
                self.live_token_acc.remove(request_id);
                self.local_prompts.remove(request_id);
                self.runs.insert(request_id.clone(), summary);
                let mut ev_out = event.clone();
                if let SwarmEvent::Dispatch {
                    orchestrator: ref mut o,
                    ..
                } = ev_out
                {
                    *o = resolved_orch;
                }
                self.prune(now_ms);
                return Some(ev_out);
            }
            SwarmEvent::Token {
                ts_ms,
                request_id,
                correlation_id,
                node,
                model,
                token_kind,
                text,
                decode_tps,
            } => {
                let effective_ts = if *ts_ms > 0 { *ts_ms } else { now_ms };
                let default_orch = self.orchestrator.name.clone();
                let run = self
                    .runs
                    .entry(request_id.clone())
                    .or_insert_with(|| SwarmRunSummary {
                        request_id: request_id.clone(),
                        correlation_id: correlation_id.clone(),
                        parent_request_id: None,
                        orchestrator: default_orch,
                        agent_name: None,
                        node: if node.trim().is_empty() {
                            "local".to_string()
                        } else {
                            node.clone()
                        },
                        backend: BackendKind::Remote,
                        model: model.clone(),
                        asked_model: model.clone(),
                        task_type: None,
                        peer_access: None,
                        route_reason: None,
                        attempt: None,
                        phase: SwarmPhase::Prompting,
                        started_at_ms: effective_ts,
                        ended_at_ms: None,
                        prompt_preview: String::new(),
                        system_preview: None,
                        thinking_preview: String::new(),
                        output_preview: String::new(),
                        tool_preview: String::new(),
                        decode_tps: 0.0,
                        latency_ms: 0.0,
                        ttft_ms: None,
                        prompt_tokens: 0,
                        completion_tokens: 0,
                        reasoning_tokens: 0,
                        status_code: 0,
                        error: None,
                        trace_id: None,
                    });

                if run.correlation_id.is_none() && correlation_id.is_some() {
                    run.correlation_id = correlation_id.clone();
                }
                // Tool labels and arguments from hooks are not generated output.
                let tok_weight = if matches!(token_kind, SwarmTokenKind::ToolCall) {
                    0.0
                } else {
                    estimate_stream_token_weight(text)
                };
                let acc = self
                    .live_token_acc
                    .entry(request_id.clone())
                    .or_insert((0.0, 0.0));
                acc.0 += tok_weight;
                match token_kind {
                    SwarmTokenKind::Thinking => {
                        append_tail_utf8(&mut run.thinking_preview, text, HIVE_PREVIEW_TAIL_BYTES);
                        acc.1 += tok_weight;
                        if !run.phase.is_terminal() {
                            run.phase = SwarmPhase::Thinking;
                        }
                    }
                    SwarmTokenKind::Output => {
                        append_tail_utf8(&mut run.output_preview, text, HIVE_PREVIEW_TAIL_BYTES);
                        if !run.phase.is_terminal() {
                            run.phase = SwarmPhase::Streaming;
                        }
                    }
                    SwarmTokenKind::ToolCall => {
                        append_tail_utf8(&mut run.tool_preview, text, HIVE_PREVIEW_TAIL_BYTES);
                        if !run.phase.is_terminal() {
                            run.phase = SwarmPhase::ToolCalling;
                        }
                    }
                }
                if !run.phase.is_terminal() {
                    run.completion_tokens = if acc.0 > 0.0 { acc.0.round().max(1.0) as u64 } else { 0 };
                    if acc.1 > 0.0 {
                        run.reasoning_tokens = acc.1.round().max(1.0) as u64;
                    }
                }
                if decode_tps.is_finite() && *decode_tps > 0.0 {
                    run.decode_tps = *decode_tps;
                }
            }
            SwarmEvent::Complete {
                ts_ms,
                request_id,
                correlation_id,
                node,
                model,
                ok,
                status_code,
                latency_ms,
                ttft_ms,
                decode_tps,
                prompt_tokens,
                completion_tokens,
                reasoning_tokens,
                error,
                trace_id,
            } => {
                let effective_ts = if *ts_ms > 0 { *ts_ms } else { now_ms };
                let default_orch = self.orchestrator.name.clone();
                let run = self
                    .runs
                    .entry(request_id.clone())
                    .or_insert_with(|| SwarmRunSummary {
                        request_id: request_id.clone(),
                        correlation_id: correlation_id.clone(),
                        parent_request_id: None,
                        orchestrator: default_orch,
                        agent_name: None,
                        node: if node.trim().is_empty() {
                            "local".to_string()
                        } else {
                            node.clone()
                        },
                        backend: BackendKind::Remote,
                        model: model.clone(),
                        asked_model: model.clone(),
                        task_type: None,
                        peer_access: None,
                        route_reason: None,
                        attempt: None,
                        phase: SwarmPhase::Prompting,
                        started_at_ms: effective_ts,
                        ended_at_ms: None,
                        prompt_preview: String::new(),
                        system_preview: None,
                        thinking_preview: String::new(),
                        output_preview: String::new(),
                        tool_preview: String::new(),
                        decode_tps: 0.0,
                        latency_ms: 0.0,
                        ttft_ms: None,
                        prompt_tokens: 0,
                        completion_tokens: 0,
                        reasoning_tokens: 0,
                        status_code: 0,
                        error: None,
                        trace_id: None,
                    });

                self.live_token_acc.remove(request_id);
                run.phase = if *ok {
                    SwarmPhase::Done
                } else {
                    SwarmPhase::Error
                };
                run.ended_at_ms = Some(effective_ts);
                if *status_code > 0 {
                    run.status_code = *status_code;
                }
                if latency_ms.is_finite() && *latency_ms > 0.0 {
                    run.latency_ms = *latency_ms;
                } else if run.latency_ms == 0.0 && effective_ts >= run.started_at_ms {
                    run.latency_ms = (effective_ts - run.started_at_ms) as f64;
                }
                if ttft_ms.is_some() {
                    run.ttft_ms = *ttft_ms;
                }
                if decode_tps.is_finite() && *decode_tps > 0.0 {
                    run.decode_tps = *decode_tps;
                }
                if *prompt_tokens > 0 {
                    run.prompt_tokens = *prompt_tokens;
                }
                if *completion_tokens > 0 {
                    run.completion_tokens = *completion_tokens;
                }
                if *reasoning_tokens > 0 {
                    run.reasoning_tokens = *reasoning_tokens;
                }
                if let Some(err_msg) = error {
                    run.error = Some(truncate_utf8(err_msg, HIVE_ERROR_PREVIEW_BYTES));
                }
                if trace_id.is_some() {
                    run.trace_id = trace_id.clone();
                }
                if run.correlation_id.is_none() && correlation_id.is_some() {
                    run.correlation_id = correlation_id.clone();
                }
            }
            SwarmEvent::TaskOrb {
                ts_ms: _,
                task,
                heartbeat: _,
            } => {
                self.tasks.insert(task.id.clone(), (**task).clone());
            }
        }
        self.prune(now_ms);
        Some(event.clone())
    }

    pub fn snapshot(&mut self, now_ms: i64) -> SwarmSnapshotResponse {
        self.prune(now_ms);
        let mut runs: Vec<SwarmRunSummary> = self.runs.values().cloned().collect();
        runs.sort_by(|a, b| {
            b.started_at_ms
                .cmp(&a.started_at_ms)
                .then_with(|| b.request_id.cmp(&a.request_id))
        });
        let mut orchestrators: Vec<SwarmOrchestratorState> =
            self.orchestrators.values().cloned().collect();
        orchestrators.sort_by_key(|a| std::cmp::Reverse(a.updated_at_ms));
        SwarmSnapshotResponse {
            orchestrator: self.orchestrator.clone(),
            orchestrators,
            runs,
            tasks: self.tasks.values().cloned().collect(),
        }
    }

    fn prune(&mut self, now_ms: i64) {
        self.runs.retain(|_, run| {
            if !run.phase.is_terminal() {
                // Safety net: expire completely silent Prompting ghost runs (0 tokens, 0 output)
                // after 30 minutes so abandoned synthetic subagent dispatches never haunt Swarm.
                let is_silent_prompting = run.phase == SwarmPhase::Prompting
                    && run.completion_tokens == 0
                    && run.reasoning_tokens == 0
                    && run.decode_tps == 0.0
                    && run.output_preview.is_empty()
                    && run.thinking_preview.is_empty();
                if is_silent_prompting
                    && now_ms.saturating_sub(run.started_at_ms) > HIVE_STALE_SILENT_RUN_TTL_MS
                {
                    return false;
                }
                return true;
            }
            let terminal_ts = run.ended_at_ms.unwrap_or(run.started_at_ms);
            now_ms.saturating_sub(terminal_ts) <= HIVE_TERMINAL_TTL_MS
        });

        while self.runs.len() > HIVE_MAX_RUNS {
            // Prefer evicting the oldest terminal run first so live in-flight pods stay visible.
            let victim = self
                .runs
                .iter()
                .filter(|(_, r)| r.phase.is_terminal())
                .min_by_key(|(id, r)| (r.ended_at_ms.unwrap_or(r.started_at_ms), (*id).clone()))
                .or_else(|| {
                    self.runs
                        .iter()
                        .min_by_key(|(id, r)| (r.started_at_ms, (*id).clone()))
                })
                .map(|(id, _)| id.clone());
            if let Some(key) = victim {
                self.runs.remove(&key);
            } else {
                break;
            }
        }
        self.live_token_acc.retain(|k, _| self.runs.contains_key(k));
        self.local_prompts.retain(|id, (start, _)| self.runs.get(id).is_some_and(|run|
            !run.phase.is_terminal() && run.started_at_ms == *start && run.peer_access.is_none()
                && run.task_type.as_deref() == Some("subagent")));

        // Auto-decay stale Orchestrator active states back to "idle" after 90s with no active
        // routes and no fresh heartbeat so an idle dashboard never stays stuck on "orchestrating".
        let has_active_runs = self.runs.values().any(|r| !r.phase.is_terminal());
        if !has_active_runs
            && !self.orchestrator.status.eq_ignore_ascii_case("idle")
            && self.orchestrator.updated_at_ms > 0
            && now_ms.saturating_sub(self.orchestrator.updated_at_ms) > HIVE_ORCH_STALE_IDLE_MS
        {
            self.orchestrator.status = "idle".to_string();
            self.orchestrator.active_task = None;
            self.orchestrator.detail = None;
        }
        for (k, orch) in &mut self.orchestrators {
            let has_own_active = self.runs.values().any(|r| {
                !r.phase.is_terminal() && r.orchestrator.trim().to_ascii_lowercase() == *k
            });
            if !has_own_active
                && !orch.status.eq_ignore_ascii_case("idle")
                && orch.updated_at_ms > 0
                && now_ms.saturating_sub(orch.updated_at_ms) > HIVE_ORCH_STALE_IDLE_MS
            {
                orch.status = "idle".to_string();
                orch.active_task = None;
                orch.detail = None;
            }
        }
        let primary_key = self.orchestrator.name.trim().to_ascii_lowercase();
        self.orchestrators.retain(|k, orch| {
            *k == primary_key
                || self
                    .runs
                    .values()
                    .any(|r| r.orchestrator.trim().to_ascii_lowercase() == *k)
                || now_ms.saturating_sub(orch.updated_at_ms) <= HIVE_TERMINAL_TTL_MS
        });

        // Prune killed Task Orbs after 3s and ephemeral one-shot terminal Task Orbs after 12s.
        // Recurring Armed/Waiting/Paused/Running tasks stay indefinitely until killed.
        self.tasks.retain(|_, t| {
            let age_ms = now_ms.saturating_sub(t.updated_at_ms);
            if t.state == TaskOrbState::Killed {
                return age_ms <= 3_000;
            }
            if t.ephemeral_oneshot
                && matches!(t.state, TaskOrbState::Done | TaskOrbState::Failed)
            {
                return age_ms <= 12_000;
            }
            true
        });
    }
}

fn file_mtime_sig(path: &Path) -> Option<(u64, u64)> {
    let meta = fs::metadata(path).ok()?;
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos().min(u64::MAX as u128) as u64)
        .unwrap_or(0);
    Some((mtime_ns, meta.len()))
}

/// Queued Antigravity `invoke_subagent` / `swarm` / `run_workflow` launch waiting to pair
/// with the spawned background subagent's own `conversationId`.
#[derive(Debug, Clone)]
pub struct PendingSubagentLaunch {
    pub tool_id: String,
    pub request_id: String,
    pub parent_conv_id: Option<String>,
    pub parent_request_id: Option<String>,
    pub parent_orch: String,
    pub workspace: Option<String>,
    pub node: String,
    pub model: String,
    pub role: String,
    pub prompt_prefix: String,
    pub started_at_ms: i64,
}

/// Active background Antigravity subagent paired by `conversationId`.
#[derive(Debug, Clone)]
pub struct ActiveSubagentConv {
    pub request_id: String,
    pub parent_orch: String,
    pub workspace: Option<String>,
    pub node: String,
    pub model: String,
    pub role: String,
    pub started_at_ms: i64,
    pub last_activity_ms: i64,
}

/// Active external vendor subagent (Claude Code, Kimi Code CLI, Codex CLI, Cursor, Hermes)
/// tracked for tool-spark routing and 5-minute stale-subagent watchdog cleanup.
#[derive(Debug, Clone)]
pub struct ExternalSubagentEntry {
    pub request_id: String,
    pub node: String,
    pub model: String,
    pub parent_orch: String,
    pub started_at_ms: i64,
    pub last_activity_ms: i64,
}

#[derive(Debug, Clone)]
pub struct VendorTurnParams {
    pub session_key: String,
    pub orchestrator: String,
    pub harness: String,
    pub node: String,
    pub model: String,
    pub workspace: Option<String>,
    pub prompt: Option<String>,
}

#[derive(Debug, Clone)]
pub struct VendorToolStartParams {
    pub session_key: String,
    pub subagent_request_id: Option<String>,
    pub tool_call_id: Option<String>,
    pub orchestrator: String,
    pub harness: String,
    pub node: String,
    pub model: String,
    pub workspace: Option<String>,
    pub prompt: Option<String>,
    pub tool_label: String,
    pub detail: Option<String>,
    pub args_preview: Option<String>,
}

#[derive(Debug, Clone)]
pub struct VendorSubagentStartParams {
    pub request_id: String,
    pub parent_session_key: Option<String>,
    pub parent_subagent_request_id: Option<String>,
    pub orchestrator: String,
    pub harness: String,
    pub node: String,
    pub model: String,
    pub role: String,
    pub workspace: Option<String>,
    pub prompt: String,
}

#[derive(Debug, Clone)]
struct ActiveVendorTurn {
    trace_id_bytes: [u8; 16],
    trace_id_hex: String,
    root_span_id: String,
    orchestrator: String,
    harness: String,
    node: String,
    model: String,
    project_name: String,
    prompt: String,
    started_at_ms: i64,
    last_activity_ms: i64,
    active_tool_span_id: Option<String>,
    steps: Vec<String>,
}

#[derive(Debug, Clone)]
struct ActiveVendorSubagent {
    trace_id_bytes: [u8; 16],
    trace_id_hex: String,
    span_id: String,
    parent_span_id: Option<String>,
    orchestrator: String,
    harness: String,
    node: String,
    model: String,
    role: String,
    project_name: String,
    prompt: String,
    started_at_ms: i64,
    last_activity_ms: i64,
    active_tool_span_id: Option<String>,
    steps: Vec<String>,
}

#[derive(Debug, Clone)]
struct ActiveVendorTool {
    trace_id_hex: String,
    span_id: String,
    parent_span_id: String,
    owner_session_key: String,
    owner_subagent_id: Option<String>,
    harness: String,
    node: String,
    model: String,
    project_name: String,
    tool_label: String,
    detail: Option<String>,
    args_preview: Option<String>,
    started_at_ms: i64,
}

#[derive(Debug, Clone)]
struct FinishedVendorTurn {
    trace_id_bytes: [u8; 16],
    root_span_id: String,
    orchestrator: String,
    project_name: String,
    finished_at_ms: i64,
}

#[derive(Debug, Default)]
struct VendorTraceTracker {
    turns: HashMap<String, ActiveVendorTurn>,
    recent_finished_turns: Vec<FinishedVendorTurn>,
    subagents: HashMap<String, ActiveVendorSubagent>,
    tools: HashMap<String, ActiveVendorTool>,
}

impl ActiveVendorTurn {
    fn to_span(&self, ended_at_ms: i64, status_ok: bool) -> LlmSpanRecord {
        let input_messages_json = if self.prompt.trim().is_empty() {
            "[]".to_string()
        } else {
            serde_json::json!([{ "role": "user", "content": self.prompt }]).to_string()
        };
        let output_content = if self.steps.is_empty() {
            format!("{} turn", self.harness)
        } else {
            self.steps.join("\n")
        };
        let attributes_json = serde_json::json!({
            "harness": self.harness,
            "orchestrator": self.orchestrator,
            "workspace": self.project_name,
            "step_count": self.steps.len(),
            "telemetry_kind": "vendor_turn",
        })
        .to_string();
        LlmSpanRecord {
            span_id: self.root_span_id.clone(),
            trace_id: self.trace_id_hex.clone(),
            parent_span_id: None,
            span_name: self.harness.clone(),
            span_kind: "AGENT".to_string(),
            project_name: self.project_name.clone(),
            started_at_ms: self.started_at_ms,
            ended_at_ms: ended_at_ms.max(self.started_at_ms),
            latency_ms: ended_at_ms.saturating_sub(self.started_at_ms).max(1) as f64,
            ttft_ms: None,
            decode_tps: None,
            node: self.node.clone(),
            provider: self.harness.to_ascii_lowercase().replace(' ', "-"),
            model: self.model.clone(),
            asked_model: self.model.clone(),
            status_code: Some(if status_ok { 200 } else { 500 }),
            status_ok,
            error_message: None,
            prompt_tokens: 0,
            completion_tokens: 0,
            reasoning_tokens: 0,
            total_tokens: 0,
            input_messages_json,
            output_content,
            reasoning_content: String::new(),
            tool_calls_json: "[]".to_string(),
            attributes_json,
            source: "hook".to_string(),
        }
    }
}

impl ActiveVendorSubagent {
    fn to_span(
        &self,
        ended_at_ms: i64,
        status_ok: bool,
        error_message: Option<String>,
    ) -> LlmSpanRecord {
        let input_messages_json = if self.prompt.trim().is_empty() {
            "[]".to_string()
        } else {
            serde_json::json!([{ "role": "user", "content": self.prompt }]).to_string()
        };
        let output_content = if !self.steps.is_empty() {
            self.steps.join("\n")
        } else if let Some(ref err) = error_message {
            err.clone()
        } else {
            format!("{} subagent", self.role)
        };
        let attributes_json = serde_json::json!({
            "harness": self.harness,
            "orchestrator": self.orchestrator,
            "role": self.role,
            "workspace": self.project_name,
            "step_count": self.steps.len(),
            "telemetry_kind": "vendor_subagent",
        })
        .to_string();
        LlmSpanRecord {
            span_id: self.span_id.clone(),
            trace_id: self.trace_id_hex.clone(),
            parent_span_id: self.parent_span_id.clone(),
            span_name: self.role.clone(),
            span_kind: "AGENT".to_string(),
            project_name: self.project_name.clone(),
            started_at_ms: self.started_at_ms,
            ended_at_ms: ended_at_ms.max(self.started_at_ms),
            latency_ms: ended_at_ms.saturating_sub(self.started_at_ms).max(1) as f64,
            ttft_ms: None,
            decode_tps: None,
            node: self.node.clone(),
            provider: self.harness.to_ascii_lowercase().replace(' ', "-"),
            model: self.model.clone(),
            asked_model: self.model.clone(),
            status_code: Some(if status_ok { 200 } else { 500 }),
            status_ok,
            error_message,
            prompt_tokens: 0,
            completion_tokens: 0,
            reasoning_tokens: 0,
            total_tokens: 0,
            input_messages_json,
            output_content,
            reasoning_content: String::new(),
            tool_calls_json: "[]".to_string(),
            attributes_json,
            source: "hook".to_string(),
        }
    }
}

impl ActiveVendorTool {
    fn to_span(
        &self,
        ended_at_ms: i64,
        status_ok: bool,
        error_message: Option<String>,
    ) -> LlmSpanRecord {
        let input_text = self
            .detail
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or(self.args_preview.as_deref())
            .unwrap_or(&self.tool_label);
        let input_messages_json =
            serde_json::json!([{ "role": "tool_call", "content": truncate_utf8(input_text, 1024) }])
                .to_string();
        let tool_calls_json = serde_json::json!([{
            "name": self.tool_label,
            "arguments": self.args_preview.as_deref().or(self.detail.as_deref()).unwrap_or(""),
        }])
        .to_string();
        let output_content = if let Some(ref err) = error_message {
            err.clone()
        } else if let Some(ref detail) = self.detail {
            format!("{} ({})", self.tool_label, detail)
        } else {
            self.tool_label.clone()
        };
        let attributes_json = serde_json::json!({
            "harness": self.harness,
            "tool_name": self.tool_label,
            "workspace": self.project_name,
            "detail": self.detail,
            "telemetry_kind": "vendor_tool",
        })
        .to_string();
        LlmSpanRecord {
            span_id: self.span_id.clone(),
            trace_id: self.trace_id_hex.clone(),
            parent_span_id: Some(self.parent_span_id.clone()),
            span_name: self.tool_label.clone(),
            span_kind: "TOOL".to_string(),
            project_name: self.project_name.clone(),
            started_at_ms: self.started_at_ms,
            ended_at_ms: ended_at_ms.max(self.started_at_ms),
            latency_ms: ended_at_ms.saturating_sub(self.started_at_ms).max(1) as f64,
            ttft_ms: None,
            decode_tps: None,
            node: self.node.clone(),
            provider: self.harness.to_ascii_lowercase().replace(' ', "-"),
            model: self.model.clone(),
            asked_model: self.model.clone(),
            status_code: Some(if status_ok { 200 } else { 500 }),
            status_ok,
            error_message,
            prompt_tokens: 0,
            completion_tokens: 0,
            reasoning_tokens: 0,
            total_tokens: 0,
            input_messages_json,
            output_content,
            reasoning_content: String::new(),
            tool_calls_json,
            attributes_json,
            source: "hook".to_string(),
        }
    }
}

pub struct DaemonState {
    pub config: AppConfig,
    pub config_path: Option<PathBuf>,
    live_remote_nodes: StdRwLock<Vec<RemoteNode>>,
    setup_completed: AtomicBool,
    pub registry: ModelRegistry,
    pub client: reqwest::Client,
    pub prober: BackendProber,
    pub remote_prober: RemoteNodeProber,
    pub store: Arc<Mutex<TelemetryStore>>,
    pub collector: Arc<Mutex<TelemetryCollector>>,
    pub host_profile: HostProfile,
    pub wake_lock: WakeLockManager,
    pub events_tx: broadcast::Sender<StreamEvent>,
    /// Ordered local feed for live hook output. Never hydrate private snippets into shared state.
    pub(crate) local_swarm_tx: broadcast::Sender<SwarmEvent>,
    pub trace_tx: mpsc::Sender<LlmSpanRecord>,
    pub latest_hardware: Arc<RwLock<HardwareSnapshot>>,
    pub latest_snapshot: Arc<RwLock<Option<DashboardSnapshot>>>,
    pub runtime: Arc<Mutex<RuntimeMetrics>>,
    hive: Mutex<SwarmTracker>,
    pub(crate) hook_output: Mutex<crate::hooks::HookOutput>,
    pub(crate) codex_projects: Mutex<crate::hooks::CodexProjects>,
    #[cfg(unix)]
    pub(crate) codex_commands: Mutex<crate::hooks::codex_commands::Pending>,
    coding_eval_cache: Mutex<CodingEvalCache>,
    /// Tracks Antigravity background `invoke_subagent`/`swarm`/`run_workflow` launches until the
    /// spawned subagent conversation fires its first hook (`SessionStart`/`PreInvocation`/`PreToolUse`).
    pending_subagent_launches: Mutex<Vec<PendingSubagentLaunch>>,
    subagent_convs: Mutex<HashMap<String, ActiveSubagentConv>>,
    known_parent_convs: Mutex<HashMap<String, i64>>,
    external_subagents: Mutex<HashMap<String, ExternalSubagentEntry>>,
    vendor_traces: Mutex<VendorTraceTracker>,
    tasks_global_paused: AtomicBool,
    /// Serializes scheduler claims, cancellations and completion writes. Never held over await.
    pub(crate) task_runs: Mutex<HashMap<String, tokio_util::sync::CancellationToken>>,
    pub(crate) agy_watchers: Mutex<std::collections::HashSet<String>>,
    external_tasks: Mutex<HashMap<String, ScheduledTaskRecord>>,
    pub orchestrate_jobs: Arc<crate::orchestrator::jobs::OrchestrateJobRegistry>,
    pub agents: crate::agents::control::Agents,
    /// Session cache of HTTP 403 permission-denied `(node, model)` pairs (1-hour TTL).
    forbidden_models: Mutex<HashMap<(String, String), Instant>>,
    next_request_seq: AtomicU64,
}

impl DaemonState {
    pub fn new(
        config: AppConfig,
        store: TelemetryStore,
        mut collector: TelemetryCollector,
    ) -> Self {
        let host_profile = collector.host_profile().clone();
        let initial_hw = collector.sample();
        let wake_mode = config.effective_wake_lock_mode(host_profile.is_laptop);
        let wake_lock = WakeLockManager::new(wake_mode);
        let registry = ModelRegistry::with_custom_entries(config.custom_aliases.clone());
        let client = reqwest::Client::builder()
            .user_agent(GATEWAY_USER_AGENT)
            .connect_timeout(Duration::from_secs(10))
            .tcp_keepalive(Duration::from_secs(20))
            .pool_idle_timeout(Duration::from_secs(60))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        let prober = BackendProber::new();
        let remote_prober = RemoteNodeProber::new();
        let (events_tx, _) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        let (imp_evals, imp_profiles) = store.import_legacy_orch_files_if_empty(
            &config.storage.coding_evals_path,
            &config.storage.model_profiles_path,
        );
        if imp_evals > 0 || imp_profiles > 0 {
            info!(
                imported_evals = imp_evals,
                imported_profiles = imp_profiles,
                "imported legacy local-orchestrator evals and model profiles into SQLite"
            );
        }
        let store = Arc::new(Mutex::new(store));
        let (trace_tx, mut trace_rx) = mpsc::channel::<LlmSpanRecord>(1024);

        // Background trace writer persists spans off the proxy request hot path.
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let store_writer = Arc::clone(&store);
            handle.spawn(async move {
                while let Some(first) = trace_rx.recv().await {
                    let mut batch = Vec::with_capacity(16);
                    batch.push(first);
                    while batch.len() < 64 {
                        match trace_rx.try_recv() {
                            Ok(next) => batch.push(next),
                            Err(_) => break,
                        }
                    }
                    let store_c = Arc::clone(&store_writer);
                    let _ = tokio::task::spawn_blocking(move || {
                        let mut guard = store_c
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        if let Err(err) = guard.insert_llm_spans_batch(&batch) {
                            warn!(error = %err, count = batch.len(), "failed to persist LLM spans");
                        }
                    })
                    .await;
                }
            });
        }

        let initial_remote_nodes = config.remote_nodes.clone();
        let initial_setup_completed = config.ui.setup_completed;
        let agents = crate::agents::control::Agents::new(config.agent_control);

        let mut initial_hive = SwarmTracker::default();
        let mut initial_external_tasks: HashMap<String, ScheduledTaskRecord> = HashMap::new();
        let boot_now_ms = now_epoch_ms();
        if let Ok(guard) = store.lock()
            && let Ok(persisted_tasks) = guard.list_scheduled_tasks()
        {
            for mut task in persisted_tasks {
                if task.state == TaskOrbState::Killed {
                    continue;
                }
                // Purge any legacy persisted external shell/daemon tasks — only recurring
                // external crons should resurrect across `murmurd` restarts.
                if !Self::should_persist_task(&task) {
                    let _ = guard.delete_scheduled_task(&task.id);
                    continue;
                }
                // No native worker survives the daemon. Never replay an interrupted
                // one-shot. Re-arm recurring work at its next future tick only.
                let interrupted = !task.is_external && task.state == TaskOrbState::Running;
                if interrupted {
                    task.last_ok = None;
                    task.last_output = "Daemon restarted before the result was recorded".into();
                    task.updated_at_ms = boot_now_ms;
                    task.next_run_at_ms = None;
                    task.state = if task.ephemeral_oneshot || task.trigger_kind == TaskTriggerKind::OneShot {
                        TaskOrbState::Failed
                    } else {
                        TaskOrbState::Armed
                    };
                }
                let roll_forward = task.state == TaskOrbState::Armed
                    && !task.ephemeral_oneshot && task.trigger_kind != TaskTriggerKind::OneShot
                    && task.next_run_at_ms.is_none_or(|n| n <= boot_now_ms)
                    && (task.cron_expr.is_some() || interrupted);
                if roll_forward {
                    match task.cron_expr.as_deref().map(|expr| compute_next_run_ms(expr, boot_now_ms)) {
                        Some(Ok(next)) => task.next_run_at_ms = Some(next),
                        Some(Err(reason)) => {
                            task.state = TaskOrbState::Failed;
                            task.next_run_at_ms = None;
                            task.last_output = reason;
                        }
                        None => task.next_run_at_ms = Some(boot_now_ms + crate::task_runner::FALLBACK_RESCHEDULE_MS),
                    }
                }
                // Native lookups and the due scanner read SQLite, not initial_hive.
                if (interrupted || roll_forward) && let Err(err) = guard.upsert_scheduled_task(&task) {
                    warn!(error = %err, "could not persist recovered task");
                }
                if task.is_external {
                    initial_external_tasks.insert(task.id.clone(), task.clone());
                }
                initial_hive.tasks.insert(task.id.clone(), task);
            }
        }

        Self {
            config,
            config_path: None,
            live_remote_nodes: StdRwLock::new(initial_remote_nodes),
            setup_completed: AtomicBool::new(initial_setup_completed),
            registry,
            client,
            prober,
            remote_prober,
            store,
            collector: Arc::new(Mutex::new(collector)),
            host_profile,
            wake_lock,
            events_tx,
            local_swarm_tx: broadcast::channel(EVENT_CHANNEL_CAPACITY).0,
            trace_tx,
            latest_hardware: Arc::new(RwLock::new(initial_hw)),
            latest_snapshot: Arc::new(RwLock::new(None)),
            runtime: Arc::new(Mutex::new(RuntimeMetrics::default())),
            hive: Mutex::new(initial_hive),
            hook_output: Mutex::default(),
            codex_projects: Mutex::default(),
            #[cfg(unix)]
            codex_commands: Mutex::default(),
            coding_eval_cache: Mutex::new(CodingEvalCache::default()),
            pending_subagent_launches: Mutex::new(Vec::new()),
            subagent_convs: Mutex::new(HashMap::new()),
            known_parent_convs: Mutex::new(HashMap::new()),
            external_subagents: Mutex::new(HashMap::new()),
            vendor_traces: Mutex::new(VendorTraceTracker::default()),
            tasks_global_paused: AtomicBool::new(false),
            task_runs: Mutex::new(HashMap::new()),
            agy_watchers: Mutex::default(),
            external_tasks: Mutex::new(initial_external_tasks),
            orchestrate_jobs: Arc::new(crate::orchestrator::jobs::OrchestrateJobRegistry::new()),
            agents,
            forbidden_models: Mutex::new(HashMap::new()),
            next_request_seq: AtomicU64::new(1),
        }
    }

    /// Discovery and model permissions both depend on the active credential.
    pub(crate) async fn key_changed(&self, env: &str) {
        let names: std::collections::HashSet<_> = self.effective_config().effective_remote_nodes()
            .into_iter()
            .filter(|node| node.api_key_env.as_deref().map(str::trim) == Some(env.trim()))
            .map(|node| node.name.to_ascii_lowercase())
            .collect();
        self.remote_prober.invalidate_nodes(&names).await;
        self.forbidden_models.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|(node, _), _| !names.contains(node));
    }

    /// Cache an HTTP 403 permission-denied `(node, model)` for 1 hour so routing and compact
    /// fleet discovery skip subscription-gated models automatically.
    pub fn mark_model_forbidden(&self, node: &str, model: &str) {
        let node_l = node.trim().to_ascii_lowercase();
        let stripped = model
            .trim()
            .strip_prefix(&format!("{}/", node.trim()))
            .or_else(|| {
                let p = format!("{node_l}/");
                let ml = model.trim().to_ascii_lowercase();
                if ml.starts_with(&p) {
                    Some(&model.trim()[p.len()..])
                } else {
                    None
                }
            })
            .unwrap_or(model.trim())
            .to_ascii_lowercase();
        if node_l.is_empty() || stripped.is_empty() {
            return;
        }
        let mut guard = self
            .forbidden_models
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert((node_l, stripped), Instant::now());
    }

    /// Returns `true` if `(node, model)` returned HTTP 403 within the last hour.
    pub fn is_model_forbidden(&self, node: &str, model: &str) -> bool {
        const FORBIDDEN_TTL: Duration = Duration::from_secs(3600);
        let node_l = node.trim().to_ascii_lowercase();
        let p = format!("{node_l}/");
        let ml = model.trim().to_ascii_lowercase();
        let stripped = ml.strip_prefix(&p).unwrap_or(&ml).to_string();
        let mut guard = self
            .forbidden_models
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = Instant::now();
        guard.retain(|_, ts| now.saturating_duration_since(*ts) < FORBIDDEN_TTL);
        guard.contains_key(&(node_l, stripped))
    }

    pub fn with_config_path(mut self, path: PathBuf) -> Self {
        self.config_path = Some(path);
        self
    }

    /// Sets the token for agent control. Without one, all of its requests are refused.
    pub fn with_agent_token(mut self, token: crate::token::AgentToken) -> Self {
        self.agents.token = token;
        self
    }

    /// The key that programs on this machine need for agent control.
    pub fn with_local_key(mut self, key: &str) -> Self {
        self.agents.local = crate::token::AgentToken::of(key);
        self
    }

    /// Returns a view of the daemon config incorporating live runtime mutations
    /// (added/removed BYOK or custom remote nodes and onboarding completion state).
    pub fn effective_config(&self) -> AppConfig {
        let mut cfg = self.config.clone();
        if let Ok(nodes) = self.live_remote_nodes.read() {
            cfg.remote_nodes = nodes.clone();
        }
        cfg.ui.setup_completed = self.setup_completed.load(Ordering::Relaxed);
        cfg.agent_control = self.agents.is_on();
        cfg
    }

    pub fn upsert_remote_node(&self, node: RemoteNode) {
        if let Ok(mut nodes) = self.live_remote_nodes.write() {
            if let Some(existing) = nodes
                .iter_mut()
                .find(|n| n.name.eq_ignore_ascii_case(&node.name))
            {
                *existing = node;
            } else {
                nodes.push(node);
            }
        }
    }

    pub fn remove_remote_node(&self, name: &str) -> bool {
        if let Ok(mut nodes) = self.live_remote_nodes.write() {
            let before = nodes.len();
            nodes.retain(|n| !n.name.eq_ignore_ascii_case(name));
            nodes.len() < before
        } else {
            false
        }
    }

    pub fn set_setup_completed(&self, done: bool) {
        self.setup_completed.store(done, Ordering::Relaxed);
    }

    pub fn tasks_global_paused(&self) -> bool {
        self.tasks_global_paused.load(Ordering::Relaxed)
    }

    pub fn set_tasks_global_paused(&self, paused: bool) {
        self.tasks_global_paused.store(paused, Ordering::Relaxed);
    }

    /// Merges persisted native SQLite scheduled tasks with live external Task Orbs,
    /// sorted by `updated_at_ms` desc, filtering out killed tasks older than 10s.
    /// Resolves the canonical orchestrator name for a workspace-scoped `murmur run` /
    /// `orchestrate_file` call: inherits the active real harness owning that workspace
    /// (e.g. `Antigravity · FuzzerLLM`) when `requested` is missing or generic (`murmur-daemon`).
    pub fn resolve_workspace_orchestrator(
        &self,
        workspace: &str,
        requested: Option<&str>,
    ) -> String {
        let ws_base = std::path::Path::new(workspace.trim())
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(req) = requested.map(str::trim).filter(|s| !s.is_empty()) {
            let (h, req_ws) = split_orchestrator_id(req);
            if !is_generic_transport_client(&h) {
                return compose_orchestrator_id(&h, req_ws.as_deref().or(ws_base), None);
            }
        }
        if let Some(ws_name) = ws_base
            && let Ok(tracker) = self.hive.lock()
            && let Some(owner) = tracker
                .orchestrators
                .values()
                .filter(|o| {
                    !is_generic_transport_client(&split_orchestrator_id(&o.name).0)
                        && o.workspace
                            .as_deref()
                            .is_some_and(|w| w.eq_ignore_ascii_case(ws_name))
                })
                .max_by_key(|o| (!o.status.eq_ignore_ascii_case("idle"), o.updated_at_ms))
        {
            return owner.name.clone();
        }
        compose_orchestrator_id("murmur-daemon", ws_base, None)
    }

    pub fn list_all_tasks(&self) -> Vec<ScheduledTaskRecord> {
        let now_ms = now_epoch_ms();
        let mut by_id: HashMap<String, ScheduledTaskRecord> = HashMap::new();
        if let Ok(guard) = self.store.lock()
            && let Ok(persisted) = guard.list_scheduled_tasks()
        {
            for t in persisted {
                by_id.insert(t.id.clone(), t);
            }
        }
        if let Ok(ext) = self.external_tasks.lock() {
            for (k, v) in ext.iter() {
                by_id.insert(k.clone(), v.clone());
            }
        }
        let mut list: Vec<ScheduledTaskRecord> = by_id
            .into_values()
            .filter(|t| {
                if t.state == TaskOrbState::Killed
                    && now_ms.saturating_sub(t.updated_at_ms) > 10_000
                {
                    return false;
                }
                if t.ephemeral_oneshot
                    && matches!(t.state, TaskOrbState::Done | TaskOrbState::Failed)
                    && now_ms.saturating_sub(t.updated_at_ms) > 12_000
                {
                    return false;
                }
                true
            })
            .collect();
        list.sort_by_key(|t| std::cmp::Reverse(t.updated_at_ms));
        list
    }

    /// Include recently finished commands so a late status cannot revive a killed orb.
    pub(crate) fn external_command(&self, scope: &str, remote: &str) -> Option<ScheduledTaskRecord> {
        self.external_tasks.lock().ok()?.values().find(|task| {
            task.vendor_task_id.as_deref() == Some(remote)
                && task.id.split('-').nth(2) == Some(scope)
                && (task.id.starts_with("ext-cmd-") || task.id.starts_with("ext-daemon-"))
        }).cloned()
    }

    pub(crate) fn running_external_commands(&self) -> Vec<ScheduledTaskRecord> {
        let Ok(tasks) = self.external_tasks.lock() else { return Vec::new() };
        tasks.values().filter(|task| task.state == TaskOrbState::Running
            && (task.id.starts_with("ext-cmd-") || task.id.starts_with("ext-daemon-")))
            .cloned().collect()
    }

    /// The CLI process has ended. A foreground hook without a matching post
    /// no longer represents live work. Retire the observation like a deletion,
    /// without signalling a process or guessing the shell's exit code.
    pub(crate) fn retire_cli_commands(&self, worker: &str) {
        let _guard = self.task_runs.lock().unwrap_or_else(|e| e.into_inner());
        let removed = {
            let Ok(mut tasks) = self.external_tasks.lock() else { return };
            let mut removed = Vec::new();
            tasks.retain(|_, task| {
                let scoped = task.id.splitn(4, '-').nth(3).and_then(|id| id.split_once('/'));
                let owned = match scoped {
                    Some((owner, _)) => owner == worker,
                    None => task.parent_request_id.as_deref() == Some(worker),
                };
                if owned && task.is_external && task.ephemeral_oneshot
                    && task.id.starts_with("ext-cmd-") && task.state == TaskOrbState::Running
                    && task.vendor_task_id.is_none() && task.last_output != "background"
                {
                    removed.push(task.clone());
                    return false;
                }
                true
            });
            removed
        };
        for mut task in removed {
            task.state = TaskOrbState::Killed;
            task.last_ok = None;
            task.updated_at_ms = now_epoch_ms();
            self.record_swarm_event(SwarmEvent::TaskOrb {
                ts_ms: task.updated_at_ms, task: Box::new(task), heartbeat: false,
            });
        }
    }

    pub fn get_task(&self, id: &str) -> Option<ScheduledTaskRecord> {
        if let Ok(ext) = self.external_tasks.lock()
            && let Some(t) = ext.get(id)
        {
            return Some(t.clone());
        }
        if let Ok(guard) = self.store.lock()
            && let Ok(persisted) = guard.list_scheduled_tasks()
        {
            return persisted.into_iter().find(|t| t.id == id);
        }
        None
    }

    /// Returns `true` for tasks that should survive `murmurd` restarts in SQLite:
    /// all native tasks plus recurring external cron schedules (never ephemeral `[CMD]` or
    /// host `ext-daemon-*` shell commands whose lifetime is not tracked across restarts).
    fn should_persist_task(task: &ScheduledTaskRecord) -> bool {
        !task.is_external
            || (!task.id.starts_with("ext-cmd-")
                && !task.id.starts_with("ext-daemon-")
                && !task.ephemeral_oneshot
                && task.trigger_kind == TaskTriggerKind::Cron)
    }

    /// Persists native tasks and recurring external cron/interval tasks to SQLite while keeping
    /// transient external `[CMD]` / one-shot tasks in memory, and broadcasts `SwarmEvent::TaskOrb`.
    pub fn upsert_scheduled_task(&self, task: &ScheduledTaskRecord, heartbeat: bool) {
        if task.is_external
            && let Ok(mut ext) = self.external_tasks.lock()
        {
            ext.insert(task.id.clone(), task.clone());
        }
        if Self::should_persist_task(task)
            && let Ok(guard) = self.store.lock()
        {
            if task.is_external && task.state == TaskOrbState::Killed {
                let _ = guard.delete_scheduled_task(&task.id);
            } else if let Err(err) = guard.upsert_scheduled_task(task) {
                warn!(error = %err, task_id = %task.id, "failed to persist scheduled task");
            }
        }
        self.record_swarm_event(SwarmEvent::TaskOrb {
            ts_ms: now_epoch_ms(),
            task: Box::new(task.clone()),
            heartbeat,
        });
    }

    /// Advances overdue external hook-observed cron schedules to their next fire window,
    /// transitions expired external one-shot timers (`schedule(DurationSeconds=...)`) to `Killed`
    /// after a 15-second grace window so they do not stay `Armed` forever with negative
    /// countdowns, expires external crons that miss 2 consecutive scheduled ticks without a
    /// real `PreInvocation` heartbeat (for example after being cancelled via a mismatched task ID),
    /// and prunes stale terminal ephemeral external tasks from memory.
    pub fn reconcile_external_scheduled_tasks(&self, now_ms: i64) -> usize {
        const EXTERNAL_SCHEDULE_FIRE_GRACE_MS: i64 = 15_000;
        const EXTERNAL_CRON_HEARTBEAT_GRACE_MS: i64 = 300_000;
        const EXTERNAL_CRON_MAX_MISSED_TICKS: u32 = 2;
        const TERMINAL_EPHEMERAL_TASK_GC_MS: i64 = 60_000;

        let due_external: Vec<ScheduledTaskRecord> = {
            let Ok(mut ext) = self.external_tasks.lock() else {
                return 0;
            };
            ext.retain(|_, t| {
                let stale_killed = t.state == TaskOrbState::Killed
                    && now_ms.saturating_sub(t.updated_at_ms) > TERMINAL_EPHEMERAL_TASK_GC_MS;
                let stale_ephemeral = t.ephemeral_oneshot
                    && matches!(t.state, TaskOrbState::Done | TaskOrbState::Failed)
                    && now_ms.saturating_sub(t.updated_at_ms) > TERMINAL_EPHEMERAL_TASK_GC_MS;
                !(stale_killed || stale_ephemeral)
            });
            ext.values()
                .filter(|t| {
                    if !t.is_external || t.state != TaskOrbState::Armed {
                        return false;
                    }
                    let grace = if t.trigger_kind == TaskTriggerKind::Cron {
                        EXTERNAL_CRON_HEARTBEAT_GRACE_MS
                    } else {
                        EXTERNAL_SCHEDULE_FIRE_GRACE_MS
                    };
                    t.next_run_at_ms
                        .is_some_and(|n| now_ms >= n.saturating_add(grace))
                })
                .cloned()
                .collect()
        };

        let mut updated = 0usize;
        for mut task in due_external {
            let _guard = self.task_runs.lock().unwrap_or_else(|e| e.into_inner());
            if self.get_task(&task.id).as_ref() != Some(&task) {
                continue;
            }
            if task.trigger_kind == TaskTriggerKind::OneShot || task.ephemeral_oneshot {
                // A deadline alone is not evidence that the vendor ran the task.
                task.state = TaskOrbState::Killed;
                task.last_output = "Timer expired without a vendor event".into();
                task.next_run_at_ms = None;
                task.updated_at_ms = now_ms;
                self.upsert_scheduled_task(&task, true);
                updated += 1;
            } else if task.trigger_kind == TaskTriggerKind::Cron
                && let Some(ref expr) = task.cron_expr
                && let Ok(next_ms) = compute_next_run_ms(expr, now_ms)
            {
                let prev_missed = task
                    .last_output
                    .strip_prefix("missed:")
                    .and_then(|s| s.parse::<u32>().ok())
                    .unwrap_or(0);
                let missed = prev_missed.saturating_add(1);
                if missed >= EXTERNAL_CRON_MAX_MISSED_TICKS {
                    task.state = TaskOrbState::Killed;
                    task.last_output = format!("expired after {missed} missed ticks");
                    task.next_run_at_ms = None;
                    task.updated_at_ms = now_ms;
                    self.upsert_scheduled_task(&task, false);
                } else {
                    task.last_output = format!("missed:{missed}");
                    task.next_run_at_ms = Some(next_ms);
                    task.updated_at_ms = now_ms;
                    self.upsert_scheduled_task(&task, false);
                }
                updated += 1;
            }
        }
        updated
    }

    /// Apply a UI or MCP transition to the current record, never a pre-delete copy.
    pub fn set_task_state(&self, id: &str, next: TaskOrbState) -> Option<ScheduledTaskRecord> {
        let mut runs = self.task_runs.lock().unwrap_or_else(|e| e.into_inner());
        let mut task = self.get_task(id)?;
        // A late resume or pause must never resurrect a cancelled record.
        if task.state == TaskOrbState::Killed && next != TaskOrbState::Killed {
            return None;
        }
        if next == TaskOrbState::Killed {
            if let Some(cancel) = runs.remove(id) {
                cancel.cancel();
            }
            task.next_run_at_ms = None;
        }
        task.state = next;
        task.updated_at_ms = now_epoch_ms();
        self.upsert_scheduled_task(&task, next == TaskOrbState::Armed);
        Some(task)
    }

    /// Removes a task from SQLite / `external_tasks` and emits a `Killed` `TaskOrb` event.
    pub fn delete_task(&self, id: &str) -> bool {
        let mut runs = self.task_runs.lock().unwrap_or_else(|e| e.into_inner());
        let mut removed = self.get_task(id);
        let mut existed = false;
        if let Ok(mut ext) = self.external_tasks.lock()
            && let Some(t) = ext.remove(id)
        {
            removed = Some(t);
            existed = true;
        }
        if let Ok(guard) = self.store.lock()
            && let Ok(deleted) = guard.delete_scheduled_task(id)
            && deleted
        {
            existed = true;
        }
        if !existed {
            return false;
        }
        if let Some(cancel) = runs.remove(id) {
            cancel.cancel();
        }
        if let Some(mut task) = removed {
            task.state = TaskOrbState::Killed;
            task.updated_at_ms = now_epoch_ms();
            self.record_swarm_event(SwarmEvent::TaskOrb {
                ts_ms: task.updated_at_ms,
                task: Box::new(task),
                heartbeat: false,
            });
        }
        existed
    }

    /// Resolves an OTLP `project_name` to a live workspace-matched Orchestrator Core if active.
    pub fn resolve_otlp_orchestrator(&self, project_name: &str) -> String {
        let trimmed = project_name.trim();
        if !trimmed.is_empty()
            && let Ok(tracker) = self.hive.lock()
        {
            let norm = trimmed.to_ascii_lowercase();
            let matched = tracker
                .orchestrators
                .values()
                .filter(|o| {
                    o.workspace
                        .as_deref()
                        .is_some_and(|w| w.trim().to_ascii_lowercase() == norm)
                })
                .max_by_key(|o| (!o.status.eq_ignore_ascii_case("idle"), o.updated_at_ms))
                .map(|o| o.name.clone());
            if let Some(name) = matched {
                return name;
            }
        }
        if trimmed.is_empty() {
            "OTLP".to_string()
        } else {
            trimmed.to_string()
        }
    }

    /// Records the full filesystem workspace path for an orchestrator so the GUI can pre-fill
    /// folder paths when opening Chat on an active orchestrator core.
    pub fn note_orchestrator_workspace_path(
        &self,
        orchestrator: &str,
        session_id: Option<&str>,
        path: &str,
    ) {
        let trimmed = path.trim();
        if trimmed.is_empty() || !std::path::Path::new(trimmed).is_absolute() {
            return;
        }
        let now_ms = now_epoch_ms();
        let mut tracker = self
            .hive
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (orch_key, clean_name, ws) =
            tracker.resolve_canonical_orch(orchestrator, session_id, now_ms);
        let entry = tracker
            .orchestrators
            .entry(orch_key.clone())
            .or_insert_with(|| SwarmOrchestratorState {
                name: clean_name.clone(),
                workspace: ws.clone(),
                ..Default::default()
            });
        entry.workspace_path = Some(trimmed.to_string());
        if tracker.orchestrator.name.trim().to_ascii_lowercase() == orch_key {
            tracker.orchestrator.workspace_path = Some(trimmed.to_string());
        }
    }

    /// Updates the in-memory Swarm tracker and broadcasts the canonicalized event over `/api/v1/stream`.
    /// Bare phantom MCP-init events suppressed by the tracker are NOT broadcast to the GUI.
    pub fn record_swarm_event(&self, event: SwarmEvent) {
        let now_ms = now_epoch_ms();
        let canonical = {
            let mut tracker = self
                .hive
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            tracker.apply(&event, now_ms)
        };
        if let Some(ev) = canonical {
            if self.local_swarm_tx.receiver_count() > 0 {
                let _ = self.local_swarm_tx.send(ev.clone());
            }
            let _ = self.events_tx.send(StreamEvent::Swarm { event: ev });
        }
    }

    pub(crate) fn record_local_prompt(&self, id: &str, start: i64, text: String) {
        let Ok(mut hive) = self.hive.lock() else { return };
        let Some(run) = hive.runs.get(id) else { return };
        if run.started_at_ms != start || run.phase.is_terminal() || run.peer_access.is_some()
            || run.task_type.as_deref() != Some("subagent") || !run.prompt_preview.is_empty()
            || murmur_core::swarm::is_thisbe_peer(&run.orchestrator)
            || hive.local_prompts.contains_key(id) { return; }
        hive.local_prompts.insert(id.into(), (start, text.clone()));
        let _ = self.local_swarm_tx.send(SwarmEvent::WorkerPrompt {
            request_id: id.into(), started_at_ms: start, text,
        });
    }

    pub(crate) fn owner_swarm_snapshot(&self) -> SwarmSnapshotResponse {
        let mut hive = self.hive.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut snapshot = hive.snapshot(now_epoch_ms());
        for run in &mut snapshot.runs {
            if let Some((_, text)) = hive.local_prompts.get(&run.request_id) {
                run.prompt_preview.clone_from(text);
            }
        }
        snapshot
    }

    pub(crate) fn record_local_output(&self, event: SwarmEvent) {
        let SwarmEvent::Token { request_id, token_kind: SwarmTokenKind::Output, text, .. } = &event else { return };
        if text.is_empty() || self.local_swarm_tx.receiver_count() == 0 { return; }
        let Ok(hive) = self.hive.lock() else { return };
        if hive.runs.get(request_id).is_some_and(|run| !run.phase.is_terminal()
            && run.peer_access.is_none() && run.task_type.as_deref() == Some("subagent"))
        {
            let _ = self.local_swarm_tx.send(event);
        }
    }

    pub(crate) fn cli_run_active(&self, id: &str) -> bool {
        self.hive.lock().is_ok_and(|h| h.runs.get(id).is_some_and(|r|
            r.correlation_id.as_deref() == Some(id) && !r.phase.is_terminal() && r.ended_at_ms.is_none()))
    }

    /// A local CLI's hook carries the request label minted by the MCP bridge.
    /// Resolve only a still-open run for the exact vendor, never by recency.
    pub(crate) fn open_cli_run(&self, id: &str, node: &str) -> Option<SwarmRunSummary> {
        id.strip_prefix("cli-")?.parse::<u64>().ok()?;
        let tracker = self.hive.lock().ok()?;
        let run = tracker.runs.get(id)?;
        (run.node == node && run.correlation_id.as_deref() == Some(id)
            && !run.phase.is_terminal() && run.ended_at_ms.is_none()).then(|| run.clone())
    }

    /// Snapshot the candidate chat owners before the MCP caller reads any Git
    /// metadata. A session that moved must not match an older active_sessions entry.
    pub(crate) fn mcp_chat_owners(
        &self, harness: &str, session: Option<&str>,
    ) -> Vec<SwarmOrchestratorState> {
        let tracker = self.hive.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        tracker.mcp_chat_owners(harness, session, now_epoch_ms())
    }

    /// Returns the most recently active canonical orchestrator within `max_age_ms`
    /// for smart auto-correlation of unattributed local proxy / MCP calls.
    pub fn recent_active_orchestrator(&self, max_age_ms: i64) -> Option<String> {
        let now_ms = now_epoch_ms();
        let tracker = self
            .hive
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        tracker.recent_active_orchestrator(now_ms, max_age_ms)
    }

    /// Context-aware orchestrator correlation for unattributed proxy calls using workspace
    /// mentions and active/recent `(node, model)` LLM ownership.
    pub fn correlate_unattributed_orchestrator(
        &self,
        max_age_ms: i64,
        node: &str,
        model: &str,
        prompt_preview: &str,
        system_preview: Option<&str>,
    ) -> Option<String> {
        let now_ms = now_epoch_ms();
        let tracker = self
            .hive
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        tracker.correlate_unattributed_orchestrator(
            now_ms,
            max_age_ms,
            node,
            model,
            prompt_preview,
            system_preview,
        )
    }

    /// Project folders only. Avoid copying the run history on every local sharing refresh.
    pub(crate) fn swarm_workspaces(&self) -> std::collections::BTreeSet<std::path::PathBuf> {
        let tracker = self.hive.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        tracker.orchestrators.values()
            .chain(std::iter::once(&tracker.orchestrator))
            .filter_map(|orch| orch.workspace_path.as_ref())
            .map(std::path::PathBuf::from)
            .filter(|path| path.is_absolute())
            .collect()
    }

    /// Returns a snapshot of the orchestrator state and active/recent Swarm runs
    /// sorted by `started_at_ms` descending.
    pub fn swarm_snapshot(&self) -> SwarmSnapshotResponse {
        let now_ms = now_epoch_ms();
        let mut tracker = self
            .hive
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        tracker.snapshot(now_ms)
    }

    /// Loads aggregated coding evals + learned model profiles from SQLite merged cleanly with
    /// any live external JSONL/JSON records on disk (deduplicated so out-of-band appends reload
    /// immediately on file mtime/size change).
    pub fn coding_evals_response(&self) -> CodingEvalsResponse {
        self.coding_evals_for_task(None)
    }

    // Filter before aggregation so the rates, sample counts, and last run all
    // refer to the same task. The shared cache contains only all-task results.
    pub(crate) fn coding_evals_for_task(&self, task: Option<&str>) -> CodingEvalsResponse {
        let evals_path = &self.config.storage.coding_evals_path;
        let profiles_path = &self.config.storage.model_profiles_path;
        let evals_sig = file_mtime_sig(evals_path);
        let profiles_sig = file_mtime_sig(profiles_path);

        let (db_evals, db_profiles) = {
            let guard = self
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (
                guard.load_coding_evals_from_db().unwrap_or_default(),
                guard.list_orch_profiles().unwrap_or_default(),
            )
        };

        if task.is_none()
            && let Ok(cache) = self.coding_eval_cache.lock()
            && cache.evals_sig == evals_sig
            && cache.profiles_sig == profiles_sig
            && cache.db_eval_count == db_evals.len()
            && cache.db_profile_count == db_profiles.len()
            && let Some(ref resp) = cache.cached
        {
            return resp.clone();
        }

        let db_eval_count = db_evals.len();
        let mut merged_evals = db_evals;
        let mut seen: std::collections::HashSet<(String, String, String, String, u32, u64)> =
            merged_evals
                .iter()
                .map(|r| {
                    (
                        r.ts.clone(),
                        r.node.clone(),
                        r.model_id.clone(),
                        r.task_type.clone(),
                        r.attempts,
                        r.completion_tokens,
                    )
                })
                .collect();

        if let Ok(raw) = fs::read_to_string(evals_path) {
            for line in raw.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if let Ok(rec) = serde_json::from_str::<CodingEvalRecord>(trimmed) {
                    let key = (
                        rec.ts.clone(),
                        rec.node.clone(),
                        rec.model_id.clone(),
                        rec.task_type.clone(),
                        rec.attempts,
                        rec.completion_tokens,
                    );
                    if seen.insert(key) {
                        merged_evals.push(rec);
                    }
                }
            }
        }

        let mut profile_map = load_model_profiles(profiles_path);
        let db_profile_count = db_profiles.len();
        for (model_key, aliases, scores, prefer_no_think, notes, source, _updated_at_ms) in
            db_profiles
        {
            profile_map.insert(
                model_key,
                ModelProfileEntry {
                    aliases,
                    scores,
                    prefer_no_think,
                    notes,
                    source,
                    updated_at: String::new(),
                },
            );
        }

        merged_evals.retain(|rec| {
            // Older native workers counted unverified writes as passes. Preserve
            // imported results from backends with their own verification format.
            let backend = rec.backend.trim();
            if rec.verify_cmd.trim().is_empty()
                && (backend.eq_ignore_ascii_case("loopback") || backend.eq_ignore_ascii_case("cli_bridge"))
            {
                return false;
            }
            let kind = rec.task_type.trim();
            let kind = if kind.is_empty() { "code" } else { kind };
            task.is_none_or(|wanted| kind.eq_ignore_ascii_case(wanted))
        });
        let total_records = merged_evals.len();
        let summaries = aggregate_coding_evals_with_profiles(&merged_evals, &profile_map);
        let resp = CodingEvalsResponse {
            total_records,
            summaries,
        };
        if task.is_none() && let Ok(mut cache) = self.coding_eval_cache.lock() {
            cache.evals_sig = evals_sig;
            cache.profiles_sig = profiles_sig;
            cache.db_eval_count = db_eval_count;
            cache.db_profile_count = db_profile_count;
            cache.cached = Some(resp.clone());
        }
        resp
    }

    pub fn record_coding_eval(&self, rec: &CodingEvalRecord) {
        {
            let guard = self
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let _ = guard.insert_coding_eval(rec);
        }
        self.invalidate_coding_eval_cache();
    }

    pub fn list_workspace_policies(&self) -> Vec<WorkspacePolicy> {
        let rows = {
            let guard = self
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.list_orch_policies().unwrap_or_default()
        };
        rows.into_iter()
            .map(
                |(scope_key, mode, silent, routing_scope, stop_gate, gate_cmd, updated_at_ms)| {
                    WorkspacePolicy {
                        scope_key,
                        mode: OrchestratorMode::parse(&mode).unwrap_or_default(),
                        silent,
                        routing_scope: RoutingScope::parse(&routing_scope).unwrap_or_default(),
                        stop_gate,
                        gate_cmd,
                        updated_at_ms,
                    }
                },
            )
            .collect()
    }

    pub fn canonical_policy_scope(raw: Option<&str>) -> String {
        let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
            return "global".to_string();
        };
        if s.eq_ignore_ascii_case("global") {
            return "global".to_string();
        }
        let path = PathBuf::from(s);
        if let Ok(canon) = fs::canonicalize(&path) {
            for anc in canon.ancestors() {
                if anc.join(".git").exists() {
                    return anc.to_string_lossy().to_string();
                }
            }
            return canon.to_string_lossy().to_string();
        }
        s.to_string()
    }

    pub fn get_workspace_policy(&self, workspace: Option<&str>) -> WorkspacePolicy {
        let scope_key = Self::canonical_policy_scope(workspace);
        let all = self.list_workspace_policies();
        if let Some(exact) = all.iter().find(|p| p.scope_key == scope_key) {
            return exact.clone();
        }
        if scope_key != "global"
            && let Some(global) = all
                .iter()
                .find(|p| p.scope_key == "global" && p.mode != OrchestratorMode::Off)
        {
            let mut merged = global.clone();
            merged.scope_key = scope_key;
            return merged;
        }
        WorkspacePolicy {
            scope_key,
            ..Default::default()
        }
    }

    pub fn update_workspace_policy(&self, req: &OrchestratorModeUpdateRequest) -> WorkspacePolicy {
        let scope_key = Self::canonical_policy_scope(req.workspace.as_deref());
        let mut cur = self.get_workspace_policy(Some(&scope_key));
        cur.scope_key = scope_key.clone();
        if let Some(m) = req.mode {
            cur.mode = m;
            if m == OrchestratorMode::Off {
                cur.silent = false;
                cur.stop_gate = false;
            }
        }
        if let Some(s) = req.silent {
            cur.silent = s;
        }
        if let Some(rs) = req.routing_scope {
            cur.routing_scope = rs;
        }
        if let Some(g) = req.stop_gate {
            cur.stop_gate = g;
        }
        if let Some(ref cmd) = req.gate_cmd {
            cur.gate_cmd = cmd.trim().to_string();
        }
        cur.updated_at_ms = now_epoch_ms();
        {
            let guard = self
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let _ = guard.upsert_orch_policy(
                &cur.scope_key,
                cur.mode.as_str(),
                cur.silent,
                cur.routing_scope.as_str(),
                cur.stop_gate,
                &cur.gate_cmd,
                cur.updated_at_ms,
            );
        }
        cur
    }

    pub fn list_orch_profiles(&self) -> Vec<ModelCapabilityPrior> {
        let rows = {
            let guard = self
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.list_orch_profiles().unwrap_or_default()
        };
        rows.into_iter()
            .map(
                |(model_key, aliases, scores, prefer_no_think, notes, source, updated_at_ms)| {
                    ModelCapabilityPrior {
                        model_key,
                        aliases,
                        scores,
                        prefer_no_think,
                        notes,
                        source,
                        updated_at_ms,
                    }
                },
            )
            .collect()
    }

    pub fn upsert_orch_profile(&self, req: &ProfileSetRequest) -> ModelCapabilityPrior {
        let existing = self
            .list_orch_profiles()
            .into_iter()
            .find(|p| p.model_key.eq_ignore_ascii_case(req.model_key.trim()));
        let mut prior = existing.unwrap_or_else(|| ModelCapabilityPrior {
            model_key: req.model_key.trim().to_string(),
            ..Default::default()
        });
        if !req.aliases.is_empty() {
            prior.aliases = req.aliases.clone();
        }
        for (k, v) in &req.scores {
            prior.scores.insert(k.to_ascii_lowercase(), v.clamp(0.0, 1.0));
        }
        if let Some(nt) = req.prefer_no_think {
            prior.prefer_no_think = nt;
        }
        if let Some(ref n) = req.notes {
            prior.notes = n.clone();
        }
        if let Some(ref s) = req.source {
            prior.source = s.clone();
        }
        prior.updated_at_ms = now_epoch_ms();
        {
            let guard = self
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let _ = guard.upsert_orch_profile(
                &prior.model_key,
                &prior.aliases,
                &prior.scores,
                prior.prefer_no_think,
                &prior.notes,
                &prior.source,
                prior.updated_at_ms,
            );
        }
        self.invalidate_coding_eval_cache();
        prior
    }

    pub fn delete_orch_profile(&self, model_key: &str) -> bool {
        let deleted = {
            let guard = self
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.delete_orch_profile(model_key.trim()).unwrap_or(false)
        };
        if deleted {
            self.invalidate_coding_eval_cache();
        }
        deleted
    }

    pub fn note_parent_conversation(&self, conv_id: &str, now_ms: i64) {
        let trimmed = conv_id.trim();
        if trimmed.is_empty() {
            return;
        }
        if let Ok(mut map) = self.known_parent_convs.lock() {
            if map.len() > 512 {
                map.retain(|_, ts| now_ms.saturating_sub(*ts) < 7_200_000);
            }
            map.insert(trimmed.to_string(), now_ms);
        }
    }

    pub fn register_pending_subagent_launch(&self, launch: PendingSubagentLaunch) {
        if let Ok(mut list) = self.pending_subagent_launches.lock() {
            let now = launch.started_at_ms;
            list.retain(|item| now.saturating_sub(item.started_at_ms) < 60_000);
            if list.len() > 128 {
                let excess = list.len() - 128;
                list.drain(..excess);
            }
            list.push(launch);
        }
    }

    pub fn cancel_pending_subagent_launch(&self, tool_id: &str) -> Option<PendingSubagentLaunch> {
        let mut list = self.pending_subagent_launches.lock().ok()?;
        let pos = list.iter().position(|item| item.tool_id == tool_id)?;
        Some(list.remove(pos))
    }

    pub fn lookup_subagent_conversation(&self, conv_id: &str) -> Option<ActiveSubagentConv> {
        self.subagent_convs
            .lock()
            .ok()
            .and_then(|m| m.get(conv_id).cloned())
    }

    pub fn touch_subagent_conversation(
        &self,
        conv_id: &str,
        now_ms: i64,
    ) -> Option<ActiveSubagentConv> {
        let mut convs = self.subagent_convs.lock().ok()?;
        let entry = convs.get_mut(conv_id)?;
        entry.last_activity_ms = now_ms;
        Some(entry.clone())
    }

    /// Pairs a newly arriving Antigravity background `conversationId` with the best matching
    /// pending `invoke_subagent`/`swarm`/`run_workflow` launch in the same workspace.
    /// Never steals an already-known parent conversation ID.
    pub fn try_bind_subagent_conversation(
        &self,
        conv_id: &str,
        workspace: Option<&str>,
        last_user_input: Option<&str>,
        model_name: Option<&str>,
        now_ms: i64,
    ) -> Option<ActiveSubagentConv> {
        let cid = conv_id.trim();
        if cid.is_empty() {
            return None;
        }
        if let Some(existing) = self.touch_subagent_conversation(cid, now_ms) {
            return Some(existing);
        }
        if self
            .known_parent_convs
            .lock()
            .ok()
            .is_some_and(|m| m.contains_key(cid))
        {
            return None;
        }

        let norm_input = last_user_input
            .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" ").to_ascii_lowercase())
            .unwrap_or_default();
        let norm_model = model_name
            .map(|s| s.trim().to_ascii_lowercase())
            .unwrap_or_default();
        let norm_ws = workspace
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());

        let matched = {
            let mut list = self.pending_subagent_launches.lock().ok()?;
            list.retain(|item| now_ms.saturating_sub(item.started_at_ms) < 45_000);
            let mut best_idx: Option<usize> = None;
            let mut best_score: i32 = -1;
            for (idx, item) in list.iter().enumerate() {
                // Delegated Antigravity sessions carry a CLI-scoped conversation ID.
                // Two concurrent workers in one workspace must never share a launch.
                let delegation = |id: &str| id.strip_prefix("cli-")?.split_once('/')?.0.parse::<u64>().ok();
                if item.parent_conv_id.as_deref().and_then(delegation) != delegation(cid)
                    || item.parent_conv_id.as_deref() == Some(cid)
                {
                    continue;
                }
                let item_ws = item
                    .workspace
                    .as_deref()
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty());
                let ws_exact = match (&norm_ws, &item_ws) {
                    (Some(a), Some(b)) if a == b => true,
                    (Some(_), Some(_)) => continue,
                    _ => false,
                };

                let mut score = if ws_exact { 20 } else { 10 };
                let pfx = item
                    .prompt_prefix
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .to_ascii_lowercase();
                if !pfx.is_empty() && !norm_input.is_empty() {
                    let cmp_len = pfx.len().min(norm_input.len()).min(80);
                    if cmp_len >= 12
                        && (norm_input.starts_with(&pfx[..cmp_len])
                            || pfx.starts_with(&norm_input[..cmp_len]))
                    {
                        score += 100;
                    }
                }
                if !norm_model.is_empty() {
                    let item_m = item.model.to_ascii_lowercase();
                    if item_m == norm_model
                        || item_m.contains(&norm_model)
                        || norm_model.contains(&item_m)
                    {
                        score += 40;
                    }
                }
                if score > best_score {
                    best_score = score;
                    best_idx = Some(idx);
                }
            }
            best_idx.map(|idx| list.remove(idx))
        }?;

        let upgraded_model = if matched.model.eq_ignore_ascii_case("Antigravity Subagent") {
            model_name
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or(matched.model)
        } else {
            matched.model
        };
        let active = ActiveSubagentConv {
            request_id: matched.request_id,
            parent_orch: matched.parent_orch,
            workspace: matched.workspace,
            node: matched.node,
            model: upgraded_model,
            role: matched.role,
            started_at_ms: matched.started_at_ms,
            last_activity_ms: now_ms,
        };
        if let Ok(mut convs) = self.subagent_convs.lock() {
            if convs.len() > 256 {
                convs.retain(|_, v| now_ms.saturating_sub(v.last_activity_ms) < 600_000);
            }
            convs.insert(cid.to_string(), active.clone());
        }
        Some(active)
    }

    pub fn complete_subagent_conversation(&self, conv_id: &str) -> Option<ActiveSubagentConv> {
        self.subagent_convs
            .lock()
            .ok()
            .and_then(|mut m| m.remove(conv_id))
    }

    /// Non-blocking span persistence onto the background SQLite trace writer channel
    /// (falls back to direct SQLite insert only in headless unit tests without a Tokio runtime).
    pub fn emit_trace_span(&self, span: LlmSpanRecord) {
        if let Err(tokio::sync::mpsc::error::TrySendError::Closed(rec)) =
            self.trace_tx.try_send(span)
            && let Ok(mut guard) = self.store.lock()
        {
            let _ = guard.insert_llm_spans_batch(&[rec]);
        }
    }

    fn ensure_vendor_turn_locked(
        tracker: &mut VendorTraceTracker,
        params: &VendorTurnParams,
        now_ms: i64,
    ) -> (Vec<LlmSpanRecord>, [u8; 16], String, String) {
        const TURN_IDLE_ROTATE_MS: i64 = 300_000;
        let mut to_emit = Vec::new();
        let project_name = params
            .workspace
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("murmur")
            .to_string();
        let incoming_prompt = params
            .prompt
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| truncate_utf8(s, 2048));
        let clean_model = if params.model.trim().is_empty() {
            params.harness.clone()
        } else {
            params.model.trim().to_string()
        };

        let should_rotate = tracker.turns.get(&params.session_key).is_some_and(|existing| {
            let idle_expired = now_ms.saturating_sub(existing.last_activity_ms) > TURN_IDLE_ROTATE_MS;
            let prompt_changed = incoming_prompt.as_deref().is_some_and(|p| {
                !existing.prompt.is_empty() && existing.prompt != p
            });
            idle_expired || prompt_changed
        });
        if should_rotate
            && let Some(prev) = tracker.turns.remove(&params.session_key)
        {
            let end_ts = prev.last_activity_ms.max(prev.started_at_ms);
            to_emit.push(prev.to_span(end_ts, true));
        }

        if let Some(existing) = tracker.turns.get_mut(&params.session_key) {
            existing.last_activity_ms = now_ms;
            if existing.prompt.is_empty()
                && let Some(p) = incoming_prompt
            {
                existing.prompt = p;
            }
            if !params.model.trim().is_empty()
                && (existing.model.eq_ignore_ascii_case(&existing.harness)
                    || existing.model.is_empty())
            {
                existing.model = clean_model;
            }
            if existing.project_name == "murmur" && project_name != "murmur" {
                existing.project_name = project_name;
            }
            to_emit.push(existing.to_span(now_ms, true));
            return (
                to_emit,
                existing.trace_id_bytes,
                existing.trace_id_hex.clone(),
                existing.root_span_id.clone(),
            );
        }

        let trace_id_bytes = crate::otlp::generate_trace_id();
        let trace_id_hex = crate::otlp::hex_encode(&trace_id_bytes);
        let root_span_id = crate::otlp::hex_encode(&crate::otlp::generate_span_id());
        let turn = ActiveVendorTurn {
            trace_id_bytes,
            trace_id_hex: trace_id_hex.clone(),
            root_span_id: root_span_id.clone(),
            orchestrator: params.orchestrator.clone(),
            harness: params.harness.clone(),
            node: params.node.clone(),
            model: clean_model,
            project_name,
            prompt: incoming_prompt.unwrap_or_default(),
            started_at_ms: now_ms,
            last_activity_ms: now_ms,
            active_tool_span_id: None,
            steps: Vec::new(),
        };
        to_emit.push(turn.to_span(now_ms, true));
        tracker.turns.insert(params.session_key.clone(), turn);
        (to_emit, trace_id_bytes, trace_id_hex, root_span_id)
    }

    pub fn vendor_turn_touch(&self, params: VendorTurnParams, now_ms: i64) {
        let spans = {
            let Ok(mut tracker) = self.vendor_traces.lock() else {
                return;
            };
            let (spans, _, _, _) = Self::ensure_vendor_turn_locked(&mut tracker, &params, now_ms);
            spans
        };
        for sp in spans {
            self.emit_trace_span(sp);
        }
    }

    pub fn vendor_turn_finish(&self, session_key: &str, now_ms: i64) {
        let span = {
            let Ok(mut tracker) = self.vendor_traces.lock() else {
                return;
            };
            tracker
                .tools
                .retain(|_, t| t.owner_session_key != session_key);
            tracker.turns.remove(session_key).map(|turn| {
                let sp = turn.to_span(now_ms, true);
                tracker.recent_finished_turns.push(FinishedVendorTurn {
                    trace_id_bytes: turn.trace_id_bytes,
                    root_span_id: turn.root_span_id,
                    orchestrator: turn.orchestrator,
                    project_name: turn.project_name,
                    finished_at_ms: now_ms,
                });
                if tracker.recent_finished_turns.len() > 24 {
                    let excess = tracker.recent_finished_turns.len() - 24;
                    tracker.recent_finished_turns.drain(..excess);
                }
                sp
            })
        };
        if let Some(sp) = span {
            self.emit_trace_span(sp);
        }
    }

    pub fn vendor_tool_start(&self, params: VendorToolStartParams, now_ms: i64) {
        let spans = {
            let Ok(mut tracker) = self.vendor_traces.lock() else {
                return;
            };
            let mut out = Vec::new();
            let tool_span_id = crate::otlp::hex_encode(&crate::otlp::generate_span_id());
            let step_line = match params.detail.as_deref().filter(|s| !s.trim().is_empty()) {
                Some(d) => format!("• {} — {}", params.tool_label, truncate_utf8(d, 96)),
                None => format!("• {}", params.tool_label),
            };

            let (trace_id_hex, parent_span_id, project_name, node, model, owner_sub) =
                if let Some(ref sub_id) = params.subagent_request_id
                    && let Some(sub) = tracker.subagents.get_mut(sub_id)
                {
                    sub.last_activity_ms = now_ms;
                    sub.active_tool_span_id = Some(tool_span_id.clone());
                    if sub.steps.len() < 48 {
                        sub.steps.push(step_line);
                    }
                    out.push(sub.to_span(now_ms, true, None));
                    (
                        sub.trace_id_hex.clone(),
                        sub.span_id.clone(),
                        sub.project_name.clone(),
                        sub.node.clone(),
                        sub.model.clone(),
                        Some(sub_id.clone()),
                    )
                } else {
                    let turn_params = VendorTurnParams {
                        session_key: params.session_key.clone(),
                        orchestrator: params.orchestrator.clone(),
                        harness: params.harness.clone(),
                        node: params.node.clone(),
                        model: params.model.clone(),
                        workspace: params.workspace.clone(),
                        prompt: params.prompt.clone(),
                    };
                    let (mut turn_spans, _, tid_hex, root_id) =
                        Self::ensure_vendor_turn_locked(&mut tracker, &turn_params, now_ms);
                    if let Some(turn) = tracker.turns.get_mut(&params.session_key) {
                        turn.active_tool_span_id = Some(tool_span_id.clone());
                        if turn.steps.len() < 48 {
                            turn.steps.push(step_line);
                        }
                        if let Some(last) = turn_spans.last_mut() {
                            *last = turn.to_span(now_ms, true);
                        }
                    }
                    out.extend(turn_spans);
                    let proj = tracker
                        .turns
                        .get(&params.session_key)
                        .map(|t| t.project_name.clone())
                        .unwrap_or_else(|| "murmur".to_string());
                    let m = tracker
                        .turns
                        .get(&params.session_key)
                        .map(|t| t.model.clone())
                        .unwrap_or_else(|| params.model.clone());
                    (tid_hex, root_id, proj, params.node.clone(), m, None)
                };

            let tool_key = match params.tool_call_id.as_deref().filter(|s| !s.trim().is_empty()) {
                Some(id) => format!(
                    "{}:{}:{id}",
                    params.session_key,
                    owner_sub.as_deref().unwrap_or("")
                ),
                None => format!(
                    "{}:{}:{}",
                    params.session_key,
                    owner_sub.as_deref().unwrap_or(""),
                    params.tool_label
                ),
            };
            let tool = ActiveVendorTool {
                trace_id_hex,
                span_id: tool_span_id,
                parent_span_id,
                owner_session_key: params.session_key.clone(),
                owner_subagent_id: owner_sub,
                harness: params.harness,
                node,
                model,
                project_name,
                tool_label: params.tool_label,
                detail: params.detail,
                args_preview: params.args_preview,
                started_at_ms: now_ms,
            };
            out.push(tool.to_span(now_ms, true, None));
            if tracker.tools.len() > 512 {
                tracker
                    .tools
                    .retain(|_, t| now_ms.saturating_sub(t.started_at_ms) < 600_000);
            }
            tracker.tools.insert(tool_key, tool);
            out
        };
        for sp in spans {
            self.emit_trace_span(sp);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn vendor_tool_finish(
        &self,
        session_key: &str,
        subagent_request_id: Option<&str>,
        tool_call_id: Option<&str>,
        tool_label: &str,
        error: Option<String>,
        now_ms: i64,
    ) {
        let spans = {
            let Ok(mut tracker) = self.vendor_traces.lock() else {
                return;
            };
            let sub_part = subagent_request_id.unwrap_or("");
            let exact_key = tool_call_id
                .filter(|s| !s.trim().is_empty())
                .map(|id| format!("{session_key}:{sub_part}:{id}"));
            let fallback_key = format!("{session_key}:{sub_part}:{tool_label}");
            let popped = exact_key
                .as_deref()
                .and_then(|k| tracker.tools.remove(k))
                .or_else(|| tracker.tools.remove(&fallback_key));
            let Some(tool) = popped else {
                return;
            };
            let mut out = Vec::new();
            let ok = error.is_none();
            out.push(tool.to_span(now_ms, ok, error));

            if let Some(ref sub_id) = tool.owner_subagent_id
                && let Some(sub) = tracker.subagents.get_mut(sub_id)
            {
                sub.last_activity_ms = now_ms;
                if sub.active_tool_span_id.as_deref() == Some(tool.span_id.as_str()) {
                    sub.active_tool_span_id = None;
                }
                out.push(sub.to_span(now_ms, true, None));
            } else if let Some(turn) = tracker.turns.get_mut(&tool.owner_session_key) {
                turn.last_activity_ms = now_ms;
                if turn.active_tool_span_id.as_deref() == Some(tool.span_id.as_str()) {
                    turn.active_tool_span_id = None;
                }
                out.push(turn.to_span(now_ms, true));
            }
            out
        };
        for sp in spans {
            self.emit_trace_span(sp);
        }
    }

    pub fn vendor_subagent_start(
        &self,
        params: VendorSubagentStartParams,
        now_ms: i64,
    ) -> Option<(String, String)> {
        let (spans, ids) = {
            let Ok(mut tracker) = self.vendor_traces.lock() else {
                return None;
            };
            let mut out = Vec::new();
            let project_name = params
                .workspace
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("murmur")
                .to_string();
            let step_line = format!("• subagent: {} ({})", params.role, params.model);

            let (trace_id_bytes, trace_id_hex, parent_span_id, resolved_project) =
                if let Some(ref p_sub_id) = params.parent_subagent_request_id
                    && let Some(p_sub) = tracker.subagents.get_mut(p_sub_id)
                {
                    p_sub.last_activity_ms = now_ms;
                    if p_sub.steps.len() < 48 {
                        p_sub.steps.push(step_line);
                    }
                    out.push(p_sub.to_span(now_ms, true, None));
                    (
                        p_sub.trace_id_bytes,
                        p_sub.trace_id_hex.clone(),
                        Some(p_sub.span_id.clone()),
                        p_sub.project_name.clone(),
                    )
                } else if let Some(ref sk) = params.parent_session_key {
                    let turn_params = VendorTurnParams {
                        session_key: sk.clone(),
                        orchestrator: params.orchestrator.clone(),
                        harness: params.harness.clone(),
                        node: params.harness.to_ascii_lowercase().replace(' ', "-"),
                        model: params.harness.clone(),
                        workspace: params.workspace.clone(),
                        prompt: None,
                    };
                    let (mut turn_spans, tid_bytes, tid_hex, root_id) =
                        Self::ensure_vendor_turn_locked(&mut tracker, &turn_params, now_ms);
                    if let Some(turn) = tracker.turns.get_mut(sk) {
                        if turn.steps.len() < 48 {
                            turn.steps.push(step_line);
                        }
                        if let Some(last) = turn_spans.last_mut() {
                            *last = turn.to_span(now_ms, true);
                        }
                    }
                    out.extend(turn_spans);
                    let proj = tracker
                        .turns
                        .get(sk)
                        .map(|t| t.project_name.clone())
                        .unwrap_or(project_name);
                    (tid_bytes, tid_hex, Some(root_id), proj)
                } else {
                    let tid_bytes = crate::otlp::generate_trace_id();
                    let tid_hex = crate::otlp::hex_encode(&tid_bytes);
                    (tid_bytes, tid_hex, None, project_name)
                };

            let span_id = crate::otlp::hex_encode(&crate::otlp::generate_span_id());
            let ids = (trace_id_hex.clone(), span_id.clone());
            let sub = ActiveVendorSubagent {
                trace_id_bytes,
                trace_id_hex,
                span_id,
                parent_span_id,
                orchestrator: params.orchestrator,
                harness: params.harness,
                node: params.node,
                model: params.model,
                role: params.role,
                project_name: resolved_project,
                prompt: truncate_utf8(&params.prompt, 2048),
                started_at_ms: now_ms,
                last_activity_ms: now_ms,
                active_tool_span_id: None,
                steps: Vec::new(),
            };
            out.push(sub.to_span(now_ms, true, None));
            if tracker.subagents.len() > 256 {
                tracker
                    .subagents
                    .retain(|_, s| now_ms.saturating_sub(s.last_activity_ms) < 900_000);
            }
            tracker.subagents.insert(params.request_id, sub);
            (out, ids)
        };
        for sp in spans {
            self.emit_trace_span(sp);
        }
        Some(ids)
    }

    pub fn vendor_subagent_finish(
        &self,
        request_id: &str,
        ok: bool,
        error: Option<String>,
        now_ms: i64,
    ) -> Option<String> {
        let (span, trace_id) = {
            let Ok(mut tracker) = self.vendor_traces.lock() else {
                return None;
            };
            tracker
                .tools
                .retain(|_, t| t.owner_subagent_id.as_deref() != Some(request_id));
            match tracker.subagents.remove(request_id) {
                Some(sub) => {
                    let tid = sub.trace_id_hex.clone();
                    (Some(sub.to_span(now_ms, ok, error)), Some(tid))
                }
                None => (None, None),
            }
        };
        if let Some(sp) = span {
            self.emit_trace_span(sp);
        }
        trace_id
    }

    /// Returns `(trace_id_bytes, Some(parent_span_id))` for the most recent active vendor
    /// turn/subagent matching `orchestrator` (or its workspace) so proxied local/cloud/MCP
    /// LLM calls attach cleanly as child spans inside the vendor's trace waterfall.
    pub fn active_vendor_trace_context(
        &self,
        orchestrator: &str,
        now_ms: i64,
    ) -> Option<([u8; 16], Option<String>)> {
        const ACTIVE_LINK_TTL_MS: i64 = 300_000;
        let tracker = self.vendor_traces.lock().ok()?;
        let trimmed = orchestrator.trim();
        let (req_harness, req_ws) = split_orchestrator_id(trimmed);
        let generic_req = req_harness.is_empty() || is_generic_transport_client(&req_harness);
        let score_match = |orch: &str, proj: &str| -> Option<u8> {
            if !trimmed.is_empty() && orch.eq_ignore_ascii_case(trimmed) {
                return Some(2);
            }
            let (cand_harness, _) = split_orchestrator_id(orch);
            let same_harness = !generic_req && cand_harness.eq_ignore_ascii_case(&req_harness);
            let same_ws = req_ws
                .as_deref()
                .is_some_and(|w| proj.eq_ignore_ascii_case(w));
            if same_harness && same_ws {
                Some(2)
            } else if same_harness || (generic_req && same_ws) {
                Some(1)
            } else {
                None
            }
        };

        let matching_turn = tracker
            .turns
            .values()
            .filter(|t| now_ms.saturating_sub(t.last_activity_ms) <= ACTIVE_LINK_TTL_MS)
            .filter_map(|t| {
                score_match(&t.orchestrator, &t.project_name)
                    .map(|rank| (rank, t.last_activity_ms, t))
            })
            .max_by_key(|(rank, ts, _)| (*rank, *ts))
            .map(|(_, _, t)| t);

        if let Some(turn) = matching_turn {
            let parent = turn
                .active_tool_span_id
                .clone()
                .unwrap_or_else(|| turn.root_span_id.clone());
            return Some((turn.trace_id_bytes, Some(parent)));
        }

        let matching_sub = tracker
            .subagents
            .values()
            .filter(|s| now_ms.saturating_sub(s.last_activity_ms) <= ACTIVE_LINK_TTL_MS)
            .filter_map(|s| {
                score_match(&s.orchestrator, &s.project_name)
                    .map(|rank| (rank, s.last_activity_ms, s))
            })
            .max_by_key(|(rank, ts, _)| (*rank, *ts))
            .map(|(_, _, s)| s);

        if let Some(s) = matching_sub {
            let parent = s
                .active_tool_span_id
                .clone()
                .unwrap_or_else(|| s.span_id.clone());
            return Some((s.trace_id_bytes, Some(parent)));
        }

        // Background MCP orchestrator jobs can fire or retry briefly after the parent turn's
        // Stop hook; link them back to the most recent finished turn within 120s.
        const RECENT_FINISHED_LINK_TTL_MS: i64 = 120_000;
        tracker
            .recent_finished_turns
            .iter()
            .filter(|t| now_ms.saturating_sub(t.finished_at_ms) <= RECENT_FINISHED_LINK_TTL_MS)
            .filter_map(|t| {
                score_match(&t.orchestrator, &t.project_name)
                    .map(|rank| (rank, t.finished_at_ms, t))
            })
            .max_by_key(|(rank, ts, _)| (*rank, *ts))
            .map(|(_, _, t)| (t.trace_id_bytes, Some(t.root_span_id.clone())))
    }

    pub fn register_external_subagent(&self, key: String, entry: ExternalSubagentEntry) {
        if let Ok(mut map) = self.external_subagents.lock() {
            if map.len() > 256 {
                let now = entry.last_activity_ms;
                map.retain(|_, v| now.saturating_sub(v.last_activity_ms) < 600_000);
            }
            map.insert(key, entry);
        }
    }

    pub fn touch_external_subagent(
        &self,
        key: &str,
        now_ms: i64,
    ) -> Option<ExternalSubagentEntry> {
        let mut map = self.external_subagents.lock().ok()?;
        let entry = map.get_mut(key)?;
        entry.last_activity_ms = now_ms;
        Some(entry.clone())
    }

    pub fn complete_external_subagent(&self, key: &str) -> Option<ExternalSubagentEntry> {
        self.external_subagents
            .lock()
            .ok()
            .and_then(|mut m| m.remove(key))
    }

    /// Close orphaned MCP `report_status(subagent_event="start")` runs owned by `orchestrator`
    /// when that orchestrator explicitly reports `status: "idle"`.
    pub fn reconcile_idle_mcp_subagents(&self, orchestrator: &str, now_ms: i64) -> usize {
        let mut closed: Vec<SwarmEvent> = Vec::new();
        if let Ok(mut ext) = self.external_subagents.lock() {
            let stale_keys: Vec<String> = ext
                .iter()
                .filter(|(k, v)| {
                    k.starts_with("mcp-sub:")
                        && v.parent_orch.eq_ignore_ascii_case(orchestrator)
                        && now_ms.saturating_sub(v.last_activity_ms) >= 10_000
                })
                .map(|(k, _)| k.clone())
                .collect();
            for k in stale_keys {
                if let Some(sub) = ext.remove(&k) {
                    closed.push(SwarmEvent::Complete {
                        ts_ms: now_ms,
                        request_id: sub.request_id,
                        correlation_id: None,
                        node: sub.node,
                        model: sub.model,
                        ok: true,
                        status_code: 200,
                        latency_ms: (now_ms - sub.started_at_ms).max(0) as f64,
                        ttft_ms: None,
                        decode_tps: 0.0,
                        prompt_tokens: 0,
                        completion_tokens: 0,
                        reasoning_tokens: 0,
                        error: None,
                        trace_id: None,
                    });
                }
            }
        }
        let count = closed.len();
        for ev in closed {
            self.record_swarm_event(ev);
        }
        count
    }

    /// Watchdog that cleanly closes stale background subagent Pods/Petals (e.g. if a CLI
    /// crashed before firing `Stop` / `SubagentStop`) after `max_idle_ms` of inactivity.
    pub fn expire_stale_subagents(&self, now_ms: i64, max_idle_ms: i64) -> usize {
        let mut expired_events: Vec<SwarmEvent> = Vec::new();

        if let Ok(mut list) = self.pending_subagent_launches.lock() {
            list.retain(|item| now_ms.saturating_sub(item.started_at_ms) < 60_000);
        }
        if let Ok(mut parents) = self.known_parent_convs.lock() {
            parents.retain(|_, ts| now_ms.saturating_sub(*ts) < 7_200_000);
        }

        if let Ok(mut convs) = self.subagent_convs.lock() {
            let stale_keys: Vec<String> = convs
                .iter()
                .filter(|(_, v)| now_ms.saturating_sub(v.last_activity_ms) >= max_idle_ms)
                .map(|(k, _)| k.clone())
                .collect();
            for k in stale_keys {
                if let Some(sub) = convs.remove(&k) {
                    expired_events.push(SwarmEvent::Complete {
                        ts_ms: now_ms,
                        request_id: sub.request_id,
                        correlation_id: None,
                        node: sub.node,
                        model: sub.model,
                        ok: true,
                        status_code: 200,
                        latency_ms: (now_ms - sub.started_at_ms).max(0) as f64,
                        ttft_ms: None,
                        decode_tps: 0.0,
                        prompt_tokens: 0,
                        completion_tokens: 0,
                        reasoning_tokens: 0,
                        error: None,
                        trace_id: Some(k),
                    });
                }
            }
        }

        if let Ok(mut ext) = self.external_subagents.lock() {
            let stale_keys: Vec<String> = ext
                .iter()
                .filter(|(_, v)| now_ms.saturating_sub(v.last_activity_ms) >= max_idle_ms)
                .map(|(k, _)| k.clone())
                .collect();
            for k in stale_keys {
                if let Some(sub) = ext.remove(&k) {
                    expired_events.push(SwarmEvent::Complete {
                        ts_ms: now_ms,
                        request_id: sub.request_id,
                        correlation_id: None,
                        node: sub.node,
                        model: sub.model,
                        ok: true,
                        status_code: 200,
                        latency_ms: (now_ms - sub.started_at_ms).max(0) as f64,
                        ttft_ms: None,
                        decode_tps: 0.0,
                        prompt_tokens: 0,
                        completion_tokens: 0,
                        reasoning_tokens: 0,
                        error: None,
                        trace_id: None,
                    });
                }
            }
        }

        let count = expired_events.len();
        for ev in expired_events {
            if let SwarmEvent::Complete { ref request_id, .. } = ev {
                self.vendor_subagent_finish(request_id, true, None, now_ms);
            }
            self.record_swarm_event(ev);
        }
        if let Ok(mut vt) = self.vendor_traces.lock() {
            const VENDOR_TRACE_GC_MS: i64 = 900_000;
            vt.turns
                .retain(|_, t| now_ms.saturating_sub(t.last_activity_ms) < VENDOR_TRACE_GC_MS);
            vt.recent_finished_turns
                .retain(|t| now_ms.saturating_sub(t.finished_at_ms) < VENDOR_TRACE_GC_MS);
            vt.subagents
                .retain(|_, s| now_ms.saturating_sub(s.last_activity_ms) < VENDOR_TRACE_GC_MS);
            vt.tools
                .retain(|_, t| now_ms.saturating_sub(t.started_at_ms) < VENDOR_TRACE_GC_MS);
        }
        count
    }

    pub fn invalidate_coding_eval_cache(&self) {
        if let Ok(mut cache) = self.coding_eval_cache.lock() {
            cache.cached = None;
            cache.evals_sig = None;
            cache.profiles_sig = None;
        }
    }

    pub fn next_request_id(&self) -> u64 {
        self.next_request_seq.fetch_add(1, Ordering::Relaxed)
    }

    // Reserve before awaiting engine discovery or a wake lock. ActiveRequestGuard
    // takes over for the response body, including streamed responses.
    pub(crate) fn owner_waiting(&self) -> WaitingOwner {
        if let Ok(mut rt) = self.runtime.lock() {
            rt.local_waiters += 1;
            if let Some(stop) = rt.private_stop.take() {
                let _ = stop.send(());
            }
        }
        WaitingOwner(Arc::clone(&self.runtime))
    }

    pub(crate) fn enter_private(&self) -> Option<PrivateSlot> {
        let mut rt = self.runtime.lock().ok()?;
        if rt.local_waiters != 0 || rt.active_requests.keys().any(|(b, _)| *b != BackendKind::Remote)
            || rt.private_stop.as_ref().is_some_and(|stop| !stop.is_closed()) {
            return None;
        }
        let (stop, cancel) = tokio::sync::oneshot::channel();
        rt.private_stop = Some(stop);
        Some(PrivateSlot(cancel))
    }

    pub fn enter_request(&self, backend: BackendKind, model: &str) -> ActiveRequestGuard {
        self.enter_request_with_id(backend, model, None)
    }

    pub fn enter_request_with_id(
        &self,
        backend: BackendKind,
        model: &str,
        request_id: Option<String>,
    ) -> ActiveRequestGuard {
        let key = (backend, model.to_string());
        if let Ok(mut rt) = self.runtime.lock() {
            if backend != BackendKind::Remote && let Some(stop) = rt.private_stop.take() {
                let _ = stop.send(());
            }
            rt.total_active_requests = rt.total_active_requests.saturating_add(1);
            *rt.active_requests.entry(key.clone()).or_insert(0) += 1;
        }
        ActiveRequestGuard {
            runtime: Arc::clone(&self.runtime),
            key,
            request_id,
        }
    }

    pub fn record_token_peek(&self, backend: BackendKind, model: &str, token: &str, done: bool) {
        let _ = self.record_token_peek_for_request(backend, model, None, None, None, token, done);
    }

    pub fn record_request_token_tps(
        &self,
        backend: BackendKind,
        model: &str,
        request_id: &str,
    ) -> f64 {
        let now = Instant::now();
        self.runtime
            .lock()
            .map(|mut rt| rt.record_request_token(backend, model, request_id, now))
            .unwrap_or(0.0)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_token_peek_for_request(
        &self,
        backend: BackendKind,
        model: &str,
        node: Option<&str>,
        request_id: Option<&str>,
        source_label: Option<&str>,
        token: &str,
        done: bool,
    ) -> f64 {
        let now = Instant::now();
        let decode_tps = self
            .runtime
            .lock()
            .map(|mut rt| {
                if !done && !token.is_empty() {
                    let weight = estimate_stream_token_weight(token);
                    if let Some(rid) = request_id {
                        rt.record_request_token_weighted(backend, model, rid, now, weight)
                    } else {
                        rt.record_token_weighted(backend, model, now, weight)
                    }
                } else if let Some(rid) = request_id {
                    rt.req_decode_tps.get(rid).copied().unwrap_or(0.0)
                } else {
                    rt.decode_tps
                }
            })
            .unwrap_or(0.0);

        let _ = self.events_tx.send(StreamEvent::TokenPeek {
            model: model.to_string(),
            backend,
            token: token.to_string(),
            decode_tps,
            done,
            request_id: request_id.map(str::to_string),
            source_label: source_label.map(str::to_string),
            node: node.map(str::to_string),
        });
        decode_tps
    }

    /// Records a completed non-streaming (`stream: false`) response so DSPy/LiteLLM/curl
    /// clients still show up in Token Peek and update live `decode_tps`/`prefill_tps`.
    pub fn record_completed_response(
        &self,
        backend: BackendKind,
        model: &str,
        text: &str,
        decode_tps: f64,
        prefill_tps: f64,
    ) {
        self.record_completed_response_for_request(
            backend,
            model,
            None,
            None,
            None,
            text,
            decode_tps,
            prefill_tps,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_completed_response_for_request(
        &self,
        backend: BackendKind,
        model: &str,
        node: Option<&str>,
        request_id: Option<&str>,
        source_label: Option<&str>,
        text: &str,
        decode_tps: f64,
        prefill_tps: f64,
    ) {
        let now = Instant::now();
        let recorded_tps = self
            .runtime
            .lock()
            .map(|mut rt| {
                let key = format!("{backend}:{model}");
                if decode_tps > 0.0 {
                    rt.model_decode_tps.insert(key.clone(), decode_tps);
                    rt.decode_tps = decode_tps;
                    rt.last_token_ts = Some(now);
                    rt.model_last_token_ts.insert(key.clone(), now);
                    match backend {
                        BackendKind::Strata => rt.strata_decode_tps = decode_tps,
                        BackendKind::Ollama => rt.ollama_decode_tps = decode_tps,
                        BackendKind::Unsloth
                | BackendKind::LlamaServer
                | BackendKind::LmStudio
                | BackendKind::Vllm
                | BackendKind::Sglang
                | BackendKind::Mlx
                | BackendKind::Remote => {}
                    }
                }
                if prefill_tps > 0.0 {
                    rt.model_prefill_tps.insert(key.clone(), prefill_tps);
                    rt.prefill_tps = prefill_tps;
                    rt.model_last_token_ts.insert(key, now);
                }
                if decode_tps > 0.0 {
                    decode_tps
                } else {
                    rt.decode_tps
                }
            })
            .unwrap_or(decode_tps.max(0.0));

        if !text.is_empty() {
            let _ = self.events_tx.send(StreamEvent::TokenPeek {
                model: model.to_string(),
                backend,
                token: text.to_string(),
                decode_tps: recorded_tps,
                done: true,
                request_id: request_id.map(str::to_string),
                source_label: source_label.map(str::to_string),
                node: node.map(str::to_string),
            });
        }
    }

    pub async fn build_snapshot(
        &self,
        hardware: HardwareSnapshot,
        probe: &ProbeSnapshot,
    ) -> (DashboardSnapshot, InferenceMetrics) {
        let headroom = MemoryHeadroom::from_hardware(&hardware);
        let wake_lock = self.wake_lock.status().await;
        let now_epoch = hardware.ts_epoch;
        let mut models = self.registry.build_unified_model_list(
            self.config.models_dir.as_deref(),
            &probe.probes,
            now_epoch as i64,
        );
        let local_gguf_count = models.iter().filter(|m| m.available).count() as u32;
        let eff_cfg = self.effective_config();
        let mut remote_nodes = self.remote_prober.probe_all(&eff_cfg, false).await;
        models.extend(build_remote_unified_models(&remote_nodes, now_epoch as i64));

        let (ai_mem_gb, strata_mem_gb, ollama_mem_gb) = probe.total_ai_mem_gb();

        let (
            active_counts,
            decode_tps,
            prefill_tps,
            strata_decode_tps,
            ollama_decode_tps,
            model_decode_tps,
            model_prefill_tps,
        ) = {
            let mut rt = self
                .runtime
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            rt.decay_if_idle(Instant::now());
            (
                rt.active_requests.clone(),
                rt.decode_tps,
                rt.prefill_tps,
                rt.strata_decode_tps,
                rt.ollama_decode_tps,
                rt.model_decode_tps.clone(),
                rt.model_prefill_tps.clone(),
            )
        };

        // Populate live in-flight request count and decode TPS on each remote node.
        for rn in &mut remote_nodes {
            let prefix = format!("{}/", rn.name.to_ascii_lowercase());
            let mut reqs = 0u32;
            let mut tps = 0.0f64;
            for ((backend, model_key), &cnt) in &active_counts {
                if *backend == BackendKind::Remote
                    && model_key.to_ascii_lowercase().starts_with(&prefix)
                {
                    reqs = reqs.saturating_add(cnt);
                }
            }
            let tps_prefix = format!("{}:{prefix}", BackendKind::Remote);
            for (k, &v) in &model_decode_tps {
                if k.to_ascii_lowercase().starts_with(&tps_prefix) && v > 0.0 {
                    tps += v;
                }
            }
            rn.active_requests = reqs;
            rn.decode_tps = tps;
        }

        let ms_per_tok = if decode_tps > 0.0 {
            1000.0 / decode_tps
        } else {
            0.0
        };

        let mut slots = probe.build_slots(
            &self.registry,
            &active_counts,
            &model_decode_tps,
            &model_prefill_tps,
            &remote_nodes,
        );
        // Backfill missing slot size_gb from scanned GGUF weights when backends omit memory stats
        // (Unsloth/llama-server router often report 0.0 even when 38+ GiB GTT is allocated).
        for slot in &mut slots {
            if slot.vram_gb <= 0.0 && slot.size_gb <= 0.0 {
                let id_l = slot.id.to_ascii_lowercase();
                let disp_l = slot.display_name.to_ascii_lowercase();
                let found_gb = models
                    .iter()
                    .filter(|m| m.size_gb > 0.0)
                    .find(|m| {
                        m.backend == slot.backend
                            && (m.id.to_ascii_lowercase() == disp_l
                                || m.id.to_ascii_lowercase() == id_l
                                || m.upstream_id.to_ascii_lowercase() == id_l
                                || m.folder
                                    .as_deref()
                                    .is_some_and(|f| f.to_ascii_lowercase() == id_l))
                    })
                    .or_else(|| {
                        models.iter().filter(|m| m.size_gb > 0.0).find(|m| {
                            m.id.to_ascii_lowercase() == disp_l
                                || m.id.to_ascii_lowercase() == id_l
                                || m.upstream_id.to_ascii_lowercase() == id_l
                                || m.folder
                                    .as_deref()
                                    .is_some_and(|f| f.to_ascii_lowercase() == id_l)
                        })
                    })
                    .map(|m| m.size_gb);
                if let Some(gb) = found_gb {
                    slot.size_gb = gb;
                }
            }
        }
        let (ai_mem_gb, strata_mem_gb, ollama_mem_gb) = if ai_mem_gb > 0.0 {
            (ai_mem_gb, strata_mem_gb, ollama_mem_gb)
        } else {
            let mut total = 0.0;
            let mut strata = 0.0;
            let mut ollama = 0.0;
            for s in &slots {
                let gb = if s.vram_gb > 0.0 { s.vram_gb } else { s.size_gb };
                total += gb;
                match s.backend {
                    BackendKind::Strata => strata += gb,
                    BackendKind::Ollama => ollama += gb,
                    BackendKind::Unsloth
                | BackendKind::LlamaServer
                | BackendKind::LmStudio
                | BackendKind::Vllm
                | BackendKind::Sglang
                | BackendKind::Mlx
                | BackendKind::Remote => {}
                }
            }
            (total, strata, ollama)
        };

        let inference = InferenceMetrics {
            ai_mem_gb,
            strata_mem_gb,
            ollama_mem_gb,
            decode_tps,
            prefill_tps,
            strata_decode_tps,
            ollama_decode_tps,
            ms_per_tok,
            mtp_accept_pct: 0.0,
            unsloth_online: probe.probes.unsloth.online,
            unsloth_latency_ms: probe.unsloth_latency_ms,
            local_gguf_count,
        };
        let backends = probe.backend_health_map(&self.config);
        let local_engines = probe.build_local_engines_status(&self.config);

        let snapshot = DashboardSnapshot {
            ts_epoch: now_epoch,
            host: self.host_profile.clone(),
            hardware,
            headroom,
            inference: inference.clone(),
            wake_lock,
            backends,
            slots,
            models,
            remote_nodes,
            local_engines,
        };

        (snapshot, inference)
    }

    pub async fn current_snapshot(&self) -> DashboardSnapshot {
        let probe = self.prober.probe_all(&self.config, false).await;
        let hw = self.latest_hardware.read().await.clone();
        let (snapshot, _) = self.build_snapshot(hw, &probe).await;
        snapshot
    }
}

pub fn now_epoch() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

pub async fn spawn_sampler_task(
    state: Arc<DaemonState>,
    mut shutdown: watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(SAMPLE_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut tick_count: u64 = 0;

        info!("telemetry sampler task started (1Hz)");
        loop {
            tokio::select! {
                _ = shutdown.changed() => {
                    if *shutdown.borrow() {
                        info!("telemetry sampler task stopping");
                        break;
                    }
                }
                _ = ticker.tick() => {
                    tick_count = tick_count.wrapping_add(1);

                    let hw = {
                        let mut collector = state
                            .collector
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        collector.sample()
                    };
                    let probe = state.prober.probe_all(&state.config, false).await;
                    let (snapshot, inference) = state.build_snapshot(hw.clone(), &probe).await;
                    let sample = hw.to_telemetry_sample(&inference);

                    {
                        let mut latest_hw = state.latest_hardware.write().await;
                        *latest_hw = hw;
                    }
                    {
                        let mut latest_snap = state.latest_snapshot.write().await;
                        *latest_snap = Some(snapshot.clone());
                    }

                    {
                        let raw_retention_secs =
                            u64::from(state.config.storage.raw_retention_days) * 86_400;
                        let rollup_retention_secs =
                            u64::from(state.config.storage.rollup_retention_days) * 86_400;
                        let mut store = state
                            .store
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        if let Err(err) = store.insert_sample(&sample) {
                            warn!(error = %err, "failed to persist telemetry sample");
                        }
                        if tick_count.is_multiple_of(ROLLUP_INTERVAL_TICKS)
                            && let Err(err) = store.rollup_completed_minutes(sample.ts)
                        {
                            warn!(error = %err, "failed to rollup 1m telemetry buckets");
                        }
                        if tick_count.is_multiple_of(PRUNE_INTERVAL_TICKS) {
                            if let Err(err) = store.prune_retention(
                                sample.ts,
                                raw_retention_secs,
                                rollup_retention_secs,
                            ) {
                                warn!(error = %err, "failed to prune telemetry retention");
                            }
                            let now_ms = (sample.ts * 1000.0).round() as i64;
                            if let Err(err) = store.prune_llm_spans(
                                now_ms,
                                state.config.storage.trace_retention_days,
                                state.config.storage.trace_max_rows,
                            ) {
                                warn!(error = %err, "failed to prune LLM trace spans");
                            }
                        }
                    }

                    if tick_count.is_multiple_of(15) {
                        let _ = state.expire_stale_subagents(now_epoch_ms(), 300_000);
                    }

                    let _ = state.events_tx.send(StreamEvent::Snapshot {
                        snapshot: Box::new(snapshot),
                    });
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_request_tokens_do_not_inflate_decode_tps_and_clean_up() {
        let mut rt = RuntimeMetrics::default();
        let t0 = Instant::now();
        let model = "Ornith-1.5-35B-A3B/UD-Q4_K_XL";

        // Two concurrent ornith requests each emit 1 token every 50ms (= 20 tok/s each, 40 tok/s total),
        // interleaved only 2ms apart (which previously blew up 1/dt to ~500 tok/s!).
        for step in 0..8 {
            let base = t0 + Duration::from_millis(step * 50);
            let r1 = rt.record_request_token(BackendKind::Unsloth, model, "ornith#1", base);
            let r2 = rt.record_request_token(
                BackendKind::Unsloth,
                model,
                "ornith#2",
                base + Duration::from_millis(2),
            );
            if step >= 2 {
                assert!((r1 - 20.0).abs() < 1.0, "req1 expected ~20 tok/s, got {r1}");
                assert!((r2 - 20.0).abs() < 1.0, "req2 expected ~20 tok/s, got {r2}");
            }
        }
        assert!(
            (rt.decode_tps - 40.0).abs() < 2.0,
            "aggregate decode_tps expected ~40 tok/s, got {}",
            rt.decode_tps
        );

        rt.finish_request("ornith#1");
        let model_key = format!("{}:{model}", BackendKind::Unsloth);
        assert!(
            (rt.decode_tps - 20.0).abs() < 1.5,
            "after req1 finishes, aggregate decode_tps should drop immediately to ~20, got {}",
            rt.decode_tps
        );
        assert!(
            (rt.model_decode_tps.get(&model_key).copied().unwrap_or(0.0) - 20.0).abs() < 1.5,
            "after req1 finishes, model decode_tps should drop immediately to ~20"
        );

        rt.finish_request("ornith#2");
        assert_eq!(rt.decode_tps, 0.0);
        assert!(!rt.model_decode_tps.contains_key(&model_key));
        assert!(rt.req_last_token_ts.is_empty());
        assert!(rt.req_token_windows.is_empty());
        assert!(rt.req_decode_tps.is_empty());
        assert!(rt.req_models.is_empty());
    }

    #[test]
    fn tcp_coalesced_sse_bursts_report_honest_decode_tps() {
        let mut rt = RuntimeMetrics::default();
        let t0 = Instant::now();
        let model = "Ornith-1.5-35B-A3B/UD-Q4_K_XL";

        // Simulate TCP-coalesced SSE chunks: 4 tokens arriving 1ms apart every 80ms
        // (= 50.0 tok/s true sustained rate). Previously EMA(1/dt) inflated this >200 tok/s.
        let mut last_tps = 0.0;
        for burst in 0..25u64 {
            let burst_start = t0 + Duration::from_millis(burst * 80);
            for offset in 0..4u64 {
                last_tps = rt.record_request_token(
                    BackendKind::Unsloth,
                    model,
                    "burst-req",
                    burst_start + Duration::from_millis(offset),
                );
            }
        }
        assert!(
            (45.0..=56.0).contains(&last_tps),
            "expected honest ~50 tok/s despite TCP burst coalescing, got {last_tps}"
        );
        assert!(
            (45.0..=56.0).contains(&rt.decode_tps),
            "expected aggregate decode_tps ~50 tok/s, got {}",
            rt.decode_tps
        );

        rt.finish_request("burst-req");
        assert!(rt.req_token_windows.is_empty());
    }

    #[test]
    fn multi_token_sse_chunks_report_true_decode_tps() {
        let mut rt = RuntimeMetrics::default();
        let t0 = Instant::now();
        let model = "colab/Qwen3.8-27B-Coder390";
        // Simulate a vLLM / speculative-decoding remote GPU emitting ~4 tokens (~14.4 bytes)
        // per SSE chunk every 32ms (= 125 tok/s true decode rate).
        let chunk = "def verify_it():"; // 16 bytes -> ~4.44 tokens/chunk -> ~138.9 tok/s at 32ms
        let weight = estimate_stream_token_weight(chunk);
        let mut last_tps = 0.0;
        for step in 0..40u64 {
            last_tps = rt.record_request_token_weighted(
                BackendKind::Remote,
                model,
                "colab#1",
                t0 + Duration::from_millis(step * 32),
                weight,
            );
        }
        let expected = weight / 0.032;
        assert!(
            (last_tps - expected).abs() < 4.0,
            "expected multi-token SSE rate ~{expected:.1} tok/s, got {last_tps:.1}"
        );
        rt.finish_request("colab#1");
        assert!(rt.req_token_windows.is_empty());
    }

    #[test]
    fn idle_decay_clears_global_and_per_model_decode_and_prefill_tps() {
        let mut rt = RuntimeMetrics::default();
        let t0 = Instant::now();
        let model = "Nemotron-Labs-Cascade-3-30B-A3B";
        let key = format!("{}:{model}", BackendKind::Unsloth);

        rt.model_decode_tps.insert(key.clone(), 203.7);
        rt.model_prefill_tps.insert(key.clone(), 854.2);
        rt.model_last_token_ts.insert(key.clone(), t0);
        rt.model_token_windows
            .insert(key.clone(), VecDeque::from([(t0, 1.0)]));
        rt.decode_tps = 203.7;
        rt.prefill_tps = 854.2;
        rt.last_token_ts = Some(t0);

        // Before idle timeout: preserved.
        rt.decay_if_idle(t0 + Duration::from_secs(2));
        assert_eq!(rt.decode_tps, 203.7);
        assert_eq!(rt.prefill_tps, 854.2);
        assert_eq!(rt.model_decode_tps.get(&key).copied(), Some(203.7));
        assert!(rt.model_token_windows.contains_key(&key));

        // After idle timeout with 0 active requests: global & per-model readouts clear to 0 / empty.
        rt.decay_if_idle(t0 + Duration::from_secs(5));
        assert_eq!(rt.decode_tps, 0.0);
        assert_eq!(rt.prefill_tps, 0.0);
        assert!(!rt.model_decode_tps.contains_key(&key));
        assert!(!rt.model_prefill_tps.contains_key(&key));
        assert!(!rt.model_last_token_ts.contains_key(&key));
        assert!(!rt.model_token_windows.contains_key(&key));
    }

    #[test]
    fn swarm_tracker_lifecycle_tail_truncation_pruning_and_cap() {
        let mut tracker = SwarmTracker::default();
        let base_ms = 1_750_000_000_000i64;

        tracker.apply(
            &SwarmEvent::OrchestratorPulse {
                ts_ms: base_ms,
                orchestrator: "CoordinatorA".to_string(),
                goal: Some("Implement protocol".to_string()),
                status: "active".to_string(),
                active_task: Some("state.rs".to_string()),
                detail: None,
                session_id: Some("sess-1".to_string()),
            },
            base_ms,
        );

        tracker.apply(
            &SwarmEvent::Dispatch {
                ts_ms: base_ms + 10,
                request_id: "req-1".to_string(),
                correlation_id: Some("corr-1".to_string()),
                parent_request_id: None,
                orchestrator: "CoordinatorA".to_string(),
                agent_name: Some("worker-1".to_string()),
                node: "local".to_string(),
                backend: BackendKind::LlamaServer,
                model: "demo-model".to_string(),
                asked_model: "demo-model".to_string(),
                task_type: Some("code".to_string()),
                peer_access: None,
                route_reason: Some("lowest latency".to_string()),
                attempt: Some(1),
                prompt_preview: "Write unit tests".to_string(),
                system_preview: Some("Be concise".to_string()),
                stream: true,
                trace_id: Some("trace-1".to_string()),
                span_id: Some("span-1".to_string()),
            },
            base_ms + 10,
        );

        // Emit thinking, output (with multibyte overflow > 6000 bytes), and tool call tokens.
        tracker.apply(
            &SwarmEvent::Token {
                ts_ms: base_ms + 20,
                request_id: "req-1".to_string(),
                correlation_id: Some("corr-1".to_string()),
                node: "local".to_string(),
                model: "demo-model".to_string(),
                token_kind: SwarmTokenKind::Thinking,
                text: "reasoning step".to_string(),
                decode_tps: 42.5,
            },
            base_ms + 20,
        );
        assert_eq!(
            tracker.snapshot(base_ms + 20).runs[0].phase,
            SwarmPhase::Thinking
        );
        assert!(
            tracker.snapshot(base_ms + 20).runs[0].reasoning_tokens > 0,
            "live reasoning_tokens should tick upward before Complete"
        );
        assert!(
            tracker.snapshot(base_ms + 20).runs[0].completion_tokens > 0,
            "live completion_tokens should tick upward before Complete"
        );

        let big_output = format!("{}✨TAIL", "a".repeat(HIVE_PREVIEW_TAIL_BYTES + 200));
        tracker.apply(
            &SwarmEvent::Token {
                ts_ms: base_ms + 30,
                request_id: "req-1".to_string(),
                correlation_id: Some("corr-1".to_string()),
                node: "local".to_string(),
                model: "demo-model".to_string(),
                token_kind: SwarmTokenKind::Output,
                text: big_output,
                decode_tps: 55.0,
            },
            base_ms + 30,
        );
        let snap_mid = tracker.snapshot(base_ms + 30);
        assert_eq!(snap_mid.runs[0].phase, SwarmPhase::Streaming);
        assert!(snap_mid.runs[0].output_preview.len() <= HIVE_PREVIEW_TAIL_BYTES);
        assert!(snap_mid.runs[0].output_preview.ends_with("✨TAIL"));
        assert!((snap_mid.runs[0].decode_tps - 55.0).abs() < 0.01);

        tracker.apply(
            &SwarmEvent::Token {
                ts_ms: base_ms + 40,
                request_id: "req-1".to_string(),
                correlation_id: Some("corr-1".to_string()),
                node: "local".to_string(),
                model: "demo-model".to_string(),
                token_kind: SwarmTokenKind::ToolCall,
                text: "read_file({\"path\":\"a.rs\"})".to_string(),
                decode_tps: 55.0,
            },
            base_ms + 40,
        );
        assert_eq!(
            tracker.snapshot(base_ms + 40).runs[0].phase,
            SwarmPhase::ToolCalling
        );

        tracker.apply(
            &SwarmEvent::Complete {
                ts_ms: base_ms + 100,
                request_id: "req-1".to_string(),
                correlation_id: Some("corr-1".to_string()),
                node: "local".to_string(),
                model: "demo-model".to_string(),
                ok: true,
                status_code: 200,
                latency_ms: 90.0,
                ttft_ms: Some(10.0),
                decode_tps: 60.0,
                prompt_tokens: 100,
                completion_tokens: 40,
                reasoning_tokens: 12,
                error: None,
                trace_id: Some("trace-1".to_string()),
            },
            base_ms + 100,
        );

        let snap_done = tracker.snapshot(base_ms + 100);
        assert_eq!(snap_done.orchestrator.name, "CoordinatorA");
        assert_eq!(
            snap_done.orchestrator.goal.as_deref(),
            Some("Implement protocol")
        );
        assert_eq!(snap_done.runs[0].phase, SwarmPhase::Done);
        assert_eq!(snap_done.runs[0].prompt_tokens, 100);
        assert_eq!(snap_done.runs[0].completion_tokens, 40);
        assert_eq!(snap_done.runs[0].reasoning_tokens, 12);

        // Terminal run is pruned after 120s TTL, and stale active orchestrator status auto-decays to idle.
        let snap_after_ttl = tracker.snapshot(base_ms + 100 + HIVE_TERMINAL_TTL_MS + 1);
        assert!(snap_after_ttl.runs.is_empty());
        assert_eq!(snap_after_ttl.orchestrator.status, "idle");
        assert!(snap_after_ttl.orchestrator.active_task.is_none());

        // Cap at HIVE_MAX_RUNS (64) and verify descending started_at_ms ordering.
        let t2 = base_ms + 200_000;
        for i in 0..80i64 {
            let rid = format!("cap-{i:03}");
            tracker.apply(
                &SwarmEvent::Dispatch {
                    ts_ms: t2 + i,
                    request_id: rid.clone(),
                    correlation_id: None,
                    parent_request_id: None,
                    orchestrator: "Orchestrator".to_string(),
                    agent_name: None,
                    node: "local".to_string(),
                    backend: BackendKind::Remote,
                    model: "m".to_string(),
                    asked_model: "m".to_string(),
                    task_type: None,
                    peer_access: None,
                    route_reason: None,
                    attempt: None,
                    prompt_preview: String::new(),
                    system_preview: None,
                    stream: false,
                    trace_id: None,
                    span_id: None,
                },
                t2 + i,
            );
            if i < 70 {
                tracker.apply(
                    &SwarmEvent::Complete {
                        ts_ms: t2 + i + 1,
                        request_id: rid,
                        correlation_id: None,
                        node: "local".to_string(),
                        model: "m".to_string(),
                        ok: true,
                        status_code: 200,
                        latency_ms: 1.0,
                        ttft_ms: None,
                        decode_tps: 0.0,
                        prompt_tokens: 0,
                        completion_tokens: 0,
                        reasoning_tokens: 0,
                        error: None,
                        trace_id: None,
                    },
                    t2 + i + 1,
                );
            }
        }
        let capped = tracker.snapshot(t2 + 100);
        assert_eq!(capped.runs.len(), HIVE_MAX_RUNS);
        // Active runs (70..80) must be preserved ahead of evicted older terminal runs.
        for i in 70..80 {
            let expected = format!("cap-{i:03}");
            assert!(capped.runs.iter().any(|r| r.request_id == expected));
        }
        assert!(
            capped
                .runs
                .windows(2)
                .all(|w| w[0].started_at_ms >= w[1].started_at_ms)
        );
    }

    #[test]
    fn swarm_tracker_dedups_mcp_init_promotes_workspace_and_separates_projects() {
        let mut tracker = SwarmTracker::default();
        let t0 = 2_000_000_000_i64;

        // 1. Bare MCP initialize ("antigravity-client") normalizes to "Antigravity"
        tracker.apply(
            &SwarmEvent::OrchestratorPulse {
                ts_ms: t0,
                orchestrator: "antigravity-client".to_string(),
                goal: None,
                status: "idle".to_string(),
                active_task: None,
                detail: Some("MCP client connected".to_string()),
                session_id: None,
            },
            t0,
        );
        // 2. Real workspace hook arrives for project 1 ("Local-AI-Dash") -> drops phantom bare entry
        tracker.apply(
            &SwarmEvent::OrchestratorPulse {
                ts_ms: t0 + 100,
                orchestrator: "Antigravity · Local-AI-Dash".to_string(),
                goal: Some("Build Murmur".to_string()),
                status: "active".to_string(),
                active_task: Some("edit_file".to_string()),
                detail: Some("swarm.rs".to_string()),
                session_id: Some("conv-1".to_string()),
            },
            t0 + 100,
        );
        // 3. Bare hook event with same session_id merges into Local-AI-Dash (no duplicate Core!)
        tracker.apply(
            &SwarmEvent::OrchestratorPulse {
                ts_ms: t0 + 200,
                orchestrator: "Antigravity".to_string(),
                goal: None,
                status: "active".to_string(),
                active_task: Some("run_command".to_string()),
                detail: Some("cargo test".to_string()),
                session_id: Some("conv-1".to_string()),
            },
            t0 + 200,
        );
        // 4. Second chat tab inside the SAME project increments active_sessions (still 1 Core)
        tracker.apply(
            &SwarmEvent::OrchestratorPulse {
                ts_ms: t0 + 300,
                orchestrator: "Antigravity · Local-AI-Dash".to_string(),
                goal: Some("Second tab review".to_string()),
                status: "active".to_string(),
                active_task: None,
                detail: None,
                session_id: Some("conv-2".to_string()),
            },
            t0 + 300,
        );
        // 5. Another Antigravity tab on a DIFFERENT project creates a 2nd independent Core
        tracker.apply(
            &SwarmEvent::OrchestratorPulse {
                ts_ms: t0 + 400,
                orchestrator: "Antigravity · FuzzerLLM".to_string(),
                goal: Some("Fuzz parser".to_string()),
                status: "active".to_string(),
                active_task: Some("run_command".to_string()),
                detail: Some("pytest".to_string()),
                session_id: Some("conv-fuzz".to_string()),
            },
            t0 + 400,
        );

        let snap = tracker.snapshot(t0 + 500);
        assert_eq!(
            snap.orchestrators.len(),
            2,
            "expected exactly 2 project Cores, got: {:?}",
            snap.orchestrators.iter().map(|o| &o.name).collect::<Vec<_>>()
        );
        let dash = snap
            .orchestrators
            .iter()
            .find(|o| o.name == "Antigravity · Local-AI-Dash")
            .expect("Local-AI-Dash Core");
        assert_eq!(dash.workspace.as_deref(), Some("Local-AI-Dash"));
        assert_eq!(dash.active_sessions.len(), 2);

        let fuzz = snap
            .orchestrators
            .iter()
            .find(|o| o.name == "Antigravity · FuzzerLLM")
            .expect("FuzzerLLM Core");
        assert_eq!(fuzz.workspace.as_deref(), Some("FuzzerLLM"));
        assert_eq!(
            tracker.recent_active_orchestrator(t0 + 500, 5_000).as_deref(),
            Some("Antigravity · FuzzerLLM")
        );

        // 6. MCP `report_status` from FuzzerLLM passing bare project name ("FuzzerLLM"),
        //    parenthesized ("Antigravity (FuzzerLLM)"), or bare harness ("Antigravity")
        //    MUST merge into the existing canonical Core AND emit rewritten canonical WS events!
        let ev_ws_only = tracker.apply(
            &SwarmEvent::OrchestratorPulse {
                ts_ms: t0 + 600,
                orchestrator: "FuzzerLLM".to_string(),
                goal: None,
                status: "active".to_string(),
                active_task: Some("mcp report".to_string()),
                detail: Some("Workspace-only MCP name".to_string()),
                session_id: None,
            },
            t0 + 600,
        );
        assert!(matches!(
            ev_ws_only,
            Some(SwarmEvent::OrchestratorPulse { ref orchestrator, .. })
                if orchestrator == "Antigravity · FuzzerLLM"
        ));

        let ev_paren = tracker.apply(
            &SwarmEvent::OrchestratorPulse {
                ts_ms: t0 + 700,
                orchestrator: "Antigravity (FuzzerLLM)".to_string(),
                goal: None,
                status: "active".to_string(),
                active_task: Some("pytest".to_string()),
                detail: None,
                session_id: None,
            },
            t0 + 700,
        );
        assert!(matches!(
            ev_paren,
            Some(SwarmEvent::OrchestratorPulse { ref orchestrator, .. })
                if orchestrator == "Antigravity · FuzzerLLM"
        ));

        let ev_bare_harness = tracker.apply(
            &SwarmEvent::OrchestratorPulse {
                ts_ms: t0 + 800,
                orchestrator: "Antigravity".to_string(),
                goal: None,
                status: "active".to_string(),
                active_task: Some("run_command".to_string()),
                detail: Some("No workspace/session passed".to_string()),
                session_id: None,
            },
            t0 + 800,
        );
        assert!(matches!(
            ev_bare_harness,
            Some(SwarmEvent::OrchestratorPulse { ref orchestrator, .. })
                if orchestrator == "Antigravity · FuzzerLLM"
        ));

        // Bare MCP-init phantom is suppressed from WS broadcast too (`None`)!
        let ev_phantom = tracker.apply(
            &SwarmEvent::OrchestratorPulse {
                ts_ms: t0 + 900,
                orchestrator: "antigravity-client".to_string(),
                goal: None,
                status: "idle".to_string(),
                active_task: None,
                detail: Some("MCP client connected".to_string()),
                session_id: None,
            },
            t0 + 900,
        );
        assert!(ev_phantom.is_none());

        // 7. Generic HTTP transport dispatches ("curl", "Local Client") MUST attach to
        //    the active Orchestrator Core rather than spawning separate "curl"/"Local Client" Cores!
        for (req_id, raw_client) in [("req-curl", "curl"), ("req-local", "Local Client")] {
            let ev_disp = tracker.apply(
                &SwarmEvent::Dispatch {
                    ts_ms: t0 + 950,
                    request_id: req_id.to_string(),
                    correlation_id: None,
                    parent_request_id: None,
                    orchestrator: raw_client.to_string(),
                    agent_name: None,
                    node: "local".to_string(),
                    backend: BackendKind::LlamaServer,
                    model: "Qwen3-Coder-32B".to_string(),
                    asked_model: "local/Qwen3-Coder-32B".to_string(),
                    task_type: None,
                    peer_access: None,
                    route_reason: None,
                    attempt: None,
                    prompt_preview: "test".to_string(),
                    system_preview: None,
                    stream: true,
                    trace_id: None,
                    span_id: None,
                },
                t0 + 950,
            );
            assert!(
                matches!(
                    ev_disp,
                    Some(SwarmEvent::Dispatch { ref orchestrator, .. })
                        if orchestrator == "Antigravity · FuzzerLLM"
                ),
                "generic transport client '{raw_client}' should attach to active Core, got {ev_disp:?}"
            );
        }

        let snap2 = tracker.snapshot(t0 + 1_000);
        assert_eq!(
            snap2.orchestrators.len(),
            2,
            "MCP variants and curl/Local Client must NEVER spawn duplicate Cores: {:?}",
            snap2.orchestrators.iter().map(|o| &o.name).collect::<Vec<_>>()
        );
        // Legacy `orchestrator` field must NOT mix `active_sessions` from other projects!
        assert_eq!(snap2.orchestrator.name, "Antigravity · FuzzerLLM");
        assert_eq!(snap2.orchestrator.active_sessions, vec!["conv-fuzz".to_string()]);
    }

    #[test]
    fn thisbe_contact_never_claims_local_work_or_a_matching_project() {
        let mut tracker = SwarmTracker::default();
        let now = 2_000_000;
        let peer = "Thisbe · Alex";
        let (key, name, workspace) = tracker.resolve_canonical_orch(peer, None, now);
        assert!(workspace.is_none());
        tracker.orchestrators.insert(key, SwarmOrchestratorState {
            name, workspace, updated_at_ms: now, status: "active".into(), ..Default::default()
        });
        assert_eq!(tracker.recent_active_orchestrator(now, 1000), None);
        assert_eq!(tracker.correlate_unattributed_orchestrator(
            now, 1000, "local", "shared", "work on Alex", None,
        ), None);
        for local in ["Alex", "curl", "Local Client · Alex"] {
            assert_ne!(tracker.resolve_canonical_orch(local, None, now).1, peer);
        }
    }

    #[test]
    fn correlate_unattributed_orchestrator_avoids_cross_chat_stealing() {
        let mut tracker = SwarmTracker::default();
        let t0 = 2_000_000_i64;

        // Tab B (FuzzerLLM) is active first and dispatches a Kimi call.
        tracker.apply(
            &SwarmEvent::OrchestratorPulse {
                ts_ms: t0,
                orchestrator: "Antigravity · FuzzerLLM".to_string(),
                goal: Some("Fuzz parser".to_string()),
                status: "active".to_string(),
                active_task: Some("local-coder".to_string()),
                detail: None,
                session_id: Some("sess-fuzz".to_string()),
            },
            t0,
        );
        tracker.apply(
            &SwarmEvent::Dispatch {
                ts_ms: t0 + 100,
                request_id: "kimi/k3.1-pro#1".to_string(),
                correlation_id: None,
                parent_request_id: None,
                orchestrator: "Antigravity · FuzzerLLM".to_string(),
                agent_name: Some("coder".to_string()),
                node: "kimi".to_string(),
                backend: BackendKind::Remote,
                model: "k3.1-pro".to_string(),
                asked_model: "kimi/k3.1-pro".to_string(),
                task_type: Some("fix".to_string()),
                peer_access: None,
                route_reason: None,
                attempt: Some(1),
                prompt_preview: "Fix fuzzer_llm/harness.py".to_string(),
                system_preview: None,
                stream: true,
                trace_id: None,
                span_id: None,
            },
            t0 + 100,
        );
        tracker.apply(
            &SwarmEvent::Complete {
                ts_ms: t0 + 500,
                request_id: "kimi/k3.1-pro#1".to_string(),
                correlation_id: None,
                node: "kimi".to_string(),
                model: "k3.1-pro".to_string(),
                ok: true,
                status_code: 200,
                latency_ms: 400.0,
                ttft_ms: Some(120.0),
                decode_tps: 40.0,
                prompt_tokens: 100,
                completion_tokens: 50,
                reasoning_tokens: 0,
                error: None,
                trace_id: None,
            },
            t0 + 500,
        );

        // Tab A (Local-AI-Dash) edits a Rust file MORE RECENTLY (t0 + 1000) with ZERO LLM runs.
        tracker.apply(
            &SwarmEvent::OrchestratorPulse {
                ts_ms: t0 + 1_000,
                orchestrator: "Antigravity · Local-AI-Dash".to_string(),
                goal: Some("Edit GUI".to_string()),
                status: "active".to_string(),
                active_task: Some("cargo test".to_string()),
                detail: None,
                session_id: Some("sess-dash".to_string()),
            },
            t0 + 1_000,
        );

        // 1. Short retry prompt with NO workspace mention (e.g. "Verification failed: ruff not found")
        //    on `kimi/k3.1-pro` MUST stay on FuzzerLLM instead of being stolen by Local-AI-Dash!
        let corr_retry = tracker.correlate_unattributed_orchestrator(
            t0 + 1_500,
            15 * 60 * 1_000,
            "kimi",
            "k3.1-pro",
            "Verification failed: /bin/sh: line 1: ruff: command not found",
            None,
        );
        assert_eq!(corr_retry.as_deref(), Some("Antigravity · FuzzerLLM"));

        // 2. Failover retry onto another model on the SAME node (`kimi/k3.2-flash`) also stays on FuzzerLLM!
        let corr_failover = tracker.correlate_unattributed_orchestrator(
            t0 + 1_600,
            15 * 60 * 1_000,
            "kimi",
            "k3.2-flash",
            "Verification failed: ruff not found",
            None,
        );
        assert_eq!(corr_failover.as_deref(), Some("Antigravity · FuzzerLLM"));

        // 3. A prompt mentioning `Local-AI-Dash` explicitly matches `Antigravity · Local-AI-Dash`
        //    even though FuzzerLLM owns recent Kimi runs!
        let corr_ws_mention = tracker.correlate_unattributed_orchestrator(
            t0 + 1_700,
            15 * 60 * 1_000,
            "kimi",
            "k3.1-pro",
            "Refactor crates in local-ai-dash workspace",
            None,
        );
        assert_eq!(
            corr_ws_mention.as_deref(),
            Some("Antigravity · Local-AI-Dash")
        );

        // 4. Bare harness Core arriving BEFORE any workspace Core (e.g. right after daemon restart)
        //    must be dissolved and its active runs migrated once a workspace Core arrives.
        let mut t2 = SwarmTracker::default();
        t2.apply(
            &SwarmEvent::Dispatch {
                ts_ms: t0,
                request_id: "nous/qwen#1".to_string(),
                correlation_id: None,
                parent_request_id: None,
                orchestrator: "Antigravity".to_string(),
                agent_name: None,
                node: "nous".to_string(),
                backend: BackendKind::Remote,
                model: "qwen".to_string(),
                asked_model: "nous/qwen".to_string(),
                task_type: None,
                peer_access: None,
                route_reason: None,
                attempt: None,
                prompt_preview: "fix".to_string(),
                system_preview: None,
                stream: true,
                trace_id: None,
                span_id: None,
            },
            t0,
        );
        t2.apply(
            &SwarmEvent::OrchestratorPulse {
                ts_ms: t0 + 200,
                orchestrator: "Antigravity · FuzzerLLM".to_string(),
                goal: Some("Build arena".to_string()),
                status: "active".to_string(),
                active_task: None,
                detail: None,
                session_id: Some("s-fuzz".to_string()),
            },
            t0 + 200,
        );
        let snap = t2.snapshot(t0 + 300);
        assert_eq!(snap.orchestrators.len(), 1);
        assert_eq!(snap.orchestrators[0].name, "Antigravity · FuzzerLLM");
        assert_eq!(snap.runs[0].orchestrator, "Antigravity · FuzzerLLM");
    }

    #[test]
    fn murmur_daemon_workspace_merges_into_active_harness_core() {
        let mut tracker = SwarmTracker::default();
        let t0 = 1_700_000_000_000i64;

        tracker.apply(
            &SwarmEvent::OrchestratorPulse {
                ts_ms: t0,
                orchestrator: "Antigravity · FuzzerLLM".to_string(),
                goal: Some("Build arena".to_string()),
                status: "active".to_string(),
                active_task: None,
                detail: None,
                session_id: Some("fuzz-1".to_string()),
            },
            t0,
        );
        tracker.apply(
            &SwarmEvent::Dispatch {
                ts_ms: t0 + 100,
                request_id: "NYX/gemma#1".to_string(),
                correlation_id: None,
                parent_request_id: None,
                orchestrator: "murmur-daemon · FuzzerLLM".to_string(),
                agent_name: None,
                node: "NYX".to_string(),
                backend: BackendKind::Remote,
                model: "gemma-4-12B-agentic-v2".to_string(),
                asked_model: "NYX/gemma-4-12B-agentic-v2".to_string(),
                task_type: Some("code".to_string()),
                peer_access: None,
                route_reason: None,
                attempt: Some(1),
                prompt_preview: "write liquidGlass.ts".to_string(),
                system_preview: None,
                stream: true,
                trace_id: None,
                span_id: None,
            },
            t0 + 100,
        );

        let snap = tracker.snapshot(t0 + 200);
        assert_eq!(
            snap.orchestrators.len(),
            1,
            "murmur-daemon · FuzzerLLM must merge into Antigravity · FuzzerLLM, never duplicate"
        );
        assert_eq!(snap.orchestrators[0].name, "Antigravity · FuzzerLLM");
        assert_eq!(snap.runs[0].orchestrator, "Antigravity · FuzzerLLM");
    }

    #[test]
    fn bare_generic_mcp_client_connected_pulse_is_suppressed() {
        let mut tracker = SwarmTracker::default();
        let t0 = 5_000_000_000_i64;
        for raw in ["mcp", "MCP Client", "mcp-client", "fastmcp", "codex-mcp-client", "Codex"] {
            let ev = tracker.apply(
                &SwarmEvent::OrchestratorPulse {
                    ts_ms: t0,
                    orchestrator: raw.to_string(),
                    goal: None,
                    status: "idle".to_string(),
                    active_task: None,
                    detail: Some("MCP client connected".to_string()),
                    session_id: None,
                },
                t0,
            );
            assert!(ev.is_none(), "bare MCP handshake for '{raw}' must be suppressed");
        }
        assert!(tracker.snapshot(t0 + 100).orchestrators.is_empty());
    }

    #[test]
    fn restart_recovers_native_jobs_in_the_store_without_replaying_one_shots() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("restart.db");
        let store = TelemetryStore::open(&path).unwrap();
        for (id, state, once) in [
            ("overdue", TaskOrbState::Armed, false),
            ("interrupted", TaskOrbState::Running, false),
            ("once", TaskOrbState::Running, true),
            ("paused", TaskOrbState::Paused, false),
        ] {
            store.upsert_scheduled_task(&ScheduledTaskRecord {
                id: id.into(), state, ephemeral_oneshot: once,
                cron_expr: (!once).then(|| "5m".into()),
                next_run_at_ms: Some(100), ..Default::default()
            }).unwrap();
        }
        let before = now_epoch_ms();
        let state = DaemonState::new(AppConfig::default(), store, TelemetryCollector::new());
        for id in ["overdue", "interrupted"] {
            let t = state.get_task(id).unwrap();
            assert_eq!(t.state, TaskOrbState::Armed);
            assert!(t.next_run_at_ms.unwrap() > before);
        }
        let once = state.get_task("once").unwrap();
        assert_eq!(once.state, TaskOrbState::Failed);
        assert_eq!(once.next_run_at_ms, None);
        assert_eq!(once.last_ok, None);
        assert_eq!(state.get_task("paused").unwrap().state, TaskOrbState::Paused);
    }

    #[test]
    fn external_recurring_cron_persists_across_daemon_restart_while_ephemeral_cmd_does_not() {
        let tmp = tempfile::tempdir().unwrap();
        let db_path = tmp.path().join("murmur_restart_test.sqlite3");

        let mut cfg = AppConfig::default();
        cfg.storage.db_path = db_path.clone();

        // Boot 1: register an external recurring cron + an ephemeral [CMD] task.
        {
            let store = TelemetryStore::open(&db_path).unwrap();
            let state = DaemonState::new(cfg.clone(), store, TelemetryCollector::new());
            let now = now_epoch_ms();
            let cron = ScheduledTaskRecord {
                id: "ext-sched-log-scan".to_string(),
                name: "Log Scanner (5m)".to_string(),
                orchestrator: "Antigravity · Local-AI-Dash".to_string(),
                workspace: Some("/home/mario/Work/Local-AI-Dash".to_string()),
                parent_request_id: None,
                trigger_kind: TaskTriggerKind::Cron,
                action_kind: murmur_core::TaskActionKind::External,
                state: TaskOrbState::Armed,
                is_external: true,
                vendor_task_id: None,
                ephemeral_oneshot: false,
                cron_expr: Some("*/5 * * * *".to_string()),
                check_cmd: None,
                check_match_pattern: None,
                command: None,
                prompt: Some("Log Scanner (5m)".to_string()),
                model: None,
                target_file: None,
                timeout_secs: 60,
                next_run_at_ms: Some(now - 60_000), // simulate missed tick during restart
                last_run_at_ms: None,
                run_count: 3,
                last_ok: Some(true),
                last_output: String::new(),
                created_at_ms: now - 300_000,
                updated_at_ms: now,
            };
            let cmd = ScheduledTaskRecord {
                id: "ext-cmd-build-1".to_string(),
                name: "cargo build".to_string(),
                orchestrator: "Antigravity · Local-AI-Dash".to_string(),
                workspace: Some("/home/mario/Work/Local-AI-Dash".to_string()),
                parent_request_id: None,
                trigger_kind: TaskTriggerKind::OneShot,
                action_kind: murmur_core::TaskActionKind::External,
                state: TaskOrbState::Running,
                is_external: true,
                vendor_task_id: None,
                ephemeral_oneshot: true,
                cron_expr: None,
                check_cmd: None,
                check_match_pattern: None,
                command: Some("cargo build".to_string()),
                prompt: None,
                model: None,
                target_file: None,
                timeout_secs: 10,
                next_run_at_ms: None,
                last_run_at_ms: Some(now),
                run_count: 1,
                last_ok: None,
                last_output: "background".to_string(),
                created_at_ms: now,
                updated_at_ms: now,
            };
            let daemon_cmd = ScheduledTaskRecord {
                id: "ext-daemon-arena-1".to_string(),
                name: "Start live Arena v3 server".to_string(),
                orchestrator: "Antigravity · FuzzerLLM".to_string(),
                workspace: Some("/home/mario/Work/FuzzerLLM".to_string()),
                parent_request_id: None,
                trigger_kind: TaskTriggerKind::Daemon,
                action_kind: murmur_core::TaskActionKind::External,
                state: TaskOrbState::Running,
                is_external: true,
                vendor_task_id: None,
                ephemeral_oneshot: false,
                cron_expr: None,
                check_cmd: None,
                check_match_pattern: None,
                command: Some("arena serve".to_string()),
                prompt: None,
                model: None,
                target_file: None,
                timeout_secs: 0,
                next_run_at_ms: None,
                last_run_at_ms: Some(now),
                run_count: 1,
                last_ok: None,
                last_output: String::new(),
                created_at_ms: now,
                updated_at_ms: now,
            };
            state.upsert_scheduled_task(&cron, true);
            state.upsert_scheduled_task(&cmd, true);
            state.upsert_scheduled_task(&daemon_cmd, true);
        }

        // Boot 2: daemon restarts against the same SQLite DB.
        let store2 = TelemetryStore::open(&db_path).unwrap();
        let state2 = DaemonState::new(cfg, store2, TelemetryCollector::new());
        let restored = state2
            .get_task("ext-sched-log-scan")
            .expect("external recurring cron must survive murmurd restart");
        assert!(restored.is_external);
        assert_eq!(restored.state, TaskOrbState::Armed);
        assert!(
            restored.next_run_at_ms.is_some_and(|n| n > now_epoch_ms() - 5_000),
            "restarted cron next_run_at_ms must roll forward past downtime"
        );
        assert!(
            state2.get_task("ext-cmd-build-1").is_none(),
            "ephemeral shell [CMD] tasks must NOT resurrect after restart"
        );
        assert!(
            state2.get_task("ext-daemon-arena-1").is_none(),
            "external shell daemon tasks must NOT resurrect as stale ghosts after restart"
        );
    }

    #[test]
    fn silent_prompting_ghost_run_prunes_after_30m_and_idle_reconciles_mcp_subagents() {
        let mut tracker = SwarmTracker::default();
        let t0 = 1_700_000_000_000i64;
        tracker.apply(
            &SwarmEvent::Dispatch {
                ts_ms: t0,
                request_id: "ghost-sub-1".to_string(),
                correlation_id: None,
                parent_request_id: None,
                orchestrator: "Antigravity · FuzzerLLM".to_string(),
                agent_name: Some("Wave M Researcher".to_string()),
                node: "local".to_string(),
                backend: BackendKind::Remote,
                model: "unknown".to_string(),
                asked_model: "unknown".to_string(),
                task_type: None,
                peer_access: None,
                route_reason: None,
                attempt: None,
                prompt_preview: String::new(),
                system_preview: None,
                stream: false,
                trace_id: None,
                span_id: None,
            },
            t0,
        );
        // Alive at 10 minutes
        assert_eq!(tracker.snapshot(t0 + 600_000).runs.len(), 1);
        // Pruned past 30-minute silent ghost TTL
        assert!(
            tracker
                .snapshot(t0 + HIVE_STALE_SILENT_RUN_TTL_MS + 1)
                .runs
                .is_empty()
        );

        // Idle reconciliation closes orphaned mcp-sub:* subagents owned by that orchestrator
        let store = TelemetryStore::open_in_memory().unwrap();
        let state = DaemonState::new(AppConfig::default(), store, TelemetryCollector::new());
        state.register_external_subagent(
            "mcp-sub:wave-m".to_string(),
            ExternalSubagentEntry {
                request_id: "wave-m".to_string(),
                node: "local".to_string(),
                model: "unknown".to_string(),
                parent_orch: "Antigravity · FuzzerLLM".to_string(),
                started_at_ms: t0,
                last_activity_ms: t0,
            },
        );
        assert_eq!(
            state.reconcile_idle_mcp_subagents("Antigravity · FuzzerLLM", t0 + 20_000),
            1
        );
        assert_eq!(
            state.reconcile_idle_mcp_subagents("Antigravity · FuzzerLLM", t0 + 30_000),
            0
        );
    }

    #[test]
    fn external_scheduled_tasks_reconcile_expires_overdue_oneshot_and_rolls_cron_forward() {
        let store = TelemetryStore::open_in_memory().unwrap();
        let state = DaemonState::new(AppConfig::default(), store, TelemetryCollector::new());
        let now = now_epoch_ms();

        let make_ext = |id: &str,
                        kind: TaskTriggerKind,
                        oneshot: bool,
                        task_state: TaskOrbState,
                        cron: Option<&str>,
                        next_run: Option<i64>,
                        updated: i64| ScheduledTaskRecord {
            id: id.to_string(),
            name: id.to_string(),
            orchestrator: "Antigravity · FuzzerLLM".to_string(),
            workspace: Some("/tmp/FuzzerLLM".to_string()),
            parent_request_id: None,
            trigger_kind: kind,
            action_kind: murmur_core::TaskActionKind::External,
            state: task_state,
            is_external: true,
            vendor_task_id: None,
            ephemeral_oneshot: oneshot,
            cron_expr: cron.map(ToString::to_string),
            check_cmd: None,
            check_match_pattern: None,
            command: None,
            prompt: None,
            model: None,
            target_file: None,
            timeout_secs: 60,
            next_run_at_ms: next_run,
            last_run_at_ms: None,
            run_count: 0,
            last_ok: None,
            last_output: String::new(),
            created_at_ms: updated,
            updated_at_ms: updated,
        };

        // Overdue external one-shot timer (fired 60s ago)
        state.upsert_scheduled_task(
            &make_ext(
                "ext-sched-deadline",
                TaskTriggerKind::OneShot,
                true,
                TaskOrbState::Armed,
                None,
                Some(now - 60_000),
                now - 120_000,
            ),
            false,
        );
        // Overdue external recurring cron (last scheduled tick 1h ago)
        state.upsert_scheduled_task(
            &make_ext(
                "ext-sched-hourly",
                TaskTriggerKind::Cron,
                false,
                TaskOrbState::Armed,
                Some("0 * * * *"),
                Some(now - 3_600_000),
                now - 3_600_000,
            ),
            false,
        );
        // Future external one-shot timer (should remain Armed untouched)
        state.upsert_scheduled_task(
            &make_ext(
                "ext-sched-future",
                TaskTriggerKind::OneShot,
                true,
                TaskOrbState::Armed,
                None,
                Some(now + 120_000),
                now,
            ),
            false,
        );
        // Old completed ephemeral command (should be garbage-collected from external_tasks)
        state.upsert_scheduled_task(
            &make_ext(
                "ext-cmd-old",
                TaskTriggerKind::OneShot,
                true,
                TaskOrbState::Done,
                None,
                None,
                now - 120_000,
            ),
            false,
        );

        let updated = state.reconcile_external_scheduled_tasks(now);
        assert_eq!(updated, 2);

        let deadline = state.get_task("ext-sched-deadline").unwrap();
        assert_eq!(deadline.state, TaskOrbState::Killed);
        assert_eq!(deadline.next_run_at_ms, None);
        assert_eq!(deadline.last_ok, None);
        assert_eq!(deadline.last_run_at_ms, None);
        assert_eq!(deadline.run_count, 0);
        assert!(state.set_task_state(&deadline.id, TaskOrbState::Armed).is_none());
        assert!(state.set_task_state(&deadline.id, TaskOrbState::Paused).is_none());

        let hourly = state.get_task("ext-sched-hourly").unwrap();
        assert_eq!(hourly.state, TaskOrbState::Armed);
        assert_eq!(hourly.run_count, 0, "missed tick must not fabricate run_count");
        assert_eq!(hourly.last_output, "missed:1");
        assert!(
            hourly.next_run_at_ms.is_some_and(|n| n > now),
            "overdue external cron next_run_at_ms must roll forward past now"
        );

        let future = state.get_task("ext-sched-future").unwrap();
        assert_eq!(future.state, TaskOrbState::Armed);
        assert_eq!(future.run_count, 0);

        // A second consecutive missed tick expires the abandoned external cron cleanly.
        let later = hourly.next_run_at_ms.unwrap() + 301_000;
        let _ = state.reconcile_external_scheduled_tasks(later);
        let expired = state.get_task("ext-sched-hourly").unwrap();
        assert_eq!(expired.state, TaskOrbState::Killed);

        assert!(
            state.get_task("ext-cmd-old").is_none(),
            "stale completed ephemeral external task must be garbage-collected"
        );

        // Newly completed ephemeral command >12s old is excluded from list_all_tasks()
        state.upsert_scheduled_task(
            &make_ext(
                "ext-cmd-recent-done",
                TaskTriggerKind::OneShot,
                true,
                TaskOrbState::Done,
                None,
                None,
                now - 20_000,
            ),
            false,
        );
        assert!(
            state
                .list_all_tasks()
                .iter()
                .all(|t| t.id != "ext-cmd-recent-done"),
            "ephemeral completed tasks older than 12s must not appear in /api/v1/tasks"
        );
    }
}
