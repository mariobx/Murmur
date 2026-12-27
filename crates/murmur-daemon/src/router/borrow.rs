//! Project-scoped requester path. A peer is never a generic remote node.
use super::*;
use crate::thisbe;
use percent_encoding::{NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use std::path::Path;

fn fail(status: StatusCode, message: &str) -> Response {
    (status, Json(serde_json::json!({"error":{"message":message,"type":"thisbe_error"}}))).into_response()
}

pub(super) async fn serve(
    state: Arc<DaemonState>, client: Option<SocketAddr>, headers: HeaderMap, payload: Value,
) -> Response {
    if !client.is_some_and(|a| a.ip().is_loopback()) || headers.contains_key("x-murmur-stay-home")
        || payload.get("stay_home").is_some_and(|flag| flag != false)
        || headers.contains_key("origin")
    {
        return fail(StatusCode::FORBIDDEN, "Peer use is disabled for this request.");
    }
    let mut folders = headers.get_all("x-thisbe-folder").iter();
    let Some(raw) = folders.next().and_then(|h| h.to_str().ok()) else {
        return fail(StatusCode::BAD_REQUEST, "Peer requests need a project folder.");
    };
    let Ok(folder) = percent_decode_str(raw).decode_utf8() else {
        return fail(StatusCode::BAD_REQUEST, "Invalid project folder.");
    };
    let path = Path::new(folder.as_ref());
    if folders.next().is_some() || !path.is_absolute() || !path.is_dir() {
        return fail(StatusCode::BAD_REQUEST, "Use one absolute project directory.");
    }
    let Ok(folder) = path.canonicalize() else {
        return fail(StatusCode::BAD_REQUEST, "Cannot open project.");
    };
    let requested = payload["model"].as_str().unwrap_or_default();
    let automatic = requested == "thisbe/auto";
    let eligible = thisbe::models(&folder).await;
    let Some(target) = eligible.iter().find(|m| m.available && if automatic {
        m.auto
    } else {
        m.route() == requested
    }) else {
        return fail(StatusCode::SERVICE_UNAVAILABLE, "No eligible peer for this project and model.");
    };
    let id = format!("peer-{}", state.next_request_id());
    let node = format!("Thisbe · {}", target.person);
    let mut run = SwarmRunGuard::new(Arc::clone(&state), id.clone(), id.clone(), node.clone(),
        target.model.clone(), None, Instant::now());
    let orchestrator = header_str(&headers, MURMUR_HDR_ORCHESTRATOR).unwrap_or_else(|| "Murmur".into());
    state.record_swarm_event(SwarmEvent::Dispatch {
        ts_ms: now_epoch_ms(), request_id: id.clone(), correlation_id: Some(id),
        parent_request_id: None,
        orchestrator: compose_orchestrator_id(&orchestrator, folder.to_str(), None),
        agent_name: None, node, backend: BackendKind::Remote, model: target.model.clone(),
        asked_model: target.route(), task_type: Some("peer".into()), peer_access: None, route_reason: None,
        attempt: None, prompt_preview: String::new(), system_preview: None,
        stream: payload["stream"] == true, trace_id: None, span_id: None,
    });
    let reply = match thisbe::send(&folder, target, &payload, automatic).await {
        Ok(response) => response,
        Err(message) => {
            run.set_error(Some(503), "Peer unavailable");
            return fail(StatusCode::SERVICE_UNAVAILABLE, &message);
        }
    };
    let is_sse = reply.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok())
        .is_some_and(|s| s.starts_with("text/event-stream"));
    let stream = futures_util::stream::unfold(Some((reply, run)), |state| async move {
        let (mut reply, mut guard) = state?;
        match reply.chunk().await {
            Ok(Some(chunk)) => Some((Ok(chunk), Some((reply, guard)))),
            Ok(None) => { guard.set_status(200); None }
            Err(_) => {
                guard.set_error(Some(503), "Peer disconnected");
                Some((Err(std::io::Error::other("Peer disconnected")), None))
            }
        }
    });
    let mut result = Body::from_stream(stream).into_response();
    let out = result.headers_mut();
    out.insert(header::CONTENT_TYPE, HeaderValue::from_static(
        if is_sse { "text/event-stream" } else { "application/json" }
    ));
    out.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    for (name, label) in [
        ("x-thisbe-person", &target.person), ("x-thisbe-model", &target.model), ("x-thisbe-id", &target.id)
    ] {
        let encoded = utf8_percent_encode(label, NON_ALPHANUMERIC).to_string();
        if let Ok(val) = HeaderValue::from_str(&encoded) { out.insert(name, val); }
    }
    result
}
