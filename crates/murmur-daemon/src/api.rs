#![forbid(unsafe_code)]

use std::net::SocketAddr;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Instant;

use axum::Router;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, FromRequestParts, Path, Query, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Json, Response};
use axum::routing::{delete, get, post};
use bytes::Bytes;
use murmur_core::{
    AppConfig, AutoConfigureRequest, BackendKind, BenchmarkRecord, BenchmarkRunRequest,
    BenchmarkRunResponse, BenchmarksResponse, CodingEvalAppendResponse, CodingEvalRecord,
    CodingEvalsResponse, DashboardSnapshot, HarnessConnectRequest, HistoryResponse, HistoryWindow,
    LocalEngineStatus, ModelActionRequest, ModelActionResponse, ModelRegistry, ModelType,
    OnboardingStatusResponse, OrchestrateBatchRequest, OrchestrateFileRequest,
    OrchestratorModeResponse, OrchestratorModeUpdateRequest, ProfileSetRequest,
    ProviderTestRequest, ProviderTestResponse, ProvidersResponse, RemoteNode, RemoteProtocol,
    RouteDecision, RoutingScope, SecretActionResponse, SecretSaveRequest, SecretsListResponse,
    StreamEvent, SwarmEvent, SwarmEventIngestRequest, SwarmEventIngestResponse,
    SwarmSnapshotResponse, TaskKind, TraceFilter, TracePruneResponse, append_coding_eval,
    delete_secret_env_var, evaluate_provider_statuses, list_secret_env_keys, save_secret_env_var,
    scan_folder_readiness,
};
use serde::Deserialize;
use tokio::sync::broadcast::error::RecvError;
use tracing::{debug, warn};

use crate::backends::{
    ModelActionErrorKind, backend_base_url, load_model, unload_model,
};
use crate::benchmark::{BenchmarkConfig, run_streaming_benchmark};
use crate::otlp::parse_otlp_traces_http;
use crate::state::{DaemonState, now_epoch, now_epoch_ms};

const DEFAULT_HISTORY_WINDOW: &str = "15m";
const DEFAULT_MAX_POINTS: usize = 300;
const MAX_ALLOWED_POINTS: usize = 2000;
const DEFAULT_BENCH_MAX_TOKENS: u32 = 256;
const DEFAULT_BENCH_PROMPT: &str =
    "Write a concise technical explanation of how KV caching speeds up autoregressive transformer decoding.";
const DEFAULT_IMAGE_BENCH_PROMPT: &str =
    "Minimalist studio photograph of a matte black mechanical keyboard on dark obsidian glass, crisp white rim lighting";

pub fn router() -> Router<Arc<DaemonState>> {
    Router::new()
        .route("/v1/traces", post(ingest_otlp_traces_handler))
        .route("/api/v1/snapshot", get(snapshot_handler))
        .route("/api/v1/history", get(history_handler))
        .route("/api/v1/benchmarks", get(benchmarks_handler))
        .route(
            "/api/v1/coding-evals",
            get(coding_evals_handler).post(append_coding_eval_handler),
        )
        .route("/api/v1/traces", get(list_traces_handler))
        .route("/api/v1/traces/analytics", get(trace_analytics_handler))
        .route("/api/v1/traces/export", get(export_traces_handler))
        .route("/api/v1/traces/prune", delete(prune_traces_handler))
        .route("/api/v1/traces/{trace_id}", get(trace_detail_handler))
        .route("/api/v1/swarm/state", get(swarm_state_handler))
        .route("/api/v1/swarm/lending", get(swarm_lending_handler))
        .route("/api/v1/swarm/events", post(ingest_swarm_event_handler))
        .route("/api/v1/hive/events", post(ingest_swarm_event_handler))
        .route("/api/v1/models/load", post(load_model_handler))
        .route("/api/v1/models/unload", post(unload_model_handler))
        .route("/api/v1/benchmarks/run", post(run_benchmark_handler))
        .route("/api/v1/engines", get(engines_handler))
        .route("/api/v1/providers", get(providers_handler))
        .route("/api/v1/providers/test", post(test_provider_handler))
        .route("/api/v1/providers/nodes", post(save_remote_node_handler))
        .route(
            "/api/v1/providers/nodes/{name}",
            delete(delete_remote_node_handler),
        )
        .route("/api/v1/secrets", get(list_secrets_handler).post(save_secret_handler))
        .route("/api/v1/secrets/{env_key}", delete(delete_secret_handler))
        .route("/api/v1/onboarding", get(onboarding_status_handler))
        .route("/api/v1/onboarding/complete", post(complete_onboarding_handler))
        .route("/api/v1/onboarding/auto-configure", post(auto_configure_handler))
        .route("/api/v1/google/status", get(google_status_handler))
        .route("/api/v1/google/login", post(google_login_handler))
        .route(
            "/api/v1/google/colab/connect",
            post(google_colab_connect_handler),
        )
        .route(
            "/api/v1/google/colab/presets",
            get(google_colab_presets_handler),
        )
        .route(
            "/api/v1/google/colab/launch",
            post(google_colab_launch_handler),
        )
        .route(
            "/api/v1/google/colab/stop",
            post(google_colab_stop_handler),
        )
        .route(
            "/api/v1/orchestrator/mode",
            get(get_orchestrator_mode_handler).post(update_orchestrator_mode_handler),
        )
        .route("/api/v1/orchestrator/route", get(route_orchestrator_handler))
        .route("/api/v1/orchestrator/run", post(run_orchestrate_file_handler))
        .route("/api/v1/orchestrator/batch", post(run_orchestrate_batch_handler))
        .route("/api/v1/orchestrator/jobs", get(list_orchestrate_jobs_handler))
        .route(
            "/api/v1/orchestrator/jobs/wait",
            post(wait_orchestrate_jobs_handler),
        )
        .route(
            "/api/v1/orchestrator/jobs/{id}/cancel",
            post(cancel_orchestrate_job_handler),
        )
        .route(
            "/api/v1/orchestrator/profiles",
            get(list_orch_profiles_handler).post(upsert_orch_profile_handler),
        )
        .route(
            "/api/v1/orchestrator/profiles/{model_key}",
            delete(delete_orch_profile_handler),
        )
        .route("/api/v1/tasks", get(list_tasks_handler).post(create_task_handler))
        .route("/api/v1/tasks/pause-all", post(pause_all_tasks_handler))
        .route("/api/v1/tasks/{id}/action", post(task_action_handler))
        .route("/api/v1/tasks/{id}", delete(delete_task_handler))
        .route("/api/v1/harnesses", get(list_harnesses_handler))
        .route("/api/v1/harnesses/connect", post(connect_harness_handler))
        .route("/api/v1/subscriptions", get(list_subscriptions_handler))
        .route("/api/v1/stream", get(stream_ws_handler))
}

/// Extractor that yields `Some(SocketAddr)` under `into_make_service_with_connect_info`
/// and `None` in in-memory unit tests using `tower::ServiceExt::oneshot`.
pub(crate) struct OptionalPeerAddr(Option<SocketAddr>);

impl<S: Send + Sync> FromRequestParts<S> for OptionalPeerAddr {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let addr = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|ConnectInfo(a)| *a);
        Ok(Self(addr))
    }
}

impl OptionalPeerAddr {
    /// Starting a local agent requires a known loopback peer.
    pub(crate) fn is_loopback(&self) -> bool {
        self.0.is_some_and(|addr| addr.ip().is_loopback())
    }

    /// `true` when the request is known to come from another machine.
    pub(crate) fn is_remote(&self) -> bool {
        self.0.is_some_and(|addr| !addr.ip().is_loopback())
    }
}

/// Returns `true` only when `origin` is `http://` on exactly `localhost`, `127.0.0.1`, or
/// `[::1]` (any port). The host is parsed rather than prefix-matched so that lookalikes such
/// as `http://localhost.example.com` are rejected.
pub(crate) fn is_loopback_origin(origin: &str) -> bool {
    reqwest::Url::parse(origin.trim()).is_ok_and(|url| {
        url.scheme() == "http"
            && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
    })
}

/// Rejects browser requests sent by a page on any non-loopback origin. Requests without an
/// `Origin` header (CLI tools, MCP clients, hooks) are allowed.
pub(crate) fn ensure_no_cross_origin(headers: &HeaderMap) -> Result<(), Response> {
    let Some(origin) = headers.get(header::ORIGIN) else {
        return Ok(());
    };
    let allowed = origin
        .to_str()
        .is_ok_and(|o| o.trim().is_empty() || is_loopback_origin(o));
    if allowed {
        return Ok(());
    }
    Err((
        StatusCode::FORBIDDEN,
        Json(serde_json::json!({
            "ok": false,
            "error": "cross-origin browser requests are not permitted on local admin endpoints"
        })),
    )
        .into_response())
}

/// Security guard for sensitive local-host admin mutations (`secrets`, `onboarding`,
/// `providers/test`): blocks non-loopback peers (even when `host = "0.0.0.0"`) AND rejects
/// cross-origin browser `Origin` headers (CSRF / DNS-rebinding protection).
fn ensure_local_admin_request(
    peer: OptionalPeerAddr,
    headers: &HeaderMap,
) -> Result<(), Response> {
    if peer.is_remote() {
        return Err((
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "ok": false,
                "error": "local admin endpoints are restricted to loopback (127.0.0.1 / ::1)"
            })),
        )
            .into_response());
    }
    ensure_no_cross_origin(headers)
}

