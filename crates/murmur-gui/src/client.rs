#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::StreamExt;
use murmur_core::{
    AutoConfigureRequest, AutoConfigureResponse, BackendKind, BenchmarkRecord,
    BenchmarkRunRequest, BenchmarkRunResponse, BenchmarksResponse, CodingEvalSummary,
    CodingEvalsResponse, ColabConnectRequest, ColabConnectResponse, ColabLaunchRequest,
    ColabLaunchResponse, ColabStopRequest, ColabStopResponse, DashboardSnapshot,
    GoogleCloudStatusResponse, GoogleLoginResponse,
    HarnessConnectRequest, HarnessConnectResponse, HarnessStatus, HistoryBucket, HistoryResponse,
    LlmSpanSummary, LocalEngineStatus, ModelActionRequest, ModelActionResponse,
    OnboardingStatusResponse, OrchestratorModeResponse, OrchestratorModeUpdateRequest,
    ProviderTestRequest, ProviderTestResponse, ProvidersResponse, RemoteNode, RemoteNodeStatus,
    ScheduleTaskRequest, ScheduledTaskRecord, SecretSaveRequest, StreamEvent,
    SubscriptionBridgeStatus, SwarmEvent, SwarmOrchestratorState, SwarmRunSummary,
    SwarmSnapshotResponse, TaskActionRequest, TaskActionResponse, TasksListResponse,
    TraceAnalyticsResponse, TraceDetailResponse, TraceFilter, TracePruneResponse,
    TracesListResponse, WorkspacePolicy,
};
use rust_glass::Waker;
use tokio::sync::mpsc;
use web_time::Instant;

use crate::agents::{AgentCommand, AgentLink, AgentsState};
use crate::platform::{self, Message};

const MAX_PEEK_CHARS: usize = 8000;
const MAX_TRACKED_PEEK_MODELS: usize = 16;
const MAX_QUICK_OUTPUT_CHARS: usize = 8000;
const MAX_HIVE_EVENTS: usize = 1024;
const MAX_HIVE_HYDRATED_RUNS: usize = 256;
const PRIMARY_CORR_TTL: Duration = Duration::from_secs(120);
const MAX_PRIMARY_CORRS: usize = 512;
const PEER_WS_CONNECT_TIMEOUT: Duration = Duration::from_secs(6);
const PEER_WS_HANDSHAKE_BACKOFF_MIN_SECS: u64 = 15;
const PEER_WS_HANDSHAKE_BACKOFF_MAX_SECS: u64 = 30;
const PEER_WS_DISCONNECT_BACKOFF_MIN_SECS: u64 = 3;
const PEER_WS_DISCONNECT_BACKOFF_MAX_SECS: u64 = 30;

/// Monotonically-sequenced Swarm event entry for lossless per-frame GUI ingestion.
#[derive(Debug, Clone, PartialEq)]
pub struct SequencedSwarmEvent {
    pub seq: u64,
    pub event: SwarmEvent,
}

/// Configured target daemon node (e.g. Local or a remote GPU box).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeTarget {
    pub name: String,
    pub base_url: String,
}

/// Shared live telemetry & interaction state updated by the background daemon worker.
#[derive(Debug, Clone)]
pub struct LiveDataState {
    pub snapshot: Option<DashboardSnapshot>,
    pub snapshot_received: Option<Instant>,
    pub fleet_recovery: HashMap<String, Instant>,
    pub history: Vec<HistoryBucket>,
    pub current_window: String,
    pub benchmarks: Vec<BenchmarkRecord>,
    pub coding_evals: Vec<CodingEvalSummary>,
    pub coding_evals_total: usize,
    pub traces_list: Option<TracesListResponse>,
    pub trace_analytics: Option<TraceAnalyticsResponse>,
    pub selected_trace_detail: Option<TraceDetailResponse>,
    pub peek_buffer: String,
    pub peek_model: String,
    pub peek_tps: f64,
    /// Bounded per-stream buffers (keyed by `request_id` when present, else `model`)
    /// so concurrent calls to the same model never interleave.
    pub peek_buffers: BTreeMap<String, String>,
    pub peek_model_tps: BTreeMap<String, f64>,
    pub peek_labels: BTreeMap<String, String>,
    pub peek_nodes: BTreeMap<String, String>,
    pub connected: bool,
    pub last_error: Option<String>,
    pub quick_prompt_output: String,
    pub quick_prompt_running: bool,
    pub benchmark_running: bool,
    pub benchmark_progress: Option<(String, String, f32)>,
    pub status_toast: Option<String>,
    pub saved_nodes: Vec<RemoteNode>,
    pub active_node_name: String,
    pub active_node_url: String,
    /// Hydrated orchestrator snapshot from `GET /api/v1/swarm/state` (plus live pulse updates).
    pub swarm_orchestrator: SwarmOrchestratorState,
    /// All active/recent distinct orchestrators for Multi-Core rendering.
    pub swarm_orchestrators: Vec<SwarmOrchestratorState>,
    /// Hydrated initial active/recent runs from `GET /api/v1/swarm/state`.
    pub swarm_hydrated_runs: Vec<SwarmRunSummary>,
    /// Monotonic hydration generation (increments whenever a fresh `/api/v1/swarm/state` arrives).
    pub swarm_hydration_gen: u64,
    /// Bounded rolling log of sequenced live Swarm events (primary WS + peer-aggregated WS, deduplicated by correlation_id).
    pub swarm_events: VecDeque<SequencedSwarmEvent>,
    /// Latest monotonic sequence number assigned in `swarm_events`.
    pub swarm_last_seq: u64,
    /// Active peer daemon names whose WebSockets are currently aggregated into the Swarm.
    pub swarm_connected_peers: Vec<String>,
    /// Owner-only data. None means a legacy or unauthenticated daemon.
    pub lending: Option<Arc<murmur_core::swarm::LendingSnapshot>>,
    pub lending_interrupted: bool,
    /// Chronologically ascending historical trace spans loaded for Swarm timelapse replay.
    pub swarm_replay_spans: Vec<LlmSpanSummary>,
    /// Whether a Swarm timelapse replay trace fetch is currently in flight.
    pub swarm_replay_loading: bool,
    /// Monotonic generation bumped whenever `swarm_replay_spans` is refreshed or cleared.
    pub swarm_replay_gen: u64,
    /// Live provider presets, secret presence, and orchestrator connect recipes from `/api/v1/providers`.
    pub providers: Option<ProvidersResponse>,
    /// First-run onboarding status from `/api/v1/onboarding`.
    pub onboarding: Option<OnboardingStatusResponse>,
    /// Latest provider connection test result (`(label, response)`).
    pub provider_test_result: Option<(String, ProviderTestResponse)>,
    pub provider_testing: bool,
    /// Latest dry-run preview or applied result from `/api/v1/onboarding/auto-configure`.
    pub auto_config_preview: Option<AutoConfigureResponse>,
    pub auto_config_busy: bool,
    /// Official Google Cloud CLI ADC + AI Studio + Colab Companion status from `/api/v1/google/status`.
    pub google_status: Option<GoogleCloudStatusResponse>,
    pub google_login_msg: Option<String>,
    pub colab_connecting: bool,
    /// Live 5-harness detection status from `/api/v1/harnesses`.
    pub harnesses: Vec<HarnessStatus>,
    /// Official subscription CLI bridges from `/api/v1/subscriptions`.
    pub subscriptions: Vec<SubscriptionBridgeStatus>,
    /// Active orchestrator workspace policies from `/api/v1/orchestrator/mode`.
    pub orch_policies: Vec<WorkspacePolicy>,
    /// Latest message returned by `POST /api/v1/harnesses/connect`.
    pub harness_connect_msg: Option<String>,
    /// Live scheduled / continuous tasks from `GET /api/v1/tasks`.
    pub scheduled_tasks: Vec<ScheduledTaskRecord>,
    /// A successful primary task snapshot supersedes events up to this sequence.
    pub task_snapshot: Option<u64>,
    /// Discard in-flight HTTP lists superseded by a task event or newer request.
    pub task_revision: u64,
    pub task_snapshot_gen: u64,
    /// Global kill-switch state from `GET /api/v1/tasks`.
    pub tasks_global_paused: bool,
    /// Latest message returned by a task mutation action.
    pub task_action_msg: Option<String>,
    /// Agents started from Murmur, and their conversations.
    pub agents: AgentsState,
}

impl Default for LiveDataState {
    fn default() -> Self {
        Self {
            snapshot: None,
            snapshot_received: None,
            fleet_recovery: HashMap::new(),
            history: Vec::new(),
            current_window: "15m".to_string(),
            benchmarks: Vec::new(),
            coding_evals: Vec::new(),
            coding_evals_total: 0,
            traces_list: None,
            trace_analytics: None,
            selected_trace_detail: None,
            peek_buffer: String::new(),
            peek_model: String::new(),
            peek_tps: 0.0,
            peek_buffers: BTreeMap::new(),
            peek_model_tps: BTreeMap::new(),
            peek_labels: BTreeMap::new(),
            peek_nodes: BTreeMap::new(),
            connected: false,
            last_error: None,
            quick_prompt_output: String::new(),
            quick_prompt_running: false,
            benchmark_running: false,
            benchmark_progress: None,
            status_toast: None,
            saved_nodes: Vec::new(),
            active_node_name: "Local".to_string(),
            active_node_url: "http://127.0.0.1:11435".to_string(),
            swarm_orchestrator: SwarmOrchestratorState::default(),
            swarm_orchestrators: Vec::new(),
            swarm_hydrated_runs: Vec::new(),
            swarm_hydration_gen: 0,
            swarm_events: VecDeque::new(),
            swarm_last_seq: 0,
            swarm_connected_peers: Vec::new(),
            lending: None,
            lending_interrupted: false,
            swarm_replay_spans: Vec::new(),
            swarm_replay_loading: false,
            swarm_replay_gen: 0,
            providers: None,
            onboarding: None,
            provider_test_result: None,
            provider_testing: false,
            auto_config_preview: None,
            auto_config_busy: false,
            google_status: None,
            google_login_msg: None,
            colab_connecting: false,
            harnesses: Vec::new(),
            subscriptions: Vec::new(),
            orch_policies: Vec::new(),
            harness_connect_msg: None,
            scheduled_tasks: Vec::new(),
            task_snapshot: None,
            task_revision: 0,
            task_snapshot_gen: 0,
            tasks_global_paused: false,
            task_action_msg: None,
            agents: AgentsState::default(),
        }
    }
}

impl LiveDataState {
    fn update_snapshot(&mut self, snapshot: DashboardSnapshot, now: Instant) {
        if self.connected && self.snapshot_received.is_some_and(|at|
            now.saturating_duration_since(at) < Duration::from_secs(10))
            && let Some(previous) = &self.snapshot
        {
            self.fleet_recovery.retain(|name, at| {
                now.saturating_duration_since(*at) < Duration::from_millis(700)
                    && snapshot.remote_nodes.iter().any(|node| {
                        node.online && node.name.eq_ignore_ascii_case(name)
                            && previous.remote_nodes.iter().any(|old| {
                                old.online && old.name.eq_ignore_ascii_case(name) && old.url == node.url
                            })
                    })
            });
            for node in snapshot.remote_nodes.iter().filter(|n| n.online) {
                let Some(success) = node.last_success_ms else { continue };
                if node.checked_at_ms == Some(success) && previous.remote_nodes.iter().any(|old|
                    !old.online && old.consecutive_failures > 0
                    && old.name.eq_ignore_ascii_case(&node.name) && old.url == node.url
                    && old.checked_at_ms.is_some_and(|at| at < success))
                {
                    self.fleet_recovery.insert(node.name.to_ascii_lowercase(), now);
                }
            }
        } else {
            self.fleet_recovery.clear();
        }
        self.snapshot_received = Some(now);
        self.snapshot = Some(snapshot);
    }

    /// A one-second dashboard stream can stall without closing its socket.
    /// Expire only the display copy, using local monotonic time for remote daemons.
    fn check_freshness(&mut self, now: Instant) {
        if self.connected && self.snapshot_received.is_some_and(|at|
            now.saturating_duration_since(at) < Duration::from_secs(10))
        {
            return;
        }
        self.connected = false;
        self.fleet_recovery.clear();
        let Some(snap) = self.snapshot.as_mut() else { return };
        for node in &mut snap.remote_nodes {
            if node.online {
                node.online = false;
                node.error = Some("stale".into());
                node.active_requests = 0;
                node.decode_tps = 0.0;
            }
        }
        for backend in snap.backends.values_mut() {
            backend.online = false;
        }
        for engine in &mut snap.local_engines {
            engine.online = false;
        }
        for model in &mut snap.models {
            model.online = Some(false);
            model.available = false;
            model.backend_online = false;
        }
    }
}

/// Commands dispatched from UI threads to the background daemon client thread.
#[derive(Debug, Clone)]
pub enum ClientCommand {
    SwitchNode {
        name: String,
        base_url: String,
    },
    FetchHistory(String),
    LoadModel {
        model: String,
        backend: Option<BackendKind>,
    },
    UnloadModel {
        model: String,
        backend: Option<BackendKind>,
    },
    RunBenchmark {
        model: String,
        backend: Option<BackendKind>,
        max_tokens: u32,
    },
    SendQuickPrompt {
        model: String,
        prompt: String,
    },
    FetchTraces(TraceFilter),
    FetchTraceAnalytics(String),
    FetchTraceDetail(String),
    ExportTraces {
        filter: TraceFilter,
        format: String,
    },
    PruneTraces {
        retention_days: Option<u32>,
        max_rows: Option<usize>,
    },
    FetchReplayTraces {
        since_ms: i64,
    },
    RefreshEngines,
    FetchProviders,
    SaveSecret {
        env_key: String,
        value: String,
    },
    DeleteSecret {
        env_key: String,
    },
    TestProvider {
        label: String,
        req: ProviderTestRequest,
    },
    SaveRemoteNode(RemoteNode, Option<murmur_core::SecretString>),
    /// The name, and the entry to list again if the removal fails.
    DeleteRemoteNode(String, Option<RemoteNode>),
    CompleteOnboarding,
    AutoConfigure {
        target: String,
        dry_run: bool,
    },
    FetchGoogleStatus,
    TriggerGoogleLogin,
    ConnectColab {
        input: String,
    },
    LaunchColabGpu {
        gpu: String,
        model: String,
        engine: String,
        tunnel: String,
    },
    StopColabGpu {
        session: Option<String>,
    },
    FetchHarnesses,
    ConnectHarness(HarnessConnectRequest),
    FetchSubscriptions,
    FetchOrchPolicies,
    UpdateOrchMode(OrchestratorModeUpdateRequest),
    FetchTasks,
    TaskAction {
        task_id: String,
        action: String,
    },
    CreateTask(ScheduleTaskRequest),
    SetTasksGlobalPaused(bool),
    Agent(AgentCommand),
    RefreshNow,
    Shutdown,
}

/// Handle owning the background tokio worker thread for HTTP + WebSocket daemon comms.
pub struct DaemonClientHandle {
    pub state: Arc<Mutex<LiveDataState>>,
    tx: mpsc::UnboundedSender<ClientCommand>,
    waker: Arc<Mutex<Option<Waker>>>,
    #[cfg(not(target_arch = "wasm32"))]
    thread: Option<std::thread::JoinHandle<()>>,
}

impl DaemonClientHandle {
    pub fn spawn(initial_node: NodeTarget) -> Self {
        Self::start(initial_node, false)
    }

    pub(crate) fn start(initial_node: NodeTarget, owner: bool) -> Self {
        let initial_state = LiveDataState {
            active_node_name: initial_node.name.clone(),
            active_node_url: normalize_base_url(&initial_node.base_url),
            ..Default::default()
        };
        let state = Arc::new(Mutex::new(initial_state));
        let waker: Arc<Mutex<Option<Waker>>> = Arc::new(Mutex::new(None));
        let (tx, rx) = mpsc::unbounded_channel();

        let state_bg = Arc::clone(&state);
        let waker_bg = Arc::clone(&waker);
        #[cfg(target_arch = "wasm32")]
        platform::spawn(worker_loop(initial_node, owner, state_bg, waker_bg, rx));
        #[cfg(not(target_arch = "wasm32"))]
        let thread = std::thread::Builder::new()
            .name("murmur-client".to_string())
            .spawn(move || {
                let rt = match tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(err) => {
                        if let Ok(mut guard) = state_bg.lock() {
                            guard.last_error = Some(format!("Runtime init error: {err}"));
                        }
                        wake_ui(&waker_bg);
                        return;
                    }
                };
                rt.block_on(worker_loop(initial_node, owner, state_bg, waker_bg, rx));
            })
            .ok();

        Self {
            state,
            tx,
            waker,
            #[cfg(not(target_arch = "wasm32"))]
            thread,
        }
    }

    pub fn set_waker(&self, waker: Option<Waker>) {
        if let Ok(mut guard) = self.waker.lock() {
            *guard = waker;
        }
    }

    pub fn send(&self, cmd: ClientCommand) {
        let _ = self.tx.send(cmd);
    }

    pub fn snapshot_state(&self) -> LiveDataState {
        let mut live = self.state.lock().map(|g| g.clone()).unwrap_or_default();
        live.check_freshness(Instant::now());
        live
    }

    pub fn take_saved_nodes(&self) -> Vec<RemoteNode> {
        self.state.lock().map(|mut g| std::mem::take(&mut g.saved_nodes)).unwrap_or_default()
    }

    pub fn take_toast(&self) -> Option<String> {
        self.state.lock().ok().and_then(|mut g| g.status_toast.take())
    }

    pub fn clear_peek(&self) {
        if let Ok(mut g) = self.state.lock() {
            g.peek_buffer.clear();
            g.peek_tps = 0.0;
            g.peek_buffers.clear();
            g.peek_model_tps.clear();
            g.peek_labels.clear();
            g.peek_nodes.clear();
        }
        wake_ui(&self.waker);
    }

    pub fn clear_peek_model(&self, model: &str) {
        if let Ok(mut g) = self.state.lock() {
            g.peek_buffers.remove(model);
            g.peek_model_tps.remove(model);
            g.peek_labels.remove(model);
            g.peek_nodes.remove(model);
            if g.peek_model == model {
                g.peek_buffer.clear();
                g.peek_tps = 0.0;
            }
        }
        wake_ui(&self.waker);
    }
}

impl Drop for DaemonClientHandle {
    fn drop(&mut self) {
        let _ = self.tx.send(ClientCommand::Shutdown);
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(handle) = self.thread.take() {
            // Do not block window close forever if a socket is draining.
            drop(handle);
        }
    }
}

pub(crate) fn wake_ui(waker: &Arc<Mutex<Option<Waker>>>) {
    if let Ok(guard) = waker.lock()
        && let Some(ref w) = *guard
    {
        w.wake();
    }
}

fn normalize_base_url(url: &str) -> String {
    let trimmed = url.trim().trim_end_matches('/');
    if let Some(stripped) = trimmed.strip_suffix("/v1") {
        stripped.trim_end_matches('/').to_string()
    } else {
        trimmed.to_string()
    }
}

fn split_scheme_host_port_path(raw: &str) -> (String, String, Option<u16>, String) {
    let norm = normalize_base_url(raw);
    let (scheme, rest) = if let Some((s, r)) = norm.split_once("://") {
        (s.to_ascii_lowercase(), r)
    } else {
        ("http".to_string(), norm.as_str())
    };
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], rest[idx..].to_string()),
        None => (rest, String::new()),
    };
    let (host, port) = if let Some(after_open) = authority.strip_prefix('[') {
        if let Some((v6, rem)) = after_open.split_once(']') {
            let p = rem.strip_prefix(':').and_then(|s| s.parse::<u16>().ok());
            (v6.to_ascii_lowercase(), p)
        } else {
            (authority.to_ascii_lowercase(), None)
        }
    } else if let Some((h, p_str)) = authority.rsplit_once(':')
        && let Ok(p) = p_str.parse::<u16>()
    {
        (h.to_ascii_lowercase(), Some(p))
    } else {
        (authority.to_ascii_lowercase(), None)
    };
    let effective_port = port.or(match scheme.as_str() {
        "https" | "wss" => Some(443),
        _ => Some(80),
    });
    (scheme, host, effective_port, path)
}

fn is_loopback_host(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "localhost" | "::1" | "0.0.0.0")
}

fn urls_match_same_daemon(a: &str, b: &str) -> bool {
    let (sa, ha, pa, path_a) = split_scheme_host_port_path(a);
    let (sb, hb, pb, path_b) = split_scheme_host_port_path(b);
    if ha.is_empty() || hb.is_empty() {
        return false;
    }
    let same_scheme = sa == sb
        || (matches!(sa.as_str(), "http" | "ws") && matches!(sb.as_str(), "http" | "ws"))
        || (matches!(sa.as_str(), "https" | "wss") && matches!(sb.as_str(), "https" | "wss"));
    if !same_scheme || pa != pb || path_a != path_b {
        return false;
    }
    ha == hb || (is_loopback_host(&ha) && is_loopback_host(&hb))
}

fn ws_stream_url(base_url: &str) -> String {
    let base = normalize_base_url(base_url);
    if let Some(rest) = base.strip_prefix("https://") {
        format!("wss://{rest}/api/v1/stream")
    } else if let Some(rest) = base.strip_prefix("http://") {
        format!("ws://{rest}/api/v1/stream")
    } else {
        format!("ws://{base}/api/v1/stream")
    }
}

fn push_bounded(buf: &mut String, addition: &str, max_chars: usize) {
    buf.push_str(addition);
    if max_chars == 0 {
        buf.clear();
        return;
    }
    let char_count = buf.chars().count();
    if char_count > max_chars {
        let drop_chars = char_count - max_chars;
        if let Some((mut byte_idx, _)) = buf.char_indices().nth(drop_chars) {
            // Prefer trimming on a newline boundary nearby so lines and code fences stay intact.
            // Scan raw bytes instead of slicing `byte_idx + 256`, which can split multi-byte UTF-8.
            if let Some(rel_nl) = buf[byte_idx..].bytes().take(256).position(|b| b == b'\n') {
                byte_idx += rel_nl + 1;
            }
            buf.drain(..byte_idx);
        }
    }
}

