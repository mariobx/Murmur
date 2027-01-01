#![forbid(unsafe_code)]

mod private;
mod borrow;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, FromRequestParts, OriginalUri, Query, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Json, Response};
use axum::routing::{get, post};
use bytes::Bytes;
use futures_util::StreamExt;
use murmur_core::{
    AliasEntryInfo, AliasesResponse, BackendHealth, BackendKind, HealthResponse, MURMUR_HDR_AGENT,
    MURMUR_HDR_ATTEMPT, MURMUR_HDR_CORRELATION, MURMUR_HDR_GOAL, MURMUR_HDR_ORCHESTRATOR,
    MURMUR_HDR_PARENT, MURMUR_HDR_REASON, MURMUR_HDR_SESSION, MURMUR_HDR_TASK,
    MURMUR_HDR_WORKSPACE, ModelsListResponse, OpenAiErrorBody, OpenAiErrorResponse, RemoteNode,
    RemoteProtocol, RouteDecision, SwarmEvent, SwarmTokenKind, compose_orchestrator_id,
    scan_folder_readiness, truncate_utf8,
};
use serde::Deserialize;
use serde_json::Value;
use tracing::{debug, warn};

use crate::backends::{REMOTE_PROBE_HEADER, backend_base_url, build_remote_unified_models};
use crate::otlp::{LlmTraceCollector, parse_incoming_trace_context, split_inline_think};
use crate::state::{ActiveRequestGuard, DaemonState, now_epoch, now_epoch_ms};
use crate::wakelock::InferenceGuard;

const MAX_SSE_LINE_BYTES: usize = 64 * 1024;
const MAX_NON_STREAM_PEEK_BYTES: usize = 256 * 1024;
const HIVE_PROMPT_PREVIEW_BYTES: usize = 4096;
const HIVE_SYSTEM_PREVIEW_BYTES: usize = 1024;
const HIVE_TOKEN_CHUNK_BYTES: usize = 4096;
const HIVE_ERROR_PREVIEW_BYTES: usize = 1024;

pub fn router() -> Router<Arc<DaemonState>> {
    Router::new()
        .route("/health", get(health_handler))
        .route("/api/health", get(health_handler))
        .route("/v1/models", get(models_handler))
        .route("/models", get(models_handler))
        .route("/api/aliases", get(aliases_handler))
        .route("/v1/aliases", get(aliases_handler))
        .route("/v1/chat/completions", post(proxy_chat_completions))
        .route("/v1/completions", post(proxy_completions))
        .route("/v1/embeddings", post(proxy_embeddings))
        .route("/v1/images/generations", post(proxy_images_generations))
        .route(
            "/v1/messages",
            post(crate::sdk_bridge::anthropic_messages_handler),
        )
        .route(
            "/v1/responses",
            post(crate::sdk_bridge::openai_responses_handler),
        )
        .route(
            "/v1beta/models/{*model_action}",
            post(crate::sdk_bridge::gemini_models_handler),
        )
}

async fn health_handler(State(state): State<Arc<DaemonState>>) -> Json<Value> {
    let probe = state.prober.probe_all(&state.config, false).await;
    let backends = probe.backend_health_map(&state.config);
    let mut health = serde_json::json!(HealthResponse {
        status: "ok".to_string(),
        provider: "local".to_string(),
        backends,
        aliases_count: state.registry.entries().len(),
    });
    health["private_requests"] = Value::from(1);
    Json(health)
}

#[derive(Debug, Default, Deserialize)]
struct ModelsQuery {
    #[serde(default)]
    local_only: bool,
}

async fn models_handler(
    State(state): State<Arc<DaemonState>>,
    headers: HeaderMap,
    Query(query): Query<ModelsQuery>,
) -> Json<Value> {
    let local_only = query.local_only || headers.contains_key(REMOTE_PROBE_HEADER);
    let eff_cfg = state.effective_config();
    let (probe, remote_nodes) = if local_only {
        (state.prober.probe_all(&state.config, false).await, Vec::new())
    } else {
        tokio::join!(
            state.prober.probe_all(&state.config, false),
            state.remote_prober.probe_all(&eff_cfg, false),
        )
    };
    let mut backends = probe.backend_health_map(&state.config);
    for rnode in &remote_nodes {
        backends.insert(
            format!("remote:{}", rnode.name),
            BackendHealth {
                online: rnode.online,
                models: rnode.models.len(),
                url: Some(rnode.url.clone()),
            },
        );
    }
    let now = now_epoch() as i64;
    let mut data = state.registry.build_unified_model_list(
        state.config.models_dir.as_deref(),
        &probe.probes,
        now,
    );
    data.extend(build_remote_unified_models(&remote_nodes, now));
    let mut list = serde_json::json!(ModelsListResponse {
        object: "list".to_string(),
        data,
        backends,
    });
    if let Some(rows) = list["data"].as_array_mut() {
        for row in rows {
            let owned = row["id"].as_str().and_then(|id| private::own_backend(&state, &probe.probes, id))
                .is_some_and(|kind| row["backend"] == serde_json::json!(kind));
            row["place"] = Value::from(if owned { "own" } else { "hosted" });
        }
    }
    Json(list)
}

async fn aliases_handler(State(state): State<Arc<DaemonState>>) -> Json<AliasesResponse> {
    let aliases = state
        .registry
        .entries()
        .iter()
        .map(|entry| {
            let (ready, size_gb) = state
                .config
                .models_dir
                .as_deref()
                .map(|dir| {
                    let r = scan_folder_readiness(dir, &entry.folder);
                    (r.ready, r.size_gb)
                })
                .unwrap_or((false, 0.0));
            AliasEntryInfo {
                alias: entry.alias.clone(),
                backend: entry.backend,
                folder: entry.folder.clone(),
                extra_aliases: entry.extra_aliases.clone(),
                description: entry.description.clone(),
                ready,
                size_gb,
            }
        })
        .collect();
    Json(AliasesResponse { aliases })
}

pub struct OptionalClientIp(pub(crate) Option<SocketAddr>);

impl<S: Send + Sync> FromRequestParts<S> for OptionalClientIp {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let addr = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|ci| ci.0);
        Ok(Self(addr))
    }
}

pub(crate) fn format_stream_label(
    model: &str,
    req_seq: u64,
    client_ip: Option<SocketAddr>,
) -> String {
    let short = model.split('/').next().unwrap_or(model);
    let short = short.chars().take(14).collect::<String>();
    match client_ip.map(|a| a.ip()) {
        Some(ip) if !ip.is_loopback() => {
            let ip_s = ip.to_string();
            let tail = ip_s.rsplit('.').next().unwrap_or(&ip_s);
            format!("{short} · #{req_seq} (.{tail})")
        }
        _ => format!("{short} · #{req_seq}"),
    }
}

async fn proxy_chat_completions(
    state: State<Arc<DaemonState>>,
    OptionalClientIp(client_ip): OptionalClientIp,
    headers: HeaderMap,
    uri: OriginalUri,
    body: Bytes,
) -> Response {
    proxy_openai_request(
        state.0,
        "/v1/chat/completions",
        false,
        client_ip,
        headers,
        uri,
        body,
    )
    .await
}

async fn proxy_completions(
    state: State<Arc<DaemonState>>,
    OptionalClientIp(client_ip): OptionalClientIp,
    headers: HeaderMap,
    uri: OriginalUri,
    body: Bytes,
) -> Response {
    proxy_openai_request(
        state.0,
        "/v1/completions",
        false,
        client_ip,
        headers,
        uri,
        body,
    )
    .await
}

async fn proxy_embeddings(
    state: State<Arc<DaemonState>>,
    OptionalClientIp(client_ip): OptionalClientIp,
    headers: HeaderMap,
    uri: OriginalUri,
    body: Bytes,
) -> Response {
    proxy_openai_request(
        state.0,
        "/v1/embeddings",
        false,
        client_ip,
        headers,
        uri,
        body,
    )
    .await
}

async fn proxy_images_generations(
    state: State<Arc<DaemonState>>,
    OptionalClientIp(client_ip): OptionalClientIp,
    headers: HeaderMap,
    uri: OriginalUri,
    body: Bytes,
) -> Response {
    proxy_openai_request(
        state.0,
        "/v1/images/generations",
        true,
        client_ip,
        headers,
        uri,
        body,
    )
    .await
}

pub(crate) fn is_hop_by_hop(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "host"
            | "content-length"
            | "connection"
            | "transfer-encoding"
            | "keep-alive"
            | "upgrade"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailers"
    )
}

fn invalid_json_response(message: impl Into<String>) -> Response {
    let body = OpenAiErrorResponse {
        error: OpenAiErrorBody {
            message: message.into(),
            error_type: "invalid_request_error".to_string(),
            param: None,
            code: Some("invalid_json".to_string()),
        },
    };
    (StatusCode::BAD_REQUEST, Json(body)).into_response()
}

pub(crate) fn resolve_remote_node<'a>(
    remote_nodes: &'a [RemoteNode],
    asked_model: &'a str,
) -> Option<(&'a RemoteNode, &'a str)> {
    let (prefix, rest) = asked_model.split_once('/')?;
    let prefix = prefix.trim();
    let rest = rest.trim();
    if prefix.is_empty() || rest.is_empty() {
        return None;
    }
    let node = remote_nodes
        .iter()
        .find(|n| !n.url.is_empty() && n.name.eq_ignore_ascii_case(prefix))?;
    Some((node, rest))
}

enum ProxyTarget {
    Local {
        backend: BackendKind,
        target_model: String,
        base_url: String,
    },
    Remote {
        node: RemoteNode,
        target_model: String,
    },
}