#[derive(Debug, Default, Deserialize)]
struct EnginesQuery {
    #[serde(default)]
    force: bool,
}

async fn engines_handler(
    State(state): State<Arc<DaemonState>>,
    Query(query): Query<EnginesQuery>,
) -> Json<Vec<LocalEngineStatus>> {
    let probe = state.prober.probe_all(&state.config, query.force).await;
    Json(probe.build_local_engines_status(&state.config))
}

async fn list_secrets_handler(
    peer: OptionalPeerAddr,
    headers: HeaderMap,
    State(state): State<Arc<DaemonState>>,
) -> Response {
    if let Err(resp) = ensure_local_admin_request(peer, &headers) {
        return resp;
    }
    let keys = list_secret_env_keys(&state.config.secrets_env_path);
    Json(SecretsListResponse {
        path: state.config.secrets_env_path.display().to_string(),
        keys,
    })
    .into_response()
}

async fn save_secret_handler(
    peer: OptionalPeerAddr,
    headers: HeaderMap,
    State(state): State<Arc<DaemonState>>,
    Json(req): Json<SecretSaveRequest>,
) -> Response {
    if let Err(resp) = ensure_local_admin_request(peer, &headers) {
        return resp;
    }
    if murmur_core::validate_env_key(&req.env_key).is_ok()
        && state.config.resolve_env_secret_source(&req.env_key) == Some("env")
        && state.config.resolve_env_secret(&req.env_key)
            .is_some_and(|key| key.expose() != req.value.trim())
    {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({"ok": false, "error": "Environment overrides this key. Choose another key name."})),
        ).into_response();
    }
    match save_secret_env_var(&state.config.secrets_env_path, &req.env_key, &req.value) {
        Ok(()) => {
            state.key_changed(&req.env_key).await;
            Json(SecretActionResponse {
                ok: true,
                env_key: req.env_key.trim().to_string(),
                stored: true,
            })
            .into_response()
        }
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn delete_secret_handler(
    peer: OptionalPeerAddr,
    headers: HeaderMap,
    State(state): State<Arc<DaemonState>>,
    Path(env_key): Path<String>,
) -> Response {
    if let Err(resp) = ensure_local_admin_request(peer, &headers) {
        return resp;
    }
    match delete_secret_env_var(&state.config.secrets_env_path, &env_key) {
        Ok(removed) => {
            state.key_changed(&env_key).await;
            Json(SecretActionResponse {
                ok: true,
                env_key: env_key.trim().to_string(),
                stored: !removed,
            })
            .into_response()
        }
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn test_provider_handler(
    peer: OptionalPeerAddr,
    headers: HeaderMap,
    State(state): State<Arc<DaemonState>>,
    Json(req): Json<ProviderTestRequest>,
) -> Response {
    if let Err(resp) = ensure_local_admin_request(peer, &headers) {
        return resp;
    }
    let raw_url = req.url.trim().trim_end_matches('/');
    let lower = raw_url.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return (
            StatusCode::BAD_REQUEST,
            Json(ProviderTestResponse {
                ok: false,
                latency_ms: 0.0,
                models_count: 0,
                sample_models: Vec::new(),
                error: Some("URL must start with http:// or https://".to_string()),
            }),
        )
            .into_response();
    }

    let node = RemoteNode {
        name: "test".to_string(),
        url: raw_url.to_string(),
        ephemeral: true,
        api_key_env: req.api_key_env.clone(),
        protocol: req.protocol,
    };
    let api_key = req.api_key_override.as_deref()
        .map(str::trim).filter(|s| !s.is_empty())
        .map(murmur_core::SecretString::new)
        .or_else(|| req.api_key_env.as_deref()
            .and_then(|k| crate::google_auth::resolve_node_api_key(&state.config, k)));

    // Use exactly the discovery path and response checks that drive Swarm.
    let started = Instant::now();
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(6),
        crate::backends::probe_single_remote_node(&state.client, &node, api_key.as_ref()),
    ).await.unwrap_or_else(|_| Err("timeout".into()));
    let (models, error) = match result {
        Ok((_, models)) => (models, None),
        Err(reason) => (Vec::new(), Some(reason)),
    };
    Json(ProviderTestResponse {
        ok: error.is_none(),
        latency_ms: (started.elapsed().as_secs_f64() * 1000.0 * 10.0).round() / 10.0,
        models_count: models.len(),
        sample_models: models.into_iter().take(5).collect(),
        error,
    }).into_response()
}

async fn save_remote_node_handler(
    peer: OptionalPeerAddr,
    headers: HeaderMap,
    State(state): State<Arc<DaemonState>>,
    Json(mut node): Json<RemoteNode>,
) -> Response {
    if let Err(resp) = ensure_local_admin_request(peer, &headers) {
        return resp;
    }
    node.name = node.name.trim().to_string();
    node.url = node.url.trim().trim_end_matches('/').to_string();
    if node.name.is_empty() || node.name.contains('/') || node.name.len() > 64 {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "ok": false,
                "error": "node name must be 1..=64 chars without '/'"
            })),
        )
            .into_response();
    }
    let lower_url = node.url.to_ascii_lowercase();
    if !(lower_url.starts_with("http://") || lower_url.starts_with("https://")) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "ok": false,
                "error": "node url must start with http:// or https://"
            })),
        )
            .into_response();
    }
    if let Some(ref env_key) = node.api_key_env {
        let trimmed = env_key.trim();
        if trimmed.is_empty() {
            node.api_key_env = None;
        } else {
            node.api_key_env = Some(trimmed.to_string());
        }
    }

    let node_name = node.name.clone();
    if let Some(ref cfg_path) = state.config_path {
        let failure = || (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"ok": false, "error": "Could not update provider configuration"})),
        ).into_response();
        let Ok(mut disk_cfg) = AppConfig::load_or_default(Some(cfg_path)) else {
            return failure();
        };
        if let Some(existing) = disk_cfg.remote_nodes.iter_mut()
            .find(|n| n.name.eq_ignore_ascii_case(&node.name))
        {
            *existing = node.clone();
        } else {
            disk_cfg.remote_nodes.push(node.clone());
        }
        if let Err(err) = disk_cfg.save(cfg_path) {
            warn!(error = %err, "failed to persist remote node to config.toml");
            return failure();
        }
    }
    state.upsert_remote_node(node);
    state.remote_prober.invalidate().await;

    Json(serde_json::json!({
        "ok": true,
        "name": node_name,
        "saved": true
    }))
    .into_response()
}

async fn delete_remote_node_handler(
    peer: OptionalPeerAddr,
    headers: HeaderMap,
    State(state): State<Arc<DaemonState>>,
    Path(name): Path<String>,
) -> Response {
    if let Err(resp) = ensure_local_admin_request(peer, &headers) {
        return resp;
    }
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "error": "node name required" })),
        )
            .into_response();
    }
    let removed = state.remove_remote_node(trimmed);
    state.remote_prober.invalidate().await;

    if let Some(ref cfg_path) = state.config_path {
        let mut disk_cfg = AppConfig::load_or_default(Some(cfg_path))
            .unwrap_or_else(|_| state.effective_config());
        disk_cfg
            .remote_nodes
            .retain(|n| !n.name.eq_ignore_ascii_case(trimmed));
        if let Err(err) = disk_cfg.save(cfg_path) {
            warn!(error = %err, "failed to persist remote node removal to config.toml");
        }
    }

    Json(serde_json::json!({
        "ok": true,
        "name": trimmed,
        "removed": removed
    }))
    .into_response()
}

async fn onboarding_status_handler(
    State(state): State<Arc<DaemonState>>,
) -> Json<OnboardingStatusResponse> {
    let probe = state.prober.probe_all(&state.config, false).await;
    let engines = probe.build_local_engines_status(&state.config);
    let online_local_engines = engines.iter().filter(|e| e.online).count();
    let cfg = state.effective_config();
    let configured_providers = cfg.effective_remote_nodes().len();
    let swarm = state.swarm_snapshot();
    let detected_orchestrators: Vec<String> = swarm
        .orchestrators
        .into_iter()
        .filter(|o| o.updated_at_ms > 0)
        .map(|o| o.name)
        .collect();
    let setup_completed = cfg.ui.setup_completed;
    let should_show_wizard =
        !setup_completed && online_local_engines == 0 && configured_providers == 0;
    let gateway_base_url = format!("http://127.0.0.1:{}", state.config.port);
    let mcp_url = format!("{gateway_base_url}/mcp");
    Json(OnboardingStatusResponse {
        setup_completed,
        should_show_wizard,
        online_local_engines,
        configured_providers,
        detected_orchestrators,
        gateway_base_url,
        mcp_url,
    })
}