async fn fetch_initial_data(
    http: &reqwest::Client,
    base_url: &str,
    window: &str,
    state: &Arc<Mutex<LiveDataState>>,
    waker: &Arc<Mutex<Option<Waker>>>,
) -> bool {
    let mut changed = false;
    let mut any_ok = false;

    let snap_url = format!("{base_url}/api/v1/snapshot");
    match http.get(&snap_url).send().await {
        Ok(resp) if resp.status().is_success() => {
            if let Ok(snap) = resp.json::<DashboardSnapshot>().await
                && let Ok(mut g) = state.lock()
            {
                g.update_snapshot(snap, Instant::now());
                g.connected = true;
                g.last_error = None;
                changed = true;
                any_ok = true;
            }
        }
        Ok(resp) => {
            if let Ok(mut g) = state.lock() {
                g.last_error = Some(format!("Snapshot HTTP {}", resp.status().as_u16()));
                changed = true;
            }
        }
        Err(_) => {
            if let Ok(mut g) = state.lock()
                && (g.connected || g.last_error.is_none())
            {
                g.connected = false;
                g.last_error = Some("Daemon unreachable — retrying…".to_string());
                changed = true;
            }
        }
    }

    if any_ok {
        let hist_url = format!("{base_url}/api/v1/history?window={window}");
        if let Ok(resp) = http.get(&hist_url).send().await
            && resp.status().is_success()
            && let Ok(hist) = resp.json::<HistoryResponse>().await
            && let Ok(mut g) = state.lock()
        {
            g.history = hist.buckets;
            g.current_window = hist.window;
            changed = true;
        }

        changed |= fetch_benchmarks_inner(http, base_url, state).await;

        if fetch_coding_evals_inner(http, base_url, state).await {
            changed = true;
        }
        if fetch_traces_inner(http, base_url, &TraceFilter::default(), state).await {
            changed = true;
        }
        if fetch_trace_analytics_inner(http, base_url, "24h", state).await {
            changed = true;
        }
        if fetch_providers_and_onboarding_inner(http, base_url, state).await {
            changed = true;
        }
        if fetch_harnesses_inner(http, base_url, state).await {
            changed = true;
        }
        if fetch_subscriptions_inner(http, base_url, state).await {
            changed = true;
        }
        if fetch_orch_policies_inner(http, base_url, state).await {
            changed = true;
        }
        if fetch_tasks_inner(http, base_url, state).await {
            changed = true;
        }
        // Auto-load detail for the newest trace if none is loaded yet.
        let first_tid = state.lock().ok().and_then(|g| {
            if g.selected_trace_detail.is_some() {
                None
            } else {
                g.traces_list
                    .as_ref()
                    .and_then(|l| l.spans.first())
                    .map(|s| s.trace_id.clone())
            }
        });
        if let Some(tid) = first_tid
            && fetch_trace_detail_inner(http, base_url, &tid, state).await
        {
            changed = true;
        }
    }

    if changed {
        wake_ui(waker);
    }
    any_ok
}

fn trace_filter_query_pairs(filter: &TraceFilter) -> Vec<(&'static str, String)> {
    let mut pairs = Vec::new();
    if let Some(ref n) = filter.node {
        pairs.push(("node", n.clone()));
    }
    if let Some(ref m) = filter.model {
        pairs.push(("model", m.clone()));
    }
    if let Some(ref p) = filter.project {
        pairs.push(("project", p.clone()));
    }
    if let Some(ref s) = filter.status {
        pairs.push(("status", s.clone()));
    }
    if let Some(ref q) = filter.q {
        pairs.push(("q", q.clone()));
    }
    if let Some(since) = filter.since_ms {
        pairs.push(("since_ms", since.to_string()));
    }
    if let Some(min_lat) = filter.min_latency_ms {
        pairs.push(("min_latency_ms", format!("{min_lat}")));
    }
    if let Some(lim) = filter.limit {
        pairs.push(("limit", lim.to_string()));
    }
    if let Some(off) = filter.offset {
        pairs.push(("offset", off.to_string()));
    }
    pairs
}

fn percent_encode_query(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else if b == b' ' {
            out.push_str("%20");
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn build_query_url(base: &str, pairs: &[(&str, String)]) -> String {
    if pairs.is_empty() {
        return base.to_string();
    }
    let qs: Vec<String> = pairs
        .iter()
        .map(|(k, v)| format!("{}={}", percent_encode_query(k), percent_encode_query(v)))
        .collect();
    format!("{base}?{}", qs.join("&"))
}

async fn fetch_traces_inner(
    http: &reqwest::Client,
    base_url: &str,
    filter: &TraceFilter,
    state: &Arc<Mutex<LiveDataState>>,
) -> bool {
    let query = trace_filter_query_pairs(filter);
    let url = build_query_url(&format!("{base_url}/api/v1/traces"), &query);
    if let Ok(resp) = http.get(&url).send().await
        && resp.status().is_success()
        && let Ok(list) = resp.json::<TracesListResponse>().await
        && let Ok(mut g) = state.lock()
        && g.traces_list.as_ref() != Some(&list)
    {
        g.traces_list = Some(list);
        return true;
    }
    false
}

async fn fetch_trace_analytics_inner(
    http: &reqwest::Client,
    base_url: &str,
    window: &str,
    state: &Arc<Mutex<LiveDataState>>,
) -> bool {
    let url = build_query_url(
        &format!("{base_url}/api/v1/traces/analytics"),
        &[("window", window.to_string())],
    );
    if let Ok(resp) = http.get(&url).send().await
        && resp.status().is_success()
        && let Ok(an) = resp.json::<TraceAnalyticsResponse>().await
        && let Ok(mut g) = state.lock()
        && g.trace_analytics.as_ref() != Some(&an)
    {
        g.trace_analytics = Some(an);
        return true;
    }
    false
}

async fn fetch_trace_detail_inner(
    http: &reqwest::Client,
    base_url: &str,
    trace_id: &str,
    state: &Arc<Mutex<LiveDataState>>,
) -> bool {
    let url = format!("{base_url}/api/v1/traces/{trace_id}");
    if let Ok(resp) = http.get(&url).send().await
        && resp.status().is_success()
        && let Ok(det) = resp.json::<TraceDetailResponse>().await
        && let Ok(mut g) = state.lock()
        && g.selected_trace_detail.as_ref() != Some(&det)
    {
        g.selected_trace_detail = Some(det);
        return true;
    }
    false
}

async fn export_traces_task(
    http: reqwest::Client,
    base_url: String,
    filter: TraceFilter,
    format: String,
    state: Arc<Mutex<LiveDataState>>,
    waker: Arc<Mutex<Option<Waker>>>,
) {
    let mut query = trace_filter_query_pairs(&filter);
    query.push(("format", format.clone()));
    let url = build_query_url(&format!("{base_url}/api/v1/traces/export"), &query);
    let toast = match http.get(&url).send().await {
        Ok(resp) if resp.status().is_success() => match resp.text().await {
            Ok(body) => {
                let ext = if format.eq_ignore_ascii_case("csv") {
                    "csv"
                } else {
                    "jsonl"
                };
                let ts = chrono::Utc::now().format("%Y%m%d_%H%M%S");
                platform::save_export(&format!("traces_{ts}.{ext}"), &body)
            }
            Err(_) => "Export response unreadable".to_string(),
        },
        Ok(resp) => format!("Export failed (HTTP {})", resp.status().as_u16()),
        Err(_) => "Export request failed (daemon offline)".to_string(),
    };
    if let Ok(mut g) = state.lock() {
        g.status_toast = Some(toast);
    }
    wake_ui(&waker);
}

async fn prune_traces_task(
    http: reqwest::Client,
    base_url: String,
    retention_days: Option<u32>,
    max_rows: Option<usize>,
    state: Arc<Mutex<LiveDataState>>,
    waker: Arc<Mutex<Option<Waker>>>,
) {
    let mut query: Vec<(&str, String)> = Vec::new();
    if let Some(d) = retention_days {
        query.push(("retention_days", d.to_string()));
    }
    if let Some(m) = max_rows {
        query.push(("max_rows", m.to_string()));
    }
    let url = build_query_url(&format!("{base_url}/api/v1/traces/prune"), &query);
    let toast = match http.delete(&url).send().await {
        Ok(resp) if resp.status().is_success() => match resp.json::<TracePruneResponse>().await {
            Ok(res) => format!("Pruned {} old trace span(s)", res.deleted),
            Err(_) => "Trace prune completed".to_string(),
        },
        Ok(resp) => format!("Prune failed (HTTP {})", resp.status().as_u16()),
        Err(_) => "Prune request failed (daemon offline)".to_string(),
    };
    let _ = fetch_traces_inner(&http, &base_url, &TraceFilter::default(), &state).await;
    let _ = fetch_trace_analytics_inner(&http, &base_url, "24h", &state).await;
    if let Ok(mut g) = state.lock() {
        g.status_toast = Some(toast);
    }
    wake_ui(&waker);
}

async fn fetch_providers_and_onboarding_inner(
    http: &reqwest::Client,
    base_url: &str,
    state: &Arc<Mutex<LiveDataState>>,
) -> bool {
    let mut changed = false;
    if let Ok(resp) = http.get(format!("{base_url}/api/v1/providers")).send().await
        && resp.status().is_success()
        && let Ok(p) = resp.json::<ProvidersResponse>().await
        && let Ok(mut g) = state.lock()
        && g.providers.as_ref() != Some(&p)
    {
        g.providers = Some(p);
        changed = true;
    }
    if let Ok(resp) = http.get(format!("{base_url}/api/v1/onboarding")).send().await
        && resp.status().is_success()
        && let Ok(o) = resp.json::<OnboardingStatusResponse>().await
        && let Ok(mut g) = state.lock()
        && g.onboarding.as_ref() != Some(&o)
    {
        g.onboarding = Some(o);
        changed = true;
    }
    if let Ok(resp) = http.get(format!("{base_url}/api/v1/google/status")).send().await
        && resp.status().is_success()
        && let Ok(gs) = resp.json::<GoogleCloudStatusResponse>().await
        && let Ok(mut g) = state.lock()
        && g.google_status.as_ref() != Some(&gs)
    {
        g.google_status = Some(gs);
        changed = true;
    }
    changed
}

async fn trigger_google_login_task(
    http: reqwest::Client,
    base_url: String,
    state: Arc<Mutex<LiveDataState>>,
    waker: Arc<Mutex<Option<Waker>>>,
) {
    let msg = match http.post(format!("{base_url}/api/v1/google/login")).send().await {
        Ok(resp) if resp.status().is_success() => match resp.json::<GoogleLoginResponse>().await {
            Ok(r) => r.message,
            Err(_) => "Started Google sign-in".to_string(),
        },
        Ok(resp) => format!("Google sign-in HTTP {}", resp.status().as_u16()),
        Err(_) => "Daemon offline while starting Google sign-in".to_string(),
    };
    if let Ok(mut g) = state.lock() {
        g.google_login_msg = Some(msg.clone());
        g.status_toast = Some(msg);
    }
    wake_ui(&waker);
}

async fn connect_colab_task(
    http: reqwest::Client,
    base_url: String,
    input: String,
    state: Arc<Mutex<LiveDataState>>,
    waker: Arc<Mutex<Option<Waker>>>,
) {
    if let Ok(mut g) = state.lock() {
        g.colab_connecting = true;
        g.google_login_msg = Some("Connecting Colab GPU (waiting for tunnel DNS)...".to_string());
    }
    wake_ui(&waker);

    let req = ColabConnectRequest {
        input,
        node_name: None,
    };
    let msg = match http
        .post(format!("{base_url}/api/v1/google/colab/connect"))
        .timeout(Duration::from_secs(35))
        .json(&req)
        .send()
        .await
    {
        Ok(resp) => match resp.json::<ColabConnectResponse>().await {
            Ok(r) => r.message,
            Err(_) => "Updated Colab GPU endpoint".to_string(),
        },
        Err(_) => "Daemon offline while connecting Colab GPU".to_string(),
    };

    let _ = fetch_providers_and_onboarding_inner(&http, &base_url, &state).await;
    if let Ok(mut g) = state.lock() {
        g.colab_connecting = false;
        g.google_login_msg = Some(msg.clone());
        g.status_toast = Some(msg);
    }
    wake_ui(&waker);
}

async fn launch_colab_gpu_task(
    http: reqwest::Client,
    base_url: String,
    req: ColabLaunchRequest,
    state: Arc<Mutex<LiveDataState>>,
    waker: Arc<Mutex<Option<Waker>>>,
) {
    if let Ok(mut g) = state.lock() {
        g.colab_connecting = true;
        g.google_login_msg = Some(format!(
            "Provisioning headless Colab GPU ({} · {} via {})...",
            req.gpu, req.model, req.tunnel
        ));
    }
    wake_ui(&waker);

    let msg = match http
        .post(format!("{base_url}/api/v1/google/colab/launch"))
        .timeout(Duration::from_secs(20))
        .json(&req)
        .send()
        .await
    {
        Ok(resp) => match resp.json::<ColabLaunchResponse>().await {
            Ok(r) => r.message,
            Err(_) => "Started headless Colab GPU launch".to_string(),
        },
        Err(_) => "Daemon offline while launching Colab GPU".to_string(),
    };

    let _ = fetch_providers_and_onboarding_inner(&http, &base_url, &state).await;
    if let Ok(mut g) = state.lock() {
        g.colab_connecting = false;
        g.google_login_msg = Some(msg.clone());
        g.status_toast = Some(msg);
    }
    wake_ui(&waker);
}

async fn stop_colab_gpu_task(
    http: reqwest::Client,
    base_url: String,
    session: Option<String>,
    state: Arc<Mutex<LiveDataState>>,
    waker: Arc<Mutex<Option<Waker>>>,
) {
    if let Ok(mut g) = state.lock() {
        g.colab_connecting = true;
        g.google_login_msg = Some("Stopping headless Colab GPU session...".to_string());
    }
    wake_ui(&waker);

    let req = ColabStopRequest { session };
    let msg = match http
        .post(format!("{base_url}/api/v1/google/colab/stop"))
        .timeout(Duration::from_secs(35))
        .json(&req)
        .send()
        .await
    {
        Ok(resp) => match resp.json::<ColabStopResponse>().await {
            Ok(r) => r.message,
            Err(_) => "Stopped Colab GPU session".to_string(),
        },
        Err(_) => "Daemon offline while stopping Colab GPU".to_string(),
    };

    let _ = fetch_providers_and_onboarding_inner(&http, &base_url, &state).await;
    if let Ok(mut g) = state.lock() {
        g.colab_connecting = false;
        g.google_login_msg = Some(msg.clone());
        g.status_toast = Some(msg);
    }
    wake_ui(&waker);
}

#[derive(serde::Deserialize)]
struct HarnessesListWrapper {
    #[serde(default)]
    harnesses: Vec<HarnessStatus>,
}

#[derive(serde::Deserialize)]
struct SubscriptionsListWrapper {
    #[serde(default)]
    subscriptions: Vec<SubscriptionBridgeStatus>,
}

async fn fetch_tasks_inner(
    http: &reqwest::Client,
    base_url: &str,
    state: &Arc<Mutex<LiveDataState>>,
) -> bool {
    let revision = {
        let Ok(mut g) = state.lock() else { return false };
        if g.active_node_url != base_url {
            return false;
        }
        g.task_revision += 1;
        g.task_revision
    };
    if let Ok(resp) = http.get(format!("{base_url}/api/v1/tasks")).send().await
        && resp.status().is_success()
        && let Ok(list) = resp.json::<TasksListResponse>().await
        && let Ok(mut g) = state.lock()
        && g.task_revision == revision
    {
        g.scheduled_tasks = list.tasks;
        g.tasks_global_paused = list.global_paused;
        g.task_snapshot = Some(g.swarm_last_seq);
        g.task_snapshot_gen += 1;
        return true;
    }
    false
}

async fn task_action_task(
    http: reqwest::Client,
    base_url: String,
    task_id: String,
    action: String,
    state: Arc<Mutex<LiveDataState>>,
    waker: Arc<Mutex<Option<Waker>>>,
) {
    let url = format!("{base_url}/api/v1/tasks/{task_id}/action");
    let msg = match http
        .post(&url)
        .json(&TaskActionRequest {
            action: action.clone(),
        })
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => match resp.json::<TaskActionResponse>().await {
            Ok(r) => r.message,
            Err(_) => format!("Task action '{action}' sent"),
        },
        Ok(resp) => format!("Task action HTTP {}", resp.status().as_u16()),
        Err(_) => "Daemon offline while running task action".to_string(),
    };
    let _ = fetch_tasks_inner(&http, &base_url, &state).await;
    if let Ok(mut g) = state.lock() {
        g.task_action_msg = Some(msg.clone());
        g.status_toast = Some(msg);
    }
    wake_ui(&waker);
}

async fn create_task_task(
    http: reqwest::Client,
    base_url: String,
    req: ScheduleTaskRequest,
    state: Arc<Mutex<LiveDataState>>,
    waker: Arc<Mutex<Option<Waker>>>,
) {
    let msg = match http
        .post(format!("{base_url}/api/v1/tasks"))
        .json(&req)
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => match resp.json::<TaskActionResponse>().await {
            Ok(r) => r.message,
            Err(_) => format!("Scheduled task '{}'", req.name),
        },
        Ok(resp) => format!("Create task HTTP {}", resp.status().as_u16()),
        Err(_) => "Daemon offline while scheduling task".to_string(),
    };
    let _ = fetch_tasks_inner(&http, &base_url, &state).await;
    if let Ok(mut g) = state.lock() {
        g.task_action_msg = Some(msg.clone());
        g.status_toast = Some(msg);
    }
    wake_ui(&waker);
}

async fn set_tasks_global_paused_task(
    http: reqwest::Client,
    base_url: String,
    paused: bool,
    state: Arc<Mutex<LiveDataState>>,
    waker: Arc<Mutex<Option<Waker>>>,
) {
    let msg = match http
        .post(format!("{base_url}/api/v1/tasks/pause-all"))
        .json(&serde_json::json!({ "paused": paused }))
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => match resp.json::<TaskActionResponse>().await {
            Ok(r) => r.message,
            Err(_) => {
                if paused {
                    "Paused all scheduled tasks".to_string()
                } else {
                    "Resumed all scheduled tasks".to_string()
                }
            }
        },
        Ok(resp) => format!("Pause-all HTTP {}", resp.status().as_u16()),
        Err(_) => "Daemon offline while toggling tasks".to_string(),
    };
    let _ = fetch_tasks_inner(&http, &base_url, &state).await;
    if let Ok(mut g) = state.lock() {
        g.task_action_msg = Some(msg.clone());
        g.status_toast = Some(msg);
    }
    wake_ui(&waker);
}

async fn fetch_harnesses_inner(
    http: &reqwest::Client,
    base_url: &str,
    state: &Arc<Mutex<LiveDataState>>,
) -> bool {
    if let Ok(resp) = http.get(format!("{base_url}/api/v1/harnesses")).send().await
        && resp.status().is_success()
        && let Ok(wrap) = resp.json::<HarnessesListWrapper>().await
        && let Ok(mut g) = state.lock()
        && g.harnesses != wrap.harnesses
    {
        g.harnesses = wrap.harnesses;
        return true;
    }
    false
}

async fn connect_harness_task(
    http: reqwest::Client,
    base_url: String,
    req: HarnessConnectRequest,
    state: Arc<Mutex<LiveDataState>>,
    waker: Arc<Mutex<Option<Waker>>>,
) {
    let msg = match http
        .post(format!("{base_url}/api/v1/harnesses/connect"))
        .json(&req)
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => {
            match resp.json::<HarnessConnectResponse>().await {
                Ok(r) => r.message,
                Err(_) => format!("Connected {}", req.harness.display_name()),
            }
        }
        Ok(resp) => format!("Harness connect HTTP {}", resp.status().as_u16()),
        Err(_) => "Daemon offline while connecting harness".to_string(),
    };
    let _ = fetch_harnesses_inner(&http, &base_url, &state).await;
    if let Ok(mut g) = state.lock() {
        g.harness_connect_msg = Some(msg.clone());
        g.status_toast = Some(msg);
    }
    wake_ui(&waker);
}

async fn fetch_subscriptions_inner(
    http: &reqwest::Client,
    base_url: &str,
    state: &Arc<Mutex<LiveDataState>>,
) -> bool {
    if let Ok(resp) = http.get(format!("{base_url}/api/v1/subscriptions")).send().await
        && resp.status().is_success()
        && let Ok(wrap) = resp.json::<SubscriptionsListWrapper>().await
        && let Ok(mut g) = state.lock()
        && g.subscriptions != wrap.subscriptions
    {
        g.subscriptions = wrap.subscriptions;
        return true;
    }
    false
}

async fn fetch_orch_policies_inner(
    http: &reqwest::Client,
    base_url: &str,
    state: &Arc<Mutex<LiveDataState>>,
) -> bool {
    if let Ok(resp) = http
        .get(format!("{base_url}/api/v1/orchestrator/mode"))
        .send()
        .await
        && resp.status().is_success()
        && let Ok(res) = resp.json::<OrchestratorModeResponse>().await
        && let Ok(mut g) = state.lock()
        && g.orch_policies != res.all_policies
    {
        g.orch_policies = res.all_policies;
        return true;
    }
    false
}

