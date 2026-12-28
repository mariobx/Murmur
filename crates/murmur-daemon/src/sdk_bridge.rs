#![forbid(unsafe_code)]

use std::collections::{BTreeMap, VecDeque};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Instant;

use axum::body::Body;
use axum::extract::{OriginalUri, Path, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Json, Response};
use bytes::Bytes;
use futures_util::StreamExt;
use murmur_core::{
    AppConfig, BackendKind, SwarmEvent, SwarmTokenKind, OpenAiErrorBody, OpenAiErrorResponse,
    RemoteNode, RemoteProtocol, RouteDecision,
};
use serde_json::{Map, Value, json};
use tracing::{debug, warn};

use crate::backends::backend_base_url;
use crate::otlp::{LlmTraceCollector, parse_incoming_trace_context, split_inline_think};
use crate::router::{
    SwarmHeaders, SwarmRunGuard, OptionalClientIp, StreamPeekMeta, extract_error_message_from_body,
    extract_swarm_previews, format_stream_label, header_str, is_hop_by_hop, resolve_remote_node,
};
use crate::state::{ActiveRequestGuard, DaemonState, now_epoch, now_epoch_ms};
use crate::wakelock::InferenceGuard;

const ANTHROPIC_VERSION_DEFAULT: &str = "2023-06-01";
const DEFAULT_ANTHROPIC_MAX_TOKENS: u64 = 4096;
const MAX_SSE_LINE_BYTES: usize = 64 * 1024;
const MAX_NON_STREAM_PEEK_BYTES: usize = 512 * 1024;