async fn complete_onboarding_handler(
    peer: OptionalPeerAddr,
    headers: HeaderMap,
    State(state): State<Arc<DaemonState>>,
) -> Response {
    if let Err(resp) = ensure_local_admin_request(peer, &headers) {
        return resp;
    }
    state.set_setup_completed(true);
    if let Some(ref cfg_path) = state.config_path {
        let mut cfg = AppConfig::load_or_default(Some(cfg_path))
            .unwrap_or_else(|_| state.effective_config());
        cfg.ui.setup_completed = true;
        if let Err(err) = cfg.save(cfg_path) {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "ok": false, "error": err.to_string() })),
            )
                .into_response();
        }
    }
    Json(serde_json::json!({ "ok": true, "setup_completed": true })).into_response()
}

async fn auto_configure_handler(
    peer: OptionalPeerAddr,
    headers: HeaderMap,
    State(state): State<Arc<DaemonState>>,
    Json(req): Json<AutoConfigureRequest>,
) -> Response {
    if let Err(resp) = ensure_local_admin_request(peer, &headers) {
        return resp;
    }
    let gateway = format!("http://127.0.0.1:{}", state.config.port);
    let resp = crate::onboarding::auto_configure_orchestrator(&req.target, &gateway, req.dry_run);
    let code = if resp.ok {
        StatusCode::OK
    } else {
        StatusCode::BAD_REQUEST
    };
    (code, Json(resp)).into_response()
}

async fn google_status_handler(
    State(state): State<Arc<DaemonState>>,
) -> Json<murmur_core::GoogleCloudStatusResponse> {
    let eff = state.effective_config();
    Json(crate::google_auth::probe_google_cloud_status(&state.client, &eff).await)
}

async fn google_login_handler(
    peer: OptionalPeerAddr,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = ensure_local_admin_request(peer, &headers) {
        return resp;
    }
    let resp = tokio::task::spawn_blocking(crate::google_auth::trigger_gcloud_adc_login)
        .await
        .unwrap_or(murmur_core::GoogleLoginResponse {
            ok: false,
            started: false,
            message: "gcloud login task interrupted".to_string(),
            install_url: None,
        });
    Json(resp).into_response()
}

/// Keeps `~/.local/state/local-orch/nodes.json` in sync if it already tracks the same node
/// so dynamic legacy nodes never shadow a newly connected Colab tunnel URL.
fn sync_dynamic_node_if_present(
    path: &std::path::Path,
    node_name: &str,
    url: &str,
    api_key_env: Option<&str>,
) {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return;
    };
    let Ok(mut val) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return;
    };
    let Some(arr) = val.as_array_mut() else {
        return;
    };
    let mut changed = false;
    for entry in arr.iter_mut() {
        if entry
            .get("name")
            .and_then(|n| n.as_str())
            .is_some_and(|n| n.eq_ignore_ascii_case(node_name))
            && let Some(obj) = entry.as_object_mut()
        {
            obj.insert("url".to_string(), serde_json::Value::String(url.to_string()));
            if let Some(env_name) = api_key_env {
                obj.insert(
                    "api_key_env".to_string(),
                    serde_json::Value::String(env_name.to_string()),
                );
            }
            changed = true;
        }
    }
    if changed && let Ok(pretty) = serde_json::to_string_pretty(&val) {
        let _ = std::fs::write(path, format!("{pretty}\n"));
    }
}

async fn google_colab_connect_handler(
    peer: OptionalPeerAddr,
    headers: HeaderMap,
    State(state): State<Arc<DaemonState>>,
    Json(req): Json<murmur_core::ColabConnectRequest>,
) -> Response {
    if let Err(resp) = ensure_local_admin_request(peer, &headers) {
        return resp;
    }

    let parsed = match crate::google_auth::parse_colab_connect_input(&req.input) {
        Ok(p) => p,
        Err(msg) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(murmur_core::ColabConnectResponse {
                    ok: false,
                    node: "colab".to_string(),
                    url: String::new(),
                    key_saved: false,
                    online: false,
                    models: Vec::new(),
                    latency_ms: 0.0,
                    message: msg,
                }),
            )
                .into_response();
        }
    };

    let node_name = req
        .node_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.contains('/') && s.len() <= 64)
        .unwrap_or("colab")
        .to_string();

    let mut key_saved = false;
    if let Some(ref key_val) = parsed.api_key {
        if let Err(err) = murmur_core::save_secret_env_var(
            &state.config.secrets_env_path,
            crate::google_auth::COLAB_API_KEY_ENV,
            key_val,
        ) {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(murmur_core::ColabConnectResponse {
                    ok: false,
                    node: node_name,
                    url: parsed.url,
                    key_saved: false,
                    online: false,
                    models: Vec::new(),
                    latency_ms: 0.0,
                    message: format!("Could not save Colab API key: {err}"),
                }),
            )
                .into_response();
        }
        key_saved = true;
    }

    let has_existing_key = state
        .config
        .resolve_env_secret(crate::google_auth::COLAB_API_KEY_ENV)
        .is_some();
    let api_key_env = (key_saved || has_existing_key)
        .then(|| crate::google_auth::COLAB_API_KEY_ENV.to_string());

    let node = RemoteNode {
        name: node_name.clone(),
        url: parsed.url.clone(),
        ephemeral: true,
        api_key_env: api_key_env.clone(),
        protocol: RemoteProtocol::OpenAi,
    };

    state.upsert_remote_node(node.clone());
    if let Some(ref cfg_path) = state.config_path {
        let mut disk_cfg = AppConfig::load_or_default(Some(cfg_path))
            .unwrap_or_else(|_| state.effective_config());
        if let Some(existing) = disk_cfg
            .remote_nodes
            .iter_mut()
            .find(|n| n.name.eq_ignore_ascii_case(&node.name))
        {
            *existing = node.clone();
        } else {
            disk_cfg.remote_nodes.push(node.clone());
        }
        if let Err(err) = disk_cfg.save(cfg_path) {
            warn!(error = %err, "failed to persist colab node to config.toml");
        }
    }
    sync_dynamic_node_if_present(
        &state.config.storage.dynamic_nodes_path,
        &node_name,
        &parsed.url,
        api_key_env.as_deref(),
    );

    state.remote_prober.invalidate().await;
    let probe_key = parsed.api_key.as_deref().map(str::to_string).or_else(|| {
        state
            .config
            .resolve_env_secret(crate::google_auth::COLAB_API_KEY_ENV)
            .map(|s| s.expose().to_string())
    });
    let max_attempts = if parsed.url.contains("trycloudflare.com") {
        4
    } else {
        2
    };
    let (online, models, latency_ms, probe_err) = crate::google_auth::probe_colab_endpoint(
        &state.client,
        &parsed.url,
        probe_key.as_deref(),
        max_attempts,
    )
    .await;
    if online {
        state.remote_prober.invalidate().await;
    }

    let message = if online {
        if let Some(first_model) = models.first() {
            format!("Colab online ({first_model}) in {:.0}ms", latency_ms)
        } else {
            format!("Colab online in {:.0}ms", latency_ms)
        }
    } else if let Some(err) = probe_err {
        format!("Saved Colab endpoint, waiting for tunnel ({err}). Click Refresh in ~10s.")
    } else {
        "Saved Colab endpoint; click Refresh once Colab finishes booting.".to_string()
    };

    Json(murmur_core::ColabConnectResponse {
        ok: true,
        node: node_name,
        url: parsed.url,
        key_saved,
        online,
        models,
        latency_ms,
        message,
    })
    .into_response()
}

async fn google_colab_presets_handler() -> Json<murmur_core::ColabPresetsResponse> {
    let cli_installed = tokio::task::spawn_blocking(crate::google_auth::is_colab_cli_installed)
        .await
        .unwrap_or(false);
    Json(murmur_core::ColabPresetsResponse {
        colab_cli_installed: cli_installed,
        install_cmd: crate::google_auth::COLAB_CLI_INSTALL_CMD.to_string(),
        auth_cmd: format!(
            "gcloud auth application-default login --scopes={}",
            crate::google_auth::COLAB_OAUTH_SCOPES
        ),
        presets: crate::google_auth::colab_model_presets(),
    })
}

async fn google_colab_launch_handler(
    peer: OptionalPeerAddr,
    headers: HeaderMap,
    State(state): State<Arc<DaemonState>>,
    Json(req): Json<murmur_core::ColabLaunchRequest>,
) -> Response {
    if let Err(resp) = ensure_local_admin_request(peer, &headers) {
        return resp;
    }
    let port = state.config.port;
    let resp = tokio::task::spawn_blocking(move || {
        crate::google_auth::launch_colab_gpu_headless(&req, port)
    })
    .await
    .unwrap_or_else(|err| murmur_core::ColabLaunchResponse {
        ok: false,
        started: false,
        session: crate::google_auth::DEFAULT_COLAB_SESSION.to_string(),
        gpu: "auto".to_string(),
        model: "auto".to_string(),
        engine: "auto".to_string(),
        tunnel: "ssh".to_string(),
        log_path: None,
        message: format!("Colab launch task panicked: {err}"),
    });
    let status = if resp.ok {
        StatusCode::OK
    } else {
        StatusCode::BAD_REQUEST
    };
    (status, Json(resp)).into_response()
}