async fn update_orch_mode_task(
    http: reqwest::Client,
    base_url: String,
    req: OrchestratorModeUpdateRequest,
    state: Arc<Mutex<LiveDataState>>,
    waker: Arc<Mutex<Option<Waker>>>,
) {
    let toast = match http
        .post(format!("{base_url}/api/v1/orchestrator/mode"))
        .json(&req)
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => {
            match resp.json::<OrchestratorModeResponse>().await {
                Ok(res) => {
                    let label = res.policy.mode.as_str().to_ascii_uppercase();
                    if let Ok(mut g) = state.lock() {
                        g.orch_policies = res.all_policies;
                    }
                    Some(format!("Orchestrator mode set to {label}"))
                }
                Err(_) => Some("Orchestrator mode updated".to_string()),
            }
        }
        Ok(resp) => Some(format!("Mode update HTTP {}", resp.status().as_u16())),
        Err(_) => Some("Daemon offline while updating orchestrator mode".to_string()),
    };
    if let Some(msg) = toast
        && let Ok(mut g) = state.lock()
    {
        g.status_toast = Some(msg);
    }
    wake_ui(&waker);
}

async fn refresh_engines_task(
    http: reqwest::Client,
    base_url: String,
    state: Arc<Mutex<LiveDataState>>,
    waker: Arc<Mutex<Option<Waker>>>,
) {
    if let Ok(resp) = http
        .get(format!("{base_url}/api/v1/engines?force=true"))
        .send()
        .await
        && resp.status().is_success()
        && let Ok(engines) = resp.json::<Vec<LocalEngineStatus>>().await
        && let Ok(mut g) = state.lock()
    {
        let online = engines.iter().filter(|e| e.online).count();
        if let Some(ref mut snap) = g.snapshot {
            snap.local_engines = engines;
        }
        g.status_toast = Some(format!("Scanned local engines: {online} online"));
    }
    let _ = fetch_providers_and_onboarding_inner(&http, &base_url, &state).await;
    wake_ui(&waker);
}

async fn store_provider_key(
    http: &reqwest::Client,
    base_url: &str,
    env_key: &str,
    value: String,
) -> Result<(), String> {
    let env_key = murmur_core::validate_env_key(env_key)
        .map_err(|_| "Key name must be 2–64 uppercase letters, digits or underscores, starting with a letter")?;
    let response = http.post(format!("{base_url}/api/v1/secrets"))
        .json(&SecretSaveRequest { env_key, value })
        .send().await.map_err(|_| "Daemon offline while saving key")?;
    match response.status().as_u16() {
        200..=299 => Ok(()),
        409 => Err("Environment overrides this key. Use another key name.".into()),
        code => Err(format!("Failed saving key (HTTP {code})")),
    }
}

async fn save_secret_task(
    http: reqwest::Client,
    base_url: String,
    env_key: String,
    value: String,
    state: Arc<Mutex<LiveDataState>>,
    waker: Arc<Mutex<Option<Waker>>>,
) {
    let toast = match store_provider_key(&http, &base_url, &env_key, value).await {
        Ok(()) => format!("Saved {env_key}"),
        Err(err) => err,
    };
    let _ = fetch_providers_and_onboarding_inner(&http, &base_url, &state).await;
    if let Ok(mut g) = state.lock() {
        g.status_toast = Some(toast);
    }
    wake_ui(&waker);
}

async fn delete_secret_task(
    http: reqwest::Client,
    base_url: String,
    env_key: String,
    state: Arc<Mutex<LiveDataState>>,
    waker: Arc<Mutex<Option<Waker>>>,
) {
    let toast = match http
        .delete(format!("{base_url}/api/v1/secrets/{env_key}"))
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => format!("Removed {env_key}"),
        Ok(resp) => format!("Delete failed (HTTP {})", resp.status().as_u16()),
        Err(_) => "Daemon offline while removing secret".to_string(),
    };
    let _ = fetch_providers_and_onboarding_inner(&http, &base_url, &state).await;
    if let Ok(mut g) = state.lock() {
        g.status_toast = Some(toast);
    }
    wake_ui(&waker);
}

async fn test_provider_task(
    http: reqwest::Client,
    base_url: String,
    label: String,
    req: ProviderTestRequest,
    state: Arc<Mutex<LiveDataState>>,
    waker: Arc<Mutex<Option<Waker>>>,
) {
    if let Ok(mut g) = state.lock() {
        g.provider_testing = true;
    }
    wake_ui(&waker);

    let result = match http
        .post(format!("{base_url}/api/v1/providers/test"))
        .json(&req)
        .send()
        .await
    {
        Ok(resp) => match resp.json::<ProviderTestResponse>().await {
            Ok(r) => r,
            Err(_) => ProviderTestResponse {
                ok: false,
                latency_ms: 0.0,
                models_count: 0,
                sample_models: Vec::new(),
                error: Some("Invalid test response".to_string()),
            },
        },
        Err(_) => ProviderTestResponse {
            ok: false,
            latency_ms: 0.0,
            models_count: 0,
            sample_models: Vec::new(),
            error: Some("Daemon unreachable".to_string()),
        },
    };
    if let Ok(mut g) = state.lock() {
        g.provider_testing = false;
        g.provider_test_result = Some((label, result));
    }
    wake_ui(&waker);
}

async fn save_remote_node_task(
    http: reqwest::Client,
    base_url: String,
    node: RemoteNode,
    secret: Option<murmur_core::SecretString>,
    state: Arc<Mutex<LiveDataState>>,
    waker: Arc<Mutex<Option<Waker>>>,
) {
    // Adding a connection must never race its key write.
    if let Some(secret) = secret
        && let Err(err) = store_provider_key(
            &http, &base_url, node.api_key_env.as_deref().unwrap_or_default(),
            secret.expose().to_owned(),
        ).await
    {
        if let Ok(mut g) = state.lock() {
            g.status_toast = Some(err);
        }
        wake_ui(&waker);
        return;
    }
    let name = node.name.clone();
    let toast = match http
        .post(format!("{base_url}/api/v1/providers/nodes"))
        .json(&node)
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => {
            if let Ok(mut g) = state.lock() {
                g.saved_nodes.push(node);
            }
            format!("Added endpoint '{name}' to fleet")
        }
        Ok(resp) => format!("Failed adding '{name}' (HTTP {})", resp.status().as_u16()),
        Err(_) => "Daemon offline while saving endpoint".to_string(),
    };
    let _ = fetch_providers_and_onboarding_inner(&http, &base_url, &state).await;
    if let Ok(resp) = http.get(format!("{base_url}/api/v1/snapshot")).send().await
        && resp.status().is_success()
        && let Ok(snap) = resp.json::<DashboardSnapshot>().await
        && let Ok(mut g) = state.lock()
    {
        g.update_snapshot(snap, Instant::now());
    }
    if let Ok(mut g) = state.lock() {
        g.status_toast = Some(toast);
    }
    wake_ui(&waker);
}

async fn delete_remote_node_task(
    http: reqwest::Client,
    base_url: String,
    name: String,
    hidden: Option<RemoteNode>,
    state: Arc<Mutex<LiveDataState>>,
    waker: Arc<Mutex<Option<Waker>>>,
) {
    let encoded = percent_encode_query(&name);
    let mut removed = false;
    let toast = match http
        .delete(format!("{base_url}/api/v1/providers/nodes/{encoded}"))
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => {
            removed = true;
            format!("Removed endpoint '{name}'")
        }
        Ok(resp) => format!("Failed removing '{name}' (HTTP {})", resp.status().as_u16()),
        Err(_) => "Daemon offline while removing endpoint".to_string(),
    };
    // The list drops the row at once, so a failed removal brings it back.
    if !removed && let Ok(mut g) = state.lock() {
        g.saved_nodes.extend(hidden);
    }
    let _ = fetch_providers_and_onboarding_inner(&http, &base_url, &state).await;
    if let Ok(resp) = http.get(format!("{base_url}/api/v1/snapshot")).send().await
        && resp.status().is_success()
        && let Ok(snap) = resp.json::<DashboardSnapshot>().await
        && let Ok(mut g) = state.lock()
    {
        g.update_snapshot(snap, Instant::now());
    }
    if let Ok(mut g) = state.lock() {
        g.status_toast = Some(toast);
    }
    wake_ui(&waker);
}

async fn complete_onboarding_task(
    http: reqwest::Client,
    base_url: String,
    state: Arc<Mutex<LiveDataState>>,
    waker: Arc<Mutex<Option<Waker>>>,
) {
    let _ = http
        .post(format!("{base_url}/api/v1/onboarding/complete"))
        .send()
        .await;
    let _ = fetch_providers_and_onboarding_inner(&http, &base_url, &state).await;
    wake_ui(&waker);
}

async fn auto_configure_task(
    http: reqwest::Client,
    base_url: String,
    target: String,
    dry_run: bool,
    state: Arc<Mutex<LiveDataState>>,
    waker: Arc<Mutex<Option<Waker>>>,
) {
    if let Ok(mut g) = state.lock() {
        g.auto_config_busy = true;
    }
    wake_ui(&waker);

    let req = AutoConfigureRequest {
        target: target.clone(),
        dry_run,
    };
    let resp_opt = match http
        .post(format!("{base_url}/api/v1/onboarding/auto-configure"))
        .json(&req)
        .send()
        .await
    {
        Ok(resp) => resp.json::<AutoConfigureResponse>().await.ok(),
        Err(_) => Some(AutoConfigureResponse {
            ok: false,
            target,
            applied: false,
            files: Vec::new(),
            message: "Daemon unreachable".to_string(),
        }),
    };
    if let Ok(mut g) = state.lock() {
        g.auto_config_busy = false;
        if let Some(ref r) = resp_opt
            && r.applied
        {
            g.status_toast = Some(r.message.clone());
        }
        g.auto_config_preview = resp_opt;
    }
    wake_ui(&waker);
}

async fn fetch_benchmarks_inner(
    http: &reqwest::Client,
    base_url: &str,
    state: &Arc<Mutex<LiveDataState>>,
) -> bool {
    if let Ok(resp) = http.get(format!("{base_url}/api/v1/benchmarks")).send().await
        && resp.status().is_success()
        && let Ok(bench) = resp.json::<BenchmarksResponse>().await
        && let Ok(mut g) = state.lock()
        && !g.benchmark_running && g.benchmarks != bench.benchmarks
    {
        g.benchmarks = bench.benchmarks;
        return true;
    }
    false
}

async fn fetch_coding_evals_inner(
    http: &reqwest::Client,
    base_url: &str,
    state: &Arc<Mutex<LiveDataState>>,
) -> bool {
    let url = format!("{base_url}/api/v1/coding-evals");
    if let Ok(resp) = http.get(&url).send().await
        && resp.status().is_success()
        && let Ok(evals) = resp.json::<CodingEvalsResponse>().await
        && let Ok(mut g) = state.lock()
        && (g.coding_evals != evals.summaries || g.coding_evals_total != evals.total_records)
    {
        g.coding_evals = evals.summaries;
        g.coding_evals_total = evals.total_records;
        return true;
    }
    false
}

async fn fetch_history_only(
    http: &reqwest::Client,
    base_url: &str,
    window: &str,
    state: &Arc<Mutex<LiveDataState>>,
    waker: &Arc<Mutex<Option<Waker>>>,
) {
    let url = format!("{base_url}/api/v1/history?window={window}");
    match http.get(&url).send().await {
        Ok(resp) if resp.status().is_success() => {
            if let Ok(hist) = resp.json::<HistoryResponse>().await
                && let Ok(mut g) = state.lock()
            {
                g.history = hist.buckets;
                g.current_window = hist.window;
            }
            wake_ui(waker);
        }
        Ok(resp) => {
            if let Ok(mut g) = state.lock() {
                g.status_toast = Some(format!("History failed (HTTP {})", resp.status().as_u16()));
            }
            wake_ui(waker);
        }
        Err(_) => {
            if let Ok(mut g) = state.lock() {
                g.status_toast = Some("Failed to fetch history".to_string());
            }
            wake_ui(waker);
        }
    }
}

async fn run_model_action(
    http: &reqwest::Client,
    base_url: &str,
    action: &str,
    model: String,
    backend: Option<BackendKind>,
    state: &Arc<Mutex<LiveDataState>>,
    waker: &Arc<Mutex<Option<Waker>>>,
) {
    let url = format!("{base_url}/api/v1/models/{action}");
    let body = ModelActionRequest {
        model: model.clone(),
        backend,
    };
    let toast = match http.post(&url).json(&body).send().await {
        Ok(resp) if resp.status().is_success() => match resp.json::<ModelActionResponse>().await {
            Ok(res) if res.ok => format!("{}: {}", res.model, res.message),
            Ok(res) => format!("{} failed: {}", res.model, res.message),
            Err(_) => format!("{action} sent for {model}"),
        },
        Ok(resp) => {
            let code = resp.status().as_u16();
            match resp.json::<ModelActionResponse>().await {
                Ok(res) if !res.message.is_empty() => res.message,
                _ => format!("{action} {model} failed (HTTP {code})"),
            }
        }
        Err(_) => format!("Daemon offline while requesting {action} for {model}"),
    };
    if let Ok(mut g) = state.lock() {
        g.status_toast = Some(toast);
    }
    wake_ui(waker);
    let win = state
        .lock()
        .map(|g| g.current_window.clone())
        .unwrap_or_else(|_| "15m".to_string());
    fetch_initial_data(http, base_url, &win, state, waker).await;
}

async fn run_benchmark_task(
    http: reqwest::Client,
    base_url: String,
    model: String,
    backend: Option<BackendKind>,
    max_tokens: u32,
    state: Arc<Mutex<LiveDataState>>,
    waker: Arc<Mutex<Option<Waker>>>,
) {
    if let Ok(mut g) = state.lock() {
        g.benchmark_running = true;
        g.benchmark_progress = Some((model.clone(), "Starting".to_string(), 0.05));
    }
    wake_ui(&waker);

    let url = format!("{base_url}/api/v1/benchmarks/run");
    let req = BenchmarkRunRequest {
        model: model.clone(),
        backend,
        max_tokens: Some(max_tokens),
        prompt: None,
    };

    let toast = match http
        .post(&url)
        .timeout(Duration::from_secs(300))
        .json(&req)
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => match resp.json::<BenchmarkRunResponse>().await {
            Ok(res) => {
                let speed = res.record.decode_tok_s;
                let key = res.record.key();
                if let Ok(mut g) = state.lock() {
                    if let Some(existing) = g.benchmarks.iter_mut().find(|r| r.key() == key) {
                        *existing = res.record;
                    } else {
                        g.benchmarks.push(res.record);
                    }
                }
                if res.ok {
                    if speed > 0.0 {
                        format!("Benchmark complete: {model} ({speed:.1} tok/s)")
                    } else {
                        format!("Benchmark complete: {model}")
                    }
                } else {
                    format!("Benchmark failed: {model}")
                }
            }
            Err(_) => format!("Benchmark response unreadable for {model}"),
        },
        Ok(resp) => {
            let code = resp.status().as_u16();
            match resp.json::<BenchmarkRunResponse>().await {
                Ok(res) => {
                    let err_msg = res.record.error.clone();
                    let key = res.record.key();
                    if let Ok(mut g) = state.lock() {
                        if let Some(existing) = g.benchmarks.iter_mut().find(|r| r.key() == key) {
                            *existing = res.record;
                        } else {
                            g.benchmarks.push(res.record);
                        }
                    }
                    if err_msg.is_empty() {
                        format!("Benchmark {model} failed (HTTP {code})")
                    } else {
                        format!("Benchmark {model} failed: {err_msg}")
                    }
                }
                Err(_) => format!("Benchmark {model} HTTP {code}"),
            }
        }
        Err(_) => format!("Benchmark request failed for {model}"),
    };

    if let Ok(mut g) = state.lock() {
        g.benchmark_running = false;
        g.benchmark_progress = None;
        g.status_toast = Some(toast);
    }
    wake_ui(&waker);
}

/// Streams a quick test prompt via OpenAI-compatible SSE `/v1/chat/completions`.
/// Never logs prompt or completion text.
async fn run_quick_prompt_task(
    http: reqwest::Client,
    base_url: String,
    model: String,
    prompt: String,
    state: Arc<Mutex<LiveDataState>>,
    waker: Arc<Mutex<Option<Waker>>>,
) {
    if let Ok(mut g) = state.lock() {
        g.quick_prompt_running = true;
        g.quick_prompt_output.clear();
        g.peek_model = model.clone();
    }
    wake_ui(&waker);

    let url = format!("{base_url}/v1/chat/completions");
    let payload = serde_json::json!({
        "model": model,
        "stream": true,
        "max_tokens": 256,
        "messages": [
            { "role": "user", "content": prompt }
        ]
    });

    let started = Instant::now();
    let mut emitted_tokens: u64 = 0;

    let result = http
        .post(&url)
        .timeout(Duration::from_secs(120))
        .json(&payload)
        .send()
        .await;

    match result {
        Ok(resp) if resp.status().is_success() => {
            let mut stream = resp.bytes_stream();
            let mut line_buf = String::new();
            while let Some(chunk_res) = stream.next().await {
                let Ok(bytes) = chunk_res else {
                    break;
                };
                line_buf.push_str(&String::from_utf8_lossy(&bytes));
                while let Some(pos) = line_buf.find('\n') {
                    let line = line_buf[..pos].trim().to_string();
                    line_buf.drain(..=pos);
                    if let Some(data) = line.strip_prefix("data:") {
                        let trimmed = data.trim();
                        if trimmed == "[DONE]" {
                            break;
                        }
                        if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed)
                            && let Some(d_obj) = val
                                .get("choices")
                                .and_then(|c| c.get(0))
                                .and_then(|c| c.get("delta"))
                            && let Some(delta) = d_obj
                                .get("content")
                                .and_then(|s| s.as_str())
                                .filter(|s| !s.is_empty())
                                .or_else(|| {
                                    d_obj
                                        .get("reasoning_content")
                                        .and_then(|s| s.as_str())
                                        .filter(|s| !s.is_empty())
                                })
                                .or_else(|| {
                                    d_obj
                                        .get("reasoning")
                                        .and_then(|s| s.as_str())
                                        .filter(|s| !s.is_empty())
                                })
                        {
                            emitted_tokens = emitted_tokens.saturating_add(1);
                            let secs = started.elapsed().as_secs_f64().max(0.05);
                            let tps = emitted_tokens as f64 / secs;
                            if let Ok(mut g) = state.lock() {
                                push_bounded(&mut g.quick_prompt_output, delta, MAX_QUICK_OUTPUT_CHARS);
                                push_peek_for_model(&mut g, &model, delta, tps, false);
                            }
                            wake_ui(&waker);
                        }
                    }
                }
            }
        }
        Ok(resp) => {
            if let Ok(mut g) = state.lock() {
                g.quick_prompt_output = format!("HTTP error {}", resp.status().as_u16());
                g.status_toast = Some(format!("Prompt HTTP {}", resp.status().as_u16()));
            }
        }
        Err(_) => {
            if let Ok(mut g) = state.lock() {
                g.quick_prompt_output = "Daemon unreachable or timed out.".to_string();
                g.status_toast = Some("Quick prompt failed".to_string());
            }
        }
    }

    if let Ok(mut g) = state.lock() {
        g.quick_prompt_running = false;
    }
    wake_ui(&waker);
}

#[derive(Clone)]
struct HiveSharedContext {
    http: reqwest::Client,
    primary_epoch: Arc<AtomicU64>,
    replay_req_seq: Arc<AtomicU64>,
    state: Arc<Mutex<LiveDataState>>,
    seen_primary_corrs: Arc<Mutex<HashMap<String, Instant>>>,
    waker: Arc<Mutex<Option<Waker>>>,
}

fn record_primary_corr(seen: &mut HashMap<String, Instant>, corr: &str, now: Instant) {
    seen.insert(corr.to_string(), now);
    if seen.len() > MAX_PRIMARY_CORRS {
        prune_seen_primary_corrs(seen, now);
    }
}

fn is_primary_corr_seen(seen: &mut HashMap<String, Instant>, corr: &str, now: Instant) -> bool {
    match seen.get(corr).copied() {
        Some(ts) if now.saturating_duration_since(ts) <= PRIMARY_CORR_TTL => true,
        Some(_) => {
            seen.remove(corr);
            false
        }
        None => false,
    }
}

fn prune_seen_primary_corrs(seen: &mut HashMap<String, Instant>, now: Instant) {
    seen.retain(|_, ts| now.saturating_duration_since(*ts) <= PRIMARY_CORR_TTL);
    if seen.len() > MAX_PRIMARY_CORRS {
        let excess = seen.len() - MAX_PRIMARY_CORRS;
        let mut entries: Vec<(String, Instant)> =
            seen.iter().map(|(k, v)| (k.clone(), *v)).collect();
        entries.sort_by_key(|(_, ts)| *ts);
        for (k, _) in entries.into_iter().take(excess) {
            seen.remove(&k);
        }
    }
}

fn apply_orchestrator_pulse(orch: &mut SwarmOrchestratorState, event: &SwarmEvent) {
    let SwarmEvent::OrchestratorPulse {
        ts_ms,
        orchestrator,
        goal,
        status,
        active_task,
        detail,
        session_id,
    } = event
    else {
        return;
    };

    let session_changed =
        session_id.is_some() && orch.session_id.is_some() && orch.session_id != *session_id;
    if !orchestrator.trim().is_empty() {
        orch.name = orchestrator.trim().to_string();
    }
    if let Some(g) = goal {
        orch.goal = Some(g.clone());
    } else if session_changed {
        orch.goal = None;
    }
    if !status.trim().is_empty() {
        orch.status = status.trim().to_string();
    }
    let is_idle = orch.status.eq_ignore_ascii_case("idle");
    if let Some(t) = active_task {
        orch.active_task = Some(t.clone());
    } else if is_idle || session_changed {
        orch.active_task = None;
    }
    if let Some(d) = detail {
        orch.detail = Some(d.clone());
    } else if is_idle || session_changed {
        orch.detail = None;
    }
    if let Some(sid) = session_id {
        orch.session_id = Some(sid.clone());
    }
    orch.updated_at_ms = orch.updated_at_ms.max(*ts_ms);
}

fn prefix_peer_request_id(id: &str, peer_name: &str) -> String {
    if id.starts_with("peer:") {
        id.to_string()
    } else {
        format!("peer:{peer_name}:{id}")
    }
}