pub(crate) fn header_str(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|v| std::str::from_utf8(v.as_bytes()).ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn header_str_any(headers: &HeaderMap, primary: &str, legacy: &str) -> Option<String> {
    header_str(headers, primary).or_else(|| header_str(headers, legacy))
}

/// Legacy `local-orchestrator` scripts used `"Antigravity · local-orch"` / `"Antigravity - local-orch"`
/// as a static fallback without knowing the workspace folder. Treat that sentinel as unattributed
/// when no workspace header is supplied so smart correlation attaches it to the real project Core.
fn is_legacy_generic_hive_orchestrator(raw: &str) -> bool {
    let norm: String = raw
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    matches!(
        norm.as_str(),
        "antigravitylocalorch" | "localorch" | "hivemind"
    )
}

/// Sanitizes an arbitrary UTF-8 string into a strictly printable ASCII HTTP `HeaderValue`
/// (`0x20..=0x7E`, single-line, collapsed whitespace, capped at `max_len` bytes).
///
/// Common Unicode punctuation (`·`, `–`, `—`, curly quotes, `…`, `→`) is transliterated to
/// readable ASCII so peer Murmur daemons (e.g. `NYX`) reconstruct `"Antigravity · Workspace"`
/// cleanly and `reqwest` NEVER fails with a `builder error` (502) on non-ASCII bytes.
pub(crate) fn sanitize_ascii_header_value(raw: &str, max_len: usize) -> Option<HeaderValue> {
    if max_len == 0 {
        return None;
    }
    let mut buf = String::with_capacity(raw.len().min(max_len));
    let mut prev_space = true;

    let push_ascii = |out: &mut String, prev_sp: &mut bool, s: &str| {
        for b in s.bytes() {
            if out.len() >= max_len {
                break;
            }
            if b == b' ' {
                if !*prev_sp {
                    out.push(' ');
                    *prev_sp = true;
                }
            } else if (0x21..=0x7E).contains(&b) {
                out.push(b as char);
                *prev_sp = false;
            }
        }
    };

    for ch in raw.chars() {
        if buf.len() >= max_len {
            break;
        }
        match ch {
            '\u{00B7}' | '\u{2013}' | '\u{2014}' | '\u{2212}' => {
                push_ascii(&mut buf, &mut prev_space, "-");
            }
            '\u{2018}' | '\u{2019}' => push_ascii(&mut buf, &mut prev_space, "'"),
            '\u{201C}' | '\u{201D}' => push_ascii(&mut buf, &mut prev_space, "\""),
            '\u{2026}' => push_ascii(&mut buf, &mut prev_space, "..."),
            '\u{2192}' => push_ascii(&mut buf, &mut prev_space, "->"),
            '\r' | '\n' | '\t' | ' ' => push_ascii(&mut buf, &mut prev_space, " "),
            c if c.is_ascii() && (0x21..=0x7E).contains(&(c as u32)) => {
                buf.push(c);
                prev_space = false;
            }
            _ => {}
        }
    }

    let trimmed = buf.trim();
    if trimmed.is_empty() {
        return None;
    }
    HeaderValue::from_str(trimmed).ok()
}

pub(crate) fn with_sanitized_header(
    req: reqwest::RequestBuilder,
    name: HeaderName,
    raw: &str,
    max_len: usize,
) -> reqwest::RequestBuilder {
    if let Some(val) = sanitize_ascii_header_value(raw, max_len) {
        req.header(name, val)
    } else {
        req
    }
}

fn explicit_orchestrator_header(headers: &HeaderMap, has_workspace: bool) -> Option<String> {
    if let Some(primary) = header_str(headers, MURMUR_HDR_ORCHESTRATOR) {
        if !has_workspace && is_legacy_generic_hive_orchestrator(&primary) {
            return None;
        }
        return Some(primary);
    }
    if let Some(legacy) = header_str(headers, "x-hive-orchestrator") {
        if !has_workspace && is_legacy_generic_hive_orchestrator(&legacy) {
            return None;
        }
        return Some(legacy);
    }
    None
}

fn infer_orchestrator(headers: &HeaderMap, client_ip: Option<SocketAddr>) -> String {
    let has_ws = header_str_any(headers, MURMUR_HDR_WORKSPACE, "x-hive-workspace").is_some();
    if let Some(explicit) = explicit_orchestrator_header(headers, has_ws) {
        return truncate_utf8(&explicit, 128);
    }
    if let Some(ua) = header_str(headers, "user-agent") {
        let ua_l = ua.to_ascii_lowercase();
        if ua_l.contains("dspy") {
            return "DSPy".to_string();
        }
        if ua_l.contains("litellm") {
            return "LiteLLM".to_string();
        }
        if ua_l.contains("langchain") {
            return "LangChain".to_string();
        }
        if ua_l.contains("python-urllib")
            || ua_l.contains("python-httpx")
            || ua_l.contains("python-requests")
            || ua_l.contains("openai/python")
        {
            return "Local Client".to_string();
        }
        if ua_l.contains("curl") {
            return "curl".to_string();
        }
        if ua_l.contains("claude") {
            return "Claude Code".to_string();
        }
        if ua_l.contains("anthropic") {
            return "Anthropic SDK".to_string();
        }
        if ua_l.contains("google-genai") {
            return "Google GenAI".to_string();
        }
        if ua_l.contains("codex") {
            return "Codex".to_string();
        }
        if ua_l.contains("hermes") {
            return "Hermes".to_string();
        }
        if ua_l.contains("antigravity") {
            return "Antigravity".to_string();
        }
    }
    if let Some(addr) = client_ip {
        let ip = addr.ip();
        if !ip.is_loopback() {
            return ip.to_string();
        }
    }
    "Orchestrator".to_string()
}

fn extract_message_content(value: &Value, max_bytes: usize) -> String {
    match value {
        Value::String(s) => truncate_utf8(s, max_bytes),
        Value::Array(parts) => {
            let mut out = String::new();
            for part in parts {
                if let Some(text) = part.get("text").and_then(Value::as_str) {
                    if !out.is_empty() {
                        out.push('\n');
                    }
                    out.push_str(text);
                    if out.len() >= max_bytes {
                        return truncate_utf8(&out, max_bytes);
                    }
                } else if part.get("type").and_then(Value::as_str) == Some("image_url") {
                    if !out.is_empty() {
                        out.push('\n');
                    }
                    out.push_str("[image]");
                }
            }
            truncate_utf8(&out, max_bytes)
        }
        Value::Null => String::new(),
        other => truncate_utf8(&other.to_string(), max_bytes),
    }
}

pub(crate) fn extract_swarm_previews(payload: &Value) -> (String, Option<String>) {
    let mut prompt_preview = String::new();
    let mut system_preview = None;

    if let Some(msgs) = payload.get("messages").and_then(Value::as_array) {
        for msg in msgs {
            let role = msg.get("role").and_then(Value::as_str).unwrap_or("");
            let content = msg
                .get("content")
                .map(|v| {
                    let cap = if role == "system" || role == "developer" {
                        HIVE_SYSTEM_PREVIEW_BYTES
                    } else {
                        HIVE_PROMPT_PREVIEW_BYTES
                    };
                    extract_message_content(v, cap)
                })
                .unwrap_or_default();
            if (role == "system" || role == "developer")
                && system_preview.is_none()
                && !content.trim().is_empty()
            {
                system_preview = Some(truncate_utf8(&content, HIVE_SYSTEM_PREVIEW_BYTES));
            }
            if role == "user" && !content.trim().is_empty() {
                prompt_preview = truncate_utf8(&content, HIVE_PROMPT_PREVIEW_BYTES);
            }
        }
        if prompt_preview.is_empty()
            && let Some(last) = msgs.last()
            && let Some(content) = last.get("content")
        {
            prompt_preview = extract_message_content(content, HIVE_PROMPT_PREVIEW_BYTES);
        }
    } else if let Some(prompt) = payload.get("prompt") {
        prompt_preview = extract_message_content(prompt, HIVE_PROMPT_PREVIEW_BYTES);
    }

    (prompt_preview, system_preview)
}

pub(crate) struct SwarmHeaders {
    pub(crate) orchestrator: String,
    pub(crate) explicit_orchestrator: Option<String>,
    pub(crate) agent_name: Option<String>,
    pub(crate) parent_request_id: Option<String>,
    pub(crate) task_type: Option<String>,
    pub(crate) goal: Option<String>,
    pub(crate) route_reason: Option<String>,
    pub(crate) attempt: Option<u32>,
    pub(crate) correlation_id: String,
}

impl SwarmHeaders {
    pub(crate) fn from_request(
        headers: &HeaderMap,
        client_ip: Option<SocketAddr>,
        parent_span_id: Option<&str>,
        now_ms: i64,
        req_seq: u64,
    ) -> Self {
        let workspace = header_str_any(headers, MURMUR_HDR_WORKSPACE, "x-hive-workspace");
        let session = header_str_any(headers, MURMUR_HDR_SESSION, "x-hive-session");
        let explicit_orchestrator = explicit_orchestrator_header(headers, workspace.is_some());
        let raw_orch = infer_orchestrator(headers, client_ip);
        let orchestrator = if explicit_orchestrator.is_some() || workspace.is_some() {
            compose_orchestrator_id(&raw_orch, workspace.as_deref(), session.as_deref())
        } else {
            raw_orch
        };
        let parent_request_id = header_str_any(headers, MURMUR_HDR_PARENT, "x-hive-parent")
            .or_else(|| parent_span_id.map(str::to_string));
        let correlation_id =
            header_str_any(headers, MURMUR_HDR_CORRELATION, "x-hive-correlation-id")
                .unwrap_or_else(|| format!("hive-{now_ms}-{req_seq}"));
        Self {
            orchestrator,
            explicit_orchestrator,
            agent_name: header_str_any(headers, MURMUR_HDR_AGENT, "x-hive-agent"),
            parent_request_id,
            task_type: header_str_any(headers, MURMUR_HDR_TASK, "x-hive-task"),
            goal: header_str_any(headers, MURMUR_HDR_GOAL, "x-hive-goal"),
            route_reason: header_str_any(headers, MURMUR_HDR_REASON, "x-hive-reason"),
            attempt: header_str_any(headers, MURMUR_HDR_ATTEMPT, "x-hive-attempt")
                .and_then(|s| s.parse::<u32>().ok()),
            correlation_id,
        }
    }

    /// Smart auto-correlation: if the request carried no explicit orchestrator header
    /// and fell back to a generic transport client (`"Local Client"`, `"curl"`,
    /// `"Orchestrator"`, etc.), attach it to the best-matching real Orchestrator Core
    /// using workspace mentions (prompt/system/goal) and active/recent `(node, model)`
    /// LLM dispatch ownership so sibling file-editing tabs NEVER steal LLM calls.
    pub(crate) fn with_smart_correlation(
        mut self,
        state: &DaemonState,
        node: &str,
        model: &str,
        prompt_preview: &str,
        system_preview: Option<&str>,
    ) -> Self {
        let (orch_harness, orch_ws) = murmur_core::split_orchestrator_id(&self.orchestrator);
        let is_generic = self.explicit_orchestrator.is_none()
            && crate::state::is_generic_transport_client(&self.orchestrator);
        let is_bare_harness = orch_ws.is_none() && !is_generic;

        if is_generic || is_bare_harness {
            let combined_prompt = if let Some(ref g) = self.goal {
                format!("{g}\n{prompt_preview}")
            } else {
                prompt_preview.to_string()
            };
            if let Some(active) = state.correlate_unattributed_orchestrator(
                15 * 60 * 1_000,
                node,
                model,
                &combined_prompt,
                system_preview,
            ) {
                let (act_h, act_ws) = murmur_core::split_orchestrator_id(&active);
                if is_generic
                    || (is_bare_harness
                        && act_ws.is_some()
                        && act_h.eq_ignore_ascii_case(&orch_harness))
                {
                    if is_generic
                        && self.agent_name.is_none()
                        && self.orchestrator.eq_ignore_ascii_case("curl")
                    {
                        self.agent_name = Some("curl".to_string());
                    }
                    self.orchestrator = active;
                }
            }
        }
        self
    }

    /// Propagates Swarm correlation & metadata headers to remote `http://` peer Murmur
    /// nodes using strictly printable ASCII values (`0x20..=0x7E`) so non-ASCII bytes in
    /// orchestrator labels (`·`), goals, or task metadata never cause `reqwest` builder errors (502).
    pub(crate) fn apply_peer_headers(
        &self,
        mut req: reqwest::RequestBuilder,
    ) -> reqwest::RequestBuilder {
        req = with_sanitized_header(
            req,
            HeaderName::from_static(MURMUR_HDR_CORRELATION),
            &self.correlation_id,
            128,
        );
        if self.explicit_orchestrator.is_some() || self.orchestrator != "Orchestrator" {
            req = with_sanitized_header(
                req,
                HeaderName::from_static(MURMUR_HDR_ORCHESTRATOR),
                &self.orchestrator,
                128,
            );
        }
        if let Some(ref agent) = self.agent_name {
            req = with_sanitized_header(req, HeaderName::from_static(MURMUR_HDR_AGENT), agent, 128);
        }
        if let Some(ref parent) = self.parent_request_id {
            req = with_sanitized_header(
                req,
                HeaderName::from_static(MURMUR_HDR_PARENT),
                parent,
                128,
            );
        }
        if let Some(ref task) = self.task_type {
            req = with_sanitized_header(req, HeaderName::from_static(MURMUR_HDR_TASK), task, 128);
        }
        if let Some(ref goal) = self.goal {
            req = with_sanitized_header(req, HeaderName::from_static(MURMUR_HDR_GOAL), goal, 256);
        }
        if let Some(ref reason) = self.route_reason {
            req = with_sanitized_header(
                req,
                HeaderName::from_static(MURMUR_HDR_REASON),
                reason,
                256,
            );
        }
        if let Some(attempt) = self.attempt {
            req = with_sanitized_header(
                req,
                HeaderName::from_static(MURMUR_HDR_ATTEMPT),
                &attempt.to_string(),
                16,
            );
        }
        req
    }

    pub(crate) fn emit_goal_pulse_if_set(&self, state: &DaemonState, now_ms: i64) {
        if let Some(ref goal) = self.goal {
            state.record_swarm_event(SwarmEvent::OrchestratorPulse {
                ts_ms: now_ms,
                orchestrator: self.orchestrator.clone(),
                goal: Some(truncate_utf8(goal, 512)),
                status: "active".to_string(),
                active_task: self.task_type.clone(),
                detail: self.route_reason.clone(),
                session_id: None,
            });
        }
    }
}

/// Incremental streaming splitter for inline `<think>...</think>` tags inside `delta.content`.
/// Handles tags arbitrarily split across SSE chunk boundaries (e.g. `"<thi"` + `"nk>"`) so
/// reasoning models emit live `SwarmTokenKind::Thinking` -> `SwarmTokenKind::Output` transitions.
#[derive(Debug, Default)]
struct InlineThinkSplitter {
    in_think: bool,
    pending: String,
}

impl InlineThinkSplitter {
    const OPEN_TAG: &'static str = "<think>";
    const CLOSE_TAG: &'static str = "</think>";

    fn push(&mut self, chunk: &str) -> Vec<(SwarmTokenKind, String)> {
        if chunk.is_empty() {
            return Vec::new();
        }
        self.pending.push_str(chunk);
        let mut out = Vec::new();

        loop {
            let needle = if self.in_think {
                Self::CLOSE_TAG
            } else {
                Self::OPEN_TAG
            };
            let lower = self.pending.to_ascii_lowercase();
            if let Some(idx) = lower.find(needle) {
                if idx > 0 {
                    let before = self.pending[..idx].to_string();
                    let kind = if self.in_think {
                        SwarmTokenKind::Thinking
                    } else {
                        SwarmTokenKind::Output
                    };
                    out.push((kind, before));
                }
                self.pending.drain(..idx + needle.len());
                self.in_think = !self.in_think;
                continue;
            }

            let max_prefix = (needle.len() - 1).min(lower.len());
            let mut hold = 0usize;
            for len in (1..=max_prefix).rev() {
                let start = lower.len() - len;
                if self.pending.is_char_boundary(start) && lower.ends_with(&needle[..len]) {
                    hold = len;
                    break;
                }
            }
            let emit_len = self.pending.len() - hold;
            if emit_len > 0 {
                let emitted = self.pending[..emit_len].to_string();
                self.pending.drain(..emit_len);
                let kind = if self.in_think {
                    SwarmTokenKind::Thinking
                } else {
                    SwarmTokenKind::Output
                };
                out.push((kind, emitted));
            }
            break;
        }
        out
    }

    fn flush(&mut self) -> Option<(SwarmTokenKind, String)> {
        if self.pending.is_empty() {
            return None;
        }
        let kind = if self.in_think {
            SwarmTokenKind::Thinking
        } else {
            SwarmTokenKind::Output
        };
        Some((kind, std::mem::take(&mut self.pending)))
    }
}

/// RAII guard guaranteeing `SwarmEvent::Complete` is always emitted once per dispatched
/// LLM request (whether on normal EOF, non-2xx error, connection error, or client drop).
pub(crate) struct SwarmRunGuard {
    state: Arc<DaemonState>,
    request_id: String,
    correlation_id: String,
    node: String,
    model: String,
    trace_id: Option<String>,
    started: Instant,
    first_token: Option<Instant>,
    token_chunks: u64,
    output_bytes: u64,
    last_decode_tps: f64,
    timings_decode_tps: Option<f64>,
    prompt_tokens: u64,
    completion_tokens: u64,
    reasoning_tokens: u64,
    reasoning_chars: u64,
    status_code: u16,
    error: Option<String>,
    think_splitter: InlineThinkSplitter,
    saw_explicit_reasoning: bool,
    emitted: bool,
}

impl SwarmRunGuard {
    pub(crate) fn new(
        state: Arc<DaemonState>,
        request_id: String,
        correlation_id: String,
        node: String,
        model: String,
        trace_id: Option<String>,
        started: Instant,
    ) -> Self {
        Self {
            state,
            request_id,
            correlation_id,
            node,
            model,
            trace_id,
            started,
            first_token: None,
            token_chunks: 0,
            output_bytes: 0,
            last_decode_tps: 0.0,
            timings_decode_tps: None,
            prompt_tokens: 0,
            completion_tokens: 0,
            reasoning_tokens: 0,
            reasoning_chars: 0,
            status_code: 0,
            error: None,
            think_splitter: InlineThinkSplitter::default(),
            saw_explicit_reasoning: false,
            emitted: false,
        }
    }

    pub(crate) fn set_status(&mut self, status_code: u16) {
        self.status_code = status_code;
    }

    pub(crate) fn set_error(&mut self, status_code: Option<u16>, message: impl Into<String>) {
        if let Some(code) = status_code {
            self.status_code = code;
        }
        self.error = Some(truncate_utf8(&message.into(), HIVE_ERROR_PREVIEW_BYTES));
    }

    pub(crate) fn set_usage(
        &mut self,
        prompt: Option<u64>,
        completion: Option<u64>,
        reasoning: Option<u64>,
    ) {
        if let Some(p) = prompt {
            self.prompt_tokens = p;
        }
        if let Some(c) = completion {
            self.completion_tokens = c;
        }
        if let Some(r) = reasoning {
            self.reasoning_tokens = r;
        }
    }

    pub(crate) fn set_decode_tps(&mut self, decode_tps: f64) {
        if decode_tps.is_finite() && decode_tps > 0.0 {
            self.last_decode_tps = decode_tps;
        }
    }

    pub(crate) fn last_decode_tps(&self) -> f64 {
        self.last_decode_tps
    }

    pub(crate) fn record_usage_and_timings(&mut self, json: &Value) {
        if let Some(usage) = json.get("usage") {
            if let Some(p) = usage
                .get("prompt_tokens")
                .or_else(|| usage.get("input_tokens"))
                .and_then(Value::as_u64)
            {
                self.prompt_tokens = p;
            }
            if let Some(c) = usage
                .get("completion_tokens")
                .or_else(|| usage.get("output_tokens"))
                .and_then(Value::as_u64)
            {
                self.completion_tokens = c;
            }
            if let Some(r) = usage
                .get("completion_tokens_details")
                .and_then(|d| d.get("reasoning_tokens"))
                .or_else(|| usage.get("reasoning_tokens"))
                .and_then(Value::as_u64)
            {
                self.reasoning_tokens = r;
            }
        }
        if let Some(tps) = json
            .get("timings")
            .and_then(|t| t.get("predicted_per_second"))
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v > 0.0)
        {
            self.timings_decode_tps = Some(tps);
            self.last_decode_tps = tps;
        }
    }

    fn emit_token_segment(&mut self, token_kind: SwarmTokenKind, text: &str, decode_tps: f64) {
        if text.is_empty() {
            return;
        }
        if self.first_token.is_none() {
            self.first_token = Some(Instant::now());
        }
        self.token_chunks = self.token_chunks.saturating_add(1);
        self.output_bytes = self.output_bytes.saturating_add(text.len() as u64);
        if token_kind == SwarmTokenKind::Thinking {
            self.reasoning_chars = self
                .reasoning_chars
                .saturating_add(text.chars().count() as u64);
        }
        if decode_tps.is_finite() && decode_tps > 0.0 {
            self.last_decode_tps = decode_tps;
        }
        self.state.record_swarm_event(SwarmEvent::Token {
            ts_ms: now_epoch_ms(),
            request_id: self.request_id.clone(),
            correlation_id: Some(self.correlation_id.clone()),
            node: self.node.clone(),
            model: self.model.clone(),
            token_kind,
            text: truncate_utf8(text, HIVE_TOKEN_CHUNK_BYTES),
            decode_tps: self.last_decode_tps,
        });
    }

    pub(crate) fn record_token(&mut self, token_kind: SwarmTokenKind, text: &str, decode_tps: f64) {
        if text.is_empty() {
            return;
        }
        match token_kind {
            SwarmTokenKind::Thinking => {
                self.saw_explicit_reasoning = true;
                self.emit_token_segment(SwarmTokenKind::Thinking, text, decode_tps);
            }
            SwarmTokenKind::Output if !self.saw_explicit_reasoning => {
                let segments = self.think_splitter.push(text);
                for (kind, seg) in segments {
                    self.emit_token_segment(kind, &seg, decode_tps);
                }
            }
            SwarmTokenKind::Output => {
                self.emit_token_segment(SwarmTokenKind::Output, text, decode_tps);
            }
            SwarmTokenKind::ToolCall => {
                if let Some((kind, seg)) = self.think_splitter.flush() {
                    self.emit_token_segment(kind, &seg, decode_tps);
                }
                self.emit_token_segment(SwarmTokenKind::ToolCall, text, decode_tps);
            }
        }
    }

    pub(crate) fn finish(&mut self) {
        if self.emitted {
            return;
        }
        if let Some((kind, seg)) = self.think_splitter.flush() {
            let tps = self.last_decode_tps;
            self.emit_token_segment(kind, &seg, tps);
        }
        self.emitted = true;

        let elapsed_ms = self.started.elapsed().as_secs_f64() * 1000.0;
        let latency_ms = if elapsed_ms.is_finite() && elapsed_ms >= 0.0 {
            elapsed_ms
        } else {
            0.0
        };
        let ttft_ms = self
            .first_token
            .map(|ft| ft.saturating_duration_since(self.started).as_secs_f64() * 1000.0);

        let completion_tokens = if self.completion_tokens > 0 {
            self.completion_tokens
        } else if self.output_bytes > 0 {
            ((self.output_bytes as f64) / 3.6)
                .round()
                .max(self.token_chunks as f64) as u64
        } else {
            self.token_chunks
        };
        let reasoning_tokens = if self.reasoning_tokens > 0 {
            self.reasoning_tokens
        } else if self.reasoning_chars > 0 {
            let est = self.reasoning_chars.div_ceil(4);
            if completion_tokens > 0 {
                est.min(completion_tokens)
            } else {
                est
            }
        } else {
            0
        };
        let decode_secs = match self.first_token {
            Some(ft) => ft.elapsed().as_secs_f64(),
            None => self.started.elapsed().as_secs_f64(),
        };
        // Prefer authoritative backend timings, then exact usage.completion_tokens / decode_secs
        // (matching SQLite traces), then the live sliding-window estimate.
        let decode_tps = if let Some(tps) = self.timings_decode_tps {
            tps
        } else if self.completion_tokens > 0 && decode_secs > 0.02 {
            ((self.completion_tokens as f64) / decode_secs).min(2000.0)
        } else if self.last_decode_tps.is_finite() && self.last_decode_tps > 0.0 {
            self.last_decode_tps
        } else if completion_tokens > 0 && decode_secs > 0.005 {
            ((completion_tokens as f64) / decode_secs).min(2000.0)
        } else {
            0.0
        };

        let ok = self.error.is_none() && (200..400).contains(&self.status_code);
        let error = if ok {
            None
        } else {
            self.error.clone().or_else(|| {
                Some(if self.status_code > 0 {
                    format!("HTTP {}", self.status_code)
                } else {
                    "request failed".to_string()
                })
            })
        };

        self.state.record_swarm_event(SwarmEvent::Complete {
            ts_ms: now_epoch_ms(),
            request_id: self.request_id.clone(),
            correlation_id: Some(self.correlation_id.clone()),
            node: self.node.clone(),
            model: self.model.clone(),
            ok,
            status_code: self.status_code,
            latency_ms,
            ttft_ms,
            decode_tps,
            prompt_tokens: self.prompt_tokens,
            completion_tokens,
            reasoning_tokens,
            error,
            trace_id: self.trace_id.clone(),
        });
        // Both MCP and orchestrated CLI runs finish here, including on drop.
        if self.request_id.starts_with("cli-") && self.correlation_id == self.request_id {
            self.state.retire_cli_commands(&self.request_id);
        }
    }
}