async fn google_colab_stop_handler(
    peer: OptionalPeerAddr,
    headers: HeaderMap,
    State(state): State<Arc<DaemonState>>,
    Json(req): Json<murmur_core::ColabStopRequest>,
) -> Response {
    if let Err(resp) = ensure_local_admin_request(peer, &headers) {
        return resp;
    }
    let resp = tokio::task::spawn_blocking(move || {
        crate::google_auth::stop_colab_gpu_headless(req.session.as_deref())
    })
    .await
    .unwrap_or_else(|err| murmur_core::ColabStopResponse {
        ok: false,
        session: crate::google_auth::DEFAULT_COLAB_SESSION.to_string(),
        message: format!("Colab stop task panicked: {err}"),
    });
    state.remote_prober.invalidate().await;
    let status = if resp.ok {
        StatusCode::OK
    } else {
        StatusCode::BAD_REQUEST
    };
    (status, Json(resp)).into_response()
}

async fn providers_handler(State(state): State<Arc<DaemonState>>) -> Json<ProvidersResponse> {
    let gateway_url = format!("http://127.0.0.1:{}", state.config.port);
    let eff_cfg = state.effective_config();
    Json(evaluate_provider_statuses(&eff_cfg, &gateway_url))
}

async fn snapshot_handler(State(state): State<Arc<DaemonState>>) -> Json<DashboardSnapshot> {
    Json(state.current_snapshot().await)
}

async fn swarm_state_handler(State(state): State<Arc<DaemonState>>) -> Json<SwarmSnapshotResponse> {
    Json(state.swarm_snapshot())
}

/// Owner-only detail. Keep names and project grants out of shared snapshots and events.
async fn swarm_lending_handler(
    State(state): State<Arc<DaemonState>>,
    peer: OptionalPeerAddr,
    headers: HeaderMap,
) -> Response {
    let response = if !peer.is_loopback()
        || crate::agents::control::check_page(&axum::http::Method::GET, &headers).is_err()
    {
        StatusCode::FORBIDDEN.into_response()
    } else if state.agents.local.check(&headers).is_err() {
        StatusCode::UNAUTHORIZED.into_response()
    } else {
        match crate::thisbe::lending().await {
            Ok(mut snapshot) => {
                if !snapshot.peers.is_empty() {
                    crate::thisbe::include_offers(&mut snapshot, state.swarm_workspaces()).await;
                }
                Json(snapshot).into_response()
            }
            Err(status) => status.into_response(),
        }
    };
    ([(header::CACHE_CONTROL, "no-store")], response).into_response()
}

async fn ingest_swarm_event_handler(
    State(state): State<Arc<DaemonState>>,
    Json(req): Json<SwarmEventIngestRequest>,
) -> Response {
    let now_ms = now_epoch_ms();
    let fallback_req_id = format!("swarm-ext-{}", state.next_request_id());
    match req.into_event(now_ms, &fallback_req_id) {
        Ok(event) => {
            let kind = event.kind_str().to_string();
            state.record_swarm_event(event);
            (
                StatusCode::OK,
                Json(SwarmEventIngestResponse { ok: true, kind }),
            )
                .into_response()
        }
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "error": err })),
        )
            .into_response(),
    }
}

#[derive(Debug, Deserialize)]
struct HistoryQuery {
    window: Option<String>,
    max_points: Option<usize>,
}

async fn history_handler(
    State(state): State<Arc<DaemonState>>,
    Query(params): Query<HistoryQuery>,
) -> Response {
    let window_str = params
        .window
        .as_deref()
        .unwrap_or(DEFAULT_HISTORY_WINDOW)
        .trim();
    let window = match HistoryWindow::from_str(window_str) {
        Ok(w) => w,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": err.to_string() })),
            )
                .into_response();
        }
    };

    let max_points = params
        .max_points
        .unwrap_or(DEFAULT_MAX_POINTS)
        .clamp(1, MAX_ALLOWED_POINTS);
    let now = now_epoch();

    let buckets = {
        let store = state
            .store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match store.query_window(window, now, max_points) {
            Ok(b) => b,
            Err(err) => {
                warn!(error = %err, "history query failed");
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({ "error": "failed to query telemetry history" })),
                )
                    .into_response();
            }
        }
    };

    Json(HistoryResponse {
        window: window_str.to_string(),
        buckets,
    })
    .into_response()
}

async fn benchmarks_handler(State(state): State<Arc<DaemonState>>) -> Response {
    let benchmarks = {
        let store = state
            .store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match store.list_benchmarks() {
            Ok(list) => list,
            Err(err) => {
                warn!(error = %err, "benchmarks list failed");
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({ "error": "failed to list benchmarks" })),
                )
                    .into_response();
            }
        }
    };
    Json(BenchmarksResponse { benchmarks }).into_response()
}

async fn coding_evals_handler(State(state): State<Arc<DaemonState>>) -> Json<CodingEvalsResponse> {
    Json(state.coding_evals_response())
}

async fn append_coding_eval_handler(
    State(state): State<Arc<DaemonState>>,
    Json(mut record): Json<CodingEvalRecord>,
) -> Response {
    if record.model_id.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "error": "model_id is required" })),
        )
            .into_response();
    }
    if record.ts.trim().is_empty() {
        record.ts = chrono::Utc::now().to_rfc3339();
    }
    if record.task_type.trim().is_empty() {
        record.task_type = "code".to_string();
    }
    if record.attempts == 0 {
        record.attempts = 1;
    }
    if let Err(err) = append_coding_eval(&state.config.storage.coding_evals_path, &record) {
        warn!(error = %err, "failed to append coding eval JSONL record");
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "ok": false, "error": "failed to persist coding eval" })),
        )
            .into_response();
    }
    state.record_coding_eval(&record);
    let refreshed = state.coding_evals_response();
    (
        StatusCode::OK,
        Json(CodingEvalAppendResponse {
            ok: true,
            total_records: refreshed.total_records,
        }),
    )
        .into_response()
}

async fn resolve_target_for_action(
    state: &DaemonState,
    model: &str,
    explicit_backend: Option<BackendKind>,
) -> Result<(BackendKind, String, bool), String> {
    let probe = state.prober.probe_all(&state.config, false).await;
    let is_image = state
        .registry
        .lookup(model)
        .is_some_and(|e| e.model_type == ModelType::Image);
    if let Some(backend) = explicit_backend {
        let backend_state = probe.probes.get(backend);
        let entry_opt = state.registry.lookup(model);
        let target = entry_opt
            .and_then(|e| {
                if is_image {
                    let img_ids: Vec<String> = backend_state
                        .models
                        .iter()
                        .filter(|m| {
                            let ml = m.to_ascii_lowercase();
                            (ml.contains("image") || ml.contains("flux") || ml.contains("sdxl"))
                                && !ml.contains("vl-")
                                && !ml.contains("text-encoder")
                        })
                        .cloned()
                        .collect();
                    ModelRegistry::match_upstream_id(model, &e.folder, &img_ids)
                } else {
                    None
                }
                .or_else(|| {
                    ModelRegistry::match_upstream_id(model, &e.folder, &backend_state.models)
                })
            })
            .or_else(|| ModelRegistry::match_upstream_id(model, model, &backend_state.models))
            .unwrap_or_else(|| {
                if is_image {
                    "Qwen-Image-2.1-Turbo/qwen-image-2.1-turbo-Q8_0".to_string()
                } else {
                    entry_opt
                        .map(|e| e.folder.clone())
                        .unwrap_or_else(|| model.to_string())
                }
            });
        return Ok((backend, target, backend_state.online));
    }

    match state.registry.resolve_route(model, is_image, &probe.probes) {
        RouteDecision::Matched {
            backend,
            target_model,
            backend_online,
            ..
        } => Ok((backend, target_model, backend_online)),
        RouteDecision::NotFound { requested } => Err(format!("Unknown model '{requested}'")),
    }
}

fn infer_quant_from_id(id: &str, backend: BackendKind) -> String {
    let upper = id.to_ascii_uppercase();
    for pat in [
        "UD-Q4_K_XL",
        "UD-Q8_K_XL",
        "UD-IQ4_XS",
        "Q4_K_M",
        "Q4_K_S",
        "Q5_K_M",
        "Q6_K",
        "Q8_0",
        "SQ-96",
        "SQ96",
        "ULTRA",
        "IQ3_S",
        "IQ1_M",
        "BF16",
        "FP16",
        "FP8",
    ] {
        if upper.contains(pat) {
            return pat.to_string();
        }
    }
    match backend {
        BackendKind::Strata => "STRATA".to_string(),
        BackendKind::Ollama => "OLLAMA".to_string(),
        BackendKind::LmStudio => "LMSTUDIO".to_string(),
        BackendKind::Vllm => "VLLM".to_string(),
        BackendKind::Sglang => "SGLANG".to_string(),
        BackendKind::Mlx => "MLX".to_string(),
        BackendKind::LlamaServer | BackendKind::Unsloth => "GGUF".to_string(),
        BackendKind::Remote => "REMOTE".to_string(),
    }
}

async fn load_model_handler(
    State(state): State<Arc<DaemonState>>,
    Json(req): Json<ModelActionRequest>,
) -> Response {
    handle_model_action(state, req, true).await
}

async fn unload_model_handler(
    State(state): State<Arc<DaemonState>>,
    Json(req): Json<ModelActionRequest>,
) -> Response {
    handle_model_action(state, req, false).await
}