fn rewrite_peer_event(event: SwarmEvent, peer_name: &str) -> SwarmEvent {
    let mut rewritten = event.with_peer_node(peer_name);
    match &mut rewritten {
        SwarmEvent::OrchestratorPulse { .. } | SwarmEvent::TaskOrb { .. } | SwarmEvent::WorkerPrompt { .. } | SwarmEvent::PrivateProgress { .. } => {}
        SwarmEvent::Dispatch {
            request_id,
            parent_request_id,
            ..
        } => {
            *request_id = prefix_peer_request_id(request_id, peer_name);
            if let Some(parent) = parent_request_id.as_mut()
                && !parent.trim().is_empty()
            {
                *parent = prefix_peer_request_id(parent, peer_name);
            }
        }
        SwarmEvent::Token { request_id, .. } | SwarmEvent::Complete { request_id, .. } => {
            *request_id = prefix_peer_request_id(request_id, peer_name);
        }
    }
    rewritten
}

fn rewrite_peer_run(mut run: SwarmRunSummary, peer_name: &str) -> SwarmRunSummary {
    if run.node.trim().is_empty() || run.node.eq_ignore_ascii_case("local") {
        run.node = peer_name.to_string();
    }
    run.request_id = prefix_peer_request_id(&run.request_id, peer_name);
    if let Some(parent) = run.parent_request_id.as_mut()
        && !parent.trim().is_empty()
    {
        *parent = prefix_peer_request_id(parent, peer_name);
    }
    run
}

fn push_swarm_event(
    guard: &mut LiveDataState,
    event: SwarmEvent,
    from_peer: Option<&str>,
    seen_primary_corrs: &mut HashMap<String, Instant>,
) -> bool {
    let now = Instant::now();
    let final_event = match from_peer {
        None => {
            if matches!(event, SwarmEvent::TaskOrb { .. }) {
                guard.task_revision += 1;
            }
            if let Some(corr) = event
                .correlation_id()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                record_primary_corr(seen_primary_corrs, corr, now);
            }
            if matches!(event, SwarmEvent::OrchestratorPulse { .. }) {
                apply_orchestrator_pulse(&mut guard.swarm_orchestrator, &event);
                if let SwarmEvent::OrchestratorPulse { ref orchestrator, .. } = event {
                    let clean = orchestrator.trim();
                    if !clean.is_empty() {
                        if let Some(existing) = guard
                            .swarm_orchestrators
                            .iter_mut()
                            .find(|o| o.name.eq_ignore_ascii_case(clean))
                        {
                            apply_orchestrator_pulse(existing, &event);
                        } else {
                            let mut entry = SwarmOrchestratorState {
                                name: clean.to_string(),
                                ..Default::default()
                            };
                            apply_orchestrator_pulse(&mut entry, &event);
                            guard.swarm_orchestrators.push(entry);
                        }
                    }
                }
            }
            event
        }
        Some(peer_name) => {
            // Only accept peer Dispatch/Token/Complete so peer heartbeats never overwrite
            // the primary orchestrator's name, goal, or active status.
            if matches!(event, SwarmEvent::OrchestratorPulse { .. } | SwarmEvent::TaskOrb { .. } | SwarmEvent::WorkerPrompt { .. } | SwarmEvent::PrivateProgress { .. }) {
                return false;
            }
            // Drop cross-host proxied duplicates already observed from the primary daemon.
            if let Some(corr) = event
                .correlation_id()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                && is_primary_corr_seen(seen_primary_corrs, corr, now)
            {
                return false;
            }
            rewrite_peer_event(event, peer_name)
        }
    };

    guard.swarm_last_seq = guard.swarm_last_seq.saturating_add(1);
    let seq = guard.swarm_last_seq;
    while guard.swarm_events.len() >= MAX_HIVE_EVENTS {
        guard.swarm_events.pop_front();
    }
    guard.swarm_events.push_back(SequencedSwarmEvent {
        seq,
        event: final_event,
    });
    true
}

fn cap_hydrated_runs(runs: &mut Vec<SwarmRunSummary>) {
    if runs.len() > MAX_HIVE_HYDRATED_RUNS {
        runs.sort_by(|a, b| {
            a.phase
                .is_terminal()
                .cmp(&b.phase.is_terminal())
                .then_with(|| b.started_at_ms.cmp(&a.started_at_ms))
        });
        runs.truncate(MAX_HIVE_HYDRATED_RUNS);
    }
}

fn apply_primary_swarm_hydration(
    guard: &mut LiveDataState,
    snap: SwarmSnapshotResponse,
    seen_primary_corrs: &mut HashMap<String, Instant>,
    now: Instant,
) {
    if snap.orchestrator.updated_at_ms >= guard.swarm_orchestrator.updated_at_ms
        || guard.swarm_orchestrator.updated_at_ms == 0
    {
        guard.swarm_orchestrator = snap.orchestrator;
    }
    if !snap.orchestrators.is_empty() {
        guard.swarm_orchestrators = snap.orchestrators;
    }

    let mut primary_corrs: HashSet<String> = HashSet::new();
    for run in &snap.runs {
        if let Some(corr) = run
            .correlation_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            record_primary_corr(seen_primary_corrs, corr, now);
            primary_corrs.insert(corr.to_string());
        }
    }

    let mut merged: Vec<SwarmRunSummary> = snap.runs;
    for existing in guard.swarm_hydrated_runs.drain(..) {
        if existing.request_id.starts_with("peer:") {
            let is_dup = existing
                .correlation_id
                .as_deref()
                .map(str::trim)
                .is_some_and(|c| !c.is_empty() && primary_corrs.contains(c));
            if !is_dup {
                merged.push(existing);
            }
        }
    }
    cap_hydrated_runs(&mut merged);
    guard.swarm_hydrated_runs = merged;
    guard.swarm_hydration_gen = guard.swarm_hydration_gen.saturating_add(1);
}

fn apply_peer_swarm_hydration(
    guard: &mut LiveDataState,
    peer_name: &str,
    snap: SwarmSnapshotResponse,
    seen_primary_corrs: &mut HashMap<String, Instant>,
    now: Instant,
) -> bool {
    let primary_hydrated_corrs: HashSet<String> = guard
        .swarm_hydrated_runs
        .iter()
        .filter(|r| !r.request_id.starts_with("peer:"))
        .filter_map(|r| r.correlation_id.as_deref().map(str::trim))
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect();

    let peer_prefix = format!("peer:{peer_name}:");
    let mut new_peer_runs: Vec<SwarmRunSummary> = Vec::new();
    for run in snap.runs {
        let is_dup = run
            .correlation_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_some_and(|corr| {
                primary_hydrated_corrs.contains(corr)
                    || is_primary_corr_seen(seen_primary_corrs, corr, now)
            });
        if !is_dup {
            new_peer_runs.push(rewrite_peer_run(run, peer_name));
        }
    }

    let had_prev_for_peer = guard
        .swarm_hydrated_runs
        .iter()
        .any(|r| r.request_id.starts_with(&peer_prefix));
    if new_peer_runs.is_empty() && !had_prev_for_peer {
        return false;
    }

    guard
        .swarm_hydrated_runs
        .retain(|r| !r.request_id.starts_with(&peer_prefix));
    guard.swarm_hydrated_runs.extend(new_peer_runs);
    cap_hydrated_runs(&mut guard.swarm_hydrated_runs);
    guard.swarm_hydration_gen = guard.swarm_hydration_gen.saturating_add(1);
    true
}

async fn hydrate_primary_swarm_state(ctx: HiveSharedContext, base_url: String, epoch: u64, owner: bool) {
    let url = format!("{base_url}/api/v1/swarm/state");
    let request = if owner && let Some(key) = platform::agent_key().filter(|k| !k.is_empty()) {
        platform::local_http_client().get(&url).bearer_auth(key)
    } else {
        ctx.http.get(&url)
    };
    let Ok(resp) = request.send().await else {
        return;
    };
    if !resp.status().is_success() {
        // Gracefully ignore 404 (older daemons) and transient non-2xx responses.
        return;
    }
    let Ok(snap) = resp.json::<SwarmSnapshotResponse>().await else {
        return;
    };
    if ctx.primary_epoch.load(Ordering::Acquire) != epoch {
        return;
    }
    let now = Instant::now();
    let updated = if let Ok(mut g) = ctx.state.lock()
        && let Ok(mut seen) = ctx.seen_primary_corrs.lock()
    {
        if ctx.primary_epoch.load(Ordering::Acquire) != epoch {
            false
        } else {
            apply_primary_swarm_hydration(&mut g, snap, &mut seen, now);
            true
        }
    } else {
        false
    };
    if updated {
        wake_ui(&ctx.waker);
    }
}

async fn hydrate_peer_swarm_state(
    ctx: HiveSharedContext,
    peer_name: String,
    peer_url: String,
    epoch: u64,
) {
    let url = format!("{peer_url}/api/v1/swarm/state");
    let Ok(resp) = ctx.http.get(&url).send().await else {
        return;
    };
    if !resp.status().is_success() {
        return;
    }
    let Ok(snap) = resp.json::<SwarmSnapshotResponse>().await else {
        return;
    };
    if ctx.primary_epoch.load(Ordering::Acquire) != epoch {
        return;
    }
    let now = Instant::now();
    let updated = if let Ok(mut g) = ctx.state.lock()
        && let Ok(mut seen) = ctx.seen_primary_corrs.lock()
    {
        if ctx.primary_epoch.load(Ordering::Acquire) != epoch {
            false
        } else {
            apply_peer_swarm_hydration(&mut g, &peer_name, snap, &mut seen, now)
        }
    } else {
        false
    };
    if updated {
        wake_ui(&ctx.waker);
    }
}

async fn fetch_replay_traces_task(
    ctx: HiveSharedContext,
    base_url: String,
    since_ms: i64,
    epoch: u64,
    req_seq: u64,
) {
    if ctx.primary_epoch.load(Ordering::Acquire) != epoch
        || ctx.replay_req_seq.load(Ordering::Acquire) != req_seq
    {
        return;
    }
    if let Ok(mut g) = ctx.state.lock() {
        g.swarm_replay_loading = true;
    }
    wake_ui(&ctx.waker);

    const PAGE_LIMIT: usize = 250;
    const MAX_REPLAY_SPANS: usize = 1_500;
    const MAX_PAGES: usize = MAX_REPLAY_SPANS / PAGE_LIMIT;

    let mut all_spans: Vec<LlmSpanSummary> = Vec::new();
    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut succeeded_first = false;

    for page in 0..MAX_PAGES {
        if ctx.primary_epoch.load(Ordering::Acquire) != epoch
            || ctx.replay_req_seq.load(Ordering::Acquire) != req_seq
        {
            return;
        }
        let mut params = vec![
            ("since_ms", since_ms.to_string()),
            ("limit", PAGE_LIMIT.to_string()),
        ];
        if page > 0 {
            params.push(("offset", (page * PAGE_LIMIT).to_string()));
        }
        let url = build_query_url(&format!("{base_url}/api/v1/traces"), &params);
        let page_resp = match ctx.http.get(&url).send().await {
            Ok(resp) if resp.status().is_success() => resp.json::<TracesListResponse>().await.ok(),
            _ => None,
        };
        let Some(list) = page_resp else {
            break;
        };
        if page == 0 {
            succeeded_first = true;
        }
        let batch_len = list.spans.len();
        for sp in list.spans {
            if seen_ids.insert(sp.span_id.clone()) {
                all_spans.push(sp);
            }
        }
        if batch_len < PAGE_LIMIT
            || all_spans.len() >= list.total
            || all_spans.len() >= MAX_REPLAY_SPANS
        {
            break;
        }
    }

    let fetched = if succeeded_first {
        all_spans.sort_by_key(|s| s.started_at_ms);
        Some(all_spans)
    } else {
        None
    };

    if ctx.primary_epoch.load(Ordering::Acquire) != epoch
        || ctx.replay_req_seq.load(Ordering::Acquire) != req_seq
    {
        return;
    }

    if let Ok(mut g) = ctx.state.lock() {
        if ctx.primary_epoch.load(Ordering::Acquire) != epoch
            || ctx.replay_req_seq.load(Ordering::Acquire) != req_seq
        {
            return;
        }
        if let Some(spans) = fetched {
            g.swarm_replay_spans = spans;
            g.swarm_replay_gen = g.swarm_replay_gen.saturating_add(1);
        }
        g.swarm_replay_loading = false;
    }
    wake_ui(&ctx.waker);
}

struct PeerConnectionGuard {
    peer_name: String,
    epoch: u64,
    ctx: HiveSharedContext,
    connected: bool,
}

impl PeerConnectionGuard {
    fn mark_connected(&mut self) {
        if self.connected {
            return;
        }
        if self.ctx.primary_epoch.load(Ordering::Acquire) != self.epoch {
            return;
        }
        self.connected = true;
        let mut changed = false;
        if let Ok(mut g) = self.ctx.state.lock()
            && !g.swarm_connected_peers.iter().any(|p| p == &self.peer_name)
        {
            g.swarm_connected_peers.push(self.peer_name.clone());
            g.swarm_connected_peers.sort();
            g.swarm_connected_peers.dedup();
            changed = true;
        }
        if changed {
            wake_ui(&self.ctx.waker);
        }
    }

    fn mark_disconnected(&mut self) {
        if !self.connected {
            return;
        }
        self.connected = false;
        if self.ctx.primary_epoch.load(Ordering::Acquire) != self.epoch {
            return;
        }
        let mut changed = false;
        if let Ok(mut g) = self.ctx.state.lock() {
            let prev_len = g.swarm_connected_peers.len();
            g.swarm_connected_peers.retain(|p| p != &self.peer_name);
            changed = g.swarm_connected_peers.len() != prev_len;
        }
        if changed {
            wake_ui(&self.ctx.waker);
        }
    }
}

impl Drop for PeerConnectionGuard {
    fn drop(&mut self) {
        self.mark_disconnected();
    }
}

async fn run_peer_aggregator_task(
    ctx: HiveSharedContext,
    peer_name: String,
    peer_url: String,
    epoch: u64,
) {
    let ws_url = ws_stream_url(&peer_url);
    let mut handshake_backoff_secs = PEER_WS_HANDSHAKE_BACKOFF_MIN_SECS;
    let mut disconnect_backoff_secs = PEER_WS_DISCONNECT_BACKOFF_MIN_SECS;
    let mut conn_guard = PeerConnectionGuard {
        peer_name: peer_name.clone(),
        epoch,
        ctx: ctx.clone(),
        connected: false,
    };

    loop {
        if ctx.primary_epoch.load(Ordering::Acquire) != epoch {
            return;
        }

        match platform::time::timeout(
            PEER_WS_CONNECT_TIMEOUT,
            platform::connect_ws(&ws_url, false),
        )
        .await
        {
            Ok(Ok(mut ws)) => {
                let connected_at = Instant::now();
                handshake_backoff_secs = PEER_WS_HANDSHAKE_BACKOFF_MIN_SECS;
                conn_guard.mark_connected();

                platform::spawn(hydrate_peer_swarm_state(
                    ctx.clone(),
                    peer_name.clone(),
                    peer_url.clone(),
                    epoch,
                ));

                while let Some(msg) = ws.next().await {
                    if ctx.primary_epoch.load(Ordering::Acquire) != epoch {
                        return;
                    }
                    match msg {
                        Ok(Message::Text(text)) => {
                            if let Ok(StreamEvent::Swarm { event }) =
                                serde_json::from_str::<StreamEvent>(&text)
                            {
                                let accepted = if let Ok(mut g) = ctx.state.lock()
                                    && let Ok(mut seen) = ctx.seen_primary_corrs.lock()
                                {
                                    if ctx.primary_epoch.load(Ordering::Acquire) != epoch {
                                        return;
                                    }
                                    push_swarm_event(&mut g, event, Some(&peer_name), &mut seen)
                                } else {
                                    false
                                };
                                if accepted {
                                    wake_ui(&ctx.waker);
                                }
                            }
                        }
                        Ok(Message::Close(_)) | Err(_) => break,
                        _ => {}
                    }
                }

                conn_guard.mark_disconnected();
                if connected_at.elapsed() >= Duration::from_secs(15) {
                    disconnect_backoff_secs = PEER_WS_DISCONNECT_BACKOFF_MIN_SECS;
                }
                let delay = Duration::from_secs(disconnect_backoff_secs);
                disconnect_backoff_secs =
                    (disconnect_backoff_secs * 2).min(PEER_WS_DISCONNECT_BACKOFF_MAX_SECS);
                platform::time::sleep(delay).await;
            }
            Ok(Err(_)) | Err(_) => {
                // Non-Murmur HTTP server (e.g. 404 / plain HTTP) or unreachable peer:
                // back off quietly (15–30s) without spamming logs or blocking primary UI.
                conn_guard.mark_disconnected();
                let delay = Duration::from_secs(handshake_backoff_secs);
                handshake_backoff_secs =
                    (handshake_backoff_secs * 2).min(PEER_WS_HANDSHAKE_BACKOFF_MAX_SECS);
                platform::time::sleep(delay).await;
            }
        }
    }
}

struct PeerTaskHandle {
    peer_url: String,
    task: platform::Task,
}

#[derive(Default)]
struct PeerAggregatorManager {
    tasks: HashMap<String, PeerTaskHandle>,
}

impl PeerAggregatorManager {
    fn reconcile(
        &mut self,
        remote_nodes: &[RemoteNodeStatus],
        primary_base_url: &str,
        epoch: u64,
        ctx: &HiveSharedContext,
    ) {
        // Browsers only let the page talk to the daemon that served it.
        if cfg!(target_arch = "wasm32") {
            return;
        }
        let mut desired: HashMap<String, String> = HashMap::new();
        let mut claimed_urls: Vec<String> = Vec::new();
        for node in remote_nodes {
            if !node.online || node.ephemeral {
                continue;
            }
            let peer_name = node.name.trim();
            let peer_url = normalize_base_url(&node.url);
            if peer_name.is_empty() || peer_url.is_empty() {
                continue;
            }
            if urls_match_same_daemon(&peer_url, primary_base_url) {
                continue;
            }
            if claimed_urls
                .iter()
                .any(|u| urls_match_same_daemon(u, &peer_url))
            {
                continue;
            }
            claimed_urls.push(peer_url.clone());
            desired.insert(peer_name.to_string(), peer_url);
        }

        // Stop tasks for peers that went offline, were removed, or changed URL.
        let to_stop: Vec<String> = self
            .tasks
            .iter()
            .filter_map(|(name, handle)| match desired.get(name) {
                Some(url) if url == &handle.peer_url => None,
                _ => Some(name.clone()),
            })
            .collect();
        for name in to_stop {
            if let Some(handle) = self.tasks.remove(&name) {
                handle.task.abort();
            }
        }

        // Spawn aggregator tasks for newly online eligible peers.
        for (peer_name, peer_url) in desired {
            self.tasks.entry(peer_name.clone()).or_insert_with(|| {
                let task = platform::spawn(run_peer_aggregator_task(
                    ctx.clone(),
                    peer_name,
                    peer_url.clone(),
                    epoch,
                ));
                PeerTaskHandle { peer_url, task }
            });
        }
    }

    fn sync_from_state(&mut self, primary_base_url: &str, epoch: u64, ctx: &HiveSharedContext) {
        let remote_nodes = ctx
            .state
            .lock()
            .ok()
            .and_then(|g| g.snapshot.as_ref().map(|s| s.remote_nodes.clone()));
        if let Some(nodes) = remote_nodes {
            self.reconcile(&nodes, primary_base_url, epoch, ctx);
        }
    }

    fn stop_all(&mut self) {
        for (_, handle) in self.tasks.drain() {
            handle.task.abort();
        }
    }
}

fn handle_stream_event(
    ev: StreamEvent,
    state: &Arc<Mutex<LiveDataState>>,
    seen_primary_corrs: &Arc<Mutex<HashMap<String, Instant>>>,
    waker: &Arc<Mutex<Option<Waker>>>,
) -> Option<Vec<RemoteNodeStatus>> {
    let mut updated_remote_nodes = None;
    let mut should_wake = true;
    if let Ok(mut g) = state.lock() {
        match ev {
            StreamEvent::Snapshot { snapshot } => {
                updated_remote_nodes = Some(snapshot.remote_nodes.clone());
                g.update_snapshot(*snapshot, Instant::now());
                g.connected = true;
                g.last_error = None;
            }
            StreamEvent::TokenPeek {
                model,
                backend: _,
                token,
                decode_tps,
                done,
                request_id,
                source_label,
                node,
            } => {
                push_peek_for_stream(
                    &mut g,
                    &model,
                    request_id.as_deref(),
                    source_label.as_deref(),
                    node.as_deref(),
                    &token,
                    decode_tps,
                    done,
                );
            }
            StreamEvent::BenchmarkProgress {
                model,
                stage,
                progress,
            } => {
                g.benchmark_running = progress < 1.0;
                g.benchmark_progress = if progress >= 1.0 {
                    None
                } else {
                    Some((model, stage, progress))
                };
            }
            StreamEvent::Alert { level: _, message } => {
                g.status_toast = Some(message);
            }
            StreamEvent::Swarm { event } => {
                if let Ok(mut seen) = seen_primary_corrs.lock() {
                    should_wake = push_swarm_event(&mut g, event, None, &mut seen);
                } else {
                    should_wake = false;
                }
            }
        }
    }
    if should_wake {
        wake_ui(waker);
    }
    updated_remote_nodes
}

/// Keep the dashboard's FIFO intact while letting chat run during slow I/O.
/// A node switch or shutdown is a barrier for both types of command.
struct CommandInbox {
    rx: mpsc::UnboundedReceiver<ClientCommand>,
    deferred: VecDeque<ClientCommand>,
}

impl CommandInbox {
    fn new(rx: mpsc::UnboundedReceiver<ClientCommand>) -> Self {
        Self { rx, deferred: VecDeque::new() }
    }

    async fn recv(&mut self) -> Option<ClientCommand> {
        match self.deferred.pop_front() {
            Some(command) => Some(command),
            None => self.rx.recv().await,
        }
    }