impl Drop for SwarmRunGuard {
    fn drop(&mut self) {
        if !self.emitted {
            if self.status_code == 0 && self.error.is_none() {
                self.error = Some("request cancelled".to_string());
            }
            self.finish();
        }
    }
}

/// Adapt legacy callers only for direct OpenAI Chat Completions. Other
/// compatible gateways may still require max_tokens.
pub(crate) fn normalize_openai_limit(endpoint: &str, obj: &mut serde_json::Map<String, Value>) {
    if !obj.contains_key("max_tokens") { return; }
    let Ok(url) = reqwest::Url::parse(endpoint) else { return };
    if url.host_str() == Some("api.openai.com") && url.path() == "/v1/chat/completions"
        && let Some(limit) = obj.remove("max_tokens")
    {
        obj.entry("max_completion_tokens").or_insert(limit);
    }
}

/// Translates Murmur's internal `"no_think"` flag into provider-native fields and strips
/// non-standard keys before forwarding upstream.
pub(crate) fn normalize_upstream_thinking_flags(
    obj: &mut serde_json::Map<String, Value>,
    local_target: Option<BackendKind>,
    target_endpoint: &str,
    target_model: &str,
) {
    let no_think = obj.remove("no_think").and_then(|v| v.as_bool());
    let ep_lower = target_endpoint.to_ascii_lowercase();
    let is_ollama = local_target == Some(BackendKind::Ollama) || ep_lower.contains(":11434");
    let is_local_or_tunnel = local_target.is_some()
        || ep_lower.starts_with("http://")
        || ep_lower.contains(".trycloudflare.com");

    if no_think == Some(true) {
        if is_ollama {
            obj.insert("think".to_string(), Value::Bool(false));
            obj.insert(
                "reasoning_effort".to_string(),
                Value::String("none".to_string()),
            );
            obj.remove("chat_template_kwargs");
        } else if is_local_or_tunnel {
            let kwargs = obj
                .entry("chat_template_kwargs".to_string())
                .or_insert_with(|| serde_json::json!({}));
            if let Some(map) = kwargs.as_object_mut() {
                map.insert("enable_thinking".to_string(), Value::Bool(false));
            }
        } else {
            // Strict proprietary cloud APIs reject `chat_template_kwargs`; keep it only for
            // open-weight models on OpenAI-compatible gateways that honor template kwargs.
            let m_lower = target_model.to_ascii_lowercase();
            let is_strict_proprietary = m_lower.contains("claude")
                || m_lower.contains("gpt-")
                || m_lower.contains("gemini")
                || m_lower.starts_with("o1")
                || m_lower.starts_with("o3")
                || m_lower.starts_with("o4");
            if is_strict_proprietary {
                obj.remove("chat_template_kwargs");
            }
        }
    }
}