async fn handle_model_action(
    state: Arc<DaemonState>,
    req: ModelActionRequest,
    is_load: bool,
) -> Response {
    let (backend, target_model, online) =
        match resolve_target_for_action(&state, &req.model, req.backend).await {
            Ok(resolved) => resolved,
            Err(msg) => {
                return (
                    StatusCode::NOT_FOUND,
                    Json(ModelActionResponse {
                        ok: false,
                        model: req.model,
                        backend: req.backend.unwrap_or(BackendKind::Ollama),
                        message: msg,
                    }),
                )
                    .into_response();
            }
        };

    if !online {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(ModelActionResponse {
                ok: false,
                model: target_model,
                backend,
                message: format!("{backend} backend is offline"),
            }),
        )
            .into_response();
    }

    let result = if is_load {
        load_model(&state.client, &state.config, backend, &target_model).await
    } else {
        unload_model(&state.client, &state.config, backend, &target_model).await
    };

    match result {
        Ok(message) => {
            state.prober.invalidate_backend(backend).await;
            (
                StatusCode::OK,
                Json(ModelActionResponse {
                    ok: true,
                    model: target_model,
                    backend,
                    message,
                }),
            )
                .into_response()
        }
        Err(err) => {
            let status = match err.kind {
                ModelActionErrorKind::Offline => StatusCode::SERVICE_UNAVAILABLE,
                ModelActionErrorKind::Unsupported => StatusCode::NOT_IMPLEMENTED,
                ModelActionErrorKind::Upstream => StatusCode::BAD_GATEWAY,
            };
            (
                status,
                Json(ModelActionResponse {
                    ok: false,
                    model: target_model,
                    backend,
                    message: err.message,
                }),
            )
                .into_response()
        }
    }
}

async fn run_benchmark_handler(
    State(state): State<Arc<DaemonState>>,
    Json(req): Json<BenchmarkRunRequest>,
) -> Response {
    // Support benchmarking online remote/ephemeral models addressed as `<node>/<model>`.
    let eff_cfg = state.effective_config();
    let effective_nodes = eff_cfg.effective_remote_nodes();
    if let Some((prefix, stripped_model)) = req.model.split_once('/')
        && let Some(remote_node) = effective_nodes
            .iter()
            .find(|n| n.name.eq_ignore_ascii_case(prefix.trim()) && !n.url.is_empty())
        && !stripped_model.trim().is_empty()
    {
        let target_model = stripped_model.trim().to_string();
        let node_name = remote_node.name.clone();
        let remote_statuses = state.remote_prober.probe_all(&eff_cfg, false).await;
        let node_online = remote_statuses
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(&node_name))
            .is_some_and(|s| s.online);
        if !node_online {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(serde_json::json!({
                    "ok": false,
                    "error": format!("Remote node '{node_name}' is offline")
                })),
            )
                .into_response();
        }
        let api_key = remote_node
            .api_key_env
            .as_deref()
            .and_then(|k| crate::google_auth::resolve_node_api_key(&state.config, k));
        let max_tokens = req
            .max_tokens
            .unwrap_or(DEFAULT_BENCH_MAX_TOKENS)
            .clamp(1, 4096);
        let engine_name = format!("remote:{node_name}");
        let mut tags = vec![format!("NODE:{}", node_name.to_ascii_uppercase())];
        if remote_node.ephemeral {
            tags.push("EPHEMERAL".to_string());
        }
        let cfg = BenchmarkConfig {
            model: target_model.clone(),
            display_name: format!("{node_name}/{target_model}"),
            backend: BackendKind::Remote,
            engine_override: Some(engine_name.clone()),
            base_url: remote_node.api_base_url(),
            api_key,
            max_tokens,
            prompt: req
                .prompt
                .filter(|p| !p.trim().is_empty())
                .unwrap_or_else(|| DEFAULT_BENCH_PROMPT.to_string()),
            quant: infer_quant_from_id(&target_model, BackendKind::Remote),
            size_gb: 0.0,
            context_tested: max_tokens,
            tags: tags.clone(),
            is_image: false,
        };

        let _ = state.events_tx.send(StreamEvent::BenchmarkProgress {
            model: cfg.display_name.clone(),
            stage: "streaming".to_string(),
            progress: 0.25,
        });
        let _wake_guard = state.wake_lock.acquire_inference().await;
        let fallback_hw = state.latest_hardware.read().await.clone();
        let hw_ref = Arc::clone(&state.latest_hardware);
        let hw_sampler = move || {
            hw_ref
                .try_read()
                .map(|g| g.clone())
                .unwrap_or_else(|_| fallback_hw.clone())
        };
        return match crate::benchmark::run_benchmark_for_node(&state.client, &cfg, Some(remote_node), hw_sampler).await {
            Ok(record) => {
                {
                    let mut store = state
                        .store
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Err(err) = store.upsert_benchmark(&record) {
                        warn!(error = %err, "failed to persist remote benchmark record");
                    } else if let Err(err) =
                        store.export_benchmarks_json(&state.config.storage.benchmarks_path)
                    {
                        warn!(error = %err, "failed to export benchmarks JSON");
                    }
                }
                let _ = state.events_tx.send(StreamEvent::BenchmarkProgress {
                    model: cfg.display_name,
                    stage: "complete".to_string(),
                    progress: 1.0,
                });
                (
                    StatusCode::OK,
                    Json(BenchmarkRunResponse { ok: true, record }),
                )
                    .into_response()
            }
            Err(err) => {
                let _ = state.events_tx.send(StreamEvent::BenchmarkProgress {
                    model: cfg.display_name.clone(),
                    stage: "failed".to_string(),
                    progress: 1.0,
                });
                let record = BenchmarkRecord {
                    engine: engine_name,
                    model_id: target_model,
                    display_name: cfg.display_name,
                    quant: cfg.quant,
                    size_gb: 0.0,
                    context_tested: max_tokens,
                    total_tokens: 0,
                    decode_tok_s: 0.0,
                    prefill_tok_s: 0.0,
                    ttft_ms: 0.0,
                    elapsed_s: 0.0,
                    draft_accept_pct: 0.0,
                    peak_mem_gb: 0.0,
                    avg_power_w: 0.0,
                    tok_per_w: 0.0,
                    joules_per_tok: 0.0,
                    status: "ERROR".to_string(),
                    error: err,
                    tags,
                    last_tested: chrono::Local::now().to_rfc3339(),
                };
                {
                    let mut store = state
                        .store
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Err(store_err) = store.upsert_benchmark(&record) {
                        warn!(error = %store_err, "failed to persist failed remote benchmark record");
                    } else if let Err(export_err) =
                        store.export_benchmarks_json(&state.config.storage.benchmarks_path)
                    {
                        warn!(error = %export_err, "failed to export benchmarks JSON");
                    }
                }
                (
                    StatusCode::BAD_GATEWAY,
                    Json(BenchmarkRunResponse { ok: false, record }),
                )
                    .into_response()
            }
        };
    }

    let (backend, target_model, online) =
        match resolve_target_for_action(&state, &req.model, req.backend).await {
            Ok(resolved) => resolved,
            Err(msg) => {
                return (
                    StatusCode::NOT_FOUND,
                    Json(serde_json::json!({ "ok": false, "error": msg })),
                )
                    .into_response();
            }
        };

    if !online {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({
                "ok": false,
                "error": format!("{backend} backend is offline")
            })),
        )
            .into_response();
    }

    let base_url = backend_base_url(&state.config, backend).to_string();
    let api_key = if backend == BackendKind::Unsloth {
        state.config.resolve_unsloth_api_key()
    } else {
        None
    };

    let probe = state.prober.probe_all(&state.config, false).await;
    let entry_opt = state
        .registry
        .lookup(&req.model)
        .or_else(|| state.registry.lookup(&target_model));
    let is_image = entry_opt.is_some_and(|e| e.model_type == ModelType::Image)
        || target_model.to_ascii_lowercase().contains("qwen-image");
    let display_name = entry_opt
        .map(|e| e.alias.clone())
        .unwrap_or_else(|| req.model.clone());
    let size_gb = entry_opt
        .and_then(|e| {
            state
                .config
                .models_dir
                .as_deref()
                .map(|dir| scan_folder_readiness(dir, &e.folder).size_gb)
        })
        .or_else(|| {
            state.config.models_dir.as_deref().map(|dir| {
                let folder = target_model.split('/').next().unwrap_or(&target_model);
                scan_folder_readiness(dir, folder).size_gb
            })
        })
        .or_else(|| probe.backend_meta(backend).get(&target_model).map(|m| m.size_gb))
        .unwrap_or(0.0);
    let max_tokens = req
        .max_tokens
        .unwrap_or(DEFAULT_BENCH_MAX_TOKENS)
        .clamp(1, 4096);
    let context_tested = probe
        .backend_meta(backend)
        .get(&target_model)
        .and_then(|m| m.context_length)
        .unwrap_or(max_tokens);
    let quant = if is_image {
        "IMAGE-GEN".to_string()
    } else {
        infer_quant_from_id(&target_model, backend)
    };
    let mut tags = Vec::new();
    if backend == BackendKind::Strata {
        tags.push("STRATA".to_string());
    }
    if is_image {
        tags.push("IMAGE-GEN".to_string());
    }

    let cfg = BenchmarkConfig {
        model: target_model.clone(),
        display_name: display_name.clone(),
        backend,
        engine_override: None,
        base_url,
        api_key,
        max_tokens,
        prompt: req
            .prompt
            .filter(|p| !p.trim().is_empty())
            .unwrap_or_else(|| {
                if is_image {
                    DEFAULT_IMAGE_BENCH_PROMPT.to_string()
                } else {
                    DEFAULT_BENCH_PROMPT.to_string()
                }
            }),
        quant: quant.clone(),
        size_gb,
        context_tested,
        tags: tags.clone(),
        is_image,
    };

    let _ = state.events_tx.send(StreamEvent::BenchmarkProgress {
        model: target_model.clone(),
        stage: "starting".to_string(),
        progress: 0.0,
    });

    let _wake_guard = state.wake_lock.acquire_inference().await;
    let _active_guard = state.enter_request(backend, &target_model);

    let fallback_hw = state.latest_hardware.read().await.clone();
    let hw_ref = Arc::clone(&state.latest_hardware);
    let hw_sampler = move || {
        hw_ref
            .try_read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| fallback_hw.clone())
    };

    let _ = state.events_tx.send(StreamEvent::BenchmarkProgress {
        model: target_model.clone(),
        stage: if is_image { "generating" } else { "streaming" }.to_string(),
        progress: 0.25,
    });

    match run_streaming_benchmark(&state.client, &cfg, hw_sampler).await {
        Ok(record) => {
            {
                let mut store = state
                    .store
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Err(err) = store.upsert_benchmark(&record) {
                    warn!(error = %err, "failed to persist benchmark record");
                } else if let Err(err) =
                    store.export_benchmarks_json(&state.config.storage.benchmarks_path)
                {
                    warn!(error = %err, "failed to export benchmarks JSON");
                }
            }
            let _ = state.events_tx.send(StreamEvent::BenchmarkProgress {
                model: target_model,
                stage: "complete".to_string(),
                progress: 1.0,
            });
            (
                StatusCode::OK,
                Json(BenchmarkRunResponse { ok: true, record }),
            )
                .into_response()
        }
        Err(err) => {
            let _ = state.events_tx.send(StreamEvent::BenchmarkProgress {
                model: target_model.clone(),
                stage: "failed".to_string(),
                progress: 1.0,
            });
            let record = BenchmarkRecord {
                engine: backend.to_string(),
                model_id: target_model.clone(),
                display_name,
                quant,
                size_gb,
                context_tested,
                total_tokens: 0,
                decode_tok_s: 0.0,
                prefill_tok_s: 0.0,
                ttft_ms: 0.0,
                elapsed_s: 0.0,
                draft_accept_pct: 0.0,
                peak_mem_gb: 0.0,
                avg_power_w: 0.0,
                tok_per_w: 0.0,
                joules_per_tok: 0.0,
                status: "ERROR".to_string(),
                error: err,
                tags,
                last_tested: chrono::Local::now().to_rfc3339(),
            };
            {
                let mut store = state
                    .store
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Err(store_err) = store.upsert_benchmark(&record) {
                    warn!(error = %store_err, "failed to persist failed benchmark record");
                } else if let Err(export_err) =
                    store.export_benchmarks_json(&state.config.storage.benchmarks_path)
                {
                    warn!(error = %export_err, "failed to export benchmarks JSON");
                }
            }
            (
                StatusCode::BAD_GATEWAY,
                Json(BenchmarkRunResponse { ok: false, record }),
            )
                .into_response()
        }
    }
}