    async fn during<T>(
        &mut self,
        request: impl Future<Output = T>,
        mut dispatch: impl FnMut(AgentCommand),
    ) -> Option<T> {
        tokio::pin!(request);
        loop {
            if matches!(self.deferred.back(), Some(ClientCommand::SwitchNode { .. } | ClientCommand::Shutdown)) {
                // Cancel the read when the switch is next. Otherwise finish
                // normally so earlier dashboard actions keep their context.
                return if self.deferred.len() == 1 { None } else { Some(request.await) };
            }
            tokio::select! {
                biased;
                result = &mut request => return Some(result),
                cmd = self.rx.recv() => match cmd {
                    Some(ClientCommand::Agent(command)) => dispatch(command),
                    other => self.deferred.push_back(other.unwrap_or(ClientCommand::Shutdown)),
                }
            }
        }
    }
}

/// This request is separate from the public Swarm stream and LAN aggregation.
async fn refresh_lending(ctx: HiveSharedContext, url: String, epoch: u64) {
    use murmur_core::swarm::LendingSnapshot;
    let read = async {
        let Some(key) = platform::agent_key().filter(|s| !s.is_empty()) else {
            return Ok(None);
        };
        let response = platform::local_http_client()
            .get(format!("{url}/api/v1/swarm/lending"))
            .bearer_auth(key).send().await.map_err(|_| ())?;
        match response.status().as_u16() {
            200 => response.json::<LendingSnapshot>().await.map(Some).map_err(|_| ()),
            401 | 403 | 404 => Ok(None),
            _ => Err(()),
        }
    };
    let result = platform::time::timeout(Duration::from_secs(4), read).await;
    let Ok(mut live) = ctx.state.lock() else { return };
    if ctx.primary_epoch.load(Ordering::Acquire) != epoch || live.active_node_url != url {
        return;
    }
    match result {
        Ok(Ok(snapshot)) => {
            if !live.lending_interrupted && live.lending.as_deref() == snapshot.as_ref() {
                return;
            }
            live.lending = snapshot.map(Arc::new);
            live.lending_interrupted = false;
        }
        _ if live.lending.is_some() && !live.lending_interrupted => live.lending_interrupted = true,
        _ => return,
    }
    drop(live);
    wake_ui(&ctx.waker);
}

async fn worker_loop(
    initial_node: NodeTarget,
    owner: bool,
    state: Arc<Mutex<LiveDataState>>,
    waker: Arc<Mutex<Option<Waker>>>,
    rx: mpsc::UnboundedReceiver<ClientCommand>,
) {
    let mut rx = CommandInbox::new(rx);
    let http = platform::http_client();

    let seen_primary_corrs: Arc<Mutex<HashMap<String, Instant>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let primary_epoch = Arc::new(AtomicU64::new(0));
    let replay_req_seq = Arc::new(AtomicU64::new(0));
    let swarm_ctx = HiveSharedContext {
        http: http.clone(),
        primary_epoch: Arc::clone(&primary_epoch),
        replay_req_seq: Arc::clone(&replay_req_seq),
        state: Arc::clone(&state),
        seen_primary_corrs: Arc::clone(&seen_primary_corrs),
        waker: Arc::clone(&waker),
    };
    let mut peer_mgr = PeerAggregatorManager::default();
    let mut agents = AgentLink::new(&state, &waker);

    let mut base_url = normalize_base_url(&initial_node.base_url);
    let owner_url = owner.then(|| base_url.clone());
    let mut window = "15m".to_string();
    let mut trace_filter = TraceFilter::default();
    let mut trace_window = "24h".to_string();
    let mut backoff_secs = 1u64;
    // Reconcile missed deletes even when nothing else refreshes the dashboard.
    let mut tasks_tick = platform::time::interval(Duration::from_secs(5));
    tasks_tick.set_missed_tick_behavior(platform::time::MissedTickBehavior::Skip);
    let mut history_tick = platform::time::interval(Duration::from_secs(60));
    history_tick.set_missed_tick_behavior(platform::time::MissedTickBehavior::Skip);
    let mut evals_tick = platform::time::interval(Duration::from_secs(15));
    evals_tick.set_missed_tick_behavior(platform::time::MissedTickBehavior::Skip);

    loop {
        let current_epoch = primary_epoch.load(Ordering::Acquire);
        let online = rx.during(
            fetch_initial_data(&http, &base_url, &window, &state, &waker),
            |cmd| agents.handle(&base_url, cmd),
        ).await.unwrap_or(false);
        if online {
            backoff_secs = 1;
            peer_mgr.sync_from_state(&base_url, current_epoch, &swarm_ctx);
            let ws_url = ws_stream_url(&base_url);
            if let Some(Ok(mut ws)) = rx.during(
                platform::connect_ws(&ws_url, owner_url.as_ref() == Some(&base_url)),
                |cmd| agents.handle(&base_url, cmd),
            ).await {
                platform::spawn(hydrate_primary_swarm_state(
                    swarm_ctx.clone(),
                    base_url.clone(),
                    current_epoch,
                    owner_url.as_ref() == Some(&base_url),
                ));
                loop {
                    tokio::select! {
                        msg = ws.next() => {
                            match msg {
                                Some(Ok(Message::Text(text))) => {
                                    if let Ok(ev) = serde_json::from_str::<StreamEvent>(&text)
                                        && let Some(remote_nodes) = handle_stream_event(
                                            ev,
                                            &state,
                                            &seen_primary_corrs,
                                            &waker,
                                        )
                                    {
                                        peer_mgr.reconcile(
                                            &remote_nodes,
                                            &base_url,
                                            current_epoch,
                                            &swarm_ctx,
                                        );
                                    }
                                }
                                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => {
                                    if let Ok(mut g) = state.lock() {
                                        g.connected = false;
                                        g.last_error = Some("Stream disconnected — reconnecting…".to_string());
                                    }
                                    wake_ui(&waker);
                                    break;
                                }
                                _ => {}
                            }
                        }
                        _ = tasks_tick.tick() => {
                            if owner_url.as_ref() == Some(&base_url) {
                                platform::spawn(refresh_lending(swarm_ctx.clone(), base_url.clone(), current_epoch));
                            }
                            let ctx = swarm_ctx.clone();
                            let url = base_url.clone();
                            platform::spawn(async move {
                                if fetch_tasks_inner(&ctx.http, &url, &ctx.state).await {
                                    wake_ui(&ctx.waker);
                                }
                            });
                        }
                        _ = history_tick.tick() => {
                            let _ = rx.during(
                                fetch_history_only(&http, &base_url, &window, &state, &waker),
                                |cmd| agents.handle(&base_url, cmd),
                            ).await;
                        }
                        _ = evals_tick.tick() => {
                            let refresh = async {
                                let mut woke = fetch_coding_evals_inner(&http, &base_url, &state).await;
                                woke |= fetch_benchmarks_inner(&http, &base_url, &state).await;
                                if fetch_traces_inner(&http, &base_url, &trace_filter, &state).await {
                                    woke = true;
                                }
                                if fetch_trace_analytics_inner(&http, &base_url, &trace_window, &state).await {
                                    woke = true;
                                }
                                if woke {
                                    wake_ui(&waker);
                                }
                            };
                            let _ = rx.during(refresh, |cmd| agents.handle(&base_url, cmd)).await;
                        }
                        cmd = rx.recv() => {
                            match cmd {
                                Some(ClientCommand::Shutdown) | None => {
                                    primary_epoch.fetch_add(1, Ordering::AcqRel);
                                    peer_mgr.stop_all();
                                    return;
                                }
                                Some(ClientCommand::SwitchNode { name, base_url: next_url }) => {
                                    primary_epoch.fetch_add(1, Ordering::AcqRel);
                                    peer_mgr.stop_all();
                                    agents.sign_out();
                                    base_url = normalize_base_url(&next_url);
                                    reset_for_node(
                                        &state,
                                        &seen_primary_corrs,
                                        &waker,
                                        name,
                                        base_url.clone(),
                                    );
                                    backoff_secs = 1;
                                    break;
                                }
                                Some(ClientCommand::FetchHistory(next_win)) => {
                                    window = next_win.clone();
                                    let _ = rx.during(
                                        fetch_history_only(&http, &base_url, &next_win, &state, &waker),
                                        |cmd| agents.handle(&base_url, cmd),
                                    ).await;
                                }
                                Some(ClientCommand::LoadModel { model, backend }) => {
                                    let h = http.clone();
                                    let b = base_url.clone();
                                    let s = Arc::clone(&state);
                                    let w = Arc::clone(&waker);
                                    platform::spawn(async move {
                                        run_model_action(&h, &b, "load", model, backend, &s, &w).await;
                                    });
                                }
                                Some(ClientCommand::UnloadModel { model, backend }) => {
                                    let h = http.clone();
                                    let b = base_url.clone();
                                    let s = Arc::clone(&state);
                                    let w = Arc::clone(&waker);
                                    platform::spawn(async move {
                                        run_model_action(&h, &b, "unload", model, backend, &s, &w).await;
                                    });
                                }
                                Some(ClientCommand::RunBenchmark { model, backend, max_tokens }) => {
                                    platform::spawn(run_benchmark_task(
                                        http.clone(),
                                        base_url.clone(),
                                        model,
                                        backend,
                                        max_tokens,
                                        Arc::clone(&state),
                                        Arc::clone(&waker),
                                    ));
                                }
                                Some(ClientCommand::SendQuickPrompt { model, prompt }) => {
                                    platform::spawn(run_quick_prompt_task(
                                        http.clone(),
                                        base_url.clone(),
                                        model,
                                        prompt,
                                        Arc::clone(&state),
                                        Arc::clone(&waker),
                                    ));
                                }
                                Some(ClientCommand::FetchTraces(next_filter)) => {
                                    trace_filter = next_filter.clone();
                                    let h = http.clone();
                                    let b = base_url.clone();
                                    let s = Arc::clone(&state);
                                    let w = Arc::clone(&waker);
                                    platform::spawn(async move {
                                        if fetch_traces_inner(&h, &b, &next_filter, &s).await {
                                            wake_ui(&w);
                                        }
                                    });
                                }
                                Some(ClientCommand::FetchTraceAnalytics(next_win)) => {
                                    trace_window = next_win.clone();
                                    let h = http.clone();
                                    let b = base_url.clone();
                                    let s = Arc::clone(&state);
                                    let w = Arc::clone(&waker);
                                    platform::spawn(async move {
                                        if fetch_trace_analytics_inner(&h, &b, &next_win, &s).await {
                                            wake_ui(&w);
                                        }
                                    });
                                }
                                Some(ClientCommand::FetchTraceDetail(tid)) => {
                                    let h = http.clone();
                                    let b = base_url.clone();
                                    let s = Arc::clone(&state);
                                    let w = Arc::clone(&waker);
                                    platform::spawn(async move {
                                        if fetch_trace_detail_inner(&h, &b, &tid, &s).await {
                                            wake_ui(&w);
                                        }
                                    });
                                }
                                Some(ClientCommand::ExportTraces { filter, format }) => {
                                    platform::spawn(export_traces_task(
                                        http.clone(),
                                        base_url.clone(),
                                        filter,
                                        format,
                                        Arc::clone(&state),
                                        Arc::clone(&waker),
                                    ));
                                }
                                Some(ClientCommand::PruneTraces {
                                    retention_days,
                                    max_rows,
                                }) => {
                                    platform::spawn(prune_traces_task(
                                        http.clone(),
                                        base_url.clone(),
                                        retention_days,
                                        max_rows,
                                        Arc::clone(&state),
                                        Arc::clone(&waker),
                                    ));
                                }
                                Some(ClientCommand::FetchReplayTraces { since_ms }) => {
                                    let req_seq = replay_req_seq
                                        .fetch_add(1, Ordering::AcqRel)
                                        .wrapping_add(1);
                                    platform::spawn(fetch_replay_traces_task(
                                        swarm_ctx.clone(),
                                        base_url.clone(),
                                        since_ms,
                                        current_epoch,
                                        req_seq,
                                    ));
                                }
                                Some(ClientCommand::RefreshEngines) => {
                                    platform::spawn(refresh_engines_task(
                                        http.clone(),
                                        base_url.clone(),
                                        Arc::clone(&state),
                                        Arc::clone(&waker),
                                    ));
                                }
                                Some(ClientCommand::FetchProviders) => {
                                    let h = http.clone();
                                    let b = base_url.clone();
                                    let s = Arc::clone(&state);
                                    let w = Arc::clone(&waker);
                                    platform::spawn(async move {
                                        if fetch_providers_and_onboarding_inner(&h, &b, &s).await {
                                            wake_ui(&w);
                                        }
                                    });
                                }
                                Some(ClientCommand::SaveSecret { env_key, value }) => {
                                    platform::spawn(save_secret_task(
                                        http.clone(),
                                        base_url.clone(),
                                        env_key,
                                        value,
                                        Arc::clone(&state),
                                        Arc::clone(&waker),
                                    ));
                                }
                                Some(ClientCommand::DeleteSecret { env_key }) => {
                                    platform::spawn(delete_secret_task(
                                        http.clone(),
                                        base_url.clone(),
                                        env_key,
                                        Arc::clone(&state),
                                        Arc::clone(&waker),
                                    ));
                                }
                                Some(ClientCommand::TestProvider { label, req }) => {
                                    platform::spawn(test_provider_task(
                                        http.clone(),
                                        base_url.clone(),
                                        label,
                                        req,
                                        Arc::clone(&state),
                                        Arc::clone(&waker),
                                    ));
                                }
                                Some(ClientCommand::SaveRemoteNode(node, secret)) => {
                                    platform::spawn(save_remote_node_task(
                                        http.clone(),
                                        base_url.clone(),
                                        node,
                                        secret,
                                        Arc::clone(&state),
                                        Arc::clone(&waker),
                                    ));
                                }
                                Some(ClientCommand::DeleteRemoteNode(name, hidden)) => {
                                    platform::spawn(delete_remote_node_task(
                                        http.clone(),
                                        base_url.clone(),
                                        name,
                                        hidden,
                                        Arc::clone(&state),
                                        Arc::clone(&waker),
                                    ));
                                }
                                Some(ClientCommand::CompleteOnboarding) => {
                                    platform::spawn(complete_onboarding_task(
                                        http.clone(),
                                        base_url.clone(),
                                        Arc::clone(&state),
                                        Arc::clone(&waker),
                                    ));
                                }
                                Some(ClientCommand::AutoConfigure { target, dry_run }) => {
                                    platform::spawn(auto_configure_task(
                                        http.clone(),
                                        base_url.clone(),
                                        target,
                                        dry_run,
                                        Arc::clone(&state),
                                        Arc::clone(&waker),
                                    ));
                                }
                                Some(ClientCommand::FetchGoogleStatus) => {
                                    let h = http.clone();
                                    let b = base_url.clone();
                                    let s = Arc::clone(&state);
                                    let w = Arc::clone(&waker);
                                    platform::spawn(async move {
                                        if fetch_providers_and_onboarding_inner(&h, &b, &s).await {
                                            wake_ui(&w);
                                        }
                                    });
                                }
                                Some(ClientCommand::TriggerGoogleLogin) => {
                                    platform::spawn(trigger_google_login_task(
                                        http.clone(),
                                        base_url.clone(),
                                        Arc::clone(&state),
                                        Arc::clone(&waker),
                                    ));
                                }
                                Some(ClientCommand::ConnectColab { input }) => {
                                    platform::spawn(connect_colab_task(
                                        http.clone(),
                                        base_url.clone(),
                                        input,
                                        Arc::clone(&state),
                                        Arc::clone(&waker),
                                    ));
                                }
                                Some(ClientCommand::LaunchColabGpu {
                                    gpu,
                                    model,
                                    engine,
                                    tunnel,
                                }) => {
                                    platform::spawn(launch_colab_gpu_task(
                                        http.clone(),
                                        base_url.clone(),
                                        ColabLaunchRequest {
                                            gpu,
                                            model,
                                            engine,
                                            tunnel,
                                            session: None,
                                            node_name: None,
                                            high_mem: false,
                                        },
                                        Arc::clone(&state),
                                        Arc::clone(&waker),
                                    ));
                                }
                                Some(ClientCommand::StopColabGpu { session }) => {
                                    platform::spawn(stop_colab_gpu_task(
                                        http.clone(),
                                        base_url.clone(),
                                        session,
                                        Arc::clone(&state),
                                        Arc::clone(&waker),
                                    ));
                                }
                                Some(ClientCommand::FetchHarnesses) => {
                                    let h = http.clone();
                                    let b = base_url.clone();
                                    let s = Arc::clone(&state);
                                    let w = Arc::clone(&waker);
                                    platform::spawn(async move {
                                        if fetch_harnesses_inner(&h, &b, &s).await {
                                            wake_ui(&w);
                                        }
                                    });
                                }
                                Some(ClientCommand::FetchTasks) => {
                                    let h = http.clone();
                                    let b = base_url.clone();
                                    let s = Arc::clone(&state);
                                    let w = Arc::clone(&waker);
                                    platform::spawn(async move {
                                        if fetch_tasks_inner(&h, &b, &s).await {
                                            wake_ui(&w);
                                        }
                                    });
                                }
                                Some(ClientCommand::TaskAction { task_id, action }) => {
                                    platform::spawn(task_action_task(
                                        http.clone(),
                                        base_url.clone(),
                                        task_id,
                                        action,
                                        Arc::clone(&state),
                                        Arc::clone(&waker),
                                    ));
                                }
                                Some(ClientCommand::CreateTask(req)) => {
                                    platform::spawn(create_task_task(
                                        http.clone(),
                                        base_url.clone(),
                                        req,
                                        Arc::clone(&state),
                                        Arc::clone(&waker),
                                    ));
                                }
                                Some(ClientCommand::SetTasksGlobalPaused(paused)) => {
                                    platform::spawn(set_tasks_global_paused_task(
                                        http.clone(),
                                        base_url.clone(),
                                        paused,
                                        Arc::clone(&state),
                                        Arc::clone(&waker),
                                    ));
                                }
                                Some(ClientCommand::ConnectHarness(req)) => {
                                    platform::spawn(connect_harness_task(
                                        http.clone(),
                                        base_url.clone(),
                                        req,
                                        Arc::clone(&state),
                                        Arc::clone(&waker),
                                    ));
                                }
                                Some(ClientCommand::FetchSubscriptions) => {
                                    let h = http.clone();
                                    let b = base_url.clone();
                                    let s = Arc::clone(&state);
                                    let w = Arc::clone(&waker);
                                    platform::spawn(async move {
                                        if fetch_subscriptions_inner(&h, &b, &s).await {
                                            wake_ui(&w);
                                        }
                                    });
                                }
                                Some(ClientCommand::FetchOrchPolicies) => {
                                    let h = http.clone();
                                    let b = base_url.clone();
                                    let s = Arc::clone(&state);
                                    let w = Arc::clone(&waker);
                                    platform::spawn(async move {
                                        if fetch_orch_policies_inner(&h, &b, &s).await {
                                            wake_ui(&w);
                                        }
                                    });
                                }
                                Some(ClientCommand::UpdateOrchMode(req)) => {
                                    platform::spawn(update_orch_mode_task(
                                        http.clone(),
                                        base_url.clone(),
                                        req,
                                        Arc::clone(&state),
                                        Arc::clone(&waker),
                                    ));
                                }
                                Some(ClientCommand::Agent(command)) => agents.handle(&base_url, command),
                                Some(ClientCommand::RefreshNow) => {
                                    let refreshed = rx.during(
                                        fetch_initial_data(&http, &base_url, &window, &state, &waker),
                                        |cmd| agents.handle(&base_url, cmd),
                                    ).await;
                                    if refreshed.is_none() { continue; }
                                    peer_mgr.sync_from_state(&base_url, current_epoch, &swarm_ctx);
                                    platform::spawn(hydrate_primary_swarm_state(
                                        swarm_ctx.clone(),
                                        base_url.clone(),
                                        current_epoch,
                                        owner_url.as_ref() == Some(&base_url),
                                    ));
                                }
                            }
                        }
                    }
                }
            }
        }

        // Offline backoff wait — wakes immediately on SwitchNode / RefreshNow / Shutdown.
        let delay = Duration::from_secs(backoff_secs);
        backoff_secs = (backoff_secs * 2).min(15);
        tokio::select! {
            _ = platform::time::sleep(delay) => {}
            cmd = rx.recv() => {
                match cmd {
                    Some(ClientCommand::Shutdown) | None => {
                        primary_epoch.fetch_add(1, Ordering::AcqRel);
                        peer_mgr.stop_all();
                        return;
                    }
                    Some(ClientCommand::SwitchNode { name, base_url: next_url }) => {
                        primary_epoch.fetch_add(1, Ordering::AcqRel);
                        peer_mgr.stop_all();
                        agents.sign_out();
                        base_url = normalize_base_url(&next_url);
                        reset_for_node(
                            &state,
                            &seen_primary_corrs,
                            &waker,
                            name,
                            base_url.clone(),
                        );
                        backoff_secs = 1;
                    }
                    Some(ClientCommand::FetchHistory(next_win)) => {
                        window = next_win;
                    }
                    Some(ClientCommand::Agent(command)) => agents.handle(&base_url, command),
                    Some(ClientCommand::RefreshNow) => {
                        backoff_secs = 1;
                    }
                    Some(ClientCommand::LoadModel { model, backend }) => {
                        let h = http.clone();
                        let b = base_url.clone();
                        let s = Arc::clone(&state);
                        let w = Arc::clone(&waker);
                        platform::spawn(async move {
                            run_model_action(&h, &b, "load", model, backend, &s, &w).await;
                        });
                    }
                    Some(ClientCommand::UnloadModel { model, backend }) => {
                        let h = http.clone();
                        let b = base_url.clone();
                        let s = Arc::clone(&state);
                        let w = Arc::clone(&waker);
                        platform::spawn(async move {
                            run_model_action(&h, &b, "unload", model, backend, &s, &w).await;
                        });
                    }
                    Some(ClientCommand::RunBenchmark { model, backend, max_tokens }) => {
                        platform::spawn(run_benchmark_task(
                            http.clone(),
                            base_url.clone(),
                            model,
                            backend,
                            max_tokens,
                            Arc::clone(&state),
                            Arc::clone(&waker),
                        ));
                    }
                    Some(ClientCommand::SendQuickPrompt { model, prompt }) => {
                        platform::spawn(run_quick_prompt_task(
                            http.clone(),
                            base_url.clone(),
                            model,
                            prompt,
                            Arc::clone(&state),
                            Arc::clone(&waker),
                        ));
                    }
                    Some(ClientCommand::FetchTraces(next_filter)) => {
                        trace_filter = next_filter;
                    }
                    Some(ClientCommand::FetchTraceAnalytics(next_win)) => {
                        trace_window = next_win;
                    }
                    Some(ClientCommand::FetchReplayTraces { since_ms }) => {
                        let req_seq = replay_req_seq
                            .fetch_add(1, Ordering::AcqRel)
                            .wrapping_add(1);
                        let ep = primary_epoch.load(Ordering::Acquire);
                        platform::spawn(fetch_replay_traces_task(
                            swarm_ctx.clone(),
                            base_url.clone(),
                            since_ms,
                            ep,
                            req_seq,
                        ));
                    }
                    Some(ClientCommand::FetchTraceDetail(_))
                    | Some(ClientCommand::ExportTraces { .. })
                    | Some(ClientCommand::PruneTraces { .. })
                    | Some(ClientCommand::RefreshEngines)
                    | Some(ClientCommand::FetchProviders)
                    | Some(ClientCommand::SaveSecret { .. })
                    | Some(ClientCommand::DeleteSecret { .. })
                    | Some(ClientCommand::TestProvider { .. })
                    | Some(ClientCommand::SaveRemoteNode(..))
                    | Some(ClientCommand::DeleteRemoteNode(..))
                    | Some(ClientCommand::CompleteOnboarding)
                    | Some(ClientCommand::AutoConfigure { .. })
                    | Some(ClientCommand::FetchGoogleStatus)
                    | Some(ClientCommand::TriggerGoogleLogin)
                    | Some(ClientCommand::ConnectColab { .. })
                    | Some(ClientCommand::LaunchColabGpu { .. })
                    | Some(ClientCommand::StopColabGpu { .. })
                    | Some(ClientCommand::FetchHarnesses)
                    | Some(ClientCommand::ConnectHarness(_))
                    | Some(ClientCommand::FetchSubscriptions)
                    | Some(ClientCommand::FetchOrchPolicies)
                    | Some(ClientCommand::UpdateOrchMode(_))
                    | Some(ClientCommand::FetchTasks)
                    | Some(ClientCommand::TaskAction { .. })
                    | Some(ClientCommand::CreateTask(_))
                    | Some(ClientCommand::SetTasksGlobalPaused(_)) => {}
                }
            }
        }
    }
}