// ============================================================================
// Core protocol enums & normalized intermediate representation
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InboundProtocol {
    OpenAiChat,
    AnthropicMessages,
    OpenAiResponses,
    GeminiNative,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UpstreamProtocol {
    OpenAi,
    Anthropic,
    Gemini,
}

enum BridgeTarget {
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

impl BridgeTarget {
    fn target_model(&self) -> &str {
        match self {
            Self::Local { target_model, .. } | Self::Remote { target_model, .. } => target_model,
        }
    }

    fn provider_label(&self) -> String {
        match self {
            Self::Local { backend, .. } => backend.to_string(),
            Self::Remote { node, .. } => format!("remote:{}", node.name),
        }
    }

    fn trace_node(&self) -> String {
        match self {
            Self::Local { .. } => "local".to_string(),
            Self::Remote { node, .. } => node.name.clone(),
        }
    }

    fn base_url(&self) -> String {
        match self {
            Self::Local { base_url, .. } => base_url.clone(),
            Self::Remote { node, .. } => node.api_base_url(),
        }
    }

    fn upstream_protocol(&self) -> UpstreamProtocol {
        match self {
            Self::Local { .. } => UpstreamProtocol::OpenAi,
            Self::Remote { node, .. } => match node.effective_protocol() {
                RemoteProtocol::OpenAi => UpstreamProtocol::OpenAi,
                RemoteProtocol::Anthropic => UpstreamProtocol::Anthropic,
                RemoteProtocol::Gemini => UpstreamProtocol::Gemini,
            },
        }
    }

    fn is_ephemeral_remote(&self) -> bool {
        matches!(self, Self::Remote { node, .. } if node.ephemeral)
    }

    fn local_backend(&self) -> Option<BackendKind> {
        match self {
            Self::Local { backend, .. } => Some(*backend),
            Self::Remote { .. } => None,
        }
    }
}

enum TargetError {
    NotFound {
        requested: String,
    },
    BackendOffline {
        backend: BackendKind,
        target_model: String,
        base_url: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NormalizedEvent {
    Thinking(String),
    Text(String),
    ToolCallDelta {
        index: usize,
        id: Option<String>,
        name: Option<String>,
        arguments: Option<String>,
    },
    Usage {
        prompt_tokens: Option<u64>,
        completion_tokens: Option<u64>,
        reasoning_tokens: Option<u64>,
    },
    FinishReason(String),
}

#[derive(Debug, Clone, Default)]
struct AccumulatedToolCall {
    id: String,
    name: String,
    arguments: String,
}

#[derive(Debug, Clone, Default)]
struct AggregatedResponse {
    thinking: String,
    text: String,
    tool_calls: BTreeMap<usize, AccumulatedToolCall>,
    finish_reason: Option<String>,
    prompt_tokens: u64,
    completion_tokens: u64,
    reasoning_tokens: u64,
}

impl AggregatedResponse {
    fn apply(&mut self, ev: &NormalizedEvent) {
        match ev {
            NormalizedEvent::Thinking(t) => self.thinking.push_str(t),
            NormalizedEvent::Text(t) => self.text.push_str(t),
            NormalizedEvent::ToolCallDelta {
                index,
                id,
                name,
                arguments,
            } => {
                let entry = self.tool_calls.entry(*index).or_default();
                if let Some(i) = id
                    && !i.is_empty()
                {
                    entry.id = i.clone();
                }
                if let Some(n) = name
                    && !n.is_empty()
                {
                    entry.name.push_str(n);
                }
                if let Some(a) = arguments
                    && !a.is_empty()
                {
                    entry.arguments.push_str(a);
                }
            }
            NormalizedEvent::Usage {
                prompt_tokens,
                completion_tokens,
                reasoning_tokens,
            } => {
                if let Some(p) = prompt_tokens {
                    self.prompt_tokens = *p;
                }
                if let Some(c) = completion_tokens {
                    self.completion_tokens = *c;
                }
                if let Some(r) = reasoning_tokens {
                    self.reasoning_tokens = *r;
                }
            }
            NormalizedEvent::FinishReason(r) => {
                self.finish_reason = Some(r.clone());
            }
        }
    }

    fn effective_finish_reason(&self) -> &str {
        if let Some(ref r) = self.finish_reason {
            return r.as_str();
        }
        if !self.tool_calls.is_empty() {
            "tool_calls"
        } else {
            "stop"
        }
    }
}

// ============================================================================
// Target resolution, URL & auth helpers
// ============================================================================

pub(crate) fn gemini_api_root(node: &RemoteNode) -> String {
    let base = node.api_base_url();
    if let Some(stripped) = base.strip_suffix("/v1beta/openai") {
        stripped.trim_end_matches('/').to_string()
    } else if let Some(stripped) = base.strip_suffix("/v1beta") {
        stripped.trim_end_matches('/').to_string()
    } else {
        base
    }
}

fn is_placeholder_key(raw: &str) -> bool {
    let t = raw.trim();
    t.is_empty()
        || t.eq_ignore_ascii_case("local")
        || t.eq_ignore_ascii_case("none")
        || t.eq_ignore_ascii_case("dummy")
        || t.eq_ignore_ascii_case("placeholder")
}

fn extract_bearer_token(headers: &HeaderMap) -> Option<String> {
    let raw = header_str(headers, "authorization")?;
    let token = raw
        .strip_prefix("Bearer ")
        .or_else(|| raw.strip_prefix("bearer "))
        .unwrap_or(&raw)
        .trim();
    if is_placeholder_key(token) {
        None
    } else {
        Some(token.to_string())
    }
}

fn resolve_anthropic_api_key(
    config: &AppConfig,
    node: &RemoteNode,
    incoming_headers: &HeaderMap,
    prefer_incoming: bool,
) -> Option<String> {
    let incoming = header_str(incoming_headers, "x-api-key")
        .filter(|k| !is_placeholder_key(k))
        .or_else(|| extract_bearer_token(incoming_headers));
    let from_env = node
        .api_key_env
        .as_deref()
        .and_then(|env_key| crate::google_auth::resolve_node_api_key(config, env_key))
        .map(|s| s.expose().to_string())
        .filter(|s| !s.is_empty());

    if prefer_incoming {
        incoming.or(from_env)
    } else {
        from_env.or(incoming)
    }
}

fn resolve_gemini_api_key(
    config: &AppConfig,
    node: &RemoteNode,
    incoming_headers: &HeaderMap,
    query_key: Option<&str>,
    prefer_incoming: bool,
) -> Option<String> {
    let incoming = header_str(incoming_headers, "x-goog-api-key")
        .filter(|k| !is_placeholder_key(k))
        .or_else(|| {
            query_key
                .map(str::trim)
                .filter(|k| !is_placeholder_key(k))
                .map(str::to_string)
        })
        .or_else(|| extract_bearer_token(incoming_headers));
    let from_env = node
        .api_key_env
        .as_deref()
        .and_then(|env_key| crate::google_auth::resolve_node_api_key(config, env_key))
        .map(|s| s.expose().to_string())
        .filter(|s| !s.is_empty());

    if prefer_incoming {
        incoming.or(from_env)
    } else {
        from_env.or(incoming)
    }
}

fn extract_query_param(query: Option<&str>, key: &str) -> Option<String> {
    let q = query?;
    for pair in q.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k == key
            && !v.trim().is_empty()
        {
            return Some(v.trim().to_string());
        }
    }
    None
}

async fn resolve_bridge_target(
    state: &DaemonState,
    asked_model: &str,
    protocol_hint: Option<RemoteProtocol>,
) -> Result<BridgeTarget, TargetError> {
    let eff_cfg = state.effective_config();
    let effective_nodes = eff_cfg.effective_remote_nodes();

    // 1. Explicit `<node>/<model>` prefix always wins.
    if let Some((node, stripped_model)) = resolve_remote_node(&effective_nodes, asked_model) {
        return Ok(BridgeTarget::Remote {
            node: node.clone(),
            target_model: stripped_model.to_string(),
        });
    }

    let asked_lower = asked_model.trim().to_ascii_lowercase();

    // 2. Implicit default remote provider routing for native SDK model names.
    if protocol_hint == Some(RemoteProtocol::Anthropic) && asked_lower.starts_with("claude-")
        && let Some(node) = effective_nodes
            .iter()
            .find(|n| !n.url.is_empty() && n.effective_protocol() == RemoteProtocol::Anthropic)
            .or_else(|| {
                effective_nodes
                    .iter()
                    .find(|n| !n.url.is_empty() && n.name.eq_ignore_ascii_case("anthropic"))
            })
    {
        return Ok(BridgeTarget::Remote {
            node: node.clone(),
            target_model: asked_model.trim().to_string(),
        });
    }

    if protocol_hint == Some(RemoteProtocol::Gemini) && asked_lower.starts_with("gemini-")
        && let Some(node) = effective_nodes
            .iter()
            .find(|n| !n.url.is_empty() && n.effective_protocol() == RemoteProtocol::Gemini)
            .or_else(|| {
                effective_nodes
                    .iter()
                    .find(|n| !n.url.is_empty() && n.name.eq_ignore_ascii_case("gemini"))
            })
    {
        return Ok(BridgeTarget::Remote {
            node: node.clone(),
            target_model: asked_model.trim().to_string(),
        });
    }

    // 3. Fall back to local backend routing via ModelRegistry.
    let probe = state.prober.probe_all(&state.config, false).await;
    match state
        .registry
        .resolve_route(asked_model, false, &probe.probes)
    {
        RouteDecision::NotFound { requested } => Err(TargetError::NotFound { requested }),
        RouteDecision::Matched {
            backend,
            target_model,
            backend_online,
            ..
        } => {
            let base_url = backend_base_url(&state.config, backend)
                .trim_end_matches('/')
                .to_string();
            if !backend_online {
                Err(TargetError::BackendOffline {
                    backend,
                    target_model,
                    base_url,
                })
            } else {
                Ok(BridgeTarget::Local {
                    backend,
                    target_model,
                    base_url,
                })
            }
        }
    }
}

fn protocol_error_response(
    protocol: InboundProtocol,
    status: StatusCode,
    err_type: &str,
    code: &str,
    message: String,
) -> Response {
    match protocol {
        InboundProtocol::AnthropicMessages => (
            status,
            Json(json!({
                "type": "error",
                "error": {
                    "type": err_type,
                    "message": message,
                }
            })),
        )
            .into_response(),
        InboundProtocol::GeminiNative => (
            status,
            Json(json!({
                "error": {
                    "code": status.as_u16(),
                    "message": message,
                    "status": code.to_ascii_uppercase(),
                }
            })),
        )
            .into_response(),
        InboundProtocol::OpenAiChat | InboundProtocol::OpenAiResponses => (
            status,
            Json(OpenAiErrorResponse {
                error: OpenAiErrorBody {
                    message,
                    error_type: err_type.to_string(),
                    param: None,
                    code: Some(code.to_string()),
                },
            }),
        )
            .into_response(),
    }
}

#[allow(clippy::too_many_arguments)]
fn record_offline_swarm_events(
    state: &DaemonState,
    incoming_headers: &HeaderMap,
    client_ip: Option<SocketAddr>,
    parent_span_id: Option<&str>,
    backend: BackendKind,
    asked_model: &str,
    target_model: &str,
    prompt_preview: String,
    system_preview: Option<String>,
    wants_stream: bool,
) {
    let now_ms = now_epoch_ms();
    let req_seq = state.next_request_id();
    let req_id = format!("{target_model}#{req_seq}");
    let swarm_hdrs = SwarmHeaders::from_request(
        incoming_headers,
        client_ip,
        parent_span_id,
        now_ms,
        req_seq,
    )
    .with_smart_correlation(
        state,
        "local",
        target_model,
        &prompt_preview,
        system_preview.as_deref(),
    );
    swarm_hdrs.emit_goal_pulse_if_set(state, now_ms);
    state.record_swarm_event(SwarmEvent::Dispatch {
        ts_ms: now_ms,
        request_id: req_id.clone(),
        correlation_id: Some(swarm_hdrs.correlation_id.clone()),
        parent_request_id: swarm_hdrs.parent_request_id,
        orchestrator: swarm_hdrs.orchestrator,
        agent_name: swarm_hdrs.agent_name,
        node: "local".to_string(),
        backend,
        model: target_model.to_string(),
        asked_model: asked_model.to_string(),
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
        model: target_model.to_string(),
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

// ============================================================================
// Pure Request Translators
// ============================================================================

fn flatten_text_blocks(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Array(arr) => {
            let mut parts = Vec::new();
            for item in arr {
                if let Some(s) = item.as_str() {
                    parts.push(s.to_string());
                } else if let Some(t) = item.get("text").and_then(Value::as_str) {
                    parts.push(t.to_string());
                } else if let Some(c) = item.get("content").and_then(Value::as_str) {
                    parts.push(c.to_string());
                }
            }
            parts.join("\n")
        }
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// Converts an Anthropic `/v1/messages` JSON payload into canonical OpenAI `/v1/chat/completions`.
fn anthropic_req_to_openai(payload: &Value, target_model: &str) -> Value {
    let mut messages: Vec<Value> = Vec::new();

    if let Some(system_val) = payload.get("system") {
        let sys_text = flatten_text_blocks(system_val);
        if !sys_text.trim().is_empty() {
            messages.push(json!({ "role": "system", "content": sys_text }));
        }
    }

    if let Some(in_msgs) = payload.get("messages").and_then(Value::as_array) {
        for msg in in_msgs {
            let role = msg.get("role").and_then(Value::as_str).unwrap_or("user");
            match msg.get("content") {
                Some(Value::String(s)) => {
                    messages.push(json!({ "role": role, "content": s }));
                }
                Some(Value::Array(blocks)) => {
                    if role == "assistant" {
                        let mut text_parts = Vec::new();
                        let mut tool_calls = Vec::new();
                        for block in blocks {
                            match block.get("type").and_then(Value::as_str) {
                                Some("text") => {
                                    if let Some(t) = block.get("text").and_then(Value::as_str) {
                                        text_parts.push(t.to_string());
                                    }
                                }
                                Some("tool_use") => {
                                    let id = block
                                        .get("id")
                                        .and_then(Value::as_str)
                                        .unwrap_or("call_0");
                                    let name =
                                        block.get("name").and_then(Value::as_str).unwrap_or("");
                                    let input = block
                                        .get("input")
                                        .map(|v| serde_json::to_string(v).unwrap_or_default())
                                        .unwrap_or_else(|| "{}".to_string());
                                    tool_calls.push(json!({
                                        "id": id,
                                        "type": "function",
                                        "function": {
                                            "name": name,
                                            "arguments": input,
                                        }
                                    }));
                                }
                                _ => {}
                            }
                        }
                        let mut out_msg = Map::new();
                        out_msg.insert("role".to_string(), Value::String("assistant".to_string()));
                        if !text_parts.is_empty() || tool_calls.is_empty() {
                            out_msg.insert(
                                "content".to_string(),
                                Value::String(text_parts.join("\n")),
                            );
                        } else {
                            out_msg.insert("content".to_string(), Value::Null);
                        }
                        if !tool_calls.is_empty() {
                            out_msg.insert("tool_calls".to_string(), Value::Array(tool_calls));
                        }
                        messages.push(Value::Object(out_msg));
                    } else {
                        let mut user_parts: Vec<Value> = Vec::new();
                        let mut has_image = false;
                        for block in blocks {
                            match block.get("type").and_then(Value::as_str) {
                                Some("tool_result") => {
                                    let tool_use_id = block
                                        .get("tool_use_id")
                                        .and_then(Value::as_str)
                                        .unwrap_or("");
                                    let content = block
                                        .get("content")
                                        .map(flatten_text_blocks)
                                        .unwrap_or_default();
                                    messages.push(json!({
                                        "role": "tool",
                                        "tool_call_id": tool_use_id,
                                        "content": content,
                                    }));
                                }
                                Some("text") => {
                                    if let Some(t) = block.get("text").and_then(Value::as_str) {
                                        user_parts.push(json!({ "type": "text", "text": t }));
                                    }
                                }
                                Some("image") => {
                                    if let Some(src) = block.get("source") {
                                        let media_type = src
                                            .get("media_type")
                                            .and_then(Value::as_str)
                                            .unwrap_or("image/png");
                                        if let Some(data) = src.get("data").and_then(Value::as_str)
                                        {
                                            has_image = true;
                                            user_parts.push(json!({
                                                "type": "image_url",
                                                "image_url": {
                                                    "url": format!("data:{media_type};base64,{data}")
                                                }
                                            }));
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                        if !user_parts.is_empty() {
                            if has_image {
                                messages.push(json!({ "role": role, "content": user_parts }));
                            } else {
                                let joined: Vec<&str> = user_parts
                                    .iter()
                                    .filter_map(|p| p.get("text").and_then(Value::as_str))
                                    .collect();
                                messages.push(json!({
                                    "role": role,
                                    "content": joined.join("\n"),
                                }));
                            }
                        }
                    }
                }
                _ => {
                    messages.push(json!({ "role": role, "content": "" }));
                }
            }
        }
    }

    let mut out = Map::new();
    out.insert("model".to_string(), Value::String(target_model.to_string()));
    out.insert("messages".to_string(), Value::Array(messages));
    if let Some(v) = payload.get("max_tokens") {
        out.insert("max_tokens".to_string(), v.clone());
    }
    if let Some(v) = payload.get("temperature") {
        out.insert("temperature".to_string(), v.clone());
    }
    if let Some(v) = payload.get("top_p") {
        out.insert("top_p".to_string(), v.clone());
    }
    if let Some(v) = payload.get("stop_sequences") {
        out.insert("stop".to_string(), v.clone());
    }
    let stream = payload
        .get("stream")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    out.insert("stream".to_string(), Value::Bool(stream));

    if let Some(tools) = payload.get("tools").and_then(Value::as_array) {
        let converted: Vec<Value> = tools
            .iter()
            .filter_map(|t| {
                let name = t.get("name").and_then(Value::as_str)?;
                let mut func = Map::new();
                func.insert("name".to_string(), Value::String(name.to_string()));
                if let Some(desc) = t.get("description") {
                    func.insert("description".to_string(), desc.clone());
                }
                if let Some(schema) = t.get("input_schema") {
                    func.insert("parameters".to_string(), schema.clone());
                }
                Some(json!({ "type": "function", "function": Value::Object(func) }))
            })
            .collect();
        if !converted.is_empty() {
            out.insert("tools".to_string(), Value::Array(converted));
        }
    }

    if let Some(tc) = payload.get("tool_choice") {
        match tc.get("type").and_then(Value::as_str) {
            Some("auto") => {
                out.insert("tool_choice".to_string(), Value::String("auto".to_string()));
            }
            Some("any") => {
                out.insert(
                    "tool_choice".to_string(),
                    Value::String("required".to_string()),
                );
            }
            Some("none") => {
                out.insert("tool_choice".to_string(), Value::String("none".to_string()));
            }
            Some("tool") => {
                if let Some(name) = tc.get("name").and_then(Value::as_str) {
                    out.insert(
                        "tool_choice".to_string(),
                        json!({ "type": "function", "function": { "name": name } }),
                    );
                }
            }
            _ => {}
        }
    }

    Value::Object(out)
}

/// Converts an OpenAI `/v1/responses` JSON payload into canonical OpenAI `/v1/chat/completions`.
fn responses_req_to_openai(payload: &Value, target_model: &str) -> Value {
    let mut messages: Vec<Value> = Vec::new();

    if let Some(instructions) = payload
        .get("instructions")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        messages.push(json!({ "role": "system", "content": instructions }));
    }

    match payload.get("input") {
        Some(Value::String(s)) => {
            messages.push(json!({ "role": "user", "content": s }));
        }
        Some(Value::Array(items)) => {
            for item in items {
                if let Some(s) = item.as_str() {
                    messages.push(json!({ "role": "user", "content": s }));
                    continue;
                }
                match item.get("type").and_then(Value::as_str) {
                    Some("function_call") => {
                        let call_id = item
                            .get("call_id")
                            .or_else(|| item.get("id"))
                            .and_then(Value::as_str)
                            .unwrap_or("call_0");
                        let name = item.get("name").and_then(Value::as_str).unwrap_or("");
                        let arguments = item
                            .get("arguments")
                            .and_then(Value::as_str)
                            .unwrap_or("{}");
                        messages.push(json!({
                            "role": "assistant",
                            "content": Value::Null,
                            "tool_calls": [{
                                "id": call_id,
                                "type": "function",
                                "function": { "name": name, "arguments": arguments }
                            }]
                        }));
                        continue;
                    }
                    Some("function_call_output") => {
                        let call_id = item
                            .get("call_id")
                            .and_then(Value::as_str)
                            .unwrap_or("call_0");
                        let output = item
                            .get("output")
                            .map(flatten_text_blocks)
                            .unwrap_or_default();
                        messages.push(json!({
                            "role": "tool",
                            "tool_call_id": call_id,
                            "content": output,
                        }));
                        continue;
                    }
                    _ => {}
                }

                let role = item.get("role").and_then(Value::as_str).unwrap_or("user");
                let content = item
                    .get("content")
                    .map(|c| match c {
                        Value::String(s) => Value::String(s.clone()),
                        Value::Array(parts) => {
                            let mut text_only = true;
                            let mut converted_parts = Vec::new();
                            for part in parts {
                                match part.get("type").and_then(Value::as_str) {
                                    Some("input_image") | Some("image_url") => {
                                        text_only = false;
                                        if let Some(img) = part.get("image_url") {
                                            let url_obj = if img.is_string() {
                                                json!({ "url": img })
                                            } else {
                                                img.clone()
                                            };
                                            converted_parts.push(json!({
                                                "type": "image_url",
                                                "image_url": url_obj,
                                            }));
                                        }
                                    }
                                    _ => {
                                        if let Some(t) = part.get("text").and_then(Value::as_str) {
                                            converted_parts
                                                .push(json!({ "type": "text", "text": t }));
                                        }
                                    }
                                }
                            }
                            if text_only {
                                let joined: Vec<&str> = converted_parts
                                    .iter()
                                    .filter_map(|p| p.get("text").and_then(Value::as_str))
                                    .collect();
                                Value::String(joined.join("\n"))
                            } else {
                                Value::Array(converted_parts)
                            }
                        }
                        other => Value::String(flatten_text_blocks(other)),
                    })
                    .unwrap_or_else(|| Value::String(String::new()));
                messages.push(json!({ "role": role, "content": content }));
            }
        }
        _ => {}
    }

    let mut out = Map::new();
    out.insert("model".to_string(), Value::String(target_model.to_string()));
    out.insert("messages".to_string(), Value::Array(messages));
    if let Some(v) = payload
        .get("max_output_tokens")
        .or_else(|| payload.get("max_tokens"))
    {
        out.insert("max_tokens".to_string(), v.clone());
    }
    if let Some(v) = payload.get("temperature") {
        out.insert("temperature".to_string(), v.clone());
    }
    if let Some(v) = payload.get("top_p") {
        out.insert("top_p".to_string(), v.clone());
    }
    let stream = payload
        .get("stream")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    out.insert("stream".to_string(), Value::Bool(stream));

    if let Some(tools) = payload.get("tools").and_then(Value::as_array) {
        let converted: Vec<Value> = tools
            .iter()
            .filter_map(|t| {
                if t.get("function").is_some() {
                    return Some(t.clone());
                }
                if t.get("type").and_then(Value::as_str) == Some("function")
                    && let Some(name) = t.get("name").and_then(Value::as_str)
                {
                    let mut func = Map::new();
                    func.insert("name".to_string(), Value::String(name.to_string()));
                    if let Some(desc) = t.get("description") {
                        func.insert("description".to_string(), desc.clone());
                    }
                    if let Some(params) = t.get("parameters") {
                        func.insert("parameters".to_string(), params.clone());
                    }
                    return Some(json!({ "type": "function", "function": Value::Object(func) }));
                }
                None
            })
            .collect();
        if !converted.is_empty() {
            out.insert("tools".to_string(), Value::Array(converted));
        }
    }

    Value::Object(out)
}

/// Converts a Google Gemini `generateContent` JSON payload into canonical OpenAI `/v1/chat/completions`.
fn gemini_req_to_openai(payload: &Value, target_model: &str, stream: bool) -> Value {
    let mut messages: Vec<Value> = Vec::new();

    if let Some(sys) = payload
        .get("systemInstruction")
        .or_else(|| payload.get("system_instruction"))
    {
        let sys_text = sys
            .get("parts")
            .map(flatten_text_blocks)
            .unwrap_or_else(|| flatten_text_blocks(sys));
        if !sys_text.trim().is_empty() {
            messages.push(json!({ "role": "system", "content": sys_text }));
        }
    }

    if let Some(contents) = payload.get("contents").and_then(Value::as_array) {
        let mut tc_counter = 0usize;
        for entry in contents {
            let role = match entry.get("role").and_then(Value::as_str) {
                Some("model") | Some("assistant") => "assistant",
                Some("system") => "system",
                _ => "user",
            };
            let Some(parts) = entry.get("parts").and_then(Value::as_array) else {
                continue;
            };
            let mut text_parts = Vec::new();
            let mut image_parts = Vec::new();
            let mut tool_calls = Vec::new();
            let mut tool_responses = Vec::new();

            for part in parts {
                if part.get("thought").and_then(Value::as_bool) == Some(true) {
                    continue;
                }
                if let Some(t) = part.get("text").and_then(Value::as_str) {
                    text_parts.push(t.to_string());
                } else if let Some(inline) =
                    part.get("inlineData").or_else(|| part.get("inline_data"))
                    && let Some(data) = inline.get("data").and_then(Value::as_str)
                {
                    let mime = inline
                        .get("mimeType")
                        .or_else(|| inline.get("mime_type"))
                        .and_then(Value::as_str)
                        .unwrap_or("image/png");
                    image_parts.push(json!({
                        "type": "image_url",
                        "image_url": { "url": format!("data:{mime};base64,{data}") }
                    }));
                } else if let Some(fc) = part
                    .get("functionCall")
                    .or_else(|| part.get("function_call"))
                {
                    let name = fc.get("name").and_then(Value::as_str).unwrap_or("");
                    let args = fc
                        .get("args")
                        .map(|v| serde_json::to_string(v).unwrap_or_default())
                        .unwrap_or_else(|| "{}".to_string());
                    let id = format!("call_{tc_counter}");
                    tc_counter += 1;
                    tool_calls.push(json!({
                        "id": id,
                        "type": "function",
                        "function": { "name": name, "arguments": args }
                    }));
                } else if let Some(fr) = part
                    .get("functionResponse")
                    .or_else(|| part.get("function_response"))
                {
                    let name = fr.get("name").and_then(Value::as_str).unwrap_or("tool");
                    let content = fr
                        .get("response")
                        .map(|v| serde_json::to_string(v).unwrap_or_default())
                        .unwrap_or_default();
                    tool_responses.push(json!({
                        "role": "tool",
                        "tool_call_id": name,
                        "content": content,
                    }));
                }
            }

            if !tool_responses.is_empty() {
                messages.extend(tool_responses);
            }
            if !text_parts.is_empty() || !image_parts.is_empty() || !tool_calls.is_empty() {
                let mut msg = Map::new();
                msg.insert("role".to_string(), Value::String(role.to_string()));
                if !image_parts.is_empty() {
                    let mut combined: Vec<Value> = text_parts
                        .into_iter()
                        .map(|t| json!({ "type": "text", "text": t }))
                        .collect();
                    combined.extend(image_parts);
                    msg.insert("content".to_string(), Value::Array(combined));
                } else if !text_parts.is_empty() || tool_calls.is_empty() {
                    msg.insert("content".to_string(), Value::String(text_parts.join("\n")));
                } else {
                    msg.insert("content".to_string(), Value::Null);
                }
                if !tool_calls.is_empty() {
                    msg.insert("tool_calls".to_string(), Value::Array(tool_calls));
                }
                messages.push(Value::Object(msg));
            }
        }
    }

    let mut out = Map::new();
    out.insert("model".to_string(), Value::String(target_model.to_string()));
    out.insert("messages".to_string(), Value::Array(messages));
    out.insert("stream".to_string(), Value::Bool(stream));

    if let Some(cfg) = payload
        .get("generationConfig")
        .or_else(|| payload.get("generation_config"))
    {
        if let Some(v) = cfg.get("temperature") {
            out.insert("temperature".to_string(), v.clone());
        }
        if let Some(v) = cfg.get("topP").or_else(|| cfg.get("top_p")) {
            out.insert("top_p".to_string(), v.clone());
        }
        if let Some(v) = cfg
            .get("maxOutputTokens")
            .or_else(|| cfg.get("max_output_tokens"))
        {
            out.insert("max_tokens".to_string(), v.clone());
        }
        if let Some(v) = cfg
            .get("stopSequences")
            .or_else(|| cfg.get("stop_sequences"))
        {
            out.insert("stop".to_string(), v.clone());
        }
    }

    if let Some(tools) = payload.get("tools").and_then(Value::as_array) {
        let mut converted = Vec::new();
        for tool in tools {
            if let Some(decls) = tool
                .get("functionDeclarations")
                .or_else(|| tool.get("function_declarations"))
                .and_then(Value::as_array)
            {
                for d in decls {
                    if let Some(name) = d.get("name").and_then(Value::as_str) {
                        let mut func = Map::new();
                        func.insert("name".to_string(), Value::String(name.to_string()));
                        if let Some(desc) = d.get("description") {
                            func.insert("description".to_string(), desc.clone());
                        }
                        if let Some(params) = d.get("parameters") {
                            func.insert("parameters".to_string(), params.clone());
                        }
                        converted.push(json!({ "type": "function", "function": Value::Object(func) }));
                    }
                }
            }
        }
        if !converted.is_empty() {
            out.insert("tools".to_string(), Value::Array(converted));
        }
    }

    Value::Object(out)
}

/// Converts a canonical OpenAI `/v1/chat/completions` JSON payload into Anthropic `/v1/messages`.
pub(crate) fn openai_req_to_anthropic(payload: &Value, target_model: &str) -> Value {
    translate_messages(payload, target_model, ANTHROPIC_VERSION_DEFAULT)
}

fn supports_sampling(model: &str, version: &str) -> bool {
    // https://platform.claude.com/docs/en/api/migration-2026-10-21
    if version >= "2026-10-21" {
        return false;
    }
    let lower = model.to_ascii_lowercase();
    let Some(claude) = lower.strip_prefix("claude-") else { return true };
    if claude.starts_with("mythos") {
        return false;
    }
    let mut parts = claude.split(['-', '.']).skip_while(|part| !part.starts_with(|c: char| c.is_ascii_digit()));
    match parts.next().and_then(|s| s.parse::<u32>().ok()) {
        Some(4) => !parts.next().and_then(|s| s.parse::<u32>().ok())
            .is_some_and(|minor| (7..100).contains(&minor)),
        Some(major) => major < 5,
        None => true,
    }
}

fn translate_messages(payload: &Value, target_model: &str, version: &str) -> Value {
    let mut system_parts: Vec<String> = Vec::new();
    let mut anth_messages: Vec<Value> = Vec::new();

    if let Some(msgs) = payload.get("messages").and_then(Value::as_array) {
        for msg in msgs {
            let role = msg.get("role").and_then(Value::as_str).unwrap_or("user");
            match role {
                "system" | "developer" => {
                    if let Some(c) = msg.get("content") {
                        let text = flatten_text_blocks(c);
                        if !text.trim().is_empty() {
                            system_parts.push(text);
                        }
                    }
                }
                "tool" => {
                    let tool_use_id = msg
                        .get("tool_call_id")
                        .and_then(Value::as_str)
                        .unwrap_or("call_0");
                    let content = msg
                        .get("content")
                        .map(flatten_text_blocks)
                        .unwrap_or_default();
                    let block = json!({
                        "type": "tool_result",
                        "tool_use_id": tool_use_id,
                        "content": content,
                    });
                    // Merge consecutive tool results into a single Anthropic user message.
                    if let Some(last) = anth_messages.last_mut()
                        && last.get("role").and_then(Value::as_str) == Some("user")
                        && let Some(arr) = last.get_mut("content").and_then(Value::as_array_mut)
                    {
                        arr.push(block);
                        continue;
                    }
                    anth_messages.push(json!({
                        "role": "user",
                        "content": [block],
                    }));
                }
                "assistant" => {
                    let mut blocks = Vec::new();
                    if let Some(c) = msg.get("content") {
                        let text = flatten_text_blocks(c);
                        if !text.is_empty() {
                            blocks.push(json!({ "type": "text", "text": text }));
                        }
                    }
                    if let Some(tcs) = msg.get("tool_calls").and_then(Value::as_array) {
                        for (i, tc) in tcs.iter().enumerate() {
                            let id = tc
                                .get("id")
                                .and_then(Value::as_str)
                                .map(str::to_string)
                                .unwrap_or_else(|| format!("toolu_{i}"));
                            let func = tc.get("function");
                            let name = func
                                .and_then(|f| f.get("name"))
                                .and_then(Value::as_str)
                                .unwrap_or("tool");
                            let input_val = func
                                .and_then(|f| f.get("arguments"))
                                .and_then(Value::as_str)
                                .and_then(|s| serde_json::from_str::<Value>(s).ok())
                                .unwrap_or_else(|| json!({}));
                            blocks.push(json!({
                                "type": "tool_use",
                                "id": id,
                                "name": name,
                                "input": input_val,
                            }));
                        }
                    }
                    if blocks.is_empty() {
                        blocks.push(json!({ "type": "text", "text": "" }));
                    }
                    anth_messages.push(json!({ "role": "assistant", "content": blocks }));
                }
                _ => {
                    let content_val = match msg.get("content") {
                        Some(Value::String(s)) => Value::String(s.clone()),
                        Some(Value::Array(parts)) => {
                            let mut blocks = Vec::new();
                            for part in parts {
                                if let Some(t) = part.get("text").and_then(Value::as_str) {
                                    blocks.push(json!({ "type": "text", "text": t }));
                                } else if part.get("type").and_then(Value::as_str)
                                    == Some("image_url")
                                    && let Some(url) = part
                                        .get("image_url")
                                        .and_then(|u| u.get("url").or(Some(u)))
                                        .and_then(Value::as_str)
                                    && let Some(rest) = url.strip_prefix("data:")
                                    && let Some((meta, b64)) = rest.split_once(";base64,")
                                {
                                    blocks.push(json!({
                                        "type": "image",
                                        "source": {
                                            "type": "base64",
                                            "media_type": meta,
                                            "data": b64,
                                        }
                                    }));
                                }
                            }
                            Value::Array(blocks)
                        }
                        other => Value::String(other.map(flatten_text_blocks).unwrap_or_default()),
                    };
                    anth_messages.push(json!({ "role": "user", "content": content_val }));
                }
            }
        }
    }

    let mut out = Map::new();
    out.insert("model".to_string(), Value::String(target_model.to_string()));
    let max_tokens = payload
        .get("max_tokens")
        .or_else(|| payload.get("max_completion_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(DEFAULT_ANTHROPIC_MAX_TOKENS);
    out.insert("max_tokens".to_string(), Value::from(max_tokens));
    if !system_parts.is_empty() {
        out.insert(
            "system".to_string(),
            Value::String(system_parts.join("\n\n")),
        );
    }
    out.insert("messages".to_string(), Value::Array(anth_messages));

    if supports_sampling(target_model, version) {
        // Claude 4.5+ rejects a request containing both parameters.
        if let Some(v) = payload.get("temperature").filter(|v| v.is_number()) {
            out.insert("temperature".to_string(), v.clone());
        } else if let Some(v) = payload.get("top_p").filter(|v| v.is_number()) {
            out.insert("top_p".to_string(), v.clone());
        }
    }
    if let Some(v) = payload.get("stream") {
        out.insert("stream".to_string(), v.clone());
    }
    if let Some(stop) = payload.get("stop") {
        match stop {
            Value::String(s) => {
                out.insert("stop_sequences".to_string(), json!([s]));
            }
            Value::Array(_) => {
                out.insert("stop_sequences".to_string(), stop.clone());
            }
            _ => {}
        }
    }
    if let Some(tools) = payload.get("tools").and_then(Value::as_array) {
        let converted: Vec<Value> = tools
            .iter()
            .filter_map(|t| {
                let func = t.get("function")?;
                let name = func.get("name").and_then(Value::as_str)?;
                let mut item = Map::new();
                item.insert("name".to_string(), Value::String(name.to_string()));
                if let Some(desc) = func.get("description") {
                    item.insert("description".to_string(), desc.clone());
                }
                let schema = func
                    .get("parameters")
                    .cloned()
                    .unwrap_or_else(|| json!({ "type": "object", "properties": {} }));
                item.insert("input_schema".to_string(), schema);
                Some(Value::Object(item))
            })
            .collect();
        if !converted.is_empty() {
            out.insert("tools".to_string(), Value::Array(converted));
        }
    }
    if let Some(tc) = payload.get("tool_choice") {
        match tc {
            Value::String(s) if s == "auto" => {
                out.insert("tool_choice".to_string(), json!({ "type": "auto" }));
            }
            Value::String(s) if s == "required" => {
                out.insert("tool_choice".to_string(), json!({ "type": "any" }));
            }
            Value::String(s) if s == "none" => {
                out.insert("tool_choice".to_string(), json!({ "type": "none" }));
            }
            Value::Object(map) => {
                if let Some(name) = map
                    .get("function")
                    .and_then(|f| f.get("name"))
                    .and_then(Value::as_str)
                {
                    out.insert(
                        "tool_choice".to_string(),
                        json!({ "type": "tool", "name": name }),
                    );
                }
            }
            _ => {}
        }
    }

    Value::Object(out)
}

/// Converts a canonical OpenAI `/v1/chat/completions` JSON payload into Google Gemini `generateContent`.
pub(crate) fn openai_req_to_gemini(payload: &Value) -> Value {
    let mut system_parts: Vec<String> = Vec::new();
    let mut contents: Vec<Value> = Vec::new();

    if let Some(msgs) = payload.get("messages").and_then(Value::as_array) {
        for msg in msgs {
            let role = msg.get("role").and_then(Value::as_str).unwrap_or("user");
            match role {
                "system" | "developer" => {
                    if let Some(c) = msg.get("content") {
                        let text = flatten_text_blocks(c);
                        if !text.trim().is_empty() {
                            system_parts.push(text);
                        }
                    }
                }
                "tool" => {
                    let name = msg
                        .get("name")
                        .or_else(|| msg.get("tool_call_id"))
                        .and_then(Value::as_str)
                        .unwrap_or("tool");
                    let content = msg
                        .get("content")
                        .map(flatten_text_blocks)
                        .unwrap_or_default();
                    contents.push(json!({
                        "role": "user",
                        "parts": [{
                            "functionResponse": {
                                "name": name,
                                "response": { "result": content }
                            }
                        }]
                    }));
                }
                "assistant" => {
                    let mut parts = Vec::new();
                    if let Some(c) = msg.get("content") {
                        let text = flatten_text_blocks(c);
                        if !text.is_empty() {
                            parts.push(json!({ "text": text }));
                        }
                    }
                    if let Some(tcs) = msg.get("tool_calls").and_then(Value::as_array) {
                        for tc in tcs {
                            if let Some(func) = tc.get("function") {
                                let name = func.get("name").and_then(Value::as_str).unwrap_or("");
                                let args = func
                                    .get("arguments")
                                    .and_then(Value::as_str)
                                    .and_then(|s| serde_json::from_str::<Value>(s).ok())
                                    .unwrap_or_else(|| json!({}));
                                parts.push(json!({
                                    "functionCall": { "name": name, "args": args }
                                }));
                            }
                        }
                    }
                    if !parts.is_empty() {
                        contents.push(json!({ "role": "model", "parts": parts }));
                    }
                }
                _ => {
                    let mut parts = Vec::new();
                    match msg.get("content") {
                        Some(Value::String(s)) => {
                            parts.push(json!({ "text": s }));
                        }
                        Some(Value::Array(arr)) => {
                            for p in arr {
                                if let Some(t) = p.get("text").and_then(Value::as_str) {
                                    parts.push(json!({ "text": t }));
                                } else if p.get("type").and_then(Value::as_str) == Some("image_url")
                                    && let Some(url) = p
                                        .get("image_url")
                                        .and_then(|u| u.get("url").or(Some(u)))
                                        .and_then(Value::as_str)
                                    && let Some(rest) = url.strip_prefix("data:")
                                    && let Some((meta, b64)) = rest.split_once(";base64,")
                                {
                                    parts.push(json!({
                                        "inlineData": { "mimeType": meta, "data": b64 }
                                    }));
                                }
                            }
                        }
                        other => {
                            parts.push(json!({
                                "text": other.map(flatten_text_blocks).unwrap_or_default()
                            }));
                        }
                    }
                    contents.push(json!({ "role": "user", "parts": parts }));
                }
            }
        }
    }

    let mut out = Map::new();
    if !system_parts.is_empty() {
        out.insert(
            "systemInstruction".to_string(),
            json!({ "parts": [{ "text": system_parts.join("\n\n") }] }),
        );
    }
    out.insert("contents".to_string(), Value::Array(contents));

    let mut gen_cfg = Map::new();
    if let Some(v) = payload.get("temperature") {
        gen_cfg.insert("temperature".to_string(), v.clone());
    }
    if let Some(v) = payload.get("top_p") {
        gen_cfg.insert("topP".to_string(), v.clone());
    }
    if let Some(v) = payload
        .get("max_tokens")
        .or_else(|| payload.get("max_completion_tokens"))
    {
        gen_cfg.insert("maxOutputTokens".to_string(), v.clone());
    }
    if let Some(stop) = payload.get("stop") {
        match stop {
            Value::String(s) => {
                gen_cfg.insert("stopSequences".to_string(), json!([s]));
            }
            Value::Array(_) => {
                gen_cfg.insert("stopSequences".to_string(), stop.clone());
            }
            _ => {}
        }
    }
    if !gen_cfg.is_empty() {
        out.insert("generationConfig".to_string(), Value::Object(gen_cfg));
    }

    if let Some(tools) = payload.get("tools").and_then(Value::as_array) {
        let decls: Vec<Value> = tools
            .iter()
            .filter_map(|t| {
                let func = t.get("function")?;
                let name = func.get("name").and_then(Value::as_str)?;
                let mut d = Map::new();
                d.insert("name".to_string(), Value::String(name.to_string()));
                if let Some(desc) = func.get("description") {
                    d.insert("description".to_string(), desc.clone());
                }
                if let Some(params) = func.get("parameters") {
                    d.insert("parameters".to_string(), params.clone());
                }
                Some(Value::Object(d))
            })
            .collect();
        if !decls.is_empty() {
            out.insert(
                "tools".to_string(),
                json!([{ "functionDeclarations": decls }]),
            );
        }
    }

    Value::Object(out)
}

// ============================================================================
// Upstream Response / SSE Parsers -> Vec<NormalizedEvent>
// ============================================================================

fn parse_openai_sse_chunk(json: &Value) -> Vec<NormalizedEvent> {
    let mut events = Vec::new();
    if let Some(usage) = json.get("usage")
        && usage.is_object()
    {
        let p = usage
            .get("prompt_tokens")
            .or_else(|| usage.get("input_tokens"))
            .and_then(Value::as_u64);
        let c = usage
            .get("completion_tokens")
            .or_else(|| usage.get("output_tokens"))
            .and_then(Value::as_u64);
        let r = usage
            .get("completion_tokens_details")
            .and_then(|d| d.get("reasoning_tokens"))
            .or_else(|| usage.get("reasoning_tokens"))
            .and_then(Value::as_u64);
        if p.is_some() || c.is_some() || r.is_some() {
            events.push(NormalizedEvent::Usage {
                prompt_tokens: p,
                completion_tokens: c,
                reasoning_tokens: r,
            });
        }
    }

    let Some(choice) = json
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
    else {
        return events;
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
            events.push(NormalizedEvent::Thinking(rc.to_string()));
        }
        if let Some(content) = delta
            .get("content")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            events.push(NormalizedEvent::Text(content.to_string()));
        }
        if let Some(tcs) = delta.get("tool_calls").and_then(Value::as_array) {
            for (pos, tc) in tcs.iter().enumerate() {
                let index = tc
                    .get("index")
                    .and_then(Value::as_u64)
                    .map(|i| i as usize)
                    .unwrap_or(pos);
                let id = tc
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let func = tc.get("function");
                let name = func
                    .and_then(|f| f.get("name"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let arguments = func
                    .and_then(|f| f.get("arguments"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                if id.is_some() || name.is_some() || arguments.is_some() {
                    events.push(NormalizedEvent::ToolCallDelta {
                        index,
                        id,
                        name,
                        arguments,
                    });
                }
            }
        }
    } else if let Some(text) = choice
        .get("text")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        events.push(NormalizedEvent::Text(text.to_string()));
    }

    if let Some(reason) = choice
        .get("finish_reason")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        events.push(NormalizedEvent::FinishReason(reason.to_string()));
    }

    events
}

fn parse_openai_non_stream(json: &Value) -> Vec<NormalizedEvent> {
    let mut events = Vec::new();
    if let Some(usage) = json.get("usage")
        && usage.is_object()
    {
        let p = usage
            .get("prompt_tokens")
            .or_else(|| usage.get("input_tokens"))
            .and_then(Value::as_u64);
        let c = usage
            .get("completion_tokens")
            .or_else(|| usage.get("output_tokens"))
            .and_then(Value::as_u64);
        let r = usage
            .get("completion_tokens_details")
            .and_then(|d| d.get("reasoning_tokens"))
            .or_else(|| usage.get("reasoning_tokens"))
            .and_then(Value::as_u64);
        if p.is_some() || c.is_some() || r.is_some() {
            events.push(NormalizedEvent::Usage {
                prompt_tokens: p,
                completion_tokens: c,
                reasoning_tokens: r,
            });
        }
    }

    let Some(choice) = json
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
    else {
        return events;
    };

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
            events.push(NormalizedEvent::Thinking(rc.to_string()));
        }
        if let Some(content) = msg
            .get("content")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            if explicit_reasoning.is_none() && content.contains("<think>") {
                let (thought, cleaned) = split_inline_think(content);
                if let Some(t) = thought {
                    events.push(NormalizedEvent::Thinking(t));
                }
                if !cleaned.is_empty() {
                    events.push(NormalizedEvent::Text(cleaned));
                }
            } else {
                events.push(NormalizedEvent::Text(content.to_string()));
            }
        }
        if let Some(tcs) = msg.get("tool_calls").and_then(Value::as_array) {
            for (idx, tc) in tcs.iter().enumerate() {
                let id = tc.get("id").and_then(Value::as_str).map(str::to_string);
                let func = tc.get("function");
                let name = func
                    .and_then(|f| f.get("name"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let arguments = func
                    .and_then(|f| f.get("arguments"))
                    .map(|v| match v {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    });
                events.push(NormalizedEvent::ToolCallDelta {
                    index: idx,
                    id,
                    name,
                    arguments,
                });
            }
        }
    } else if let Some(text) = choice
        .get("text")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        events.push(NormalizedEvent::Text(text.to_string()));
    }

    if let Some(reason) = choice
        .get("finish_reason")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        events.push(NormalizedEvent::FinishReason(reason.to_string()));
    }

    events
}

fn map_anthropic_stop_reason_to_openai(stop_reason: &str) -> String {
    match stop_reason {
        "tool_use" => "tool_calls".to_string(),
        "max_tokens" => "length".to_string(),
        _ => "stop".to_string(),
    }
}

pub(crate) fn parse_anthropic_sse_chunk(json: &Value) -> Vec<NormalizedEvent> {
    let mut events = Vec::new();
    let Some(ev_type) = json.get("type").and_then(Value::as_str) else {
        return events;
    };

    match ev_type {
        "message_start" => {
            if let Some(usage) = json.get("message").and_then(|m| m.get("usage")) {
                let p = usage.get("input_tokens").and_then(Value::as_u64);
                let c = usage
                    .get("output_tokens")
                    .and_then(Value::as_u64)
                    .filter(|&v| v > 0);
                if p.is_some() || c.is_some() {
                    events.push(NormalizedEvent::Usage {
                        prompt_tokens: p,
                        completion_tokens: c,
                        reasoning_tokens: None,
                    });
                }
            }
        }
        "content_block_start" => {
            let idx = json.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
            if let Some(cb) = json.get("content_block") {
                match cb.get("type").and_then(Value::as_str) {
                    Some("thinking") => {
                        if let Some(t) = cb
                            .get("thinking")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                        {
                            events.push(NormalizedEvent::Thinking(t.to_string()));
                        }
                    }
                    Some("text") => {
                        if let Some(t) = cb
                            .get("text")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                        {
                            events.push(NormalizedEvent::Text(t.to_string()));
                        }
                    }
                    Some("tool_use") => {
                        let id = cb.get("id").and_then(Value::as_str).map(str::to_string);
                        let name = cb.get("name").and_then(Value::as_str).map(str::to_string);
                        events.push(NormalizedEvent::ToolCallDelta {
                            index: idx,
                            id,
                            name,
                            arguments: None,
                        });
                    }
                    _ => {}
                }
            }
        }
        "content_block_delta" => {
            let idx = json.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
            if let Some(delta) = json.get("delta") {
                match delta.get("type").and_then(Value::as_str) {
                    Some("thinking_delta") => {
                        if let Some(t) = delta
                            .get("thinking")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                        {
                            events.push(NormalizedEvent::Thinking(t.to_string()));
                        }
                    }
                    Some("text_delta") => {
                        if let Some(t) = delta
                            .get("text")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                        {
                            events.push(NormalizedEvent::Text(t.to_string()));
                        }
                    }
                    Some("input_json_delta") => {
                        if let Some(partial) = delta
                            .get("partial_json")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                        {
                            events.push(NormalizedEvent::ToolCallDelta {
                                index: idx,
                                id: None,
                                name: None,
                                arguments: Some(partial.to_string()),
                            });
                        }
                    }
                    _ => {}
                }
            }
        }
        "message_delta" => {
            if let Some(stop_reason) = json
                .get("delta")
                .and_then(|d| d.get("stop_reason"))
                .and_then(Value::as_str)
            {
                events.push(NormalizedEvent::FinishReason(
                    map_anthropic_stop_reason_to_openai(stop_reason),
                ));
            }
            if let Some(usage) = json.get("usage") {
                let p = usage.get("input_tokens").and_then(Value::as_u64);
                let c = usage.get("output_tokens").and_then(Value::as_u64);
                if p.is_some() || c.is_some() {
                    events.push(NormalizedEvent::Usage {
                        prompt_tokens: p,
                        completion_tokens: c,
                        reasoning_tokens: None,
                    });
                }
            }
        }
        _ => {}
    }

    events
}

fn parse_anthropic_non_stream(json: &Value) -> Vec<NormalizedEvent> {
    let mut events = Vec::new();
    if let Some(content) = json.get("content").and_then(Value::as_array) {
        let mut tool_idx = 0usize;
        for block in content {
            match block.get("type").and_then(Value::as_str) {
                Some("thinking") => {
                    if let Some(t) = block
                        .get("thinking")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        events.push(NormalizedEvent::Thinking(t.to_string()));
                    }
                }
                Some("text") => {
                    if let Some(t) = block
                        .get("text")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        events.push(NormalizedEvent::Text(t.to_string()));
                    }
                }
                Some("tool_use") => {
                    let id = block.get("id").and_then(Value::as_str).map(str::to_string);
                    let name = block
                        .get("name")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    let args = block
                        .get("input")
                        .map(|v| serde_json::to_string(v).unwrap_or_default());
                    events.push(NormalizedEvent::ToolCallDelta {
                        index: tool_idx,
                        id,
                        name,
                        arguments: args,
                    });
                    tool_idx += 1;
                }
                _ => {}
            }
        }
    }

    if let Some(stop_reason) = json.get("stop_reason").and_then(Value::as_str) {
        events.push(NormalizedEvent::FinishReason(
            map_anthropic_stop_reason_to_openai(stop_reason),
        ));
    }
    if let Some(usage) = json.get("usage") {
        let p = usage.get("input_tokens").and_then(Value::as_u64);
        let c = usage.get("output_tokens").and_then(Value::as_u64);
        if p.is_some() || c.is_some() {
            events.push(NormalizedEvent::Usage {
                prompt_tokens: p,
                completion_tokens: c,
                reasoning_tokens: None,
            });
        }
    }

    events
}

pub(crate) fn parse_gemini_chunk(json: &Value) -> Vec<NormalizedEvent> {
    let mut events = Vec::new();
    if let Some(cand) = json
        .get("candidates")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
    {
        if let Some(parts) = cand
            .get("content")
            .and_then(|c| c.get("parts"))
            .and_then(Value::as_array)
        {
            let mut tc_idx = 0usize;
            for part in parts {
                let is_thought = part.get("thought").and_then(Value::as_bool) == Some(true);
                if let Some(text) = part
                    .get("text")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    if is_thought {
                        events.push(NormalizedEvent::Thinking(text.to_string()));
                    } else {
                        events.push(NormalizedEvent::Text(text.to_string()));
                    }
                } else if let Some(fc) = part
                    .get("functionCall")
                    .or_else(|| part.get("function_call"))
                {
                    let name = fc.get("name").and_then(Value::as_str).map(str::to_string);
                    let args = fc
                        .get("args")
                        .map(|v| serde_json::to_string(v).unwrap_or_default());
                    events.push(NormalizedEvent::ToolCallDelta {
                        index: tc_idx,
                        id: Some(format!("call_gem_{tc_idx}")),
                        name,
                        arguments: args,
                    });
                    tc_idx += 1;
                }
            }
        }
        if let Some(reason) = cand.get("finishReason").and_then(Value::as_str) {
            let mapped = match reason {
                "MAX_TOKENS" => "length",
                _ => "stop",
            };
            events.push(NormalizedEvent::FinishReason(mapped.to_string()));
        }
    }

    if let Some(usage) = json
        .get("usageMetadata")
        .or_else(|| json.get("usage_metadata"))
    {
        let p = usage.get("promptTokenCount").and_then(Value::as_u64);
        let c = usage.get("candidatesTokenCount").and_then(Value::as_u64);
        let r = usage.get("thoughtsTokenCount").and_then(Value::as_u64);
        if p.is_some() || c.is_some() || r.is_some() {
            events.push(NormalizedEvent::Usage {
                prompt_tokens: p,
                completion_tokens: c,
                reasoning_tokens: r,
            });
        }
    }

    events
}

// ============================================================================
// Downstream Formatters (Non-stream JSON + Zero-buffering SSE Encoders)
// ============================================================================

fn format_openai_non_stream(agg: &AggregatedResponse, model: &str, req_seq: u64) -> Value {
    let mut msg = Map::new();
    msg.insert("role".to_string(), Value::String("assistant".to_string()));
    if !agg.thinking.is_empty() {
        msg.insert(
            "reasoning_content".to_string(),
            Value::String(agg.thinking.clone()),
        );
    }
    if !agg.text.is_empty() || agg.tool_calls.is_empty() {
        msg.insert("content".to_string(), Value::String(agg.text.clone()));
    } else {
        msg.insert("content".to_string(), Value::Null);
    }
    if !agg.tool_calls.is_empty() {
        let tcs: Vec<Value> = agg
            .tool_calls
            .iter()
            .map(|(idx, tc)| {
                let id = if tc.id.is_empty() {
                    format!("call_{idx}")
                } else {
                    tc.id.clone()
                };
                json!({
                    "id": id,
                    "type": "function",
                    "function": {
                        "name": tc.name,
                        "arguments": tc.arguments,
                    }
                })
            })
            .collect();
        msg.insert("tool_calls".to_string(), Value::Array(tcs));
    }

    json!({
        "id": format!("chatcmpl-lad-{req_seq}"),
        "object": "chat.completion",
        "created": now_epoch() as i64,
        "model": model,
        "choices": [{
            "index": 0,
            "message": Value::Object(msg),
            "finish_reason": agg.effective_finish_reason(),
        }],
        "usage": {
            "prompt_tokens": agg.prompt_tokens,
            "completion_tokens": agg.completion_tokens,
            "total_tokens": agg.prompt_tokens.saturating_add(agg.completion_tokens),
            "completion_tokens_details": {
                "reasoning_tokens": agg.reasoning_tokens,
            }
        }
    })
}

fn format_anthropic_non_stream(agg: &AggregatedResponse, model: &str, req_seq: u64) -> Value {
    let mut content_blocks: Vec<Value> = Vec::new();
    if !agg.thinking.is_empty() {
        content_blocks.push(json!({
            "type": "thinking",
            "thinking": agg.thinking,
        }));
    }
    if !agg.text.is_empty() || (agg.thinking.is_empty() && agg.tool_calls.is_empty()) {
        content_blocks.push(json!({
            "type": "text",
            "text": agg.text,
        }));
    }
    for (idx, tc) in &agg.tool_calls {
        let id = if tc.id.is_empty() {
            format!("toolu_{idx}")
        } else {
            tc.id.clone()
        };
        let input_val: Value = serde_json::from_str(&tc.arguments).unwrap_or_else(|_| json!({}));
        content_blocks.push(json!({
            "type": "tool_use",
            "id": id,
            "name": tc.name,
            "input": input_val,
        }));
    }

    let stop_reason = match agg.effective_finish_reason() {
        "tool_calls" => "tool_use",
        "length" => "max_tokens",
        _ => "end_turn",
    };

    json!({
        "id": format!("msg_lad_{req_seq}"),
        "type": "message",
        "role": "assistant",
        "model": model,
        "content": content_blocks,
        "stop_reason": stop_reason,
        "stop_sequence": Value::Null,
        "usage": {
            "input_tokens": agg.prompt_tokens,
            "output_tokens": agg.completion_tokens,
        }
    })
}

fn format_responses_non_stream(agg: &AggregatedResponse, model: &str, req_seq: u64) -> Value {
    let mut output: Vec<Value> = Vec::new();
    if !agg.thinking.is_empty() {
        output.push(json!({
            "id": format!("rs_lad_{req_seq}"),
            "type": "reasoning",
            "summary": [{ "type": "summary_text", "text": agg.thinking }],
        }));
    }
    if !agg.text.is_empty() || agg.tool_calls.is_empty() {
        output.push(json!({
            "id": format!("msg_lad_{req_seq}"),
            "type": "message",
            "status": "completed",
            "role": "assistant",
            "content": [{
                "type": "output_text",
                "text": agg.text,
                "annotations": [],
            }],
        }));
    }
    for (idx, tc) in &agg.tool_calls {
        let call_id = if tc.id.is_empty() {
            format!("call_{idx}")
        } else {
            tc.id.clone()
        };
        output.push(json!({
            "id": format!("fc_lad_{req_seq}_{idx}"),
            "type": "function_call",
            "status": "completed",
            "call_id": call_id,
            "name": tc.name,
            "arguments": tc.arguments,
        }));
    }

    json!({
        "id": format!("resp_lad_{req_seq}"),
        "object": "response",
        "created_at": now_epoch() as i64,
        "status": "completed",
        "model": model,
        "output": output,
        "output_text": agg.text,
        "usage": {
            "input_tokens": agg.prompt_tokens,
            "output_tokens": agg.completion_tokens,
            "total_tokens": agg.prompt_tokens.saturating_add(agg.completion_tokens),
            "output_tokens_details": {
                "reasoning_tokens": agg.reasoning_tokens,
            }
        }
    })
}

fn format_gemini_non_stream(agg: &AggregatedResponse, model: &str) -> Value {
    let mut parts: Vec<Value> = Vec::new();
    if !agg.thinking.is_empty() {
        parts.push(json!({ "text": agg.thinking, "thought": true }));
    }
    if !agg.text.is_empty() || (agg.thinking.is_empty() && agg.tool_calls.is_empty()) {
        parts.push(json!({ "text": agg.text }));
    }
    for tc in agg.tool_calls.values() {
        let args: Value = serde_json::from_str(&tc.arguments).unwrap_or_else(|_| json!({}));
        parts.push(json!({
            "functionCall": {
                "name": tc.name,
                "args": args,
            }
        }));
    }
    let finish_reason = match agg.effective_finish_reason() {
        "length" => "MAX_TOKENS",
        _ => "STOP",
    };

    json!({
        "candidates": [{
            "content": {
                "role": "model",
                "parts": parts,
            },
            "finishReason": finish_reason,
            "index": 0,
        }],
        "usageMetadata": {
            "promptTokenCount": agg.prompt_tokens,
            "candidatesTokenCount": agg.completion_tokens,
            "thoughtsTokenCount": agg.reasoning_tokens,
            "totalTokenCount": agg.prompt_tokens.saturating_add(agg.completion_tokens),
        },
        "modelVersion": model,
    })
}

// --- Zero-buffering SSE encoders ---

enum SseEncoder {
    OpenAi(OpenAiSseEncoder),
    Anthropic(AnthropicSseEncoder),
    Responses(ResponsesSseEncoder),
    Gemini(GeminiSseEncoder),
}

impl SseEncoder {
    fn new(protocol: InboundProtocol, model: String, req_seq: u64) -> Self {
        match protocol {
            InboundProtocol::OpenAiChat => Self::OpenAi(OpenAiSseEncoder::new(model, req_seq)),
            InboundProtocol::AnthropicMessages => {
                Self::Anthropic(AnthropicSseEncoder::new(model, req_seq))
            }
            InboundProtocol::OpenAiResponses => {
                Self::Responses(ResponsesSseEncoder::new(model, req_seq))
            }
            InboundProtocol::GeminiNative => Self::Gemini(GeminiSseEncoder::new(model)),
        }
    }

    fn init_frames(&mut self) -> Vec<Bytes> {
        match self {
            Self::OpenAi(_) | Self::Gemini(_) => Vec::new(),
            Self::Anthropic(enc) => enc.init_frames(),
            Self::Responses(enc) => enc.init_frames(),
        }
    }

    fn encode_event(&mut self, ev: &NormalizedEvent) -> Vec<Bytes> {
        match self {
            Self::OpenAi(enc) => enc.encode_event(ev),
            Self::Anthropic(enc) => enc.encode_event(ev),
            Self::Responses(enc) => enc.encode_event(ev),
            Self::Gemini(enc) => enc.encode_event(ev),
        }
    }

    fn finish_frames(&mut self) -> Vec<Bytes> {
        match self {
            Self::OpenAi(enc) => enc.finish_frames(),
            Self::Anthropic(enc) => enc.finish_frames(),
            Self::Responses(enc) => enc.finish_frames(),
            Self::Gemini(enc) => enc.finish_frames(),
        }
    }
}

struct OpenAiSseEncoder {
    id: String,
    model: String,
    created: i64,
    sent_role: bool,
    agg: AggregatedResponse,
    tool_index_map: BTreeMap<usize, usize>,
}

impl OpenAiSseEncoder {
    fn new(model: String, req_seq: u64) -> Self {
        Self {
            id: format!("chatcmpl-lad-{req_seq}"),
            model,
            created: now_epoch() as i64,
            sent_role: false,
            agg: AggregatedResponse::default(),
            tool_index_map: BTreeMap::new(),
        }
    }

    fn wrap_delta(&mut self, mut delta: Map<String, Value>) -> Bytes {
        if !self.sent_role {
            delta.insert("role".to_string(), Value::String("assistant".to_string()));
            self.sent_role = true;
        }
        let chunk = json!({
            "id": self.id,
            "object": "chat.completion.chunk",
            "created": self.created,
            "model": self.model,
            "choices": [{
                "index": 0,
                "delta": Value::Object(delta),
                "finish_reason": Value::Null,
            }]
        });
        Bytes::from(format!("data: {chunk}\n\n"))
    }

    fn encode_event(&mut self, ev: &NormalizedEvent) -> Vec<Bytes> {
        self.agg.apply(ev);
        match ev {
            NormalizedEvent::Thinking(t) if !t.is_empty() => {
                let mut d = Map::new();
                d.insert("reasoning_content".to_string(), Value::String(t.clone()));
                vec![self.wrap_delta(d)]
            }
            NormalizedEvent::Text(t) if !t.is_empty() => {
                let mut d = Map::new();
                d.insert("content".to_string(), Value::String(t.clone()));
                vec![self.wrap_delta(d)]
            }
            NormalizedEvent::ToolCallDelta {
                index,
                id,
                name,
                arguments,
            } => {
                let next_idx = self.tool_index_map.len();
                let out_idx = *self.tool_index_map.entry(*index).or_insert(next_idx);
                let mut func = Map::new();
                if let Some(n) = name {
                    func.insert("name".to_string(), Value::String(n.clone()));
                }
                if let Some(a) = arguments {
                    func.insert("arguments".to_string(), Value::String(a.clone()));
                }
                let mut tc = Map::new();
                tc.insert("index".to_string(), Value::from(out_idx as u64));
                if let Some(i) = id {
                    tc.insert("id".to_string(), Value::String(i.clone()));
                    tc.insert("type".to_string(), Value::String("function".to_string()));
                }
                tc.insert("function".to_string(), Value::Object(func));
                let mut d = Map::new();
                d.insert(
                    "tool_calls".to_string(),
                    Value::Array(vec![Value::Object(tc)]),
                );
                vec![self.wrap_delta(d)]
            }
            _ => Vec::new(),
        }
    }

    fn finish_frames(&mut self) -> Vec<Bytes> {
        let final_chunk = json!({
            "id": self.id,
            "object": "chat.completion.chunk",
            "created": self.created,
            "model": self.model,
            "choices": [{
                "index": 0,
                "delta": {},
                "finish_reason": self.agg.effective_finish_reason(),
            }],
            "usage": {
                "prompt_tokens": self.agg.prompt_tokens,
                "completion_tokens": self.agg.completion_tokens,
                "total_tokens": self.agg.prompt_tokens.saturating_add(self.agg.completion_tokens),
                "completion_tokens_details": {
                    "reasoning_tokens": self.agg.reasoning_tokens,
                }
            }
        });
        vec![
            Bytes::from(format!("data: {final_chunk}\n\n")),
            Bytes::from_static(b"data: [DONE]\n\n"),
        ]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AnthropicBlockKind {
    Thinking,
    Text,
    ToolUse(usize),
}

struct AnthropicSseEncoder {
    msg_id: String,
    model: String,
    started: bool,
    current_block: Option<(usize, AnthropicBlockKind)>,
    next_block_index: usize,
    agg: AggregatedResponse,
}

impl AnthropicSseEncoder {
    fn new(model: String, req_seq: u64) -> Self {
        Self {
            msg_id: format!("msg_lad_{req_seq}"),
            model,
            started: false,
            current_block: None,
            next_block_index: 0,
            agg: AggregatedResponse::default(),
        }
    }

    fn sse_frame(event: &str, data: &Value) -> Bytes {
        Bytes::from(format!("event: {event}\ndata: {data}\n\n"))
    }

    fn init_frames(&mut self) -> Vec<Bytes> {
        if self.started {
            return Vec::new();
        }
        self.started = true;
        vec![Self::sse_frame(
            "message_start",
            &json!({
                "type": "message_start",
                "message": {
                    "id": self.msg_id,
                    "type": "message",
                    "role": "assistant",
                    "model": self.model,
                    "content": [],
                    "stop_reason": Value::Null,
                    "stop_sequence": Value::Null,
                    "usage": {
                        "input_tokens": self.agg.prompt_tokens,
                        "output_tokens": 0,
                    }
                }
            }),
        )]
    }

    fn close_current_block(&mut self, frames: &mut Vec<Bytes>) {
        if let Some((idx, _)) = self.current_block.take() {
            frames.push(Self::sse_frame(
                "content_block_stop",
                &json!({
                    "type": "content_block_stop",
                    "index": idx,
                }),
            ));
        }
    }

    fn ensure_block(
        &mut self,
        kind: AnthropicBlockKind,
        tool_meta: Option<(String, String)>,
        frames: &mut Vec<Bytes>,
    ) -> usize {
        if let Some((idx, cur)) = self.current_block
            && cur == kind
        {
            return idx;
        }
        self.close_current_block(frames);
        let idx = self.next_block_index;
        self.next_block_index += 1;
        let content_block = match kind {
            AnthropicBlockKind::Thinking => json!({ "type": "thinking", "thinking": "" }),
            AnthropicBlockKind::Text => json!({ "type": "text", "text": "" }),
            AnthropicBlockKind::ToolUse(_) => {
                let (id, name) =
                    tool_meta.unwrap_or_else(|| (format!("toolu_{idx}"), "tool".to_string()));
                json!({ "type": "tool_use", "id": id, "name": name, "input": {} })
            }
        };
        frames.push(Self::sse_frame(
            "content_block_start",
            &json!({
                "type": "content_block_start",
                "index": idx,
                "content_block": content_block,
            }),
        ));
        self.current_block = Some((idx, kind));
        idx
    }

    fn encode_event(&mut self, ev: &NormalizedEvent) -> Vec<Bytes> {
        self.agg.apply(ev);
        let mut frames = if !self.started {
            self.init_frames()
        } else {
            Vec::new()
        };

        match ev {
            NormalizedEvent::Thinking(t) if !t.is_empty() => {
                let idx = self.ensure_block(AnthropicBlockKind::Thinking, None, &mut frames);
                frames.push(Self::sse_frame(
                    "content_block_delta",
                    &json!({
                        "type": "content_block_delta",
                        "index": idx,
                        "delta": {
                            "type": "thinking_delta",
                            "thinking": t,
                        }
                    }),
                ));
            }
            NormalizedEvent::Text(t) if !t.is_empty() => {
                let idx = self.ensure_block(AnthropicBlockKind::Text, None, &mut frames);
                frames.push(Self::sse_frame(
                    "content_block_delta",
                    &json!({
                        "type": "content_block_delta",
                        "index": idx,
                        "delta": {
                            "type": "text_delta",
                            "text": t,
                        }
                    }),
                ));
            }
            NormalizedEvent::ToolCallDelta {
                index,
                id,
                name,
                arguments,
            } => {
                let tool_id = id
                    .clone()
                    .unwrap_or_else(|| format!("toolu_{index}"));
                let tool_name = name.clone().unwrap_or_else(|| "tool".to_string());
                let idx = self.ensure_block(
                    AnthropicBlockKind::ToolUse(*index),
                    Some((tool_id, tool_name)),
                    &mut frames,
                );
                if let Some(partial) = arguments
                    && !partial.is_empty()
                {
                    frames.push(Self::sse_frame(
                        "content_block_delta",
                        &json!({
                            "type": "content_block_delta",
                            "index": idx,
                            "delta": {
                                "type": "input_json_delta",
                                "partial_json": partial,
                            }
                        }),
                    ));
                }
            }
            _ => {}
        }

        frames
    }

    fn finish_frames(&mut self) -> Vec<Bytes> {
        let mut frames = if !self.started {
            self.init_frames()
        } else {
            Vec::new()
        };
        self.close_current_block(&mut frames);
        let stop_reason = match self.agg.effective_finish_reason() {
            "tool_calls" => "tool_use",
            "length" => "max_tokens",
            _ => "end_turn",
        };
        frames.push(Self::sse_frame(
            "message_delta",
            &json!({
                "type": "message_delta",
                "delta": {
                    "stop_reason": stop_reason,
                    "stop_sequence": Value::Null,
                },
                "usage": {
                    "output_tokens": self.agg.completion_tokens,
                }
            }),
        ));
        frames.push(Self::sse_frame(
            "message_stop",
            &json!({ "type": "message_stop" }),
        ));
        frames
    }
}

struct ResponsesSseEncoder {
    req_seq: u64,
    model: String,
    started: bool,
    agg: AggregatedResponse,
}

impl ResponsesSseEncoder {
    fn new(model: String, req_seq: u64) -> Self {
        Self {
            req_seq,
            model,
            started: false,
            agg: AggregatedResponse::default(),
        }
    }

    fn sse_frame(event: &str, data: &Value) -> Bytes {
        Bytes::from(format!("event: {event}\ndata: {data}\n\n"))
    }

    fn init_frames(&mut self) -> Vec<Bytes> {
        if self.started {
            return Vec::new();
        }
        self.started = true;
        vec![Self::sse_frame(
            "response.created",
            &json!({
                "type": "response.created",
                "response": {
                    "id": format!("resp_lad_{}", self.req_seq),
                    "object": "response",
                    "created_at": now_epoch() as i64,
                    "status": "in_progress",
                    "model": self.model,
                    "output": [],
                }
            }),
        )]
    }

    fn encode_event(&mut self, ev: &NormalizedEvent) -> Vec<Bytes> {
        self.agg.apply(ev);
        let mut frames = if !self.started {
            self.init_frames()
        } else {
            Vec::new()
        };

        match ev {
            NormalizedEvent::Thinking(t) if !t.is_empty() => {
                frames.push(Self::sse_frame(
                    "response.reasoning_summary_text.delta",
                    &json!({
                        "type": "response.reasoning_summary_text.delta",
                        "item_id": format!("rs_lad_{}", self.req_seq),
                        "output_index": 0,
                        "summary_index": 0,
                        "delta": t,
                    }),
                ));
            }
            NormalizedEvent::Text(t) if !t.is_empty() => {
                frames.push(Self::sse_frame(
                    "response.output_text.delta",
                    &json!({
                        "type": "response.output_text.delta",
                        "item_id": format!("msg_lad_{}", self.req_seq),
                        "output_index": 0,
                        "content_index": 0,
                        "delta": t,
                    }),
                ));
            }
            NormalizedEvent::ToolCallDelta {
                index, arguments, ..
            } => {
                if let Some(a) = arguments
                    && !a.is_empty()
                {
                    frames.push(Self::sse_frame(
                        "response.function_call_arguments.delta",
                        &json!({
                            "type": "response.function_call_arguments.delta",
                            "item_id": format!("fc_lad_{}_{index}", self.req_seq),
                            "output_index": index,
                            "delta": a,
                        }),
                    ));
                }
            }
            _ => {}
        }
        frames
    }

    fn finish_frames(&mut self) -> Vec<Bytes> {
        let mut frames = if !self.started {
            self.init_frames()
        } else {
            Vec::new()
        };
        let completed = format_responses_non_stream(&self.agg, &self.model, self.req_seq);
        frames.push(Self::sse_frame(
            "response.completed",
            &json!({
                "type": "response.completed",
                "response": completed,
            }),
        ));
        frames
    }
}

struct GeminiSseEncoder {
    model: String,
    agg: AggregatedResponse,
}

impl GeminiSseEncoder {
    fn new(model: String) -> Self {
        Self {
            model,
            agg: AggregatedResponse::default(),
        }
    }

    fn encode_event(&mut self, ev: &NormalizedEvent) -> Vec<Bytes> {
        self.agg.apply(ev);
        let part = match ev {
            NormalizedEvent::Thinking(t) if !t.is_empty() => {
                json!({ "text": t, "thought": true })
            }
            NormalizedEvent::Text(t) if !t.is_empty() => {
                json!({ "text": t })
            }
            _ => return Vec::new(),
        };
        let chunk = json!({
            "candidates": [{
                "content": {
                    "role": "model",
                    "parts": [part],
                },
                "index": 0,
            }],
            "modelVersion": self.model,
        });
        vec![Bytes::from(format!("data: {chunk}\n\n"))]
    }

    fn finish_frames(&mut self) -> Vec<Bytes> {
        let mut parts: Vec<Value> = Vec::new();
        for tc in self.agg.tool_calls.values() {
            let args: Value = serde_json::from_str(&tc.arguments).unwrap_or_else(|_| json!({}));
            parts.push(json!({
                "functionCall": { "name": tc.name, "args": args }
            }));
        }
        let finish_reason = match self.agg.effective_finish_reason() {
            "length" => "MAX_TOKENS",
            _ => "STOP",
        };
        let chunk = json!({
            "candidates": [{
                "content": {
                    "role": "model",
                    "parts": parts,
                },
                "finishReason": finish_reason,
                "index": 0,
            }],
            "usageMetadata": {
                "promptTokenCount": self.agg.prompt_tokens,
                "candidatesTokenCount": self.agg.completion_tokens,
                "thoughtsTokenCount": self.agg.reasoning_tokens,
                "totalTokenCount": self.agg.prompt_tokens.saturating_add(self.agg.completion_tokens),
            },
            "modelVersion": self.model,
        });
        vec![Bytes::from(format!("data: {chunk}\n\n"))]
    }
}

// ============================================================================
// Unified Observability Tap (Active Slots + WakeLock + Swarm + Token Peek + SQLite Traces)
// ============================================================================

struct BridgeObs {
    state: Arc<DaemonState>,
    stream_meta: StreamPeekMeta,
    req_started: Instant,
    tracer: LlmTraceCollector,
    swarm_guard: SwarmRunGuard,
    swarm_hdrs_for_peer: Option<SwarmHeaders>,
    saw_done_peek: bool,
    _wake_guard: InferenceGuard,
    _active_guard: ActiveRequestGuard,
}

impl BridgeObs {
    #[allow(clippy::too_many_arguments)]
    async fn begin(
        state: Arc<DaemonState>,
        target: &BridgeTarget,
        trace_path: &str,
        asked_model: &str,
        canonical_openai_payload: &Value,
        wants_stream: bool,
        client_ip: Option<SocketAddr>,
        incoming_headers: &HeaderMap,
        parent_ctx: Option<([u8; 16], Option<String>)>,
    ) -> (Self, u64) {
        let req_seq = state.next_request_id();
        let dispatch_now_ms = now_epoch_ms();
        let target_model = target.target_model().to_string();
        let provider_label = target.provider_label();
        let trace_node = target.trace_node();

        let wake_guard = state.wake_lock.acquire_inference().await;
        let stream_meta = match target {
            BridgeTarget::Local { backend, .. } => {
                let req_id = format!("{target_model}#{req_seq}");
                let label = format_stream_label(&target_model, req_seq, client_ip);
                StreamPeekMeta {
                    backend: *backend,
                    slot_key: target_model.clone(),
                    node: None,
                    request_id: req_id,
                    source_label: label,
                }
            }
            BridgeTarget::Remote { node, .. } => {
                let slot_key = format!("{}/{target_model}", node.name);
                let req_id = format!("{slot_key}#{req_seq}");
                let label = format!(
                    "[{}] {}",
                    node.name,
                    format_stream_label(&target_model, req_seq, client_ip)
                );
                StreamPeekMeta {
                    backend: BackendKind::Remote,
                    slot_key,
                    node: Some(node.name.clone()),
                    request_id: req_id,
                    source_label: label,
                }
            }
        };

        let active_guard = state.enter_request_with_id(
            stream_meta.backend,
            &stream_meta.slot_key,
            Some(stream_meta.request_id.clone()),
        );

        let (prompt_preview, system_preview) = extract_swarm_previews(canonical_openai_payload);
        let swarm_hdrs = SwarmHeaders::from_request(
            incoming_headers,
            client_ip,
            parent_ctx.as_ref().and_then(|(_, p)| p.as_deref()),
            dispatch_now_ms,
            req_seq,
        )
        .with_smart_correlation(
            &state,
            &trace_node,
            &target_model,
            &prompt_preview,
            system_preview.as_deref(),
        );
        let effective_parent_ctx = parent_ctx
            .or_else(|| state.active_vendor_trace_context(&swarm_hdrs.orchestrator, dispatch_now_ms));

        let empty_map = Map::new();
        let payload_map = canonical_openai_payload.as_object().unwrap_or(&empty_map);
        let tracer = LlmTraceCollector::new(
            state.config.otlp_traces_endpoint.clone(),
            state.config.otlp_project_name.clone(),
            state.client.clone(),
            Some(state.trace_tx.clone()),
            trace_path,
            asked_model,
            &target_model,
            trace_node.clone(),
            provider_label,
            effective_parent_ctx,
            payload_map,
        );
        let trace_id = Some(tracer.trace_id_hex());
        let span_id = Some(tracer.span_id_hex());
        swarm_hdrs.emit_goal_pulse_if_set(&state, dispatch_now_ms);
        state.record_swarm_event(SwarmEvent::Dispatch {
            ts_ms: dispatch_now_ms,
            request_id: stream_meta.request_id.clone(),
            correlation_id: Some(swarm_hdrs.correlation_id.clone()),
            parent_request_id: swarm_hdrs.parent_request_id.clone(),
            orchestrator: swarm_hdrs.orchestrator.clone(),
            agent_name: swarm_hdrs.agent_name.clone(),
            node: trace_node.clone(),
            backend: stream_meta.backend,
            model: target_model.clone(),
            asked_model: asked_model.to_string(),
            task_type: swarm_hdrs.task_type.clone(),
            peer_access: None,
            route_reason: swarm_hdrs.route_reason.clone(),
            attempt: swarm_hdrs.attempt,
            prompt_preview,
            system_preview,
            stream: wants_stream,
            trace_id: trace_id.clone(),
            span_id,
        });

        let req_started = Instant::now();
        let swarm_guard = SwarmRunGuard::new(
            Arc::clone(&state),
            stream_meta.request_id.clone(),
            swarm_hdrs.correlation_id.clone(),
            trace_node,
            target_model,
            trace_id,
            req_started,
        );

        let swarm_hdrs_for_peer = match target {
            BridgeTarget::Remote { .. } => Some(swarm_hdrs),
            BridgeTarget::Local { .. } => None,
        };

        (
            Self {
                state,
                stream_meta,
                req_started,
                tracer,
                swarm_guard,
                swarm_hdrs_for_peer,
                saw_done_peek: false,
                _wake_guard: wake_guard,
                _active_guard: active_guard,
            },
            req_seq,
        )
    }

    fn apply_peer_swarm_headers(
        &self,
        req: reqwest::RequestBuilder,
        target_url: &str,
    ) -> reqwest::RequestBuilder {
        if target_url.to_ascii_lowercase().starts_with("http://")
            && let Some(ref hdrs) = self.swarm_hdrs_for_peer
        {
            return hdrs.apply_peer_headers(req);
        }
        req
    }

    fn set_status(&mut self, status_code: u16) {
        self.swarm_guard.set_status(status_code);
        self.tracer.set_status(status_code);
    }

    fn record_error(&mut self, status_code: Option<u16>, message: impl Into<String>) {
        let msg = message.into();
        self.swarm_guard.set_error(status_code, msg.clone());
        self.tracer.record_error(status_code, msg);
    }

    fn tap_stream_events(&mut self, events: &[NormalizedEvent]) {
        feed_normalized_to_tracer(&mut self.tracer, events);

        for ev in events {
            match ev {
                NormalizedEvent::Thinking(t) if !t.is_empty() => {
                    let tps = self.state.record_token_peek_for_request(
                        self.stream_meta.backend,
                        &self.stream_meta.slot_key,
                        self.stream_meta.node.as_deref(),
                        Some(&self.stream_meta.request_id),
                        Some(&self.stream_meta.source_label),
                        t,
                        false,
                    );
                    self.swarm_guard
                        .record_token(SwarmTokenKind::Thinking, t, tps);
                }
                NormalizedEvent::Text(t) if !t.is_empty() => {
                    let tps = self.state.record_token_peek_for_request(
                        self.stream_meta.backend,
                        &self.stream_meta.slot_key,
                        self.stream_meta.node.as_deref(),
                        Some(&self.stream_meta.request_id),
                        Some(&self.stream_meta.source_label),
                        t,
                        false,
                    );
                    self.swarm_guard.record_token(SwarmTokenKind::Output, t, tps);
                }
                NormalizedEvent::ToolCallDelta {
                    name, arguments, ..
                } => {
                    let mut piece = String::new();
                    if let Some(n) = name
                        && !n.is_empty()
                    {
                        piece.push_str(n);
                        piece.push('(');
                    }
                    if let Some(a) = arguments
                        && !a.is_empty()
                    {
                        piece.push_str(a);
                    }
                    if !piece.is_empty() {
                        let tps = self.state.record_request_token_tps(
                            self.stream_meta.backend,
                            &self.stream_meta.slot_key,
                            &self.stream_meta.request_id,
                        );
                        self.swarm_guard
                            .record_token(SwarmTokenKind::ToolCall, &piece, tps);
                    }
                }
                NormalizedEvent::Usage {
                    prompt_tokens,
                    completion_tokens,
                    reasoning_tokens,
                } => {
                    self.swarm_guard.set_usage(
                        *prompt_tokens,
                        *completion_tokens,
                        *reasoning_tokens,
                    );
                }
                _ => {}
            }
        }
    }

    fn tap_non_stream_events(&mut self, events: &[NormalizedEvent]) {
        feed_normalized_to_tracer(&mut self.tracer, events);

        let mut agg = AggregatedResponse::default();
        for ev in events {
            agg.apply(ev);
        }

        let secs = self.req_started.elapsed().as_secs_f64();
        let decode_tps = if agg.completion_tokens > 0 && secs > 0.001 {
            ((agg.completion_tokens as f64) / secs).min(2000.0)
        } else {
            0.0
        };
        self.swarm_guard.set_usage(
            (agg.prompt_tokens > 0).then_some(agg.prompt_tokens),
            (agg.completion_tokens > 0).then_some(agg.completion_tokens),
            (agg.reasoning_tokens > 0).then_some(agg.reasoning_tokens),
        );
        self.swarm_guard.set_decode_tps(decode_tps);

        let peek_text = if !agg.text.is_empty() {
            agg.text.as_str()
        } else {
            agg.thinking.as_str()
        };
        if !peek_text.is_empty() {
            self.state.record_completed_response_for_request(
                self.stream_meta.backend,
                &self.stream_meta.slot_key,
                self.stream_meta.node.as_deref(),
                Some(&self.stream_meta.request_id),
                Some(&self.stream_meta.source_label),
                peek_text,
                decode_tps,
                0.0,
            );
        }

        let tps = self.swarm_guard.last_decode_tps();
        if !agg.thinking.is_empty() {
            self.swarm_guard
                .record_token(SwarmTokenKind::Thinking, &agg.thinking, tps);
        }
        if !agg.text.is_empty() {
            self.swarm_guard
                .record_token(SwarmTokenKind::Output, &agg.text, tps);
        }
        if !agg.tool_calls.is_empty() {
            let summary: Vec<String> = agg
                .tool_calls
                .values()
                .map(|tc| format!("{}({})", tc.name, tc.arguments))
                .collect();
            self.swarm_guard
                .record_token(SwarmTokenKind::ToolCall, &summary.join("\n"), tps);
        }
    }

    fn finish_stream(&mut self) {
        if !self.saw_done_peek {
            self.saw_done_peek = true;
            let _ = self.state.record_token_peek_for_request(
                self.stream_meta.backend,
                &self.stream_meta.slot_key,
                self.stream_meta.node.as_deref(),
                Some(&self.stream_meta.request_id),
                Some(&self.stream_meta.source_label),
                "",
                true,
            );
        }
        self.swarm_guard.finish();
        self.tracer.finish();
    }

    fn finish_non_stream(&mut self) {
        self.swarm_guard.finish();
        self.tracer.finish();
    }
}

fn feed_normalized_to_tracer(tracer: &mut LlmTraceCollector, events: &[NormalizedEvent]) {
    for ev in events {
        match ev {
            NormalizedEvent::Thinking(t) if !t.is_empty() => {
                tracer.record_sse_json(&json!({
                    "choices": [{"delta": {"reasoning_content": t}}]
                }));
            }
            NormalizedEvent::Text(t) if !t.is_empty() => {
                tracer.record_sse_json(&json!({
                    "choices": [{"delta": {"content": t}}]
                }));
            }
            NormalizedEvent::ToolCallDelta {
                index,
                id,
                name,
                arguments,
            } => {
                let mut func = Map::new();
                if let Some(n) = name {
                    func.insert("name".to_string(), Value::String(n.clone()));
                }
                if let Some(a) = arguments {
                    func.insert("arguments".to_string(), Value::String(a.clone()));
                }
                let mut tc = Map::new();
                tc.insert("index".to_string(), Value::from(*index as u64));
                if let Some(i) = id {
                    tc.insert("id".to_string(), Value::String(i.clone()));
                }
                tc.insert("function".to_string(), Value::Object(func));
                tracer.record_sse_json(&json!({
                    "choices": [{"delta": {"tool_calls": [Value::Object(tc)]}}]
                }));
            }
            NormalizedEvent::Usage {
                prompt_tokens,
                completion_tokens,
                reasoning_tokens,
            } => {
                let mut usage = Map::new();
                if let Some(p) = prompt_tokens {
                    usage.insert("prompt_tokens".to_string(), Value::from(*p));
                }
                if let Some(c) = completion_tokens {
                    usage.insert("completion_tokens".to_string(), Value::from(*c));
                }
                if let Some(r) = reasoning_tokens {
                    usage.insert(
                        "completion_tokens_details".to_string(),
                        json!({"reasoning_tokens": r}),
                    );
                }
                if !usage.is_empty() {
                    tracer.record_sse_json(&json!({"usage": Value::Object(usage)}));
                }
            }
            _ => {}
        }
    }
}

// ============================================================================
// Upstream execution: Native Pass-through & Translated Bridge
// ============================================================================

fn map_upstream_connect_error(
    err: reqwest::Error,
    target: &BridgeTarget,
    inbound: InboundProtocol,
    obs: &mut BridgeObs,
) -> Response {
    let reason = if err.is_connect() {
        "connection refused".to_string()
    } else if err.is_timeout() {
        "upstream timed out".to_string()
    } else {
        err.without_url().to_string()
    };
    let is_eph = target.is_ephemeral_remote();
    let status = if is_eph {
        StatusCode::SERVICE_UNAVAILABLE
    } else {
        StatusCode::BAD_GATEWAY
    };
    obs.record_error(Some(status.as_u16()), &reason);
    obs.finish_non_stream();
    let label = target.provider_label();
    if is_eph {
        debug!(provider = %label, model = %target.target_model(), reason = %reason, "ephemeral remote node offline");
    } else {
        warn!(provider = %label, model = %target.target_model(), reason = %reason, "upstream bridge error");
    }
    let code = if is_eph {
        "ephemeral_node_offline"
    } else if target.local_backend().is_some() {
        "backend_unavailable"
    } else {
        "remote_node_unavailable"
    };
    protocol_error_response(
        inbound,
        status,
        "api_error",
        code,
        format!(
            "Upstream '{label}' at {} is unavailable: {reason}",
            target.base_url()
        ),
    )
}

fn parse_upstream_sse_line(
    upstream: UpstreamProtocol,
    line_bytes: &[u8],
) -> Option<Vec<NormalizedEvent>> {
    let line = std::str::from_utf8(line_bytes).ok()?;
    let data = line.trim().strip_prefix("data:")?.trim();
    if data.is_empty() || data == "[DONE]" {
        return None;
    }
    let json = serde_json::from_str::<Value>(data).ok()?;
    let evs = match upstream {
        UpstreamProtocol::OpenAi => parse_openai_sse_chunk(&json),
        UpstreamProtocol::Anthropic => parse_anthropic_sse_chunk(&json),
        UpstreamProtocol::Gemini => parse_gemini_chunk(&json),
    };
    if evs.is_empty() { None } else { Some(evs) }
}

fn parse_upstream_non_stream(upstream: UpstreamProtocol, body: &[u8]) -> Vec<NormalizedEvent> {
    let Ok(json) = serde_json::from_slice::<Value>(body) else {
        return Vec::new();
    };
    match upstream {
        UpstreamProtocol::OpenAi => parse_openai_non_stream(&json),
        UpstreamProtocol::Anthropic => parse_anthropic_non_stream(&json),
        UpstreamProtocol::Gemini => parse_gemini_chunk(&json),
    }
}

struct NativePassthroughState<S> {
    inner: S,
    upstream: UpstreamProtocol,
    is_sse: bool,
    upstream_status: StatusCode,
    line_buf: Vec<u8>,
    non_stream_buf: Vec<u8>,
    non_stream_truncated: bool,
    obs: BridgeObs,
}

async fn execute_native_passthrough(
    req_builder: reqwest::RequestBuilder,
    body: Vec<u8>,
    upstream: UpstreamProtocol,
    inbound: InboundProtocol,
    target: &BridgeTarget,
    mut obs: BridgeObs,
) -> Response {
    let provider_label = target.provider_label();
    let upstream_resp = match req_builder.body(body).send().await {
        Ok(resp) => resp,
        Err(err) => return map_upstream_connect_error(err, target, inbound, &mut obs),
    };

    let status = upstream_resp.status();
    obs.set_status(status.as_u16());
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

    let st = NativePassthroughState {
        inner: upstream_resp.bytes_stream(),
        upstream,
        is_sse,
        upstream_status: status,
        line_buf: Vec::new(),
        non_stream_buf: Vec::new(),
        non_stream_truncated: false,
        obs,
    };

    let out_stream = futures_util::stream::unfold(st, |mut st| async move {
        match st.inner.next().await {
            Some(Ok(chunk)) => {
                if st.is_sse {
                    for &b in &chunk {
                        if b == b'\n' {
                            if let Some(evs) = parse_upstream_sse_line(st.upstream, &st.line_buf) {
                                st.obs.tap_stream_events(&evs);
                            }
                            st.line_buf.clear();
                        } else if b != b'\r' && st.line_buf.len() < MAX_SSE_LINE_BYTES {
                            st.line_buf.push(b);
                        }
                    }
                } else if !st.non_stream_truncated {
                    if st.non_stream_buf.len() + chunk.len() <= MAX_NON_STREAM_PEEK_BYTES {
                        st.non_stream_buf.extend_from_slice(&chunk);
                    } else {
                        st.non_stream_truncated = true;
                        st.non_stream_buf.clear();
                    }
                }
                Some((Ok::<Bytes, reqwest::Error>(chunk), st))
            }
            Some(Err(err)) => {
                let err = err.without_url();
                st.obs.record_error(None, err.to_string());
                if st.is_sse {
                    st.obs.finish_stream();
                } else {
                    st.obs.finish_non_stream();
                }
                Some((Err(err), st))
            }
            None => {
                if st.is_sse {
                    if !st.line_buf.is_empty() {
                        if let Some(evs) = parse_upstream_sse_line(st.upstream, &st.line_buf) {
                            st.obs.tap_stream_events(&evs);
                        }
                        st.line_buf.clear();
                    }
                    st.obs.finish_stream();
                } else {
                    if !st.non_stream_truncated && !st.non_stream_buf.is_empty() {
                        if st.upstream_status.is_success() {
                            let evs = parse_upstream_non_stream(st.upstream, &st.non_stream_buf);
                            st.obs.tap_non_stream_events(&evs);
                        } else if let Some(msg) =
                            extract_error_message_from_body(&st.non_stream_buf)
                        {
                            st.obs.record_error(Some(st.upstream_status.as_u16()), msg);
                        }
                        st.non_stream_buf.clear();
                    }
                    st.obs.finish_non_stream();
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

struct TranslatedStreamState<S> {
    inner: S,
    upstream: UpstreamProtocol,
    line_buf: Vec<u8>,
    encoder: SseEncoder,
    pending_out: VecDeque<Bytes>,
    obs: BridgeObs,
    /// The upstream said that its answer is over.
    ended: bool,
    /// Why the answer broke off. Passed on after everything that did arrive.
    broken: Option<String>,
    finished: bool,
}

impl<S> TranslatedStreamState<S> {
    fn process_line(&mut self) {
        // Some OpenAI-compatible servers only send [DONE], without a finish reason.
        self.ended |= self.upstream == UpstreamProtocol::OpenAi
            && self.line_buf.strip_prefix(b"data:").is_some_and(|data| data.trim_ascii() == b"[DONE]");
        if let Some(evs) = parse_upstream_sse_line(self.upstream, &self.line_buf) {
            self.ended |= evs.iter().any(|ev| matches!(ev, NormalizedEvent::FinishReason(_)));
            self.obs.tap_stream_events(&evs);
            for ev in &evs {
                self.pending_out.extend(self.encoder.encode_event(ev));
            }
        }
        self.line_buf.clear();
    }

    fn process_upstream_bytes(&mut self, chunk: &[u8]) {
        for &b in chunk {
            if b == b'\n' {
                self.process_line();
            } else if b != b'\r' && self.line_buf.len() < MAX_SSE_LINE_BYTES {
                self.line_buf.push(b);
            }
        }
    }

    fn handle_eof(&mut self) {
        self.process_line();
        if !self.ended {
            return self.handle_error("upstream answer broke off before it was finished".into());
        }
        for frame in self.encoder.finish_frames() {
            self.pending_out.push_back(frame);
        }
        self.obs.finish_stream();
        self.finished = true;
    }

    /// Ends the stream with an error, as the untranslated path does. An ending made up here would
    /// make half an answer look finished.
    fn handle_error(&mut self, err_msg: String) {
        self.obs.record_error(None, &err_msg);
        self.broken = Some(err_msg);
        self.obs.finish_stream();
        self.finished = true;
    }
}

#[allow(clippy::too_many_arguments)]
async fn execute_translated_bridge(
    state: &DaemonState,
    target: &BridgeTarget,
    inbound: InboundProtocol,
    asked_model: &str,
    canonical_openai_payload: Value,
    wants_stream: bool,
    incoming_headers: &HeaderMap,
    mut obs: BridgeObs,
    req_seq: u64,
) -> Response {
    let upstream = target.upstream_protocol();
    let provider_label = target.provider_label();

    let (target_url, req_builder, out_body) = match target {
        BridgeTarget::Local {
            backend, base_url, ..
        } => {
            let url = format!("{base_url}/v1/chat/completions");
            let mut rb = state
                .client
                .post(&url)
                .header(header::CONTENT_TYPE, "application/json");
            if *backend == BackendKind::Unsloth
                && let Some(key) = state.config.resolve_unsloth_api_key()
                && !key.is_empty()
            {
                rb = rb.bearer_auth(key.expose());
            }
            let body = serde_json::to_vec(&canonical_openai_payload).unwrap_or_default();
            (url, rb, body)
        }
        BridgeTarget::Remote { node, target_model } => match upstream {
            UpstreamProtocol::OpenAi => {
                let url = node.openai_endpoint_url("/chat/completions");
                let mut canonical_openai_payload = canonical_openai_payload;
                if let Some(obj) = canonical_openai_payload.as_object_mut() {
                    crate::router::normalize_openai_limit(&url, obj);
                }
                let mut rb = state
                    .client
                    .post(&url)
                    .header(header::CONTENT_TYPE, "application/json");
                rb = obs.apply_peer_swarm_headers(rb, &url);
                if let Some(ref env_key) = node.api_key_env
                    && let Some(key) = crate::google_auth::resolve_node_api_key(&state.config, env_key)
                    && !key.is_empty()
                {
                    rb = rb.bearer_auth(key.expose());
                }
                let body = serde_json::to_vec(&canonical_openai_payload).unwrap_or_default();
                (url, rb, body)
            }
            UpstreamProtocol::Anthropic => {
                let base = node.api_base_url();
                let url = format!("{base}/v1/messages");
                let version = header_str(incoming_headers, "anthropic-version")
                    .unwrap_or_else(|| ANTHROPIC_VERSION_DEFAULT.to_string());
                let mut rb = state
                    .client
                    .post(&url)
                    .header(header::CONTENT_TYPE, "application/json")
                    .header("anthropic-version", &version);
                if let Some(key) =
                    resolve_anthropic_api_key(&state.config, node, incoming_headers, false)
                {
                    rb = rb.header("x-api-key", key);
                }
                let anth_payload = translate_messages(&canonical_openai_payload, target_model, &version);
                let body = serde_json::to_vec(&anth_payload).unwrap_or_default();
                (url, rb, body)
            }
            UpstreamProtocol::Gemini => {
                let root = gemini_api_root(node);
                let url = if wants_stream {
                    format!("{root}/v1beta/models/{target_model}:streamGenerateContent?alt=sse")
                } else {
                    format!("{root}/v1beta/models/{target_model}:generateContent")
                };
                let mut rb = state
                    .client
                    .post(&url)
                    .header(header::CONTENT_TYPE, "application/json");
                if let Some(key) =
                    resolve_gemini_api_key(&state.config, node, incoming_headers, None, false)
                {
                    rb = rb.header("x-goog-api-key", key);
                }
                let gem_payload = openai_req_to_gemini(&canonical_openai_payload);
                let body = serde_json::to_vec(&gem_payload).unwrap_or_default();
                (url, rb, body)
            }
        },
    };

    debug!(
        provider = %provider_label,
        model = %target.target_model(),
        url = %target_url,
        stream = wants_stream,
        "executing translated multi-SDK bridge request"
    );

    let upstream_resp = match req_builder.body(out_body).send().await {
        Ok(resp) => resp,
        Err(err) => return map_upstream_connect_error(err, target, inbound, &mut obs),
    };

    let status = upstream_resp.status();
    obs.set_status(status.as_u16());

    if !status.is_success() {
        let err_bytes = upstream_resp.bytes().await.unwrap_or_default();
        let err_msg = extract_error_message_from_body(&err_bytes)
            .unwrap_or_else(|| format!("Upstream returned HTTP {}", status.as_u16()));
        obs.record_error(Some(status.as_u16()), &err_msg);
        obs.finish_non_stream();
        let mut resp =
            protocol_error_response(inbound, status, "api_error", "upstream_error", err_msg);
        if let Ok(val) = HeaderValue::from_str(&provider_label) {
            resp.headers_mut()
                .insert(HeaderName::from_static("x-murmur-backend"), val);
        }
        return resp;
    }

    let is_upstream_sse = upstream_resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.to_ascii_lowercase().contains("text/event-stream"));

    if wants_stream {
        let mut encoder = SseEncoder::new(inbound, asked_model.to_string(), req_seq);
        let mut pending_out = VecDeque::new();
        for frame in encoder.init_frames() {
            pending_out.push_back(frame);
        }

        if !is_upstream_sse {
            // Upstream responded with a full non-stream JSON payload even though client requested SSE;
            // translate cleanly into a complete valid SSE event sequence.
            let body_bytes = match upstream_resp.bytes().await {
                Ok(bytes) => bytes,
                Err(err) => return map_upstream_connect_error(err, target, inbound, &mut obs),
            };
            let evs = parse_upstream_non_stream(upstream, &body_bytes);
            obs.tap_stream_events(&evs);
            for ev in &evs {
                for frame in encoder.encode_event(ev) {
                    pending_out.push_back(frame);
                }
            }
            for frame in encoder.finish_frames() {
                pending_out.push_back(frame);
            }
            obs.finish_stream();
            let stream = futures_util::stream::iter(
                pending_out
                    .into_iter()
                    .map(Ok::<Bytes, std::io::Error>),
            );
            let mut resp = Response::new(Body::from_stream(stream));
            *resp.status_mut() = StatusCode::OK;
            resp.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/event-stream; charset=utf-8"),
            );
            resp.headers_mut().insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("no-cache"),
            );
            if let Ok(val) = HeaderValue::from_str(&provider_label) {
                resp.headers_mut()
                    .insert(HeaderName::from_static("x-murmur-backend"), val);
            }
            return resp;
        }

        let st = TranslatedStreamState {
            inner: upstream_resp.bytes_stream(),
            upstream,
            line_buf: Vec::new(),
            encoder,
            pending_out,
            obs,
            ended: false,
            broken: None,
            finished: false,
        };

        let out_stream = futures_util::stream::unfold(st, |mut st| async move {
            loop {
                if let Some(chunk) = st.pending_out.pop_front() {
                    return Some((Ok::<Bytes, std::io::Error>(chunk), st));
                }
                if st.finished {
                    let reason = st.broken.take()?;
                    return Some((Err(std::io::Error::other(reason)), st));
                }
                match st.inner.next().await {
                    Some(Ok(bytes)) => {
                        st.process_upstream_bytes(&bytes);
                    }
                    // Nothing is missing if the connection fails after the end.
                    Some(Err(_)) if st.ended => st.handle_eof(),
                    Some(Err(err)) => {
                        st.handle_error(err.without_url().to_string());
                    }
                    None => {
                        st.handle_eof();
                    }
                }
            }
        });

        let mut resp = Response::new(Body::from_stream(out_stream));
        *resp.status_mut() = StatusCode::OK;
        resp.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/event-stream; charset=utf-8"),
        );
        resp.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-cache"),
        );
        if let Ok(val) = HeaderValue::from_str(&provider_label) {
            resp.headers_mut()
                .insert(HeaderName::from_static("x-murmur-backend"), val);
        }
        return resp;
    }

    // Non-streaming translated path
    let body_bytes = match upstream_resp.bytes().await {
        Ok(b) => b,
        Err(err) => return map_upstream_connect_error(err, target, inbound, &mut obs),
    };
    let evs = parse_upstream_non_stream(upstream, &body_bytes);
    obs.tap_non_stream_events(&evs);
    let mut agg = AggregatedResponse::default();
    for ev in &evs {
        agg.apply(ev);
    }
    obs.finish_non_stream();

    let out_json = match inbound {
        InboundProtocol::OpenAiChat => format_openai_non_stream(&agg, asked_model, req_seq),
        InboundProtocol::AnthropicMessages => {
            format_anthropic_non_stream(&agg, asked_model, req_seq)
        }
        InboundProtocol::OpenAiResponses => {
            format_responses_non_stream(&agg, asked_model, req_seq)
        }
        InboundProtocol::GeminiNative => format_gemini_non_stream(&agg, asked_model),
    };

    let mut resp = (StatusCode::OK, Json(out_json)).into_response();
    if let Ok(val) = HeaderValue::from_str(&provider_label) {
        resp.headers_mut()
            .insert(HeaderName::from_static("x-murmur-backend"), val);
    }
    resp
}

// ============================================================================
// Public Axum Inbound Handlers & Outbound Helpers
// ============================================================================

/// `POST /v1/messages` — Native Anthropic Messages API (Claude Code & Anthropic SDKs).
pub async fn anthropic_messages_handler(
    State(state): State<Arc<DaemonState>>,
    OptionalClientIp(client_ip): OptionalClientIp,
    incoming_headers: HeaderMap,
    raw_body: Bytes,
) -> Response {
    let mut payload: Value = match serde_json::from_slice::<Value>(&raw_body) {
        Ok(v) if v.is_object() => v,
        _ => {
            return protocol_error_response(
                InboundProtocol::AnthropicMessages,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "invalid_json",
                "Request body must be a valid JSON object.".to_string(),
            );
        }
    };

    let asked_model = payload
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let wants_stream = payload
        .get("stream")
        .and_then(Value::as_bool)
        .unwrap_or(false);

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

    let target = match resolve_bridge_target(&state, &asked_model, Some(RemoteProtocol::Anthropic))
        .await
    {
        Ok(t) => t,
        Err(TargetError::NotFound { requested }) => {
            return protocol_error_response(
                InboundProtocol::AnthropicMessages,
                StatusCode::NOT_FOUND,
                "not_found_error",
                "model_not_found",
                format!("Model '{requested}' was not found."),
            );
        }
        Err(TargetError::BackendOffline {
            backend,
            target_model,
            base_url,
        }) => {
            let canonical = anthropic_req_to_openai(&payload, &target_model);
            let (prompt_preview, system_preview) = extract_swarm_previews(&canonical);
            record_offline_swarm_events(
                &state,
                &incoming_headers,
                client_ip,
                parent_ctx.as_ref().and_then(|(_, p)| p.as_deref()),
                backend,
                &asked_model,
                &target_model,
                prompt_preview,
                system_preview,
                wants_stream,
            );
            return protocol_error_response(
                InboundProtocol::AnthropicMessages,
                StatusCode::SERVICE_UNAVAILABLE,
                "api_error",
                "backend_unavailable",
                format!("Backend '{backend}' at {base_url} is offline."),
            );
        }
    };

    let canonical = anthropic_req_to_openai(&payload, target.target_model());
    let (obs, req_seq) = BridgeObs::begin(
        Arc::clone(&state),
        &target,
        "/v1/messages",
        &asked_model,
        &canonical,
        wants_stream,
        client_ip,
        &incoming_headers,
        parent_ctx,
    )
    .await;

    // Native Anthropic pass-through when target speaks RemoteProtocol::Anthropic.
    if let BridgeTarget::Remote {
        ref node,
        ref target_model,
    } = target
        && node.effective_protocol() == RemoteProtocol::Anthropic
    {
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("model".to_string(), Value::String(target_model.clone()));
        }
        let out_body = serde_json::to_vec(&payload).unwrap_or_default();
        let url = format!("{}/v1/messages", node.api_base_url());
        let version = header_str(&incoming_headers, "anthropic-version")
            .unwrap_or_else(|| ANTHROPIC_VERSION_DEFAULT.to_string());
        let mut rb = state
            .client
            .post(&url)
            .header(header::CONTENT_TYPE, "application/json")
            .header("anthropic-version", version);
        if let Some(beta) = header_str(&incoming_headers, "anthropic-beta") {
            rb = rb.header("anthropic-beta", beta);
        }
        if let Some(key) =
            resolve_anthropic_api_key(&state.config, node, &incoming_headers, true)
        {
            rb = rb.header("x-api-key", key);
        }
        return execute_native_passthrough(
            rb,
            out_body,
            UpstreamProtocol::Anthropic,
            InboundProtocol::AnthropicMessages,
            &target,
            obs,
        )
        .await;
    }

    execute_translated_bridge(
        &state,
        &target,
        InboundProtocol::AnthropicMessages,
        &asked_model,
        canonical,
        wants_stream,
        &incoming_headers,
        obs,
        req_seq,
    )
    .await
}

/// `POST /v1/responses` — OpenAI Responses API (Codex CLI, OpenAI Agents SDK, modern OpenAI SDK).
pub async fn openai_responses_handler(
    State(state): State<Arc<DaemonState>>,
    OptionalClientIp(client_ip): OptionalClientIp,
    incoming_headers: HeaderMap,
    raw_body: Bytes,
) -> Response {
    let payload: Value = match serde_json::from_slice::<Value>(&raw_body) {
        Ok(v) if v.is_object() => v,
        _ => {
            return protocol_error_response(
                InboundProtocol::OpenAiResponses,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "invalid_json",
                "Request body must be a valid JSON object.".to_string(),
            );
        }
    };

    let asked_model = payload
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let wants_stream = payload
        .get("stream")
        .and_then(Value::as_bool)
        .unwrap_or(false);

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

    let target = match resolve_bridge_target(&state, &asked_model, None).await {
        Ok(t) => t,
        Err(TargetError::NotFound { requested }) => {
            return (
                StatusCode::NOT_FOUND,
                Json(OpenAiErrorResponse::model_not_found(&requested)),
            )
                .into_response();
        }
        Err(TargetError::BackendOffline {
            backend,
            target_model,
            base_url,
        }) => {
            let canonical = responses_req_to_openai(&payload, &target_model);
            let (prompt_preview, system_preview) = extract_swarm_previews(&canonical);
            record_offline_swarm_events(
                &state,
                &incoming_headers,
                client_ip,
                parent_ctx.as_ref().and_then(|(_, p)| p.as_deref()),
                backend,
                &asked_model,
                &target_model,
                prompt_preview,
                system_preview,
                wants_stream,
            );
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
    };

    let canonical = responses_req_to_openai(&payload, target.target_model());
    let (obs, req_seq) = BridgeObs::begin(
        Arc::clone(&state),
        &target,
        "/v1/responses",
        &asked_model,
        &canonical,
        wants_stream,
        client_ip,
        &incoming_headers,
        parent_ctx,
    )
    .await;

    execute_translated_bridge(
        &state,
        &target,
        InboundProtocol::OpenAiResponses,
        &asked_model,
        canonical,
        wants_stream,
        &incoming_headers,
        obs,
        req_seq,
    )
    .await
}

/// `POST /v1beta/models/{*model_action}` — Google Gemini Native API (`google-genai` SDK).
pub async fn gemini_models_handler(
    State(state): State<Arc<DaemonState>>,
    OptionalClientIp(client_ip): OptionalClientIp,
    Path(model_action): Path<String>,
    incoming_headers: HeaderMap,
    uri: OriginalUri,
    raw_body: Bytes,
) -> Response {
    let cleaned = model_action.trim().trim_start_matches('/');
    let cleaned = cleaned.strip_prefix("models/").unwrap_or(cleaned);
    let Some((raw_model, action)) = cleaned.rsplit_once(':') else {
        return protocol_error_response(
            InboundProtocol::GeminiNative,
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "INVALID_ARGUMENT",
            format!("Invalid Gemini model action '{model_action}'; expected '<model>:generateContent' or '<model>:streamGenerateContent'."),
        );
    };

    let wants_stream = match action {
        "generateContent" => false,
        "streamGenerateContent" => true,
        other => {
            return protocol_error_response(
                InboundProtocol::GeminiNative,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "INVALID_ARGUMENT",
                format!("Unsupported Gemini action '{other}'."),
            );
        }
    };

    let asked_model = raw_model.trim().to_string();
    let payload: Value = match serde_json::from_slice::<Value>(&raw_body) {
        Ok(v) if v.is_object() => v,
        _ => {
            return protocol_error_response(
                InboundProtocol::GeminiNative,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "INVALID_ARGUMENT",
                "Request body must be a valid JSON object.".to_string(),
            );
        }
    };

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

    let target = match resolve_bridge_target(&state, &asked_model, Some(RemoteProtocol::Gemini))
        .await
    {
        Ok(t) => t,
        Err(TargetError::NotFound { requested }) => {
            return protocol_error_response(
                InboundProtocol::GeminiNative,
                StatusCode::NOT_FOUND,
                "not_found_error",
                "NOT_FOUND",
                format!("Model '{requested}' was not found."),
            );
        }
        Err(TargetError::BackendOffline {
            backend,
            target_model,
            base_url,
        }) => {
            let canonical = gemini_req_to_openai(&payload, &target_model, wants_stream);
            let (prompt_preview, system_preview) = extract_swarm_previews(&canonical);
            record_offline_swarm_events(
                &state,
                &incoming_headers,
                client_ip,
                parent_ctx.as_ref().and_then(|(_, p)| p.as_deref()),
                backend,
                &asked_model,
                &target_model,
                prompt_preview,
                system_preview,
                wants_stream,
            );
            return protocol_error_response(
                InboundProtocol::GeminiNative,
                StatusCode::SERVICE_UNAVAILABLE,
                "api_error",
                "UNAVAILABLE",
                format!("Backend '{backend}' at {base_url} is offline."),
            );
        }
    };

    let canonical = gemini_req_to_openai(&payload, target.target_model(), wants_stream);
    let trace_path = if wants_stream {
        "/v1beta/models/streamGenerateContent"
    } else {
        "/v1beta/models/generateContent"
    };
    let (obs, req_seq) = BridgeObs::begin(
        Arc::clone(&state),
        &target,
        trace_path,
        &asked_model,
        &canonical,
        wants_stream,
        client_ip,
        &incoming_headers,
        parent_ctx,
    )
    .await;

    // Native Gemini pass-through when target speaks RemoteProtocol::Gemini.
    if let BridgeTarget::Remote {
        ref node,
        ref target_model,
    } = target
        && node.effective_protocol() == RemoteProtocol::Gemini
    {
        let root = gemini_api_root(node);
        let query_key = extract_query_param(uri.query(), "key");
        let mut kept_params: Vec<&str> = uri
            .query()
            .unwrap_or("")
            .split('&')
            .filter(|p| !p.is_empty() && !p.starts_with("key="))
            .collect();
        if wants_stream && !kept_params.iter().any(|p| p.starts_with("alt=")) {
            kept_params.push("alt=sse");
        }
        let target_url = if kept_params.is_empty() {
            format!("{root}/v1beta/models/{target_model}:{action}")
        } else {
            format!(
                "{root}/v1beta/models/{target_model}:{action}?{}",
                kept_params.join("&")
            )
        };
        let mut rb = state
            .client
            .post(&target_url)
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(key) = resolve_gemini_api_key(
            &state.config,
            node,
            &incoming_headers,
            query_key.as_deref(),
            true,
        ) {
            rb = rb.header("x-goog-api-key", key);
        }
        return execute_native_passthrough(
            rb,
            raw_body.to_vec(),
            UpstreamProtocol::Gemini,
            InboundProtocol::GeminiNative,
            &target,
            obs,
        )
        .await;
    }

    execute_translated_bridge(
        &state,
        &target,
        InboundProtocol::GeminiNative,
        &asked_model,
        canonical,
        wants_stream,
        &incoming_headers,
        obs,
        req_seq,
    )
    .await
}

/// Outbound translator called by `router.rs` when `POST /v1/chat/completions` targets a
/// remote `RemoteProtocol::Anthropic` node.
#[allow(clippy::too_many_arguments)]
pub async fn proxy_openai_to_anthropic(
    state: Arc<DaemonState>,
    node: RemoteNode,
    target_model: String,
    asked_model: String,
    mut payload: Value,
    client_ip: Option<SocketAddr>,
    incoming_headers: HeaderMap,
    parent_ctx: Option<([u8; 16], Option<String>)>,
) -> Response {
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("model".to_string(), Value::String(target_model.clone()));
    }
    let wants_stream = payload
        .get("stream")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let target = BridgeTarget::Remote { node, target_model };
    let (obs, req_seq) = BridgeObs::begin(
        Arc::clone(&state),
        &target,
        "/v1/chat/completions",
        &asked_model,
        &payload,
        wants_stream,
        client_ip,
        &incoming_headers,
        parent_ctx,
    )
    .await;

    execute_translated_bridge(
        &state,
        &target,
        InboundProtocol::OpenAiChat,
        &asked_model,
        payload,
        wants_stream,
        &incoming_headers,
        obs,
        req_seq,
    )
    .await
}

/// Outbound translator called by `router.rs` when `POST /v1/chat/completions` targets a
/// remote `RemoteProtocol::Gemini` node.
#[allow(clippy::too_many_arguments)]
pub async fn proxy_openai_to_gemini(
    state: Arc<DaemonState>,
    node: RemoteNode,
    target_model: String,
    asked_model: String,
    mut payload: Value,
    client_ip: Option<SocketAddr>,
    incoming_headers: HeaderMap,
    parent_ctx: Option<([u8; 16], Option<String>)>,
) -> Response {
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("model".to_string(), Value::String(target_model.clone()));
    }
    let wants_stream = payload
        .get("stream")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let target = BridgeTarget::Remote { node, target_model };
    let (obs, req_seq) = BridgeObs::begin(
        Arc::clone(&state),
        &target,
        "/v1/chat/completions",
        &asked_model,
        &payload,
        wants_stream,
        client_ip,
        &incoming_headers,
        parent_ctx,
    )
    .await;

    execute_translated_bridge(
        &state,
        &target,
        InboundProtocol::OpenAiChat,
        &asked_model,
        payload,
        wants_stream,
        &incoming_headers,
        obs,
        req_seq,
    )
    .await
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anthropic_sampling_matches_model_and_api_version() {
        let payload = json!({"temperature": 0.1, "top_p": 0.8, "messages": []});
        for model in ["claude-opus-4-7", "claude-opus-4.8", "claude-haiku-5-5", "claude-mythos-preview"] {
            let body = openai_req_to_anthropic(&payload, model);
            assert!(body.get("temperature").is_none() && body.get("top_p").is_none());
        }
        let legacy = openai_req_to_anthropic(&payload, "claude-sonnet-4-6");
        assert_eq!(legacy["temperature"], 0.1);
        assert!(legacy.get("top_p").is_none());
        let newer = translate_messages(&payload, "claude-sonnet-4-6", "2026-10-21");
        assert!(newer.get("temperature").is_none() && newer.get("top_p").is_none());
        let dated = openai_req_to_anthropic(&json!({"top_p": 0.8}), "claude-opus-4-20250514");
        assert_eq!(dated["top_p"], 0.8);
    }

    #[test]
    fn anthropic_request_translates_system_blocks_and_tools_to_openai() {
        let req = json!({
            "model": "qwen4",
            "max_tokens": 512,
            "system": [{"type": "text", "text": "Be concise."}, {"type": "text", "text": "Use Rust."}],
            "messages": [
                {"role": "user", "content": [{"type": "text", "text": "Check file"}]},
                {"role": "assistant", "content": [
                    {"type": "tool_use", "id": "toolu_1", "name": "read_file", "input": {"path": "main.rs"}}
                ]},
                {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "toolu_1", "content": "fn main() {}"}
                ]}
            ],
            "tools": [{
                "name": "read_file",
                "description": "Reads a file",
                "input_schema": {"type": "object", "properties": {"path": {"type": "string"}}}
            }]
        });
        let oa = anthropic_req_to_openai(&req, "Qwen4-35B-A3B/UD-Q4_K_XL");
        assert_eq!(oa["model"], "Qwen4-35B-A3B/UD-Q4_K_XL");
        assert_eq!(oa["max_tokens"], 512);
        let msgs = oa["messages"].as_array().expect("messages");
        assert_eq!(msgs[0]["role"], "system");
        assert_eq!(msgs[0]["content"], "Be concise.\nUse Rust.");
        assert_eq!(msgs[1]["role"], "user");
        assert_eq!(msgs[1]["content"], "Check file");
        assert_eq!(msgs[2]["role"], "assistant");
        assert_eq!(msgs[2]["tool_calls"][0]["id"], "toolu_1");
        assert_eq!(msgs[2]["tool_calls"][0]["function"]["name"], "read_file");
        assert_eq!(msgs[3]["role"], "tool");
        assert_eq!(msgs[3]["tool_call_id"], "toolu_1");
        assert_eq!(msgs[3]["content"], "fn main() {}");
        assert_eq!(oa["tools"][0]["function"]["name"], "read_file");
    }

    #[test]
    fn anthropic_sse_encoder_emits_thinking_and_text_block_lifecycle() {
        let mut enc = AnthropicSseEncoder::new("qwen4".to_string(), 42);
        let mut all = String::new();
        for f in enc.init_frames() {
            all.push_str(&String::from_utf8_lossy(&f));
        }
        for f in enc.encode_event(&NormalizedEvent::Thinking("step 1".to_string())) {
            all.push_str(&String::from_utf8_lossy(&f));
        }
        for f in enc.encode_event(&NormalizedEvent::Text("answer".to_string())) {
            all.push_str(&String::from_utf8_lossy(&f));
        }
        for f in enc.encode_event(&NormalizedEvent::Usage {
            prompt_tokens: Some(10),
            completion_tokens: Some(5),
            reasoning_tokens: Some(2),
        }) {
            all.push_str(&String::from_utf8_lossy(&f));
        }
        for f in enc.finish_frames() {
            all.push_str(&String::from_utf8_lossy(&f));
        }
        assert!(all.contains("event: message_start"));
        assert!(all.contains("\"type\":\"thinking_delta\""));
        assert!(all.contains("\"type\":\"text_delta\""));
        assert!(all.contains("event: content_block_stop"));
        assert!(all.contains("event: message_delta"));
        assert!(all.contains("event: message_stop"));
    }

    #[test]
    fn responses_request_and_sse_encoder_round_trip() {
        let req = json!({
            "model": "qwen4",
            "instructions": "Act as a compiler.",
            "input": [{"role": "user", "content": [{"type": "input_text", "text": "Hello"}]}],
            "max_output_tokens": 128,
            "stream": true
        });
        let oa = responses_req_to_openai(&req, "qwen4");
        assert_eq!(oa["messages"][0]["role"], "system");
        assert_eq!(oa["messages"][0]["content"], "Act as a compiler.");
        assert_eq!(oa["messages"][1]["content"], "Hello");
        assert_eq!(oa["max_tokens"], 128);

        let mut enc = ResponsesSseEncoder::new("qwen4".to_string(), 7);
        let mut out = String::new();
        for f in enc.init_frames() {
            out.push_str(&String::from_utf8_lossy(&f));
        }
        for f in enc.encode_event(&NormalizedEvent::Thinking("plan".to_string())) {
            out.push_str(&String::from_utf8_lossy(&f));
        }
        for f in enc.encode_event(&NormalizedEvent::Text("done".to_string())) {
            out.push_str(&String::from_utf8_lossy(&f));
        }
        for f in enc.finish_frames() {
            out.push_str(&String::from_utf8_lossy(&f));
        }
        assert!(out.contains("event: response.created"));
        assert!(out.contains("event: response.reasoning_summary_text.delta"));
        assert!(out.contains("event: response.output_text.delta"));
        assert!(out.contains("event: response.completed"));
    }

    #[test]
    fn gemini_request_and_chunk_parsing_handles_thoughts_and_usage() {
        let req = json!({
            "systemInstruction": {"parts": [{"text": "Be brief"}]},
            "contents": [{"role": "user", "parts": [{"text": "Hi"}]}],
            "generationConfig": {"temperature": 0.2, "maxOutputTokens": 64}
        });
        let oa = gemini_req_to_openai(&req, "qwen4", false);
        assert_eq!(oa["messages"][0]["role"], "system");
        assert_eq!(oa["messages"][0]["content"], "Be brief");
        assert_eq!(oa["messages"][1]["content"], "Hi");
        assert_eq!(oa["max_tokens"], 64);

        let chunk = json!({
            "candidates": [{
                "content": {
                    "role": "model",
                    "parts": [
                        {"text": "thinking...", "thought": true},
                        {"text": "Hello!"}
                    ]
                },
                "finishReason": "STOP"
            }],
            "usageMetadata": {
                "promptTokenCount": 8,
                "candidatesTokenCount": 4,
                "thoughtsTokenCount": 2
            }
        });
        let evs = parse_gemini_chunk(&chunk);
        assert!(evs.contains(&NormalizedEvent::Thinking("thinking...".to_string())));
        assert!(evs.contains(&NormalizedEvent::Text("Hello!".to_string())));
        assert!(evs.contains(&NormalizedEvent::Usage {
            prompt_tokens: Some(8),
            completion_tokens: Some(4),
            reasoning_tokens: Some(2),
        }));
    }
}