async fn stream_ws_handler(
    ws: WebSocketUpgrade,
    State(state): State<Arc<DaemonState>>,
    peer: OptionalPeerAddr,
    headers: HeaderMap,
) -> Response {
    let local = peer.is_loopback()
        && crate::agents::control::check_page(&axum::http::Method::GET, &headers).is_ok();
    ws.on_upgrade(move |socket| handle_ws_client(socket, state, local))
}

async fn handle_ws_client(mut socket: WebSocket, state: Arc<DaemonState>, local: bool) {
    let mut local_rx = local.then(|| state.local_swarm_tx.subscribe());
    let mut rx = state.events_tx.subscribe();

    let initial = state.current_snapshot().await;
    let initial_event = StreamEvent::Snapshot {
        snapshot: Box::new(initial),
    };
    if let Ok(json) = serde_json::to_string(&initial_event)
        && socket.send(Message::Text(json.into())).await.is_err()
    {
        return;
    }

    loop {
        tokio::select! {
            result = async { local_rx.as_mut().unwrap().recv().await }, if local_rx.is_some() => {
                match result {
                    Ok(event) => {
                        let Ok(json) = serde_json::to_string(&StreamEvent::Swarm { event }) else { continue };
                        if socket.send(Message::Text(json.into())).await.is_err() { break; }
                    }
                    Err(RecvError::Lagged(skipped)) => debug!(skipped, "local swarm stream lagged"),
                    Err(RecvError::Closed) => break,
                }
            }
            ev = rx.recv() => {
                match ev {
                    Ok(StreamEvent::Swarm { .. }) if local => continue,
                    Ok(event) => {
                        let Ok(json) = serde_json::to_string(&event) else {
                            continue;
                        };
                        if socket.send(Message::Text(json.into())).await.is_err() {
                            break;
                        }
                    }
                    Err(RecvError::Lagged(skipped)) => {
                        debug!(skipped, "websocket stream lagged; continuing");
                    }
                    Err(RecvError::Closed) => break,
                }
            }
            incoming = socket.recv() => {
                match incoming {
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(Message::Ping(payload))) => {
                        if socket.send(Message::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(_)) => {}
                    Some(Err(_)) => break,
                }
            }
        }
    }
}

async fn ingest_otlp_traces_handler(
    State(state): State<Arc<DaemonState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok());
    let project_hdr = headers
        .get("x-project-name")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let mut spans = match parse_otlp_traces_http(content_type, &body) {
        Ok(s) => s,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": err })),
            )
                .into_response();
        }
    };

    if let Some(proj) = project_hdr {
        for sp in &mut spans {
            if sp.project_name == "otlp" || sp.project_name.trim().is_empty() {
                sp.project_name = proj.to_string();
            }
        }
    }

    let accepted = spans.len();
    if !spans.is_empty() {
        let swarm_events: Vec<SwarmEvent> = spans
            .iter()
            .flat_map(|span| {
                let orch = state.resolve_otlp_orchestrator(&span.project_name);
                crate::otlp::swarm_events_from_span_with_orch(span, Some(&orch))
            })
            .collect();
        let store = Arc::clone(&state.store);
        let res = tokio::task::spawn_blocking(move || {
            let mut guard = store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.insert_llm_spans_batch(&spans)
        })
        .await;
        match res {
            Ok(Ok(())) => {
                for ev in swarm_events {
                    state.record_swarm_event(ev);
                }
            }
            Ok(Err(err)) => {
                warn!(error = %err, "failed to store ingested OTLP spans");
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({ "error": "failed to persist traces" })),
                )
                    .into_response();
            }
            Err(err) => {
                warn!(error = %err, "trace ingest task join failed");
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({ "error": "trace ingest interrupted" })),
                )
                    .into_response();
            }
        }
    }

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "partialSuccess": {},
            "acceptedSpans": accepted
        })),
    )
        .into_response()
}

#[derive(Debug, Deserialize)]
struct TraceListQuery {
    node: Option<String>,
    model: Option<String>,
    project: Option<String>,
    status: Option<String>,
    q: Option<String>,
    since_ms: Option<i64>,
    min_latency_ms: Option<f64>,
    limit: Option<usize>,
    offset: Option<usize>,
    format: Option<String>,
}

impl TraceListQuery {
    fn into_filter(self) -> (TraceFilter, Option<String>) {
        let fmt = self.format;
        (
            TraceFilter {
                node: self.node,
                model: self.model,
                project: self.project,
                status: self.status,
                q: self.q,
                since_ms: self.since_ms,
                min_latency_ms: self.min_latency_ms,
                limit: self.limit,
                offset: self.offset,
            },
            fmt,
        )
    }
}

async fn list_traces_handler(
    State(state): State<Arc<DaemonState>>,
    Query(query): Query<TraceListQuery>,
) -> Response {
    let (filter, _) = query.into_filter();
    let store = Arc::clone(&state.store);
    let res = tokio::task::spawn_blocking(move || {
        let guard = store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.query_traces(&filter)
    })
    .await;
    match res {
        Ok(Ok(payload)) => Json(payload).into_response(),
        Ok(Err(err)) => {
            warn!(error = %err, "list traces failed");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": "failed to query traces" })),
            )
                .into_response()
        }
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": "trace query interrupted" })),
        )
            .into_response(),
    }
}

async fn trace_detail_handler(
    State(state): State<Arc<DaemonState>>,
    Path(trace_id): Path<String>,
) -> Response {
    let store = Arc::clone(&state.store);
    let res = tokio::task::spawn_blocking(move || {
        let guard = store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.get_trace_detail(&trace_id)
    })
    .await;
    match res {
        Ok(Ok(Some(detail))) => Json(detail).into_response(),
        Ok(Ok(None)) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "trace not found" })),
        )
            .into_response(),
        Ok(Err(err)) => {
            warn!(error = %err, "trace detail query failed");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": "failed to load trace detail" })),
            )
                .into_response()
        }
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": "trace detail interrupted" })),
        )
            .into_response(),
    }
}