fn push_peek_for_model(
    g: &mut LiveDataState,
    model: &str,
    token: &str,
    decode_tps: f64,
    done: bool,
) {
    push_peek_for_stream(g, model, None, None, None, token, decode_tps, done);
}

#[allow(clippy::too_many_arguments)]
fn push_peek_for_stream(
    g: &mut LiveDataState,
    model: &str,
    request_id: Option<&str>,
    source_label: Option<&str>,
    node: Option<&str>,
    token: &str,
    decode_tps: f64,
    done: bool,
) {
    let stream_key = request_id.filter(|s| !s.is_empty()).unwrap_or(model);
    if !stream_key.is_empty() {
        if !g.peek_buffers.contains_key(stream_key) && g.peek_buffers.len() >= MAX_TRACKED_PEEK_MODELS {
            // Keep memory strictly bounded overnight by evicting the first idle key if full.
            let evict_key = g
                .peek_buffers
                .keys()
                .find(|k| g.peek_model_tps.get(*k).copied().unwrap_or(0.0) <= 0.0)
                .cloned()
                .or_else(|| g.peek_buffers.keys().next().cloned());
            if let Some(k) = evict_key {
                g.peek_buffers.remove(&k);
                g.peek_model_tps.remove(&k);
                g.peek_labels.remove(&k);
                g.peek_nodes.remove(&k);
            }
        }
        let entry = g.peek_buffers.entry(stream_key.to_string()).or_default();
        if !token.is_empty() {
            push_bounded(entry, token, MAX_PEEK_CHARS);
        }
        if done && !entry.trim().is_empty() && !entry.ends_with("\n\n───\n\n") {
            push_bounded(entry, "\n\n───\n\n", MAX_PEEK_CHARS);
        }
        if let Some(lbl) = source_label.filter(|s| !s.is_empty()) {
            g.peek_labels.insert(stream_key.to_string(), lbl.to_string());
        }
        if let Some(n) = node.filter(|s| !s.is_empty()) {
            g.peek_nodes.insert(stream_key.to_string(), n.to_string());
        }
        if done {
            g.peek_model_tps.insert(stream_key.to_string(), 0.0);
        } else if decode_tps > 0.0 {
            g.peek_model_tps.insert(stream_key.to_string(), decode_tps);
        }
    }

    if !token.is_empty() {
        push_bounded(&mut g.peek_buffer, token, MAX_PEEK_CHARS);
    }
    if done && !g.peek_buffer.trim().is_empty() && !g.peek_buffer.ends_with("\n\n───\n\n") {
        push_bounded(&mut g.peek_buffer, "\n\n───\n\n", MAX_PEEK_CHARS);
    }
    g.peek_model = stream_key.to_string();
    if done {
        g.peek_tps = 0.0;
    } else if decode_tps > 0.0 {
        g.peek_tps = decode_tps;
    }
}