async fn proxy_openai_request(
    state: Arc<DaemonState>,
    path: &str,
    is_image_req: bool,
    client_ip: Option<SocketAddr>,
    incoming_headers: HeaderMap,
    uri: OriginalUri,
    raw_body: Bytes,
) -> Response {
    // Never let a malformed or unsupported private request fall through to tracing.
    if incoming_headers.contains_key("x-murmur-private") || incoming_headers.contains_key("x-murmur-peer") {
        if path != "/v1/chat/completions" {
            return StatusCode::BAD_REQUEST.into_response();
        }
        return private::serve(state, client_ip, incoming_headers, raw_body).await;
    }
    let mut payload: Value = match serde_json::from_slice(&raw_body) {
        Ok(v) => v,
        Err(_) => return invalid_json_response("Request body must be valid JSON."),
    };
    if payload["model"].as_str().is_some_and(|id| id.starts_with("thisbe/")) {
        if path != "/v1/chat/completions" { return StatusCode::BAD_REQUEST.into_response(); }
        return borrow::serve(state, client_ip, incoming_headers, payload).await;
    }
    let is_llm_endpoint = matches!(path, "/v1/chat/completions" | "/v1/completions");
    let wants_stream = payload
        .get("stream")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let (prompt_preview, system_preview) = if is_llm_endpoint {
        extract_swarm_previews(&payload)
    } else {
        (String::new(), None)
    };
    if !payload.is_object() {
        return invalid_json_response("Request body must be a JSON object.");
    }

    let asked_model = payload
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    let parent_ctx = parse_incoming_trace_context(
        incoming_headers
            .get("traceparent")
            .and_then(|v| v.to_str().ok()),
        incoming_headers
            .get("x-trace-id")
            .and_then(|v| v.to_str().ok()),
        incoming_headers
            .get("x-parent-span-id")
            .and_then(|v| v.to_str().ok()),
    );

    let eff_cfg = state.effective_config();
    let effective_nodes = eff_cfg.effective_remote_nodes();
    // MCP and the gateway read separate configuration snapshots. Recheck the
    // exact project grant here so a removed provider cannot fall back to local.
    if let Some(label) = incoming_headers.get("x-murmur-api-account") {
        let project = incoming_headers.get("x-murmur-api-project")
            .and_then(|h| h.to_str().ok())
            .and_then(|s| percent_encoding::percent_decode_str(s).decode_utf8().ok());
        let valid = client_ip.is_some_and(|addr| addr.ip().is_loopback())
            && label.to_str().ok().zip(project).and_then(|(name, project)| {
                murmur_core::ApiAccount::resolve(std::path::Path::new(project.as_ref()), name, &asked_model).ok()
            }).is_some_and(|a| {
                crate::mcp::api_available(&a, &eff_cfg)
                    && !state.is_model_forbidden(&a.connection, &a.model)
                    && resolve_remote_node(&effective_nodes, &asked_model).is_some()
            });
        if !valid {
            return (StatusCode::FORBIDDEN, "Project API account unavailable.").into_response();
        }
    }
    let _waiting = resolve_remote_node(&effective_nodes, &asked_model).is_none()
        .then(|| state.owner_waiting());
    let target = if let Some((node, stripped_model)) =
        resolve_remote_node(&effective_nodes, &asked_model)
    {
        ProxyTarget::Remote {
            node: node.clone(),
            target_model: stripped_model.to_string(),
        }
    } else {
        let probe = state.prober.probe_all(&state.config, false).await;
        let decision = state
            .registry
            .resolve_route(&asked_model, is_image_req, &probe.probes);

        let (backend, target_model, backend_online) = match decision {
            RouteDecision::NotFound { requested } => {
                return (
                    StatusCode::NOT_FOUND,
                    Json(OpenAiErrorResponse::model_not_found(&requested)),
                )
                    .into_response();
            }
            RouteDecision::Matched {
                backend,
                target_model,
                backend_online,
                ..
            } => (backend, target_model, backend_online),
        };

        let base_url = backend_base_url(&state.config, backend)
            .trim_end_matches('/')
            .to_string();
        if !backend_online {
            if is_llm_endpoint {
                let now_ms = now_epoch_ms();
                let req_seq = state.next_request_id();
                let req_id = format!("{target_model}#{req_seq}");
                let swarm_hdrs = SwarmHeaders::from_request(
                    &incoming_headers,
                    client_ip,
                    parent_ctx.as_ref().and_then(|(_, p)| p.as_deref()),
                    now_ms,
                    req_seq,
                )
                .with_smart_correlation(
                    &state,
                    "local",
                    &target_model,
                    &prompt_preview,
                    system_preview.as_deref(),
                );
                swarm_hdrs.emit_goal_pulse_if_set(&state, now_ms);
                state.record_swarm_event(SwarmEvent::Dispatch {
                    ts_ms: now_ms,
                    request_id: req_id.clone(),
                    correlation_id: Some(swarm_hdrs.correlation_id.clone()),
                    parent_request_id: swarm_hdrs.parent_request_id,
                    orchestrator: swarm_hdrs.orchestrator,
                    agent_name: swarm_hdrs.agent_name,
                    node: "local".to_string(),
                    backend,
                    model: target_model.clone(),
                    asked_model: asked_model.clone(),
                    task_type: swarm_hdrs.task_type,
                    peer_access: None,
                    route_reason: swarm_hdrs.route_reason,
                    attempt: swarm_hdrs.attempt,
                    prompt_preview,
                    system_preview,
                    stream: wants_stream,
                    trace_id: None,
                    span_id: None,
                });
                state.record_swarm_event(SwarmEvent::Complete {
                    ts_ms: now_epoch_ms(),
                    request_id: req_id,
                    correlation_id: Some(swarm_hdrs.correlation_id),
                    node: "local".to_string(),
                    model: target_model,
                    ok: false,
                    status_code: StatusCode::SERVICE_UNAVAILABLE.as_u16(),
                    latency_ms: 0.0,
                    ttft_ms: None,
                    decode_tps: 0.0,
                    prompt_tokens: 0,
                    completion_tokens: 0,
                    reasoning_tokens: 0,
                    error: Some("backend is offline".to_string()),
                    trace_id: None,
                });
            }
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(OpenAiErrorResponse::backend_unavailable(
                    backend,
                    &base_url,
                    "backend is offline",
                )),
            )
                .into_response();
        }
        ProxyTarget::Local {
            backend,
            target_model,
            base_url,
        }
    };

    let (target_model, base_url, target_endpoint, provider_label, local_target, remote_info) =
        match target {
            ProxyTarget::Local {
                backend,
                target_model,
                base_url,
            } => {
                let label = backend.to_string();
                let endpoint = format!("{base_url}{path}");
                (target_model, base_url, endpoint, label, Some(backend), None)
            }
            ProxyTarget::Remote { node, target_model } => {
                if path == "/v1/chat/completions" {
                    match node.effective_protocol() {
                        RemoteProtocol::Anthropic => {
                            return crate::sdk_bridge::proxy_openai_to_anthropic(
                                state,
                                node,
                                target_model,
                                asked_model,
                                payload,
                                client_ip,
                                incoming_headers,
                                parent_ctx,
                            )
                            .await;
                        }
                        RemoteProtocol::Gemini => {
                            return crate::sdk_bridge::proxy_openai_to_gemini(
                                state,
                                node,
                                target_model,
                                asked_model,
                                payload,
                                client_ip,
                                incoming_headers,
                                parent_ctx,
                            )
                            .await;
                        }
                        RemoteProtocol::OpenAi => {}
                    }
                }
                let sub_path = path.strip_prefix("/v1").unwrap_or(path);
                let endpoint = node.openai_endpoint_url(sub_path);
                let base_url = node.api_base_url();
                let label = format!("remote:{}", node.name);
                (
                    target_model,
                    base_url,
                    endpoint,
                    label,
                    None,
                    Some((node.name, node.ephemeral, node.api_key_env)),
                )
            }
        };

    if let Some(obj) = payload.as_object_mut() {
        obj.insert("model".to_string(), Value::String(target_model.clone()));
        normalize_upstream_thinking_flags(obj, local_target, &target_endpoint, &target_model);
        normalize_openai_limit(&target_endpoint, obj);
    }
    let rewritten_body = match serde_json::to_vec(&payload) {
        Ok(b) => b,
        Err(_) => return invalid_json_response("Failed to serialize request payload."),
    };

    let target_url = match uri.query() {
        Some(q) if !q.is_empty() => format!("{target_endpoint}?{q}"),
        _ => target_endpoint,
    };

    let req_seq = state.next_request_id();
    let dispatch_now_ms = now_epoch_ms();
    let corr_node = remote_info
        .as_ref()
        .map(|(n, _, _)| n.as_str())
        .unwrap_or("local");
    let swarm_hdrs = if is_llm_endpoint {
        Some(
            SwarmHeaders::from_request(
                &incoming_headers,
                client_ip,
                parent_ctx.as_ref().and_then(|(_, p)| p.as_deref()),
                dispatch_now_ms,
                req_seq,
            )
            .with_smart_correlation(
                &state,
                corr_node,
                &target_model,
                &prompt_preview,
                system_preview.as_deref(),
            ),
        )
    } else {
        None
    };

    let mut req_builder = state.client.post(&target_url);
    for (name, value) in &incoming_headers {
        let lower = name.as_str().to_ascii_lowercase();
        if is_hop_by_hop(&lower)
            || lower == "authorization"
            || lower == "content-type"
            || lower == "user-agent"
            || lower.starts_with("x-thisbe-")
            || (is_llm_endpoint
                && (lower.starts_with("x-murmur-") || lower.starts_with("x-hive-")))
        {
            continue;
        }
        req_builder = req_builder.header(name.clone(), value.clone());
    }
    req_builder = req_builder
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::USER_AGENT, crate::state::GATEWAY_USER_AGENT);

    // Propagate Swarm correlation & metadata headers to remote HTTP peer Murmur nodes
    // so both daemons share the exact same correlation_id for cross-PC deduplication, while
    // never sending custom internal headers to external HTTPS cloud providers.
    if remote_info.is_some()
        && target_url.to_ascii_lowercase().starts_with("http://")
        && let Some(ref hdrs) = swarm_hdrs
    {
        req_builder = hdrs.apply_peer_headers(req_builder);
    }

    if local_target == Some(BackendKind::Unsloth)
        && let Some(api_key) = state.config.resolve_unsloth_api_key()
        && !api_key.is_empty()
    {
        req_builder = req_builder.bearer_auth(api_key.expose());
    } else if let Some((_, _, Some(ref env_key))) = remote_info
        && let Some(api_key) = crate::google_auth::resolve_node_api_key(&state.config, env_key)
        && !api_key.is_empty()
    {
        req_builder = req_builder.bearer_auth(api_key.expose());
    }

    debug!(
        provider = %provider_label,
        model = %target_model,
        path = %path,
        "proxying OpenAI-compatible request"
    );

    // Hold wake lock and track live Slots + Token Peek metadata for BOTH local AND remote/ephemeral targets.
    let wake_guard = state.wake_lock.acquire_inference().await;
    let stream_meta = if let Some(backend) = local_target {
        let req_id = format!("{target_model}#{req_seq}");
        let label = format_stream_label(&target_model, req_seq, client_ip);
        Some(StreamPeekMeta {
            backend,
            slot_key: target_model.clone(),
            node: None,
            request_id: req_id,
            source_label: label,
        })
    } else if let Some((ref node_name, _, _)) = remote_info {
        let slot_key = format!("{node_name}/{target_model}");
        let req_id = format!("{slot_key}#{req_seq}");
        let label = format!(
            "[{node_name}] {}",
            format_stream_label(&target_model, req_seq, client_ip)
        );
        Some(StreamPeekMeta {
            backend: BackendKind::Remote,
            slot_key,
            node: Some(node_name.clone()),
            request_id: req_id,
            source_label: label,
        })
    } else {
        None
    };
    let active_guard = stream_meta.as_ref().map(|m| {
        state.enter_request_with_id(m.backend, &m.slot_key, Some(m.request_id.clone()))
    });

    let trace_node = remote_info
        .as_ref()
        .map(|(n, _, _)| n.clone())
        .unwrap_or_else(|| "local".to_string());

    // Always capture and persist spans locally into SQLite; external OTLP export is optional.
    // When no explicit W3C `traceparent` was supplied, link into the active vendor hook turn
    // (Antigravity / Claude Code / Codex / Kimi / Cursor / Hermes) owning this orchestrator so
    // delegated local & cloud LLM calls appear as child spans in the vendor's trace waterfall.
    let effective_parent_ctx = parent_ctx.or_else(|| {
        swarm_hdrs
            .as_ref()
            .and_then(|h| state.active_vendor_trace_context(&h.orchestrator, dispatch_now_ms))
    });
    let mut tracer = if is_llm_endpoint {
        payload.as_object().map(|map| {
            LlmTraceCollector::new(
                state.config.otlp_traces_endpoint.clone(),
                state.config.otlp_project_name.clone(),
                state.client.clone(),
                Some(state.trace_tx.clone()),
                path,
                &asked_model,
                &target_model,
                trace_node.clone(),
                provider_label.clone(),
                effective_parent_ctx,
                map,
            )
        })
    } else {
        None
    };

    let req_started = Instant::now();
    let mut swarm_guard = if let (Some(hdrs), Some(meta)) = (swarm_hdrs, stream_meta.as_ref()) {
        let trace_id = tracer.as_ref().map(LlmTraceCollector::trace_id_hex);
        let span_id = tracer.as_ref().map(LlmTraceCollector::span_id_hex);
        hdrs.emit_goal_pulse_if_set(&state, dispatch_now_ms);
        state.record_swarm_event(SwarmEvent::Dispatch {
            ts_ms: dispatch_now_ms,
            request_id: meta.request_id.clone(),
            correlation_id: Some(hdrs.correlation_id.clone()),
            parent_request_id: hdrs.parent_request_id,
            orchestrator: hdrs.orchestrator,
            agent_name: hdrs.agent_name,
            node: trace_node.clone(),
            backend: meta.backend,
            model: target_model.clone(),
            asked_model: asked_model.clone(),
            task_type: hdrs.task_type,
            peer_access: None,
            route_reason: hdrs.route_reason,
            attempt: hdrs.attempt,
            prompt_preview,
            system_preview,
            stream: wants_stream,
            trace_id: trace_id.clone(),
            span_id,
        });
        Some(SwarmRunGuard::new(
            Arc::clone(&state),
            meta.request_id.clone(),
            hdrs.correlation_id,
            trace_node,
            target_model.clone(),
            trace_id,
            req_started,
        ))
    } else {
        None
    };

    let upstream_resp = match req_builder.body(rewritten_body).send().await {
        Ok(resp) => resp,
        Err(err) => {
            let (reason, is_connect) = format_upstream_error_reason(err);
            let is_ephemeral_remote = remote_info.as_ref().is_some_and(|(_, eph, _)| *eph);
            let err_status = if is_ephemeral_remote {
                StatusCode::SERVICE_UNAVAILABLE
            } else {
                StatusCode::BAD_GATEWAY
            };
            if let Some(ref mut hg) = swarm_guard {
                hg.set_error(Some(err_status.as_u16()), &reason);
                hg.finish();
            }
            if let Some(ref mut t) = tracer {
                t.record_error(Some(err_status.as_u16()), &reason);
                t.finish();
            }
            if is_ephemeral_remote && is_connect {
                debug!(provider = %provider_label, model = %target_model, reason = %reason, "ephemeral remote node offline");
            } else {
                warn!(provider = %provider_label, model = %target_model, reason = %reason, "upstream proxy error");
            }
            return if let Some(backend) = local_target {
                (
                    StatusCode::BAD_GATEWAY,
                    Json(OpenAiErrorResponse::backend_unavailable(
                        backend, &base_url, &reason,
                    )),
                )
                    .into_response()
            } else {
                let node_name = provider_label
                    .strip_prefix("remote:")
                    .unwrap_or(&provider_label);
                let code = if is_ephemeral_remote {
                    "ephemeral_node_offline"
                } else {
                    "remote_node_unavailable"
                };
                (
                    err_status,
                    Json(OpenAiErrorResponse {
                        error: OpenAiErrorBody {
                            message: format!(
                                "Remote node '{node_name}' at {base_url} is unavailable: {reason}"
                            ),
                            error_type: "api_error".to_string(),
                            param: None,
                            code: Some(code.to_string()),
                        },
                    }),
                )
                    .into_response()
            };
        }
    };

    let status = upstream_resp.status();
    if let Some(ref mut hg) = swarm_guard {
        hg.set_status(status.as_u16());
    }
    if let Some(ref mut t) = tracer {
        t.set_status(status.as_u16());
    }
    let is_sse = upstream_resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.to_ascii_lowercase().contains("text/event-stream"));

    let mut resp_headers = HeaderMap::new();
    for (name, value) in upstream_resp.headers() {
        if is_hop_by_hop(name.as_str()) {
            continue;
        }
        resp_headers.append(name.clone(), value.clone());
    }
    if let Ok(val) = HeaderValue::from_str(&provider_label) {
        resp_headers.insert(HeaderName::from_static("x-murmur-backend"), val);
    }

    let capture_non_stream_body = !is_sse
        && is_llm_endpoint
        && (stream_meta.is_some() || swarm_guard.is_some());

    let upstream_stream = upstream_resp.bytes_stream();
    let stream_state = PassThroughState {
        inner: upstream_stream,
        state: Arc::clone(&state),
        stream_meta,
        is_sse,
        upstream_status: status,
        capture_non_stream_body,
        non_stream_buf: Vec::new(),
        non_stream_truncated: false,
        req_started,
        line_buf: Vec::new(),
        tracer,
        swarm_guard,
        _wake_guard: wake_guard,
        _active_guard: active_guard,
    };

    let out_stream = futures_util::stream::unfold(stream_state, |mut st| async move {
        match st.inner.next().await {
            Some(Ok(chunk)) => {
                if st.is_sse {
                    tap_sse_chunk(
                        &mut st.line_buf,
                        &chunk,
                        &st.state,
                        st.stream_meta.as_ref(),
                        st.tracer.as_mut(),
                        st.swarm_guard.as_mut(),
                    );
                } else {
                    if st.capture_non_stream_body && !st.non_stream_truncated {
                        if st.non_stream_buf.len() + chunk.len() <= MAX_NON_STREAM_PEEK_BYTES {
                            st.non_stream_buf.extend_from_slice(&chunk);
                        } else {
                            st.non_stream_truncated = true;
                            st.non_stream_buf.clear();
                        }
                    }
                    if let Some(ref mut t) = st.tracer {
                        t.record_non_stream_chunk(&chunk);
                    }
                }
                Some((Ok::<Bytes, reqwest::Error>(chunk), st))
            }
            Some(Err(err)) => {
                let err = err.without_url();
                if let Some(ref mut hg) = st.swarm_guard {
                    hg.set_error(None, err.to_string());
                    hg.finish();
                }
                if let Some(ref mut t) = st.tracer {
                    t.record_error(None, err.to_string());
                    t.finish();
                }
                Some((Err(err), st))
            }
            None => {
                if st.is_sse && !st.line_buf.is_empty() {
                    process_sse_line(
                        &st.line_buf,
                        &st.state,
                        st.stream_meta.as_ref(),
                        st.tracer.as_mut(),
                        st.swarm_guard.as_mut(),
                    );
                    st.line_buf.clear();
                } else if st.capture_non_stream_body
                    && !st.non_stream_truncated
                    && !st.non_stream_buf.is_empty()
                {
                    if st.upstream_status.is_success() {
                        if let Some(meta) = st.stream_meta.as_ref() {
                            process_non_stream_peek(
                                &st.non_stream_buf,
                                &st.state,
                                meta,
                                st.req_started.elapsed(),
                                st.swarm_guard.as_mut(),
                            );
                        }
                    } else if let Some(ref mut hg) = st.swarm_guard
                        && let Some(err_msg) = extract_error_message_from_body(&st.non_stream_buf)
                    {
                        hg.set_error(Some(st.upstream_status.as_u16()), err_msg);
                    }
                    st.non_stream_buf.clear();
                }
                if let Some(ref mut hg) = st.swarm_guard {
                    hg.finish();
                }
                if let Some(ref mut t) = st.tracer {
                    t.finish();
                }
                None
            }
        }
    });

    let mut response = Response::new(Body::from_stream(out_stream));
    *response.status_mut() = status;
    *response.headers_mut() = resp_headers;
    response
}