#[derive(Debug, Deserialize)]
struct TraceAnalyticsQuery {
    window: Option<String>,
}

async fn trace_analytics_handler(
    State(state): State<Arc<DaemonState>>,
    Query(query): Query<TraceAnalyticsQuery>,
) -> Response {
    let window = query.window.unwrap_or_else(|| "24h".to_string());
    let now_ms = (now_epoch() * 1000.0).round() as i64;
    let store = Arc::clone(&state.store);
    let res = tokio::task::spawn_blocking(move || {
        let guard = store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.query_trace_analytics(&window, now_ms)
    })
    .await;
    match res {
        Ok(Ok(payload)) => Json(payload).into_response(),
        Ok(Err(err)) => {
            warn!(error = %err, "trace analytics query failed");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": "failed to compute trace analytics" })),
            )
                .into_response()
        }
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": "trace analytics interrupted" })),
        )
            .into_response(),
    }
}

async fn export_traces_handler(
    State(state): State<Arc<DaemonState>>,
    Query(query): Query<TraceListQuery>,
) -> Response {
    let (filter, fmt_opt) = query.into_filter();
    let format = fmt_opt.unwrap_or_else(|| "jsonl".to_string());
    let is_csv = format.trim().eq_ignore_ascii_case("csv");
    let store = Arc::clone(&state.store);
    let fmt_c = format.clone();
    let res = tokio::task::spawn_blocking(move || {
        let guard = store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.export_traces(&filter, &fmt_c)
    })
    .await;
    match res {
        Ok(Ok(body)) => {
            let (ct, ext) = if is_csv {
                ("text/csv; charset=utf-8", "csv")
            } else {
                ("application/x-ndjson; charset=utf-8", "jsonl")
            };
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, ct)
                .header(
                    header::CONTENT_DISPOSITION,
                    format!("attachment; filename=\"murmur-traces.{ext}\""),
                )
                .body(axum::body::Body::from(body))
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
        }
        Ok(Err(err)) => {
            warn!(error = %err, "trace export failed");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": "failed to export traces" })),
            )
                .into_response()
        }
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": "trace export interrupted" })),
        )
            .into_response(),
    }
}

#[derive(Debug, Deserialize)]
struct TracePruneQuery {
    retention_days: Option<u32>,
    max_rows: Option<usize>,
}

async fn prune_traces_handler(
    State(state): State<Arc<DaemonState>>,
    Query(query): Query<TracePruneQuery>,
) -> Response {
    let retention_days = query
        .retention_days
        .unwrap_or(state.config.storage.trace_retention_days);
    let max_rows = query
        .max_rows
        .unwrap_or(state.config.storage.trace_max_rows);
    let now_ms = (now_epoch() * 1000.0).round() as i64;
    let store = Arc::clone(&state.store);
    let res = tokio::task::spawn_blocking(move || {
        let mut guard = store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.prune_llm_spans(now_ms, retention_days, max_rows)
    })
    .await;
    match res {
        Ok(Ok(deleted)) => Json(TracePruneResponse { ok: true, deleted }).into_response(),
        Ok(Err(err)) => {
            warn!(error = %err, "trace prune failed");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "ok": false, "error": "failed to prune traces" })),
            )
                .into_response()
        }
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "ok": false, "error": "trace prune interrupted" })),
        )
            .into_response(),
    }
}

#[derive(Debug, Deserialize)]
struct OrchModeQuery {
    workspace: Option<String>,
}

async fn get_orchestrator_mode_handler(
    State(state): State<Arc<DaemonState>>,
    Query(query): Query<OrchModeQuery>,
) -> Response {
    let policy = state.get_workspace_policy(query.workspace.as_deref());
    let all_policies = state.list_workspace_policies();
    Json(OrchestratorModeResponse {
        policy,
        all_policies,
    })
    .into_response()
}

async fn update_orchestrator_mode_handler(
    State(state): State<Arc<DaemonState>>,
    peer: OptionalPeerAddr,
    headers: HeaderMap,
    Json(req): Json<OrchestratorModeUpdateRequest>,
) -> Response {
    if let Err(resp) = ensure_local_admin_request(peer, &headers) {
        return resp;
    }
    let policy = state.update_workspace_policy(&req);
    let all_policies = state.list_workspace_policies();
    Json(OrchestratorModeResponse {
        policy,
        all_policies,
    })
    .into_response()
}

#[derive(Debug, Deserialize)]
struct OrchRouteQuery {
    #[serde(alias = "task")]
    task_type: Option<String>,
    scope: Option<String>,
    node: Option<String>,
    model: Option<String>,
}

async fn route_orchestrator_handler(
    State(state): State<Arc<DaemonState>>,
    Query(query): Query<OrchRouteQuery>,
) -> Response {
    let task_type = query
        .task_type
        .as_deref()
        .and_then(TaskKind::parse)
        .unwrap_or(TaskKind::Code);
    let scope = query
        .scope
        .as_deref()
        .and_then(RoutingScope::parse)
        .unwrap_or(RoutingScope::LocalOnly);
    let resp = crate::orchestrator::worker::recommend_for_state(
        &state,
        task_type,
        scope,
        query.node.as_deref(),
        query.model.as_deref(),
    )
    .await;
    Json(resp).into_response()
}

async fn run_orchestrate_file_handler(
    State(state): State<Arc<DaemonState>>,
    peer: OptionalPeerAddr,
    headers: HeaderMap,
    Json(req): Json<OrchestrateFileRequest>,
) -> Response {
    if let Err(resp) = ensure_local_admin_request(peer, &headers) {
        return resp;
    }
    if req.background {
        let target = req.target.clone();
        let job_id = state.orchestrate_jobs.spawn_file_job(Arc::clone(&state), req);
        let resp = murmur_core::OrchestrateSpawnResponse {
            ok: true,
            background: true,
            job_id: Some(job_id.clone()),
            job_ids: vec![job_id],
            target: Some(target),
            count: 1,
            hint: "POST /api/v1/orchestrator/jobs/wait to await completion.".to_string(),
        };
        return (StatusCode::ACCEPTED, Json(resp)).into_response();
    }
    let resp = crate::orchestrator::worker::run_orchestrate_file(state, req).await;
    let status = if resp.ok {
        StatusCode::OK
    } else {
        StatusCode::UNPROCESSABLE_ENTITY
    };
    (status, Json(resp)).into_response()
}

async fn run_orchestrate_batch_handler(
    State(state): State<Arc<DaemonState>>,
    peer: OptionalPeerAddr,
    headers: HeaderMap,
    Json(req): Json<OrchestrateBatchRequest>,
) -> Response {
    if let Err(resp) = ensure_local_admin_request(peer, &headers) {
        return resp;
    }
    if req.background {
        let job_ids = state
            .orchestrate_jobs
            .spawn_batch_jobs(Arc::clone(&state), req)
            .await;
        let count = job_ids.len();
        let resp = murmur_core::OrchestrateSpawnResponse {
            ok: true,
            background: true,
            job_id: None,
            job_ids,
            target: None,
            count,
            hint: "POST /api/v1/orchestrator/jobs/wait to await completions.".to_string(),
        };
        return (StatusCode::ACCEPTED, Json(resp)).into_response();
    }
    let resp = crate::orchestrator::worker::run_orchestrate_batch(state, req).await;
    Json(resp).into_response()
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct OrchestrateJobsWaitBody {
    job_ids: Vec<String>,
    wait_mode: Option<String>,
    timeout_secs: Option<u64>,
    compact: Option<bool>,
}

async fn list_orchestrate_jobs_handler(
    State(state): State<Arc<DaemonState>>,
    peer: OptionalPeerAddr,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = ensure_local_admin_request(peer, &headers) {
        return resp;
    }
    Json(state.orchestrate_jobs.list(false)).into_response()
}

async fn wait_orchestrate_jobs_handler(
    State(state): State<Arc<DaemonState>>,
    peer: OptionalPeerAddr,
    headers: HeaderMap,
    Json(body): Json<OrchestrateJobsWaitBody>,
) -> Response {
    if let Err(resp) = ensure_local_admin_request(peer, &headers) {
        return resp;
    }
    let wait_all = body
        .wait_mode
        .as_deref()
        .is_some_and(|m| m.eq_ignore_ascii_case("all"));
    let compact = body.compact.unwrap_or(false);
    let resp = state
        .orchestrate_jobs
        .wait(&body.job_ids, wait_all, body.timeout_secs, compact)
        .await;
    Json(resp).into_response()
}

async fn cancel_orchestrate_job_handler(
    State(state): State<Arc<DaemonState>>,
    peer: OptionalPeerAddr,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if let Err(resp) = ensure_local_admin_request(peer, &headers) {
        return resp;
    }
    Json(state.orchestrate_jobs.cancel(&[id], false)).into_response()
}

async fn list_orch_profiles_handler(State(state): State<Arc<DaemonState>>) -> Response {
    Json(serde_json::json!({ "profiles": state.list_orch_profiles() })).into_response()
}

async fn upsert_orch_profile_handler(
    State(state): State<Arc<DaemonState>>,
    peer: OptionalPeerAddr,
    headers: HeaderMap,
    Json(req): Json<ProfileSetRequest>,
) -> Response {
    if let Err(resp) = ensure_local_admin_request(peer, &headers) {
        return resp;
    }
    if req.model_key.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "error": "model_key is required" })),
        )
            .into_response();
    }
    let profile = state.upsert_orch_profile(&req);
    Json(serde_json::json!({ "ok": true, "profile": profile })).into_response()
}