fn reset_for_node(
    state: &Arc<Mutex<LiveDataState>>,
    seen_primary_corrs: &Arc<Mutex<HashMap<String, Instant>>>,
    waker: &Arc<Mutex<Option<Waker>>>,
    name: String,
    base_url: String,
) {
    if let Ok(mut g) = state.lock() {
        if let Ok(mut seen) = seen_primary_corrs.lock() {
            seen.clear();
        }
        g.active_node_name = name;
        g.active_node_url = base_url;
        g.scheduled_tasks.clear();
        g.tasks_global_paused = false;
        g.task_revision += 1;
        g.task_snapshot = Some(g.swarm_last_seq);
        g.task_snapshot_gen += 1;
        g.snapshot = None;
        g.snapshot_received = None;
        g.fleet_recovery.clear();
        g.history.clear();
        g.benchmarks.clear();
        g.coding_evals.clear();
        g.coding_evals_total = 0;
        g.traces_list = None;
        g.trace_analytics = None;
        g.selected_trace_detail = None;
        g.peek_buffer.clear();
        g.peek_model.clear();
        g.peek_tps = 0.0;
        g.peek_buffers.clear();
        g.peek_model_tps.clear();
        g.peek_labels.clear();
        g.peek_nodes.clear();
        g.swarm_orchestrator = SwarmOrchestratorState::default();
        g.swarm_orchestrators.clear();
        g.swarm_hydrated_runs.clear();
        g.swarm_events.clear();
        g.swarm_connected_peers.clear();
        g.lending = None;
        g.lending_interrupted = false;
        g.swarm_hydration_gen = g.swarm_hydration_gen.saturating_add(1);
        g.swarm_replay_spans.clear();
        g.swarm_replay_loading = false;
        g.swarm_replay_gen = g.swarm_replay_gen.saturating_add(1);
        g.connected = false;
        g.last_error = Some("Connecting…".to_string());
    }
    wake_ui(waker);
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::SinkExt;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn provider_add_waits_for_the_key_and_stops_on_conflict() {
        for (status, saved) in [("409 Conflict", false), ("200 OK", true)] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let state = Arc::new(Mutex::new(LiveDataState::default()));
            let node = RemoteNode {
                name: "poe".into(),
                url: "https://api.poe.com/v1".into(),
                api_key_env: Some("POE_API_KEY".into()),
                ephemeral: true,
                protocol: murmur_core::RemoteProtocol::OpenAi,
            };
            let job = tokio::spawn(save_remote_node_task(
                reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(2)).build().unwrap(),
                base, node, Some(murmur_core::SecretString::new("fixture")),
                state.clone(), Arc::new(Mutex::new(None)),
            ));
            let (mut stream, _) = tokio::time::timeout(Duration::from_secs(3), listener.accept()).await.unwrap().unwrap();
            let mut buf = [0u8; 2048];
            let n = stream.read(&mut buf).await.unwrap();
            assert!(buf[..n].starts_with(b"POST /api/v1/secrets "));
            assert!(state.lock().unwrap().saved_nodes.is_empty());
            stream.write_all(format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
            if saved {
                let (mut stream, _) = tokio::time::timeout(Duration::from_secs(3), listener.accept()).await.unwrap().unwrap();
                let n = stream.read(&mut buf).await.unwrap();
                let request = String::from_utf8_lossy(&buf[..n]);
                assert!(request.starts_with("POST /api/v1/providers/nodes "));
                assert!(!request.contains("fixture"));
                stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
            }
            drop(listener);
            job.await.unwrap();
            let live = state.lock().unwrap();
            assert_eq!(live.saved_nodes.len(), usize::from(saved));
            let toast = live.status_toast.as_deref().unwrap();
            assert!(toast.contains(if saved { "Added endpoint" } else { "Environment overrides" }));
        }
    }

    #[tokio::test]
    async fn a_failed_removal_brings_the_provider_back() {
        for (status, removed) in [("500 Internal Server Error", false), ("200 OK", true)] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let state = Arc::new(Mutex::new(LiveDataState::default()));
            let node = RemoteNode {
                name: "laptop".into(),
                url: "http://192.168.1.20:11434".into(),
                api_key_env: None,
                ephemeral: false,
                protocol: murmur_core::RemoteProtocol::OpenAi,
            };
            let job = tokio::spawn(delete_remote_node_task(
                reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(2)).build().unwrap(),
                base, node.name.clone(), Some(node.clone()), state.clone(), Arc::new(Mutex::new(None)),
            ));
            let (mut stream, _) = tokio::time::timeout(Duration::from_secs(3), listener.accept()).await.unwrap().unwrap();
            let mut buf = [0u8; 2048];
            let n = stream.read(&mut buf).await.unwrap();
            assert!(buf[..n].starts_with(b"DELETE /api/v1/providers/nodes/laptop "));
            stream.write_all(format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
            drop(listener);
            job.await.unwrap();
            let live = state.lock().unwrap();
            assert_eq!(live.saved_nodes, if removed { vec![] } else { vec![node] });
            let toast = live.status_toast.as_deref().unwrap();
            assert!(toast.contains(if removed { "Removed endpoint" } else { "Failed removing" }));
        }
    }

    #[tokio::test]
    async fn agent_commands_bypass_a_stalled_dashboard_without_overtaking_node_switches() {
        let (tx, rx) = mpsc::unbounded_channel();
        let mut inbox = CommandInbox::new(rx);
        let send = |id: &str| ClientCommand::Agent(AgentCommand::Send {
            id: id.into(), text: "message".into(), images: vec![],
        });
        tx.send(ClientCommand::FetchHistory("1h".into())).unwrap();
        tx.send(send("first")).unwrap();
        tx.send(ClientCommand::RefreshNow).unwrap();
        tx.send(send("second")).unwrap();
        tx.send(ClientCommand::SwitchNode { name: "new".into(), base_url: "new".into() }).unwrap();
        tx.send(send("after")).unwrap();
        let mut handled = Vec::new();
        // No timers or network needed. Polling once drains the ready commands
        // while an unrelated dashboard request stays pending.
        {
            let waiting = inbox.during(std::future::pending::<()>(), |cmd| {
                let AgentCommand::Send { id, .. } = cmd else { panic!("unexpected command") };
                handled.push(id);
            });
            tokio::pin!(waiting);
            assert!(futures_util::poll!(waiting.as_mut()).is_pending());
        }
        assert_eq!(handled, ["first", "second"]);
        assert!(matches!(inbox.recv().await, Some(ClientCommand::FetchHistory(w)) if w == "1h"));
        // A subsequent refresh must still respect the deferred switch.
        assert_eq!(inbox.during(async { 12 }, |_| panic!("wrong node")).await, Some(12));
        assert!(matches!(inbox.recv().await, Some(ClientCommand::RefreshNow)));
        let read = inbox.during(std::future::pending::<()>(), |_| panic!("wrong node"));
        assert_eq!(futures_util::poll!(std::pin::pin!(read)), std::task::Poll::Ready(None));
        assert!(matches!(inbox.recv().await, Some(ClientCommand::SwitchNode { .. })));
        assert!(matches!(inbox.recv().await,
            Some(ClientCommand::Agent(AgentCommand::Send { id, .. })) if id == "after"));
    }

    #[tokio::test]
    async fn shutdown_interrupts_a_stalled_dashboard_read() {
        let (tx, rx) = mpsc::unbounded_channel();
        let mut inbox = CommandInbox::new(rx);
        tx.send(ClientCommand::Shutdown).unwrap();
        let read = inbox.during(std::future::pending::<()>(), |_| panic!("unexpected agent"));
        assert_eq!(futures_util::poll!(std::pin::pin!(read)), std::task::Poll::Ready(None));
        assert!(matches!(inbox.recv().await, Some(ClientCommand::Shutdown)));
    }

    #[test]
    fn push_bounded_never_panics_on_multibyte_utf8_boundaries() {
        // Place multi-byte chars (2-byte, 3-byte em dash '—' / '•', 4-byte emoji) at every
        // alignment around the 256-byte newline lookahead window.
        let fillers = ["—", "•", "→", "é", "🚀", "日本語"];
        for filler in fillers {
            for pad in 0..=270 {
                let mut buf = "x".repeat(pad);
                buf.push_str(filler);
                buf.push_str(&"a".repeat(32));
                buf.push('\n');
                buf.push_str("tail");
                let addition = "—end";
                push_bounded(&mut buf, addition, 40);
                assert!(buf.ends_with("—end"));
                assert!(buf.len() < 400);
            }
        }

        // Exact regression of the live crash: '—' spanning bytes 257..260 past byte_idx.
        let mut reg = String::new();
        reg.push_str(&"p".repeat(100)); // dropped prefix
        reg.push_str(&"a".repeat(257));
        reg.push('—');
        reg.push_str(&"b".repeat(40));
        push_bounded(&mut reg, "ok", 302);
        assert!(reg.ends_with("ok"));
        assert!(reg.contains('—'));
    }

    #[test]
    fn push_bounded_prefers_nearby_newline_and_handles_edges() {
        // drop_chars = 5 lands inside "dropme", advances cleanly to first '\n'.
        let mut buf = "dropme\nkeep line 1\nkeep line 2".to_string();
        push_bounded(&mut buf, "!", 26);
        assert_eq!(buf, "keep line 1\nkeep line 2!");

        // drop_chars = 7 lands at 'k' of "keep line 1", advances cleanly to second '\n'.
        let mut buf2 = "dropme\nkeep line 1\nkeep line 2".to_string();
        push_bounded(&mut buf2, "!", 24);
        assert_eq!(buf2, "keep line 2!");

        // Newline further than 256 bytes falls back cleanly to exact char boundary.
        let mut long = format!("{}{}\nend", "a".repeat(50), "b".repeat(300));
        push_bounded(&mut long, "", 304);
        assert!(long.ends_with("\nend"));

        // Zero cap clears buffer cleanly.
        let mut z = "hello".to_string();
        push_bounded(&mut z, " world", 0);
        assert!(z.is_empty());
    }

    #[test]
    fn push_peek_for_model_isolates_evicts_and_stays_bounded_with_utf8() {
        let mut g = LiveDataState::default();
        let chunk = "token — • → 🚀\n";
        for _ in 0..800 {
            push_peek_for_model(&mut g, "ornith", chunk, 45.2, false);
        }
        assert!(g.peek_buffers["ornith"].chars().count() <= MAX_PEEK_CHARS);
        assert!((g.peek_model_tps["ornith"] - 45.2).abs() < 0.01);

        // Concurrent model does not overwrite ornith's buffer.
        push_peek_for_model(&mut g, "qwen4-strata", "hello", 60.0, true);
        assert!(g.peek_buffers["qwen4-strata"].ends_with("\n\n───\n\n"));
        assert_eq!(g.peek_model_tps["qwen4-strata"], 0.0);
        assert!(g.peek_buffers["ornith"].contains("token"));

        // Eviction caps tracked models at MAX_TRACKED_PEEK_MODELS.
        for i in 0..(MAX_TRACKED_PEEK_MODELS + 5) {
            push_peek_for_model(&mut g, &format!("m-{i}"), "hi", 0.0, true);
        }
        assert!(g.peek_buffers.len() <= MAX_TRACKED_PEEK_MODELS);
    }

    #[test]
    fn daemon_client_survives_multibyte_ws_flood_and_keeps_models() {
        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        let (addr, _server_task, expected_models, expected_slots) = rt.block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock");
            let addr = listener.local_addr().expect("mock addr");

            // Reuse the app's real DashboardSnapshot struct so mock schema can never drift.
            let snapshot = crate::app::build_demo_live_state()
                .snapshot
                .expect("demo snapshot");
            let expected_models = snapshot.models.len();
            let expected_slots = snapshot.slots.len();
            let snap_body = serde_json::to_string(&snapshot).expect("serialize snapshot");

            let server_task = tokio::spawn(async move {
                loop {
                    let Ok((mut stream, _)) = listener.accept().await else {
                        break;
                    };
                    let snap_body = snap_body.clone();
                    tokio::spawn(async move {
                        let mut buf = [0u8; 4096];
                        let Ok(n) = stream.peek(&mut buf).await else {
                            return;
                        };
                        let head = String::from_utf8_lossy(&buf[..n]).into_owned();
                        if head.starts_with("GET /api/v1/stream") {
                            let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else {
                                return;
                            };
                            // Flood > MAX_PEEK_CHARS with em dashes, bullets, and emoji at varied offsets.
                            let piece = "alpha — beta • gamma → delta 🚀\n".to_string();
                            for i in 0..420 {
                                let ev = StreamEvent::TokenPeek {
                                    model: "ornith".to_string(),
                                    backend: BackendKind::Unsloth,
                                    token: format!("{i}: {piece}"),
                                    decode_tps: 55.0,
                                    done: false,
                                    request_id: None,
                                    source_label: None,
                                    node: None,
                                };
                                let txt = serde_json::to_string(&ev).expect("serialize ev");
                                if ws.send(Message::Text(txt.into())).await.is_err() {
                                    return;
                                }
                            }
                            let done_ev = StreamEvent::TokenPeek {
                                model: "ornith".to_string(),
                                backend: BackendKind::Unsloth,
                                token: String::new(),
                                decode_tps: 0.0,
                                done: true,
                                request_id: None,
                                source_label: None,
                                node: None,
                            };
                            let _ = ws
                                .send(Message::Text(
                                    serde_json::to_string(&done_ev).expect("done").into(),
                                ))
                                .await;
                            let _ = tokio::time::sleep(Duration::from_secs(2)).await;
                        } else {
                            let _ = stream.read(&mut buf).await;
                            let body = if head.starts_with("GET /api/v1/snapshot") {
                                snap_body
                            } else if head.starts_with("GET /api/v1/history") {
                                r#"{"window":"15m","buckets":[]}"#.to_string()
                            } else if head.starts_with("GET /api/v1/benchmarks") {
                                r#"{"benchmarks":[]}"#.to_string()
                            } else if head.starts_with("GET /api/v1/coding-evals") {
                                r#"{"total_records":0,"summaries":[]}"#.to_string()
                            } else if head.starts_with("GET /api/v1/traces/analytics") {
                                r#"{"window":"24h","total_calls":0,"error_calls":0,"error_rate_pct":0.0,"prompt_tokens":0,"completion_tokens":0,"reasoning_tokens":0,"total_tokens":0,"p50_latency_ms":0.0,"p95_latency_ms":0.0,"p50_ttft_ms":0.0,"avg_decode_tps":0.0,"by_node":[],"by_model":[],"series":[],"cloud_savings":[]}"#.to_string()
                            } else if head.starts_with("GET /api/v1/traces") {
                                r#"{"total":0,"limit":100,"offset":0,"spans":[],"facets":{"nodes":[],"models":[],"projects":[]}}"#.to_string()
                            } else {
                                "{}".to_string()
                            };
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = stream.write_all(resp.as_bytes()).await;
                        }
                    });
                }
            });
            (addr, server_task, expected_models, expected_slots)
        });

        let client = DaemonClientHandle::spawn(NodeTarget {
            name: "Mock".to_string(),
            base_url: format!("http://{addr}"),
        });

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut saw_done = false;
        while std::time::Instant::now() < deadline {
            let st = client.snapshot_state();
            if st.connected
                && st
                    .snapshot
                    .as_ref()
                    .is_some_and(|s| s.models.len() == expected_models && s.slots.len() == expected_slots)
                && st
                    .peek_buffers
                    .get("ornith")
                    .is_some_and(|b| b.ends_with("\n\n───\n\n") && b.contains('—'))
            {
                saw_done = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }

        let final_state = client.snapshot_state();
        assert!(
            saw_done,
            "client stopped or failed during multi-byte WS flood: connected={}, models={}, peek_len={}",
            final_state.connected,
            final_state.snapshot.as_ref().map(|s| s.models.len()).unwrap_or(0),
            final_state.peek_buffers.get("ornith").map(|s| s.len()).unwrap_or(0),
        );
        assert!(final_state.peek_buffers["ornith"].chars().count() <= MAX_PEEK_CHARS);
    }

    #[test]
    fn concurrent_ornith_requests_stay_isolated_with_labels() {
        let mut g = LiveDataState::default();
        push_peek_for_stream(
            &mut g,
            "Ornith-1.5-35B-A3B",
            Some("Ornith-1.5#1"),
            Some("Ornith-1.5 · #1 (.3)"),
            None,
            "class KotlinBackend:",
            44.0,
            false,
        );
        push_peek_for_stream(
            &mut g,
            "Ornith-1.5-35B-A3B",
            Some("Ornith-1.5#2"),
            Some("Ornith-1.5 · #2 (.4)"),
            Some("gpu-a"),
            "func validateSwift()",
            41.0,
            false,
        );

        assert_eq!(g.peek_buffers["Ornith-1.5#1"], "class KotlinBackend:");
        assert_eq!(g.peek_buffers["Ornith-1.5#2"], "func validateSwift()");
        assert_eq!(g.peek_labels["Ornith-1.5#1"], "Ornith-1.5 · #1 (.3)");
        assert_eq!(g.peek_labels["Ornith-1.5#2"], "Ornith-1.5 · #2 (.4)");
        assert_eq!(g.peek_nodes.get("Ornith-1.5#1"), None);
        assert_eq!(g.peek_nodes.get("Ornith-1.5#2").map(String::as_str), Some("gpu-a"));

        // Finishing request #1 must NOT zero out request #2's live speed.
        push_peek_for_stream(
            &mut g,
            "Ornith-1.5-35B-A3B",
            Some("Ornith-1.5#1"),
            Some("Ornith-1.5 · #1 (.3)"),
            None,
            "",
            0.0,
            true,
        );
        assert_eq!(g.peek_model_tps["Ornith-1.5#1"], 0.0);
        assert_eq!(g.peek_model_tps["Ornith-1.5#2"], 41.0);
        assert!(g.peek_buffers["Ornith-1.5#1"].ends_with("\n\n───\n\n"));
        assert!(!g.peek_buffers["Ornith-1.5#2"].contains("───"));
    }

    fn make_dispatch_event(
        request_id: &str,
        correlation_id: Option<&str>,
        parent_request_id: Option<&str>,
        node: &str,
    ) -> SwarmEvent {
        SwarmEvent::Dispatch {
            ts_ms: 1_700_000_000_000,
            request_id: request_id.to_string(),
            correlation_id: correlation_id.map(ToOwned::to_owned),
            parent_request_id: parent_request_id.map(ToOwned::to_owned),
            orchestrator: "Antigravity".to_string(),
            agent_name: Some("coder-1".to_string()),
            node: node.to_string(),
            backend: BackendKind::Unsloth,
            model: "qwen3-coder".to_string(),
            asked_model: "qwen3-coder".to_string(),
            task_type: Some("code".to_string()),
            peer_access: None,
            route_reason: None,
            attempt: Some(1),
            prompt_preview: "write tests".to_string(),
            system_preview: None,
            stream: true,
            trace_id: None,
            span_id: None,
        }
    }

    fn make_run_summary(
        request_id: &str,
        correlation_id: Option<&str>,
        parent_request_id: Option<&str>,
        node: &str,
        phase: murmur_core::SwarmPhase,
        started_at_ms: i64,
    ) -> SwarmRunSummary {
        SwarmRunSummary {
            request_id: request_id.to_string(),
            correlation_id: correlation_id.map(ToOwned::to_owned),
            parent_request_id: parent_request_id.map(ToOwned::to_owned),
            orchestrator: "Antigravity".to_string(),
            agent_name: Some("worker".to_string()),
            node: node.to_string(),
            backend: BackendKind::Unsloth,
            model: "qwen3-coder".to_string(),
            asked_model: "qwen3-coder".to_string(),
            task_type: Some("fix".to_string()),
            peer_access: None,
            route_reason: None,
            attempt: Some(1),
            phase,
            started_at_ms,
            ended_at_ms: None,
            prompt_preview: "fix bug".to_string(),
            system_preview: None,
            thinking_preview: String::new(),
            output_preview: String::new(),
            tool_preview: String::new(),
            decode_tps: 42.0,
            latency_ms: 120.0,
            ttft_ms: Some(18.0),
            prompt_tokens: 100,
            completion_tokens: 50,
            reasoning_tokens: 0,
            status_code: 200,
            error: None,
            trace_id: None,
        }
    }

    #[test]
    fn push_swarm_event_monotonic_seq_ring_cap_and_orchestrator_pulse() {
        let mut g = LiveDataState::default();
        let mut seen = HashMap::new();

        // Primary OrchestratorPulse updates swarm_orchestrator and increments seq.
        let pulse = SwarmEvent::OrchestratorPulse {
            ts_ms: 1_700_000_001_000,
            orchestrator: "Antigravity".to_string(),
            goal: Some("Build Swarm".to_string()),
            status: "active".to_string(),
            active_task: Some("client.rs".to_string()),
            detail: Some("aggregating peers".to_string()),
            session_id: Some("sess-1".to_string()),
        };
        assert!(push_swarm_event(&mut g, pulse, None, &mut seen));
        assert_eq!(g.swarm_last_seq, 1);
        assert_eq!(g.swarm_events.len(), 1);
        assert_eq!(g.swarm_orchestrator.name, "Antigravity");
        assert_eq!(g.swarm_orchestrator.goal.as_deref(), Some("Build Swarm"));
        assert_eq!(g.swarm_orchestrator.active_task.as_deref(), Some("client.rs"));
        assert_eq!(g.swarm_orchestrator.updated_at_ms, 1_700_000_001_000);

        // Peer OrchestratorPulse must be ignored so it never overwrites primary orchestrator.
        let peer_pulse = SwarmEvent::OrchestratorPulse {
            ts_ms: 1_700_000_002_000,
            orchestrator: "NYX-Cron".to_string(),
            goal: Some("Unrelated".to_string()),
            status: "idle".to_string(),
            active_task: None,
            detail: None,
            session_id: Some("nyx-sess".to_string()),
        };
        assert!(!push_swarm_event(&mut g, peer_pulse, Some("NYX"), &mut seen));
        assert_eq!(g.swarm_last_seq, 1);
        assert_eq!(g.swarm_orchestrator.name, "Antigravity");
        assert_eq!(g.swarm_orchestrator.goal.as_deref(), Some("Build Swarm"));

        // Push beyond MAX_HIVE_EVENTS and assert exact ring cap + strict sequence monotonicity.
        let extra = 60usize;
        for i in 0..(MAX_HIVE_EVENTS + extra) {
            let ev = SwarmEvent::Token {
                ts_ms: 1_700_000_003_000 + i as i64,
                request_id: format!("req-{i}"),
                correlation_id: None,
                node: "local".to_string(),
                model: "ornith".to_string(),
                token_kind: murmur_core::SwarmTokenKind::Output,
                text: "tok".to_string(),
                decode_tps: 50.0,
            };
            assert!(push_swarm_event(&mut g, ev, None, &mut seen));
        }

        let expected_last_seq = (1 + MAX_HIVE_EVENTS + extra) as u64;
        assert_eq!(g.swarm_last_seq, expected_last_seq);
        assert_eq!(g.swarm_events.len(), MAX_HIVE_EVENTS);
        assert_eq!(
            g.swarm_events.front().expect("front").seq,
            expected_last_seq - MAX_HIVE_EVENTS as u64 + 1
        );
        assert_eq!(g.swarm_events.back().expect("back").seq, expected_last_seq);
        for pair in g.swarm_events.iter().zip(g.swarm_events.iter().skip(1)) {
            assert_eq!(pair.0.seq + 1, pair.1.seq);
        }
    }

    #[test]
    fn push_swarm_event_peer_deduplication_and_id_rewriting() {
        let mut g = LiveDataState::default();
        let mut seen = HashMap::new();

        // 1. Primary event with correlation_id is accepted and recorded.
        let primary_dispatch =
            make_dispatch_event("req-10", Some("corr-proxied-1"), None, "NYX");
        assert!(push_swarm_event(&mut g, primary_dispatch, None, &mut seen));
        assert_eq!(g.swarm_events.len(), 1);
        assert_eq!(g.swarm_last_seq, 1);

        // 2. Matching peer Dispatch/Token/Complete with same correlation_id are all dropped.
        let peer_dup_dispatch =
            make_dispatch_event("req-99", Some("corr-proxied-1"), None, "local");
        assert!(!push_swarm_event(
            &mut g,
            peer_dup_dispatch,
            Some("NYX"),
            &mut seen
        ));
        let peer_dup_token = SwarmEvent::Token {
            ts_ms: 1_700_000_000_100,
            request_id: "req-99".to_string(),
            correlation_id: Some("corr-proxied-1".to_string()),
            node: "local".to_string(),
            model: "qwen3-coder".to_string(),
            token_kind: murmur_core::SwarmTokenKind::Output,
            text: "dup".to_string(),
            decode_tps: 40.0,
        };
        assert!(!push_swarm_event(
            &mut g,
            peer_dup_token,
            Some("NYX"),
            &mut seen
        ));
        let peer_dup_complete = SwarmEvent::Complete {
            ts_ms: 1_700_000_000_200,
            request_id: "req-99".to_string(),
            correlation_id: Some("corr-proxied-1".to_string()),
            node: "local".to_string(),
            model: "qwen3-coder".to_string(),
            ok: true,
            status_code: 200,
            latency_ms: 200.0,
            ttft_ms: Some(25.0),
            decode_tps: 40.0,
            prompt_tokens: 10,
            completion_tokens: 20,
            reasoning_tokens: 0,
            error: None,
            trace_id: None,
        };
        assert!(!push_swarm_event(
            &mut g,
            peer_dup_complete,
            Some("NYX"),
            &mut seen
        ));
        assert_eq!(g.swarm_events.len(), 1);
        assert_eq!(g.swarm_last_seq, 1);

        // 3. Direct peer event with non-matching correlation_id is accepted, node -> "NYX",
        //    request_id & parent_request_id prefixed with "peer:NYX:".
        let peer_direct = make_dispatch_event(
            "req-7",
            Some("corr-nyx-direct"),
            Some("req-root"),
            "local",
        );
        assert!(push_swarm_event(&mut g, peer_direct, Some("NYX"), &mut seen));
        assert_eq!(g.swarm_events.len(), 2);
        assert_eq!(g.swarm_last_seq, 2);
        match &g.swarm_events.back().expect("direct").event {
            SwarmEvent::Dispatch {
                request_id,
                parent_request_id,
                node,
                correlation_id,
                ..
            } => {
                assert_eq!(node, "NYX");
                assert_eq!(request_id, "peer:NYX:req-7");
                assert_eq!(parent_request_id.as_deref(), Some("peer:NYX:req-root"));
                assert_eq!(correlation_id.as_deref(), Some("corr-nyx-direct"));
            }
            other => panic!("unexpected variant: {other:?}"),
        }

        // 4. Already-prefixed parent_request_id is not double-prefixed, and non-local node stays intact.
        let peer_chained = make_dispatch_event(
            "req-8",
            None,
            Some("peer:OTHER:req-0"),
            "colab",
        );
        assert!(push_swarm_event(&mut g, peer_chained, Some("NYX"), &mut seen));
        match &g.swarm_events.back().expect("chained").event {
            SwarmEvent::Dispatch {
                request_id,
                parent_request_id,
                node,
                ..
            } => {
                assert_eq!(node, "colab");
                assert_eq!(request_id, "peer:NYX:req-8");
                assert_eq!(parent_request_id.as_deref(), Some("peer:OTHER:req-0"));
            }
            other => panic!("unexpected variant: {other:?}"),
        }

        // 5. Primary correlation cache enforces MAX_PRIMARY_CORRS bound.
        let now = Instant::now();
        for i in 0..(MAX_PRIMARY_CORRS + 64) {
            record_primary_corr(&mut seen, &format!("corr-cap-{i}"), now);
        }
        assert!(seen.len() <= MAX_PRIMARY_CORRS);
    }

    #[test]
    fn peer_hydration_deduplicates_against_primary_in_either_order() {
        let now = Instant::now();
        let primary_snap = SwarmSnapshotResponse {
            orchestrator: SwarmOrchestratorState {
                name: "Antigravity".to_string(),
                goal: Some("Ship Hive".to_string()),
                status: "active".to_string(),
                active_task: None,
                detail: None,
                session_id: None,
                updated_at_ms: 1000,
                ..Default::default()
            },
            orchestrators: Vec::new(),
            runs: vec![make_run_summary(
                "req-primary-1",
                Some("corr-shared"),
                None,
                "NYX",
                murmur_core::SwarmPhase::Streaming,
                1000,
            )],
            tasks: Vec::new(),
        };
        let peer_snap = SwarmSnapshotResponse {
            orchestrator: SwarmOrchestratorState {
                name: "Peer-Orch".to_string(),
                ..Default::default()
            },
            orchestrators: Vec::new(),
            runs: vec![
                make_run_summary(
                    "req-nyx-dup",
                    Some("corr-shared"),
                    None,
                    "local",
                    murmur_core::SwarmPhase::Streaming,
                    1001,
                ),
                make_run_summary(
                    "req-nyx-direct",
                    Some("corr-direct"),
                    Some("req-nyx-parent"),
                    "local",
                    murmur_core::SwarmPhase::Done,
                    1002,
                ),
            ],
            tasks: Vec::new(),
        };

        // Order A: primary hydrates first, then peer hydrates.
        let mut g1 = LiveDataState::default();
        let mut seen1 = HashMap::new();
        apply_primary_swarm_hydration(&mut g1, primary_snap.clone(), &mut seen1, now);
        assert_eq!(g1.swarm_hydration_gen, 1);
        assert!(apply_peer_swarm_hydration(
            &mut g1,
            "NYX",
            peer_snap.clone(),
            &mut seen1,
            now
        ));
        assert_eq!(g1.swarm_hydration_gen, 2);
        assert_eq!(g1.swarm_hydrated_runs.len(), 2);
        assert_eq!(g1.swarm_orchestrator.name, "Antigravity");
        let direct = g1
            .swarm_hydrated_runs
            .iter()
            .find(|r| r.request_id == "peer:NYX:req-nyx-direct")
            .expect("direct peer run");
        assert_eq!(direct.node, "NYX");
        assert_eq!(
            direct.parent_request_id.as_deref(),
            Some("peer:NYX:req-nyx-parent")
        );

        // Order B: peer hydrates BEFORE primary hydrates; primary hydration strips the duplicate!
        let mut g2 = LiveDataState::default();
        let mut seen2 = HashMap::new();
        assert!(apply_peer_swarm_hydration(
            &mut g2,
            "NYX",
            peer_snap,
            &mut seen2,
            now
        ));
        assert_eq!(g2.swarm_hydrated_runs.len(), 2);
        apply_primary_swarm_hydration(&mut g2, primary_snap, &mut seen2, now);
        assert_eq!(g2.swarm_hydrated_runs.len(), 2);
        assert!(g2
            .swarm_hydrated_runs
            .iter()
            .any(|r| r.request_id == "req-primary-1"));
        assert!(g2
            .swarm_hydrated_runs
            .iter()
            .any(|r| r.request_id == "peer:NYX:req-nyx-direct"));
        assert!(!g2
            .swarm_hydrated_runs
            .iter()
            .any(|r| r.request_id == "peer:NYX:req-nyx-dup"));
    }

    #[test]
    fn urls_match_same_daemon_detects_self_and_allows_distinct_peers() {
        assert!(urls_match_same_daemon(
            "http://127.0.0.1:11435",
            "http://127.0.0.1:11435/"
        ));
        assert!(urls_match_same_daemon(
            "http://127.0.0.1:11435",
            "http://localhost:11435/v1"
        ));
        assert!(urls_match_same_daemon(
            "http://127.0.0.1:11435",
            "http://[::1]:11435"
        ));
        assert!(urls_match_same_daemon(
            "http://100.115.136.49:11435",
            "http://100.115.136.49:11435/v1/"
        ));
        assert!(!urls_match_same_daemon(
            "http://127.0.0.1:11435",
            "http://127.0.0.1:11436"
        ));
        assert!(!urls_match_same_daemon(
            "http://127.0.0.1:11435",
            "http://100.115.136.49:11435"
        ));
    }

    #[test]
    fn primary_and_peer_ws_aggregation_deduplicates_hydrates_and_resets_on_switch() {
        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        let (primary_addr, second_primary_addr, _tasks) = rt.block_on(async {
            let peer_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind peer");
            let peer_addr = peer_listener.local_addr().expect("peer addr");

            let bad_peer_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind bad peer");
            let bad_peer_addr = bad_peer_listener.local_addr().expect("bad peer addr");

            let primary_listener = TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind primary");
            let primary_addr = primary_listener.local_addr().expect("primary addr");

            let second_listener = TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind second");
            let second_addr = second_listener.local_addr().expect("second addr");

            let mut base_snap = crate::app::build_demo_live_state()
                .snapshot
                .expect("demo snapshot");
            base_snap.remote_nodes = vec![
                RemoteNodeStatus {
                    checked_at_ms: None, last_success_ms: None, consecutive_failures: 0,
                    name: "NYX".to_string(),
                    url: format!("http://{peer_addr}"),
                    ephemeral: false,
                    dynamic: false,
                    online: true,
                    latency_ms: 4.0,
                    models: vec!["qwen3-coder".to_string()],
                    active_requests: 0,
                    decode_tps: 0.0,
                    error: None,
                },
                RemoteNodeStatus {
                    checked_at_ms: None, last_success_ms: None, consecutive_failures: 0,
                    name: "plain-http-404".to_string(),
                    url: format!("http://{bad_peer_addr}"),
                    ephemeral: false,
                    dynamic: false,
                    online: true,
                    latency_ms: 2.0,
                    models: vec![],
                    active_requests: 0,
                    decode_tps: 0.0,
                    error: None,
                },
                RemoteNodeStatus {
                    checked_at_ms: None, last_success_ms: None, consecutive_failures: 0,
                    name: "colab".to_string(),
                    url: format!("http://{peer_addr}"),
                    ephemeral: true,
                    dynamic: true,
                    online: true,
                    latency_ms: 12.0,
                    models: vec![],
                    active_requests: 0,
                    decode_tps: 0.0,
                    error: None,
                },
                RemoteNodeStatus {
                    checked_at_ms: None, last_success_ms: None, consecutive_failures: 0,
                    name: "self-loop".to_string(),
                    url: format!("http://{primary_addr}/"),
                    ephemeral: false,
                    dynamic: false,
                    online: true,
                    latency_ms: 1.0,
                    models: vec![],
                    active_requests: 0,
                    decode_tps: 0.0,
                    error: None,
                },
            ];
            let primary_snap_body = serde_json::to_string(&base_snap).expect("primary snap");

            let mut second_snap = base_snap.clone();
            second_snap.remote_nodes.clear();
            let second_snap_body = serde_json::to_string(&second_snap).expect("second snap");

            let primary_swarm_state = serde_json::to_string(&SwarmSnapshotResponse {
                orchestrator: SwarmOrchestratorState {
                    name: "Ananke-Orch".to_string(),
                    goal: Some("Unified Hive".to_string()),
                    status: "active".to_string(),
                    active_task: None,
                    detail: None,
                    session_id: None,
                    updated_at_ms: 5000,
                    ..Default::default()
                },
                orchestrators: Vec::new(),
                runs: vec![make_run_summary(
                    "hyd-p1",
                    Some("corr-hyd-dup"),
                    None,
                    "NYX",
                    murmur_core::SwarmPhase::Done,
                    5000,
                )],
                tasks: Vec::new(),
            })
            .expect("primary hive state");

            let peer_swarm_state = serde_json::to_string(&SwarmSnapshotResponse {
                orchestrator: SwarmOrchestratorState {
                    name: "NYX-Orch".to_string(),
                    ..Default::default()
                },
                orchestrators: Vec::new(),
                runs: vec![
                    make_run_summary(
                        "hyd-nyx-dup",
                        Some("corr-hyd-dup"),
                        None,
                        "local",
                        murmur_core::SwarmPhase::Done,
                        5001,
                    ),
                    make_run_summary(
                        "hyd-nyx-direct",
                        Some("corr-hyd-direct"),
                        None,
                        "local",
                        murmur_core::SwarmPhase::Done,
                        5002,
                    ),
                ],
                tasks: Vec::new(),
            })
            .expect("peer hive state");

            let second_swarm_state = serde_json::to_string(&SwarmSnapshotResponse {
                orchestrator: SwarmOrchestratorState {
                    name: "Second-Node-Orch".to_string(),
                    goal: Some("Switched".to_string()),
                    status: "active".to_string(),
                    active_task: None,
                    detail: None,
                    session_id: None,
                    updated_at_ms: 9000,
                    ..Default::default()
                },
                orchestrators: Vec::new(),
                runs: vec![],
                tasks: Vec::new(),
            })
            .expect("second hive state");

            // Plain HTTP 404 server to ensure non-Murmur peers do not break primary UI.
            let t_bad = tokio::spawn(async move {
                loop {
                    let Ok((mut stream, _)) = bad_peer_listener.accept().await else {
                        break;
                    };
                    tokio::spawn(async move {
                        let mut buf = [0u8; 2048];
                        let _ = stream.read(&mut buf).await;
                        let resp = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                        let _ = stream.write_all(resp.as_bytes()).await;
                    });
                }
            });

            // Peer ("NYX") server.
            let t_peer = tokio::spawn(async move {
                loop {
                    let Ok((mut stream, _)) = peer_listener.accept().await else {
                        break;
                    };
                    let peer_swarm_state = peer_swarm_state.clone();
                    tokio::spawn(async move {
                        let mut buf = [0u8; 4096];
                        let Ok(n) = stream.peek(&mut buf).await else {
                            return;
                        };
                        let head = String::from_utf8_lossy(&buf[..n]).into_owned();
                        if head.starts_with("GET /api/v1/stream") {
                            let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else {
                                return;
                            };
                            // Wait briefly so primary WS emits corr-live-proxied first.
                            tokio::time::sleep(Duration::from_millis(120)).await;
                            let dup_ev = StreamEvent::Swarm {
                                event: make_dispatch_event(
                                    "nyx-proxied-local",
                                    Some("corr-live-proxied"),
                                    None,
                                    "local",
                                ),
                            };
                            let direct_ev = StreamEvent::Swarm {
                                event: make_dispatch_event(
                                    "nyx-direct-1",
                                    Some("corr-live-direct"),
                                    None,
                                    "local",
                                ),
                            };
                            for ev in [dup_ev, direct_ev] {
                                let txt = serde_json::to_string(&ev).expect("ser peer ev");
                                if ws.send(Message::Text(txt.into())).await.is_err() {
                                    return;
                                }
                            }
                            tokio::time::sleep(Duration::from_secs(5)).await;
                        } else {
                            let _ = stream.read(&mut buf).await;
                            let body = if head.starts_with("GET /api/v1/swarm/state") {
                                peer_swarm_state
                            } else {
                                "{}".to_string()
                            };
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = stream.write_all(resp.as_bytes()).await;
                        }
                    });
                }
            });

            // Primary server.
            let t_primary = tokio::spawn(async move {
                loop {
                    let Ok((mut stream, _)) = primary_listener.accept().await else {
                        break;
                    };
                    let snap_body = primary_snap_body.clone();
                    let swarm_body = primary_swarm_state.clone();
                    tokio::spawn(async move {
                        let mut buf = [0u8; 4096];
                        let Ok(n) = stream.peek(&mut buf).await else {
                            return;
                        };
                        let head = String::from_utf8_lossy(&buf[..n]).into_owned();
                        if head.starts_with("GET /api/v1/stream") {
                            let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else {
                                return;
                            };
                            let ev = StreamEvent::Swarm {
                                event: make_dispatch_event(
                                    "ananke-proxied-1",
                                    Some("corr-live-proxied"),
                                    None,
                                    "NYX",
                                ),
                            };
                            let txt = serde_json::to_string(&ev).expect("ser primary ev");
                            let _ = ws.send(Message::Text(txt.into())).await;
                            tokio::time::sleep(Duration::from_secs(5)).await;
                        } else {
                            let _ = stream.read(&mut buf).await;
                            let body = if head.starts_with("GET /api/v1/snapshot") {
                                snap_body
                            } else if head.starts_with("GET /api/v1/swarm/state") {
                                swarm_body
                            } else if head.starts_with("GET /api/v1/history") {
                                r#"{"window":"15m","buckets":[]}"#.to_string()
                            } else if head.starts_with("GET /api/v1/benchmarks") {
                                r#"{"benchmarks":[]}"#.to_string()
                            } else if head.starts_with("GET /api/v1/coding-evals") {
                                r#"{"total_records":0,"summaries":[]}"#.to_string()
                            } else if head.starts_with("GET /api/v1/traces/analytics") {
                                r#"{"window":"24h","total_calls":0,"error_calls":0,"error_rate_pct":0.0,"prompt_tokens":0,"completion_tokens":0,"reasoning_tokens":0,"total_tokens":0,"p50_latency_ms":0.0,"p95_latency_ms":0.0,"p50_ttft_ms":0.0,"avg_decode_tps":0.0,"by_node":[],"by_model":[],"series":[],"cloud_savings":[]}"#.to_string()
                            } else if head.starts_with("GET /api/v1/traces") {
                                r#"{"total":0,"limit":100,"offset":0,"spans":[],"facets":{"nodes":[],"models":[],"projects":[]}}"#.to_string()
                            } else {
                                "{}".to_string()
                            };
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = stream.write_all(resp.as_bytes()).await;
                        }
                    });
                }
            });

            // Second primary node for SwitchNode test.
            let t_second = tokio::spawn(async move {
                loop {
                    let Ok((mut stream, _)) = second_listener.accept().await else {
                        break;
                    };
                    let snap_body = second_snap_body.clone();
                    let swarm_body = second_swarm_state.clone();
                    tokio::spawn(async move {
                        let mut buf = [0u8; 4096];
                        let Ok(n) = stream.peek(&mut buf).await else {
                            return;
                        };
                        let head = String::from_utf8_lossy(&buf[..n]).into_owned();
                        if head.starts_with("GET /api/v1/stream") {
                            let Ok(_ws) = tokio_tungstenite::accept_async(stream).await else {
                                return;
                            };
                            tokio::time::sleep(Duration::from_secs(5)).await;
                        } else {
                            let _ = stream.read(&mut buf).await;
                            let body = if head.starts_with("GET /api/v1/snapshot") {
                                snap_body
                            } else if head.starts_with("GET /api/v1/swarm/state") {
                                swarm_body
                            } else if head.starts_with("GET /api/v1/history") {
                                r#"{"window":"15m","buckets":[]}"#.to_string()
                            } else if head.starts_with("GET /api/v1/benchmarks") {
                                r#"{"benchmarks":[]}"#.to_string()
                            } else if head.starts_with("GET /api/v1/coding-evals") {
                                r#"{"total_records":0,"summaries":[]}"#.to_string()
                            } else if head.starts_with("GET /api/v1/traces/analytics") {
                                r#"{"window":"24h","total_calls":0,"error_calls":0,"error_rate_pct":0.0,"prompt_tokens":0,"completion_tokens":0,"reasoning_tokens":0,"total_tokens":0,"p50_latency_ms":0.0,"p95_latency_ms":0.0,"p50_ttft_ms":0.0,"avg_decode_tps":0.0,"by_node":[],"by_model":[],"series":[],"cloud_savings":[]}"#.to_string()
                            } else if head.starts_with("GET /api/v1/traces") {
                                r#"{"total":0,"limit":100,"offset":0,"spans":[],"facets":{"nodes":[],"models":[],"projects":[]}}"#.to_string()
                            } else {
                                "{}".to_string()
                            };
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = stream.write_all(resp.as_bytes()).await;
                        }
                    });
                }
            });

            (primary_addr, second_addr, (t_bad, t_peer, t_primary, t_second))
        });

        let client = DaemonClientHandle::spawn(NodeTarget {
            name: "Ananke".to_string(),
            base_url: format!("http://{primary_addr}"),
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut ready = false;
        while Instant::now() < deadline {
            let st = client.snapshot_state();
            if st.connected
                && st.swarm_orchestrator.name == "Ananke-Orch"
                && st.swarm_connected_peers == vec!["NYX".to_string()]
                && st.swarm_hydrated_runs.len() == 2
                && st.swarm_events.len() == 2
            {
                ready = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }

        let st = client.snapshot_state();
        assert!(
            ready,
            "expected unified primary+peer hive state: orch={}, peers={:?}, hydrated={}, events={:?}",
            st.swarm_orchestrator.name,
            st.swarm_connected_peers,
            st.swarm_hydrated_runs.len(),
            st.swarm_events
        );
        // Exactly one proxied event and one rewritten direct peer event (zero duplicates!).
        assert_eq!(st.swarm_events.len(), 2);
        assert!(st.swarm_events.iter().any(|e| matches!(
            &e.event,
            SwarmEvent::Dispatch { request_id, node, .. }
                if request_id == "ananke-proxied-1" && node == "NYX"
        )));
        assert!(st.swarm_events.iter().any(|e| matches!(
            &e.event,
            SwarmEvent::Dispatch { request_id, node, .. }
                if request_id == "peer:NYX:nyx-direct-1" && node == "NYX"
        )));
        assert!(st
            .swarm_hydrated_runs
            .iter()
            .any(|r| r.request_id == "hyd-p1"));
        assert!(st
            .swarm_hydrated_runs
            .iter()
            .any(|r| r.request_id == "peer:NYX:hyd-nyx-direct" && r.node == "NYX"));
        let prev_gen = st.swarm_hydration_gen;

        // SwitchNode must clear previous Swarm state/peers and hydrate from the new node.
        client.send(ClientCommand::SwitchNode {
            name: "Second".to_string(),
            base_url: format!("http://{second_primary_addr}"),
        });

        let switch_deadline = Instant::now() + Duration::from_secs(5);
        let mut switched = false;
        while Instant::now() < switch_deadline {
            let s2 = client.snapshot_state();
            if s2.connected
                && s2.active_node_name == "Second"
                && s2.swarm_orchestrator.name == "Second-Node-Orch"
                && s2.swarm_hydration_gen > prev_gen
                && s2.swarm_events.is_empty()
                && s2.swarm_hydrated_runs.is_empty()
                && s2.swarm_connected_peers.is_empty()
            {
                switched = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(switched, "SwitchNode did not reset and re-hydrate Swarm state cleanly");
    }

    fn make_replay_span(span_id: &str, started_at_ms: i64) -> LlmSpanSummary {
        LlmSpanSummary {
            span_id: span_id.to_string(),
            trace_id: format!("trace-{span_id}"),
            parent_span_id: None,
            span_name: "chat.completions".to_string(),
            span_kind: "LLM".to_string(),
            project_name: "murmur".to_string(),
            started_at_ms,
            ended_at_ms: started_at_ms + 500,
            latency_ms: 500.0,
            ttft_ms: Some(45.0),
            decode_tps: Some(52.0),
            node: "local".to_string(),
            provider: "unsloth".to_string(),
            model: "qwen3-coder".to_string(),
            asked_model: "qwen3-coder".to_string(),
            status_code: Some(200),
            status_ok: true,
            error_message: None,
            prompt_tokens: 120,
            completion_tokens: 80,
            reasoning_tokens: 0,
            total_tokens: 200,
            has_reasoning: false,
            has_tool_calls: false,
            source: "proxy".to_string(),
            input_preview: "hello".to_string(),
            output_preview: "world".to_string(),
        }
    }

    #[test]
    fn fetch_replay_traces_sorts_ascending_handles_404_and_resets_on_switch() {
        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        let (ok_addr, err_addr, _tasks) = rt.block_on(async {
            let ok_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ok");
            let ok_addr = ok_listener.local_addr().expect("ok addr");

            let err_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind 404");
            let err_addr = err_listener.local_addr().expect("err addr");

            let replay_resp = serde_json::to_string(&TracesListResponse {
                total: 3,
                limit: 250,
                offset: 0,
                spans: vec![
                    make_replay_span("s-late", 3000),
                    make_replay_span("s-early", 1000),
                    make_replay_span("s-mid", 2000),
                ],
                facets: murmur_core::TraceFacets::default(),
            })
            .expect("serialize replay traces");

            let t_ok = tokio::spawn(async move {
                loop {
                    let Ok((mut stream, _)) = ok_listener.accept().await else {
                        break;
                    };
                    let body = replay_resp.clone();
                    tokio::spawn(async move {
                        let mut buf = [0u8; 4096];
                        let Ok(n) = stream.read(&mut buf).await else {
                            return;
                        };
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let first_line = req.lines().next().unwrap_or("");
                        if first_line.starts_with("GET /api/v1/traces?since_ms=12345&limit=250 ") {
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = stream.write_all(resp.as_bytes()).await;
                        } else {
                            let resp = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                            let _ = stream.write_all(resp.as_bytes()).await;
                        }
                    });
                }
            });

            let t_err = tokio::spawn(async move {
                loop {
                    let Ok((mut stream, _)) = err_listener.accept().await else {
                        break;
                    };
                    tokio::spawn(async move {
                        let mut buf = [0u8; 2048];
                        let _ = stream.read(&mut buf).await;
                        let resp =
                            "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                        let _ = stream.write_all(resp.as_bytes()).await;
                    });
                }
            });

            (ok_addr, err_addr, (t_ok, t_err))
        });

        let state = Arc::new(Mutex::new(LiveDataState::default()));
        let seen_primary_corrs = Arc::new(Mutex::new(HashMap::new()));
        let waker: Arc<Mutex<Option<Waker>>> = Arc::new(Mutex::new(None));
        let primary_epoch = Arc::new(AtomicU64::new(1));
        let replay_req_seq = Arc::new(AtomicU64::new(1));
        let ctx = HiveSharedContext {
            http: reqwest::Client::new(),
            primary_epoch: Arc::clone(&primary_epoch),
            replay_req_seq: Arc::clone(&replay_req_seq),
            state: Arc::clone(&state),
            seen_primary_corrs: Arc::clone(&seen_primary_corrs),
            waker: Arc::clone(&waker),
        };

        // 1. Successful fetch sorts chronologically ascending and bumps swarm_replay_gen.
        rt.block_on(fetch_replay_traces_task(
            ctx.clone(),
            format!("http://{ok_addr}"),
            12345,
            1,
            1,
        ));
        {
            let g = state.lock().expect("lock");
            assert!(!g.swarm_replay_loading);
            assert_eq!(g.swarm_replay_gen, 1);
            let ids: Vec<&str> = g.swarm_replay_spans.iter().map(|s| s.span_id.as_str()).collect();
            assert_eq!(ids, vec!["s-early", "s-mid", "s-late"]);
        }

        // 2. 404 clears swarm_replay_loading cleanly without crashing or bumping gen.
        replay_req_seq.store(2, Ordering::Release);
        rt.block_on(fetch_replay_traces_task(
            ctx.clone(),
            format!("http://{err_addr}"),
            12345,
            1,
            2,
        ));
        {
            let g = state.lock().expect("lock");
            assert!(!g.swarm_replay_loading);
            assert_eq!(g.swarm_replay_gen, 1);
            assert_eq!(g.swarm_replay_spans.len(), 3);
        }

        // 3. Stale epoch fetch is ignored.
        primary_epoch.store(2, Ordering::Release);
        replay_req_seq.store(3, Ordering::Release);
        rt.block_on(fetch_replay_traces_task(
            ctx,
            format!("http://{ok_addr}"),
            12345,
            1,
            3,
        ));
        {
            let g = state.lock().expect("lock");
            assert_eq!(g.swarm_replay_gen, 1);
        }

        // 4. reset_for_node clears replay spans, resets loading, and bumps swarm_replay_gen.
        if let Ok(mut g) = state.lock() {
            g.swarm_replay_loading = true;
        }
        reset_for_node(
            &state,
            &seen_primary_corrs,
            &waker,
            "NYX".to_string(),
            "http://100.115.136.49:11435".to_string(),
        );
        {
            let g = state.lock().expect("lock");
            assert!(g.swarm_replay_spans.is_empty());
            assert!(!g.swarm_replay_loading);
            assert_eq!(g.swarm_replay_gen, 2);
        }
    }
}

#[cfg(test)]
mod fleet_snapshot_tests {
    use super::*;

    fn dashboard() -> DashboardSnapshot {
        let mut snapshot = crate::app::build_demo_live_state().snapshot.unwrap();
        snapshot.remote_nodes.truncate(1);
        let node = &mut snapshot.remote_nodes[0];
        node.name = "Worker".into();
        node.url = "https://worker.invalid".into();
        node.online = true;
        node.error = None;
        node.consecutive_failures = 0;
        node.checked_at_ms = Some(100);
        node.last_success_ms = Some(100);
        node.active_requests = 2;
        node.decode_tps = 25.0;
        snapshot
    }

    fn failed(snapshot: &DashboardSnapshot) -> DashboardSnapshot {
        let mut failed = snapshot.clone();
        let node = &mut failed.remote_nodes[0];
        node.online = false;
        node.error = Some("timeout".into());
        node.checked_at_ms = Some(200);
        node.consecutive_failures = 1;
        failed
    }

    fn success(snapshot: &DashboardSnapshot, timestamp: i64) -> DashboardSnapshot {
        let mut latest = snapshot.clone();
        let node = &mut latest.remote_nodes[0];
        node.checked_at_ms = Some(timestamp);
        node.last_success_ms = Some(timestamp);
        latest
    }

    // Match handle_stream_event: the old connection state is still visible on receipt.
    fn receive(live: &mut LiveDataState, snapshot: DashboardSnapshot, at: Instant) {
        live.update_snapshot(snapshot, at);
        live.connected = true;
    }

    #[test]
    fn dashboard_expires_at_ten_seconds_without_recording_a_failed_probe() {
        let t = Instant::now();
        let mut live = LiveDataState::default();
        receive(&mut live, dashboard(), t);
        live.check_freshness(t + Duration::from_millis(9999));
        assert!(live.connected);
        assert!(live.snapshot.as_ref().unwrap().remote_nodes[0].online);

        // The UI ages a clone. The worker still owns the unmodified probe result.
        let mut display = live.clone();
        display.check_freshness(t + Duration::from_secs(10));
        assert!(!display.connected);
        let snap = display.snapshot.unwrap();
        let node = &snap.remote_nodes[0];
        assert!(!node.online);
        assert_eq!(node.health_label(), "Unconfirmed");
        assert_eq!(node.last_success_ms, Some(100));
        assert_eq!(node.consecutive_failures, 0);
        assert_eq!(node.active_requests, 0);
        assert_eq!(node.decode_tps, 0.0);
        assert!(snap.backends.values().all(|backend| !backend.online));
        assert!(snap.local_engines.iter().all(|engine| !engine.online));
        assert!(snap.models.iter().all(|model| {
            model.online == Some(false) && !model.available && !model.backend_online
        }));
        assert!(live.snapshot.as_ref().unwrap().remote_nodes[0].online);
    }

    #[test]
    fn disconnection_expires_the_display_immediately_but_preserves_confirmed_failures() {
        let t = Instant::now();
        let mut live = LiveDataState::default();
        let mut snapshot = dashboard();
        let mut offline = failed(&snapshot).remote_nodes.remove(0);
        offline.name = "Another worker".into();
        offline.consecutive_failures = 2;
        snapshot.remote_nodes.push(offline);
        receive(&mut live, snapshot, t);
        live.connected = false;
        live.check_freshness(t + Duration::from_millis(1));
        let nodes = &live.snapshot.as_ref().unwrap().remote_nodes;
        assert_eq!(nodes[0].health_label(), "Unconfirmed");
        assert_eq!(nodes[1].health_label(), "Offline");
        assert_eq!(nodes[1].error.as_deref(), Some("timeout"));
    }

    #[test]
    fn only_a_new_success_after_a_failed_probe_starts_one_pulse() {
        let t = Instant::now();
        let mut live = LiveDataState::default();
        let baseline = dashboard();
        receive(&mut live, baseline.clone(), t);
        assert!(live.fleet_recovery.is_empty(), "initial connection");
        receive(&mut live, baseline.clone(), t + Duration::from_secs(1));
        receive(&mut live, success(&baseline, 150), t + Duration::from_secs(2));
        assert!(live.fleet_recovery.is_empty(), "routine checks");
        receive(&mut live, failed(&baseline), t + Duration::from_secs(3));
        assert!(live.fleet_recovery.is_empty(), "failure");
        let recovered = t + Duration::from_secs(4);
        let mut healthy = success(&baseline, 300);
        healthy.remote_nodes[0].name = "WORKER".into();
        receive(&mut live, healthy.clone(), recovered);
        assert_eq!(live.fleet_recovery.get("worker"), Some(&recovered));
        receive(&mut live, healthy, recovered + Duration::from_millis(100));
        receive(&mut live, success(&baseline, 400), recovered + Duration::from_millis(699));
        assert_eq!(live.fleet_recovery.get("worker"), Some(&recovered));
        receive(&mut live, success(&baseline, 500), recovered + Duration::from_millis(700));
        assert!(live.fleet_recovery.is_empty(), "no extended or repeated pulse");
    }

    #[test]
    fn missing_or_cached_checks_and_node_replacements_are_not_recoveries() {
        let t = Instant::now();
        let base = dashboard();
        let mut no_success = success(&base, 300);
        no_success.remote_nodes[0].last_success_ms = None;
        let mut mismatched = success(&base, 300);
        mismatched.remote_nodes[0].checked_at_ms = Some(350);
        let mut replaced = success(&base, 300);
        replaced.remote_nodes[0].url = "https://replacement.invalid".into();
        let mut renamed = success(&base, 300);
        renamed.remote_nodes[0].name = "Replacement".into();
        for next in [base.clone(), success(&base, 200), no_success, mismatched, replaced, renamed] {
            let mut live = LiveDataState::default();
            receive(&mut live, failed(&base), t);
            receive(&mut live, next, t + Duration::from_secs(1));
            assert!(live.fleet_recovery.is_empty());
        }
        let mut unprobed = failed(&base);
        unprobed.remote_nodes[0].checked_at_ms = None;
        let mut stale = failed(&base);
        stale.remote_nodes[0].consecutive_failures = 0;
        stale.remote_nodes[0].error = Some("stale".into());
        for previous in [unprobed, stale] {
            let mut live = LiveDataState::default();
            receive(&mut live, previous, t);
            receive(&mut live, success(&base, 300), t + Duration::from_secs(1));
            assert!(live.fleet_recovery.is_empty());
        }
    }

    #[test]
    fn stale_stream_and_reconnect_do_not_bridge_probe_history() {
        let t = Instant::now();
        let base = dashboard();
        for (connected, gap_seconds) in [(true, 10), (false, 1)] {
            let mut live = LiveDataState::default();
            receive(&mut live, failed(&base), t);
            live.connected = connected;
            let resumed = t + Duration::from_secs(gap_seconds);
            receive(&mut live, success(&base, 300), resumed);
            assert!(live.fleet_recovery.is_empty());

            let mut failure = failed(&base);
            failure.remote_nodes[0].checked_at_ms = Some(400);
            failure.remote_nodes[0].last_success_ms = Some(300);
            receive(&mut live, failure, resumed + Duration::from_secs(1));
            let recovered = resumed + Duration::from_secs(2);
            receive(&mut live, success(&base, 500), recovered);
            assert_eq!(live.fleet_recovery.get("worker"), Some(&recovered));
        }
    }

    #[test]
    fn a_replacement_or_reconnection_cannot_inherit_a_recent_pulse() {
        let t = Instant::now();
        let base = dashboard();
        let mut live = LiveDataState::default();
        receive(&mut live, failed(&base), t);
        let recovered = t + Duration::from_secs(1);
        receive(&mut live, success(&base, 300), recovered);
        assert!(live.fleet_recovery.contains_key("worker"));
        let soon = recovered + Duration::from_millis(100);

        let mut reconnecting = live.clone();
        reconnecting.connected = false;
        receive(&mut reconnecting, success(&base, 350), soon);
        assert!(reconnecting.fleet_recovery.is_empty());

        let mut replacement = success(&base, 350);
        replacement.remote_nodes[0].url = "https://replacement.invalid".into();
        receive(&mut live, replacement, soon);
        assert!(live.fleet_recovery.is_empty());
    }
}