pub(crate) struct StreamPeekMeta {
    pub(crate) backend: BackendKind,
    pub(crate) slot_key: String,
    pub(crate) node: Option<String>,
    pub(crate) request_id: String,
    pub(crate) source_label: String,
}

struct PassThroughState<S> {
    inner: S,
    state: Arc<DaemonState>,
    stream_meta: Option<StreamPeekMeta>,
    is_sse: bool,
    upstream_status: StatusCode,
    capture_non_stream_body: bool,
    non_stream_buf: Vec<u8>,
    non_stream_truncated: bool,
    req_started: Instant,
    line_buf: Vec<u8>,
    tracer: Option<LlmTraceCollector>,
    swarm_guard: Option<SwarmRunGuard>,
    _wake_guard: InferenceGuard,
    _active_guard: Option<ActiveRequestGuard>,
}

fn tap_sse_chunk(
    line_buf: &mut Vec<u8>,
    chunk: &[u8],
    state: &DaemonState,
    stream_meta: Option<&StreamPeekMeta>,
    mut tracer: Option<&mut LlmTraceCollector>,
    mut swarm_guard: Option<&mut SwarmRunGuard>,
) {
    for &b in chunk {
        if b == b'\n' {
            process_sse_line(
                line_buf,
                state,
                stream_meta,
                tracer.as_deref_mut(),
                swarm_guard.as_deref_mut(),
            );
            line_buf.clear();
        } else if b != b'\r' && line_buf.len() < MAX_SSE_LINE_BYTES {
            line_buf.push(b);
        }
    }
}