async fn delete_orch_profile_handler(
    State(state): State<Arc<DaemonState>>,
    peer: OptionalPeerAddr,
    headers: HeaderMap,
    Path(model_key): Path<String>,
) -> Response {
    if let Err(resp) = ensure_local_admin_request(peer, &headers) {
        return resp;
    }
    let deleted = state.delete_orch_profile(&model_key);
    Json(serde_json::json!({ "ok": deleted, "model_key": model_key })).into_response()
}

async fn list_harnesses_handler(State(state): State<Arc<DaemonState>>) -> Response {
    let harnesses = crate::harness_connect::detect_harnesses(state.config.port);
    Json(serde_json::json!({ "harnesses": harnesses })).into_response()
}

async fn connect_harness_handler(
    State(state): State<Arc<DaemonState>>,
    peer: OptionalPeerAddr,
    headers: HeaderMap,
    Json(req): Json<HarnessConnectRequest>,
) -> Response {
    if let Err(resp) = ensure_local_admin_request(peer, &headers) {
        return resp;
    }
    let resp = crate::harness_connect::connect_harness(&req, state.config.port);
    Json(resp).into_response()
}

async fn list_subscriptions_handler() -> Response {
    let bridges = crate::cli_bridge::probe_subscription_bridges();
    Json(serde_json::json!({ "subscriptions": bridges })).into_response()
}

async fn list_tasks_handler(State(state): State<Arc<DaemonState>>) -> Response {
    let resp = murmur_core::TasksListResponse {
        global_paused: state.tasks_global_paused(),
        tasks: state.list_all_tasks(),
    };
    Json(resp).into_response()
}

async fn create_task_handler(
    State(state): State<Arc<DaemonState>>,
    peer: OptionalPeerAddr,
    headers: HeaderMap,
    Json(req): Json<murmur_core::ScheduleTaskRequest>,
) -> Response {
    if let Err(resp) = ensure_local_admin_request(peer, &headers) {
        return resp;
    }
    let name = req.name.trim();
    if name.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(murmur_core::TaskActionResponse {
                ok: false,
                task: None,
                message: "name is required".to_string(),
            }),
        )
            .into_response();
    }
    let now_ms = crate::state::now_epoch_ms();
    let orchestrator = req
        .orchestrator
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| state.recent_active_orchestrator(30 * 60 * 1_000))
        .unwrap_or_else(|| "Murmur".to_string());
    let next_run_at_ms = match crate::task_runner::initial_run_ms(
        req.trigger_kind, req.cron_expr.as_deref(), req.delay_secs, now_ms,
    ) {
        Ok(at) => Some(at),
        Err(message) => return (StatusCode::BAD_REQUEST, Json(murmur_core::TaskActionResponse {
            ok: false, task: None, message,
        })).into_response(),
    };
    let rec = murmur_core::ScheduledTaskRecord {
        id: format!("task-{}-{}", now_ms, state.next_request_id()),
        name: murmur_core::truncate_utf8(name, 120),
        orchestrator,
        workspace: req.workspace,
        parent_request_id: req.parent_request_id,
        trigger_kind: req.trigger_kind,
        action_kind: req.action_kind,
        state: murmur_core::TaskOrbState::Armed,
        is_external: false,
        vendor_task_id: None,
        ephemeral_oneshot: req
            .ephemeral_oneshot
            .unwrap_or(req.trigger_kind == murmur_core::TaskTriggerKind::OneShot),
        cron_expr: req.cron_expr,
        check_cmd: req.check_cmd,
        check_match_pattern: req.check_match_pattern,
        command: req.command,
        prompt: req.prompt,
        model: req.model,
        target_file: req.target_file,
        timeout_secs: req.timeout_secs.unwrap_or(60),
        next_run_at_ms,
        last_run_at_ms: None,
        run_count: 0,
        last_ok: None,
        last_output: String::new(),
        created_at_ms: now_ms,
        updated_at_ms: now_ms,
    };
    state.upsert_scheduled_task(&rec, true);
    Json(murmur_core::TaskActionResponse {
        ok: true,
        task: Some(rec),
        message: "scheduled task created".to_string(),
    })
    .into_response()
}

async fn pause_all_tasks_handler(
    State(state): State<Arc<DaemonState>>,
    peer: OptionalPeerAddr,
    headers: HeaderMap,
    Json(body): Json<serde_json::Value>,
) -> Response {
    if let Err(resp) = ensure_local_admin_request(peer, &headers) {
        return resp;
    }
    let paused = body
        .get("paused")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    state.set_tasks_global_paused(paused);
    Json(murmur_core::TasksListResponse {
        global_paused: state.tasks_global_paused(),
        tasks: state.list_all_tasks(),
    })
    .into_response()
}

async fn task_action_handler(
    State(state): State<Arc<DaemonState>>,
    peer: OptionalPeerAddr,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<murmur_core::TaskActionRequest>,
) -> Response {
    if let Err(resp) = ensure_local_admin_request(peer, &headers) {
        return resp;
    }
    let action = req.action.trim().to_ascii_lowercase();
    if action == "delete" {
        let deleted = state.delete_task(&id);
        return Json(murmur_core::TaskActionResponse {
            ok: deleted,
            task: None,
            message: if deleted {
                "task deleted".to_string()
            } else {
                format!("task not found: {id}")
            },
        })
        .into_response();
    }
    match action.as_str() {
        "run_now" => match crate::task_runner::execute_task_now(Arc::clone(&state), &id).await {
            Ok(updated) => Json(murmur_core::TaskActionResponse {
                ok: updated.last_ok.unwrap_or(true),
                task: Some(updated),
                message: "executed".to_string(),
            })
            .into_response(),
            Err(err) => (
                if err == "task not found" { StatusCode::NOT_FOUND } else { StatusCode::CONFLICT },
                Json(murmur_core::TaskActionResponse {
                    ok: false,
                    task: None,
                    message: err,
                }),
            )
                .into_response(),
        },
        "pause" | "resume" | "kill" => {
            let next = match action.as_str() {
                "pause" => murmur_core::TaskOrbState::Paused,
                "resume" => murmur_core::TaskOrbState::Armed,
                _ => murmur_core::TaskOrbState::Killed,
            };
            let Some(task) = state.set_task_state(&id, next) else {
                return (StatusCode::NOT_FOUND, Json(murmur_core::TaskActionResponse {
                    ok: false, task: None, message: format!("task not found: {id}"),
                })).into_response();
            };
            Json(murmur_core::TaskActionResponse {
                ok: true,
                task: Some(task),
                message: format!("task {action}d"),
            })
            .into_response()
        }
        other => (
            StatusCode::BAD_REQUEST,
            Json(murmur_core::TaskActionResponse {
                ok: false,
                task: None,
                message: format!("unsupported action: {other}"),
            }),
        )
            .into_response(),
    }
}

async fn delete_task_handler(
    State(state): State<Arc<DaemonState>>,
    peer: OptionalPeerAddr,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if let Err(resp) = ensure_local_admin_request(peer, &headers) {
        return resp;
    }
    let deleted = state.delete_task(&id);
    Json(murmur_core::TaskActionResponse {
        ok: deleted,
        task: None,
        message: if deleted {
            "task deleted".to_string()
        } else {
            format!("task not found: {id}")
        },
    })
    .into_response()
}

#[cfg(test)]
mod origin_guard_tests {
    use super::*;
    use axum::http::HeaderValue;

    fn check(origin: &[u8]) -> bool {
        let mut headers = HeaderMap::new();
        headers.insert(header::ORIGIN, HeaderValue::from_bytes(origin).unwrap());
        ensure_no_cross_origin(&headers).is_ok()
    }

    #[test]
    fn loopback_origins_and_missing_origin_are_allowed() {
        assert!(ensure_no_cross_origin(&HeaderMap::new()).is_ok());
        for origin in [
            "http://localhost",
            "http://localhost:3000",
            "HTTP://LOCALHOST:3000",
            "http://127.0.0.1:11435",
            "http://[::1]:11435",
        ] {
            assert!(check(origin.as_bytes()), "should allow {origin}");
        }
    }

    #[test]
    fn foreign_lookalike_and_malformed_origins_are_rejected() {
        for origin in [
            "https://evil.example",
            "http://localhost.evil.example",
            "http://localhostevil.example",
            "http://127.0.0.1.evil.example",
            "http://localhost@evil.example",
            "http://[::1].evil.example",
            "http://192.168.1.10:11435",
            "null",
            "localhost",
        ] {
            assert!(!check(origin.as_bytes()), "should reject {origin}");
        }
        assert!(!check(b"http://localhost\xff"));
    }
}