fn extract_swarm_sse_tokens(json: &Value) -> Vec<(SwarmTokenKind, String)> {
    let mut out = Vec::new();
    let Some(choice) = json
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
    else {
        return out;
    };

    if let Some(delta) = choice.get("delta") {
        if let Some(rc) = delta
            .get("reasoning_content")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                delta
                    .get("reasoning")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
            })
        {
            out.push((SwarmTokenKind::Thinking, rc.to_string()));
        }
        if let Some(content) = delta
            .get("content")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            out.push((SwarmTokenKind::Output, content.to_string()));
        }
        if let Some(tcs) = delta.get("tool_calls").and_then(Value::as_array) {
            for tc in tcs {
                let mut piece = String::new();
                if let Some(func) = tc.get("function") {
                    if let Some(name) = func.get("name").and_then(Value::as_str)
                        && !name.is_empty()
                    {
                        piece.push_str(name);
                        piece.push('(');
                    }
                    if let Some(args) = func.get("arguments").and_then(Value::as_str)
                        && !args.is_empty()
                    {
                        piece.push_str(args);
                    }
                }
                if !piece.is_empty() {
                    out.push((SwarmTokenKind::ToolCall, piece));
                }
            }
        }
    }

    if out.is_empty()
        && let Some(text) = choice
            .get("text")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    {
        out.push((SwarmTokenKind::Output, text.to_string()));
    }
    out
}

pub(crate) fn extract_error_message_from_body(body: &[u8]) -> Option<String> {
    if let Ok(json) = serde_json::from_slice::<Value>(body) {
        if let Some(msg) = json
            .get("error")
            .and_then(|e| e.get("message").or(Some(e)))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(truncate_utf8(msg, HIVE_ERROR_PREVIEW_BYTES));
        }
        if let Some(detail) = json
            .get("detail")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(truncate_utf8(detail, HIVE_ERROR_PREVIEW_BYTES));
        }
    }
    let raw = String::from_utf8_lossy(body);
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(truncate_utf8(trimmed, HIVE_ERROR_PREVIEW_BYTES))
    }
}

fn extract_sse_token(json: &Value) -> Option<&str> {
    let choice = json
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())?;
    let delta = choice.get("delta");

    fn nonempty(v: Option<&Value>) -> Option<&str> {
        v.and_then(Value::as_str).filter(|s| !s.is_empty())
    }

    nonempty(delta.and_then(|d| d.get("content")))
        .or_else(|| nonempty(delta.and_then(|d| d.get("reasoning_content"))))
        .or_else(|| nonempty(delta.and_then(|d| d.get("reasoning"))))
        .or_else(|| nonempty(choice.get("text")))
}

fn extract_non_stream_text(json: &Value) -> Option<&str> {
    let choice = json
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())?;
    let msg = choice.get("message");

    fn nonempty(v: Option<&Value>) -> Option<&str> {
        v.and_then(Value::as_str).filter(|s| !s.is_empty())
    }

    nonempty(msg.and_then(|m| m.get("content")))
        .or_else(|| nonempty(msg.and_then(|m| m.get("reasoning_content"))))
        .or_else(|| nonempty(msg.and_then(|m| m.get("reasoning"))))
        .or_else(|| nonempty(choice.get("text")))
}

fn extract_non_stream_timings(json: &Value, elapsed: Duration) -> (f64, f64) {
    let timings = json.get("timings");
    let prefill_tps = timings
        .and_then(|t| t.get("prompt_per_second"))
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(0.0);

    let decode_tps = timings
        .and_then(|t| t.get("predicted_per_second"))
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or_else(|| {
            let toks = json
                .get("usage")
                .and_then(|u| u.get("completion_tokens"))
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            let secs = elapsed.as_secs_f64();
            if toks > 0.0 && secs > 0.001 {
                (toks / secs).min(2000.0)
            } else {
                0.0
            }
        });

    (decode_tps, prefill_tps)
}

fn process_non_stream_peek(
    body: &[u8],
    state: &DaemonState,
    meta: &StreamPeekMeta,
    elapsed: Duration,
    swarm_guard: Option<&mut SwarmRunGuard>,
) {
    let Ok(json) = serde_json::from_slice::<Value>(body) else {
        return;
    };
    let (decode_tps, prefill_tps) = extract_non_stream_timings(&json, elapsed);
    if let Some(text) = extract_non_stream_text(&json) {
        state.record_completed_response_for_request(
            meta.backend,
            &meta.slot_key,
            meta.node.as_deref(),
            Some(&meta.request_id),
            Some(&meta.source_label),
            text,
            decode_tps,
            prefill_tps,
        );
    }

    if let Some(hg) = swarm_guard {
        hg.record_usage_and_timings(&json);
        if decode_tps.is_finite() && decode_tps > 0.0 {
            hg.last_decode_tps = decode_tps;
        }
        if let Some(choice) = json
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
        {
            if let Some(msg) = choice.get("message") {
                let explicit_reasoning = msg
                    .get("reasoning_content")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        msg.get("reasoning")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                    });
                if let Some(rc) = explicit_reasoning {
                    hg.record_token(SwarmTokenKind::Thinking, rc, decode_tps);
                }

                if let Some(content) = msg
                    .get("content")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    if explicit_reasoning.is_none() && content.contains("<think>") {
                        let (thought, cleaned) = split_inline_think(content);
                        if let Some(t) = thought {
                            hg.record_token(SwarmTokenKind::Thinking, &t, decode_tps);
                        }
                        if !cleaned.is_empty() {
                            hg.record_token(SwarmTokenKind::Output, &cleaned, decode_tps);
                        }
                    } else {
                        hg.record_token(SwarmTokenKind::Output, content, decode_tps);
                    }
                }

                if let Some(tcs) = msg.get("tool_calls").and_then(Value::as_array) {
                    let mut tool_summary = String::new();
                    for tc in tcs {
                        if let Some(func) = tc.get("function") {
                            let name = func
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or("");
                            let args = func
                                .get("arguments")
                                .and_then(Value::as_str)
                                .unwrap_or("");
                            if !name.is_empty() || !args.is_empty() {
                                if !tool_summary.is_empty() {
                                    tool_summary.push('\n');
                                }
                                tool_summary.push_str(name);
                                tool_summary.push('(');
                                tool_summary.push_str(args);
                                tool_summary.push(')');
                            }
                        }
                    }
                    if !tool_summary.is_empty() {
                        hg.record_token(SwarmTokenKind::ToolCall, &tool_summary, decode_tps);
                    }
                }
            } else if let Some(text) = choice
                .get("text")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                hg.record_token(SwarmTokenKind::Output, text, decode_tps);
            }
        }
    }
}

fn process_sse_line(
    line_bytes: &[u8],
    state: &DaemonState,
    stream_meta: Option<&StreamPeekMeta>,
    tracer: Option<&mut LlmTraceCollector>,
    swarm_guard: Option<&mut SwarmRunGuard>,
) {
    let Ok(line) = std::str::from_utf8(line_bytes) else {
        return;
    };
    let trimmed = line.trim();
    let Some(data) = trimmed.strip_prefix("data:") else {
        return;
    };
    let data = data.trim();
    if data.is_empty() {
        return;
    }
    if data == "[DONE]" {
        if let Some(meta) = stream_meta {
            let _ = state.record_token_peek_for_request(
                meta.backend,
                &meta.slot_key,
                meta.node.as_deref(),
                Some(&meta.request_id),
                Some(&meta.source_label),
                "",
                true,
            );
        }
        return;
    }
    let Ok(json) = serde_json::from_str::<Value>(data) else {
        return;
    };
    if let Some(t) = tracer {
        t.record_sse_json(&json);
    }

    let peek_tps = if let Some(meta) = stream_meta
        && let Some(tok) = extract_sse_token(&json)
    {
        Some(state.record_token_peek_for_request(
            meta.backend,
            &meta.slot_key,
            meta.node.as_deref(),
            Some(&meta.request_id),
            Some(&meta.source_label),
            tok,
            false,
        ))
    } else {
        None
    };

    if let Some(hg) = swarm_guard {
        hg.record_usage_and_timings(&json);
        let swarm_tokens = extract_swarm_sse_tokens(&json);
        if !swarm_tokens.is_empty() {
            let tps = peek_tps.unwrap_or_else(|| {
                if let Some(meta) = stream_meta {
                    state.record_request_token_tps(meta.backend, &meta.slot_key, &meta.request_id)
                } else {
                    hg.last_decode_tps
                }
            });
            for (kind, text) in swarm_tokens {
                hg.record_token(kind, &text, tps);
            }
        }
    }
}

/// Formats an upstream `reqwest::Error` into a concise, secret-free diagnostic string.
fn summarize_upstream_error(is_connect: bool, is_timeout: bool, detail: &str) -> String {
    let clean = detail.trim();
    if is_connect {
        if clean.is_empty() {
            "connection refused".to_string()
        } else {
            format!("connection refused ({clean})")
        }
    } else if is_timeout {
        if clean.is_empty() || clean.eq_ignore_ascii_case("operation timed out") {
            "upstream timed out".to_string()
        } else {
            format!("upstream timed out ({clean})")
        }
    } else if clean.is_empty() {
        "upstream request failed".to_string()
    } else {
        clean.to_string()
    }
}

fn format_upstream_error_reason(err: reqwest::Error) -> (String, bool) {
    use std::error::Error as StdError;
    let is_connect = err.is_connect();
    let is_timeout = err.is_timeout();
    let err = err.without_url();
    let mut parts: Vec<String> = Vec::new();
    let base = err.to_string();
    if !base.is_empty() {
        parts.push(base);
    }
    let mut cur = err.source();
    let mut depth = 0usize;
    while let Some(src) = cur
        && depth < 3
    {
        let s = src.to_string();
        if !s.is_empty() && !parts.iter().any(|p| p.contains(&s)) {
            parts.push(s);
        }
        cur = src.source();
        depth += 1;
    }
    let detail = parts.join(": ");
    (
        summarize_upstream_error(is_connect, is_timeout, &detail),
        is_connect,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_sse_token_priority_order() {
        // 1. content wins when non-empty
        let j = serde_json::json!({
            "choices": [{
                "delta": {
                    "content": "hello",
                    "reasoning_content": "rc",
                    "reasoning": "r"
                },
                "text": "t"
            }]
        });
        assert_eq!(extract_sse_token(&j), Some("hello"));

        // 2. reasoning_content wins when content is empty
        let j = serde_json::json!({
            "choices": [{
                "delta": {
                    "content": "",
                    "reasoning_content": "thinking-rc",
                    "reasoning": "thinking-r"
                },
                "text": "t"
            }]
        });
        assert_eq!(extract_sse_token(&j), Some("thinking-rc"));

        // 3. reasoning (Ollama qwen3 style) wins when content and reasoning_content are empty/absent
        let j = serde_json::json!({
            "choices": [{
                "delta": {
                    "content": "",
                    "reasoning": "Okay"
                }
            }]
        });
        assert_eq!(extract_sse_token(&j), Some("Okay"));

        // 4. text fallback for /v1/completions
        let j = serde_json::json!({
            "choices": [{
                "delta": { "content": "" },
                "text": "completion-tok"
            }]
        });
        assert_eq!(extract_sse_token(&j), Some("completion-tok"));

        // All empty/missing -> None
        let j = serde_json::json!({
            "choices": [{
                "delta": { "content": "", "reasoning_content": "", "reasoning": "" },
                "text": ""
            }]
        });
        assert_eq!(extract_sse_token(&j), None);
    }

    #[test]
    fn resolve_remote_node_matches_case_insensitively_and_rejects_invalid() {
        let nodes = vec![
            murmur_core::RemoteNode {
                name: "RemoteBox".to_string(),
                url: "http://100.64.0.99:11435".to_string(),
                ephemeral: false,
                api_key_env: None,
                protocol: murmur_core::RemoteProtocol::OpenAi,
            },
            murmur_core::RemoteNode {
                name: "EmptyUrl".to_string(),
                url: String::new(),
                ephemeral: false,
                api_key_env: None,
                protocol: murmur_core::RemoteProtocol::OpenAi,
            },
        ];

        let (node, model) =
            resolve_remote_node(&nodes, "remotebox/qwen4-35b-a3b-ultra").expect("match");
        assert_eq!(node.name, "RemoteBox");
        assert_eq!(model, "qwen4-35b-a3b-ultra");

        assert!(resolve_remote_node(&nodes, "unknown/model").is_none());
        assert!(resolve_remote_node(&nodes, "remotebox/").is_none());
        assert!(resolve_remote_node(&nodes, "remotebox/   ").is_none());
        assert!(resolve_remote_node(&nodes, "emptyurl/model").is_none());
        assert!(resolve_remote_node(&nodes, "qwen4").is_none());
    }

    #[test]
    fn extract_non_stream_text_and_timings_support_dspy_and_fallbacks() {
        // 1. Standard non-streaming chat completion with llama/unsloth timings.
        let j = serde_json::json!({
            "choices": [{
                "message": {
                    "content": "def test_fuzz(): pass",
                    "reasoning_content": "thinking"
                }
            }],
            "timings": {
                "predicted_per_second": 98.4,
                "prompt_per_second": 1240.0
            }
        });
        assert_eq!(extract_non_stream_text(&j), Some("def test_fuzz(): pass"));
        let (dec, pre) = extract_non_stream_timings(&j, Duration::from_secs(2));
        assert!((dec - 98.4).abs() < 0.01);
        assert!((pre - 1240.0).abs() < 0.01);

        // 2. Falls back to reasoning_content when content is empty and estimates tok/s from usage.
        let j2 = serde_json::json!({
            "choices": [{
                "message": {
                    "content": "",
                    "reasoning_content": "analyzing harness"
                }
            }],
            "usage": { "completion_tokens": 100 }
        });
        assert_eq!(extract_non_stream_text(&j2), Some("analyzing harness"));
        let (dec2, pre2) = extract_non_stream_timings(&j2, Duration::from_secs(2));
        assert!((dec2 - 50.0).abs() < 0.01);
        assert_eq!(pre2, 0.0);

        // 3. Falls back to /v1/completions text field.
        let j3 = serde_json::json!({
            "choices": [{ "text": "completed text" }]
        });
        assert_eq!(extract_non_stream_text(&j3), Some("completed text"));
    }

    #[test]
    fn extract_swarm_sse_tokens_distinguishes_thinking_output_and_tool_calls() {
        let j = serde_json::json!({
            "choices": [{
                "delta": {
                    "reasoning_content": "plan step",
                    "content": "answer chunk",
                    "tool_calls": [{
                        "index": 0,
                        "function": {"name": "search", "arguments": "{\"q\":\"rust\"}"}
                    }]
                }
            }]
        });
        let toks = extract_swarm_sse_tokens(&j);
        assert_eq!(
            toks,
            vec![
                (SwarmTokenKind::Thinking, "plan step".to_string()),
                (SwarmTokenKind::Output, "answer chunk".to_string()),
                (SwarmTokenKind::ToolCall, "search({\"q\":\"rust\"}".to_string()),
            ]
        );

        let j_completion = serde_json::json!({
            "choices": [{ "text": "raw completion" }]
        });
        assert_eq!(
            extract_swarm_sse_tokens(&j_completion),
            vec![(SwarmTokenKind::Output, "raw completion".to_string())]
        );
    }

    #[test]
    fn extract_swarm_previews_and_infer_orchestrator_zero_config() {
        let payload = serde_json::json!({
            "messages": [
                {"role": "system", "content": "System instructions."},
                {"role": "user", "content": "First question"},
                {"role": "assistant", "content": "First reply"},
                {"role": "user", "content": "Latest user prompt"}
            ]
        });
        let (prompt, sys) = extract_swarm_previews(&payload);
        assert_eq!(prompt, "Latest user prompt");
        assert_eq!(sys.as_deref(), Some("System instructions."));

        let mut hdrs = HeaderMap::new();
        hdrs.insert("user-agent", HeaderValue::from_static("python-urllib/3.12"));
        assert_eq!(infer_orchestrator(&hdrs, None), "Local Client");

        hdrs.insert("user-agent", HeaderValue::from_static("dspy-client/2.5"));
        assert_eq!(infer_orchestrator(&hdrs, None), "DSPy");

        hdrs.insert("user-agent", HeaderValue::from_static("curl/8.7.1"));
        assert_eq!(infer_orchestrator(&hdrs, None), "curl");

        hdrs.insert(
            HeaderName::from_static(MURMUR_HDR_ORCHESTRATOR),
            HeaderValue::from_static("CustomBoss"),
        );
        assert_eq!(infer_orchestrator(&hdrs, None), "CustomBoss");
    }

    #[test]
    fn inline_think_splitter_handles_split_tags_utf8_and_plain_text() {
        let mut s = InlineThinkSplitter::default();
        let mut all = Vec::new();
        for chunk in [
            "pre ",
            "<thi",
            "nk>plan ✨",
            " step 2</th",
            "ink>final ",
            "answer<th",
        ] {
            all.extend(s.push(chunk));
        }
        if let Some(tail) = s.flush() {
            all.push(tail);
        }

        let mut think = String::new();
        let mut out = String::new();
        for (kind, text) in all {
            match kind {
                SwarmTokenKind::Thinking => think.push_str(&text),
                SwarmTokenKind::Output => out.push_str(&text),
                SwarmTokenKind::ToolCall => panic!("unexpected tool call"),
            }
        }
        assert_eq!(think, "plan ✨ step 2");
        assert_eq!(out, "pre final answer<th");
    }

    #[test]
    fn sanitize_ascii_header_value_strips_utf8_and_preserves_workspace_separator() {
        let orch = sanitize_ascii_header_value("Antigravity · FuzzerLLM", 128)
            .expect("sanitized orchestrator");
        assert_eq!(orch.to_str().unwrap(), "Antigravity - FuzzerLLM");
        assert_eq!(
            murmur_core::split_orchestrator_id(orch.to_str().unwrap()),
            ("Antigravity".to_string(), Some("FuzzerLLM".to_string()))
        );

        let messy = sanitize_ascii_header_value(
            "Fix 🚀 “bug” — retry → step 2…\r\nInjected: bad\tline",
            128,
        )
        .expect("sanitized messy goal");
        let s = messy.to_str().unwrap();
        assert!(s.bytes().all(|b| (0x20..=0x7E).contains(&b)));
        assert_eq!(s, "Fix \"bug\" - retry -> step 2... Injected: bad line");

        // Pure non-ASCII / control-only input yields None instead of an invalid header.
        assert!(sanitize_ascii_header_value("🚀🚀\r\n\t", 64).is_none());
    }

    #[test]
    fn legacy_x_hive_headers_fallback_and_ignore_generic_local_orch_sentinel() {
        let mut hdrs = HeaderMap::new();
        hdrs.insert("user-agent", HeaderValue::from_static("python-urllib/3.12"));
        hdrs.insert(
            HeaderName::from_static("x-hive-orchestrator"),
            HeaderValue::from_static("Antigravity - local-orch"),
        );
        hdrs.insert(
            HeaderName::from_static("x-hive-agent"),
            HeaderValue::from_static("coder-fuzzer"),
        );
        hdrs.insert(
            HeaderName::from_static("x-hive-task"),
            HeaderValue::from_static("fix"),
        );
        hdrs.insert(
            HeaderName::from_static("x-hive-goal"),
            HeaderValue::from_static("Fix FuzzerLLM harness"),
        );
        let parsed = SwarmHeaders::from_request(&hdrs, None, None, 1_000, 7);
        assert!(
            parsed.explicit_orchestrator.is_none(),
            "generic legacy 'Antigravity - local-orch' without workspace must defer to smart correlation"
        );
        assert_eq!(parsed.orchestrator, "Local Client");
        assert_eq!(parsed.agent_name.as_deref(), Some("coder-fuzzer"));
        assert_eq!(parsed.task_type.as_deref(), Some("fix"));
        assert_eq!(parsed.goal.as_deref(), Some("Fix FuzzerLLM harness"));

        // With an explicit workspace header, compose canonical project Core.
        hdrs.insert(
            HeaderName::from_static("x-hive-workspace"),
            HeaderValue::from_static("FuzzerLLM"),
        );
        let with_ws = SwarmHeaders::from_request(&hdrs, None, None, 1_000, 8);
        assert_eq!(with_ws.orchestrator, "Antigravity · FuzzerLLM");
    }

    #[test]
    fn summarize_upstream_error_preserves_prefix_and_source_detail() {
        assert_eq!(
            summarize_upstream_error(true, false, ""),
            "connection refused"
        );
        assert_eq!(
            summarize_upstream_error(true, false, "tcp connect error"),
            "connection refused (tcp connect error)"
        );
        assert_eq!(
            summarize_upstream_error(false, true, "operation timed out"),
            "upstream timed out"
        );
        assert_eq!(
            summarize_upstream_error(false, true, "error sending request: connection reset"),
            "upstream timed out (error sending request: connection reset)"
        );
        assert_eq!(
            summarize_upstream_error(false, false, "broken pipe"),
            "broken pipe"
        );
    }

    #[test]
    fn direct_openai_uses_one_modern_limit_and_other_providers_keep_their_own() {
        let mut body = serde_json::json!({"max_tokens":99});
        normalize_openai_limit("https://api.deepseek.com/v1/chat/completions", body.as_object_mut().unwrap());
        assert_eq!(body["max_tokens"], 99);
        let endpoint = "https://api.openai.com/v1/chat/completions";
        normalize_openai_limit(endpoint, body.as_object_mut().unwrap());
        assert_eq!(body, serde_json::json!({"max_completion_tokens":99}));
        body["max_tokens"] = Value::from(54);
        normalize_openai_limit(endpoint, body.as_object_mut().unwrap());
        assert_eq!(body, serde_json::json!({"max_completion_tokens":99}));
    }

    #[test]
    fn normalize_upstream_thinking_flags_translates_for_ollama_vllm_and_cloud() {
        // 1. Remote Ollama (:11434) -> think: false, strips no_think & chat_template_kwargs
        let mut ollama_body = serde_json::json!({
            "model": "qwen3.8-27b-coder390:latest",
            "no_think": true,
            "chat_template_kwargs": { "enable_thinking": false }
        });
        normalize_upstream_thinking_flags(
            ollama_body.as_object_mut().unwrap(),
            None,
            "http://100.91.142.4:11434/v1/chat/completions",
            "qwen3.8-27b-coder390:latest",
        );
        assert!(ollama_body.get("no_think").is_none());
        assert!(ollama_body.get("chat_template_kwargs").is_none());
        assert_eq!(ollama_body["think"], false);
        assert_eq!(ollama_body["reasoning_effort"], "none");

        // 2. Colab trycloudflare vLLM -> strips no_think, preserves chat_template_kwargs
        let mut colab_body = serde_json::json!({
            "model": "Qwen3.8-27B-Coder390",
            "no_think": true
        });
        normalize_upstream_thinking_flags(
            colab_body.as_object_mut().unwrap(),
            None,
            "https://example.trycloudflare.com/v1/chat/completions",
            "Qwen3.8-27B-Coder390",
        );
        assert!(colab_body.get("no_think").is_none());
        assert_eq!(
            colab_body["chat_template_kwargs"]["enable_thinking"],
            false
        );

        // 3. Strict cloud Anthropic via aggregator -> strips both no_think and chat_template_kwargs
        let mut cloud_body = serde_json::json!({
            "model": "~anthropic/claude-haiku-latest",
            "no_think": true,
            "chat_template_kwargs": { "enable_thinking": false }
        });
        normalize_upstream_thinking_flags(
            cloud_body.as_object_mut().unwrap(),
            None,
            "https://inference-api.nousresearch.com/v1/chat/completions",
            "~anthropic/claude-haiku-latest",
        );
        assert!(cloud_body.get("no_think").is_none());
        assert!(cloud_body.get("chat_template_kwargs").is_none());
    }
}
