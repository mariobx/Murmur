//! Thisbe owner requests. Keep the request and response out of the normal
//! gateway's tracing, correlation, token peek and fallback paths.
use super::*;
use murmur_core::{BackendProbes, ModelRegistry, PeerAccess};
use percent_encoding::percent_decode_str;

fn single<'a>(headers: &'a HeaderMap, name: &'static str) -> Option<&'a str> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(value)
}

// Optional on older Thisbe versions. Ignore incomplete or malformed counts
// without changing whether the private request may run.
fn peer_access(headers: &HeaderMap) -> Option<PeerAccess> {
    let count = |name| {
        let raw = single(headers, name)?;
        if !raw.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        raw.parse::<u16>().ok().filter(|&n| n > 0)
    };
    Some(PeerAccess {
        nodes: count("x-murmur-peer-nodes")?,
        models: count("x-murmur-peer-models")?,
    })
}

fn peer_name(headers: &HeaderMap) -> Option<String> {
    if single(headers, "x-murmur-private")? != "1" {
        return None;
    }
    let raw = single(headers, "x-murmur-peer")?;
    if raw.is_empty() || raw.len() > 768 {
        return None;
    }
    // percent_decode_str otherwise treats a malformed escape as literal text.
    for (i, byte) in raw.bytes().enumerate() {
        if byte == b'%' && !raw.as_bytes().get(i + 1..i + 3)
            .is_some_and(|hex| hex.iter().all(u8::is_ascii_hexdigit))
        {
            return None;
        }
    }
    let person = percent_decode_str(raw).decode_utf8().ok()?;
    // Thisbe disambiguates same-named contacts with a numeric suffix, e.g. Alex (2).
    let base = person.strip_suffix(')').and_then(|s| s.rsplit_once(" ("))
        .filter(|(_, number)| !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()))
        .map_or(person.as_ref(), |(name, _)| name);
    if base.trim() != base || person.chars().count() > 64
        || !base.chars().any(char::is_alphanumeric)
        || !base.chars().all(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.' | '\'' | '’'))
    {
        return None;
    }
    Some(person.into_owned())
}

fn endpoint(base: &str, daemon_port: u16) -> Option<reqwest::Url> {
    let mut url = reqwest::Url::parse(base).ok()?;
    let ip = url.host_str()?.trim_matches(['[', ']']).parse::<std::net::IpAddr>().ok()?;
    let port = url.port_or_known_default()?;
    if !ip.is_loopback() || !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty() || url.password().is_some()
        || url.query().is_some() || url.fragment().is_some() || url.path() != "/"
        || port == 0 || port == daemon_port
    {
        return None;
    }
    url.set_path("/v1/chat/completions");
    Some(url)
}

fn exact_backend(probes: &BackendProbes, model: &str) -> Option<BackendKind> {
    if model.is_empty() || model.trim() != model || model.chars().any(char::is_control)
        || model.eq_ignore_ascii_case("auto") || ModelRegistry::is_auxiliary_artifact(model)
    {
        return None;
    }
    let mut matching = [
        BackendKind::Ollama, BackendKind::LmStudio, BackendKind::LlamaServer,
        BackendKind::Vllm, BackendKind::Sglang, BackendKind::Mlx,
        BackendKind::Unsloth, BackendKind::Strata,
    ].into_iter().filter(|kind| {
        let engine = probes.get(*kind);
        engine.online && engine.models.iter().any(|id| id == model)
    });
    let only = matching.next()?;
    if matching.next().is_some() {
        return None;
    }
    // The Ollama runtime can advertise hosted models at a loopback address.
    if only == BackendKind::Ollama {
        let lower = model.to_ascii_lowercase();
        if lower.ends_with(":cloud") || lower.ends_with("-cloud") || lower.contains("-cloud:") {
            return None;
        }
    }
    Some(only)
}

/// The same predicate is used to advertise ownership and to dispatch. There
/// is deliberately no prefix stripping, fuzzy alias lookup or model switching.
pub(super) fn own_backend(
    state: &DaemonState, probes: &BackendProbes, model: &str,
) -> Option<BackendKind> {
    let kind = exact_backend(probes, model)?;
    if state.registry.entries().iter().any(|entry| {
        entry.alias.eq_ignore_ascii_case(model)
            || entry.extra_aliases.iter().any(|alias| alias.eq_ignore_ascii_case(model))
    }) {
        return None;
    }
    if model.contains('/')
        && resolve_remote_node(&state.effective_config().effective_remote_nodes(), model).is_some()
    {
        return None;
    }
    endpoint(backend_base_url(&state.config, kind), state.config.port)?;
    Some(kind)
}

fn private_payload(raw: &[u8]) -> Option<serde_json::Map<String, Value>> {
    let mut body: serde_json::Map<String, Value> = serde_json::from_slice(raw).ok()?;
    body.retain(|key, _| crate::thisbe::CHAT_FIELDS.contains(&key.as_str()));
    body.get("model")?.as_str()?;
    let messages = body.get("messages")?.as_array()?;
    if messages.is_empty() || body.get("stream").is_some_and(|v| !v.is_boolean()) {
        return None;
    }
    for message in messages {
        let row = message.as_object()?;
        let role = row.get("role")?.as_str()?;
        if row.contains_key("audio") || row.contains_key("images") {
            return None;
        }
        match row.get("content") {
            Some(Value::String(_)) => {}
            Some(Value::Array(parts)) if parts.iter().all(|p| p["type"] == "text" && p["text"].is_string()) => {}
            Some(Value::Null) | None if role == "assistant" && row.get("tool_calls")?.is_array() => {}
            _ => return None,
        }
    }
    Some(body)
}

fn refuse(status: StatusCode, code: &'static str) -> Response {
    (status, Json(OpenAiErrorResponse {
        error: OpenAiErrorBody {
            message: "Private model request unavailable.".into(),
            error_type: "private_request_error".into(),
            param: None,
            code: Some(code.into()),
        },
    })).into_response()
}

// This boundary accepts neither raw headers nor input/output text.
fn dispatch(
    id: String, person: &str, kind: BackendKind, model: String, stream: bool,
    peer_access: Option<PeerAccess>,
) -> SwarmEvent {
    SwarmEvent::Dispatch {
        ts_ms: now_epoch_ms(), request_id: id.clone(), correlation_id: Some(id),
        parent_request_id: None, orchestrator: format!("Thisbe · {person}"),
        agent_name: None, node: "local".into(), backend: kind, asked_model: model.clone(), model,
        task_type: Some("peer".into()), peer_access, route_reason: None, attempt: None,
        prompt_preview: String::new(), system_preview: None, stream, trace_id: None, span_id: None,
    }
}

#[derive(Default)]
struct PrivateProgress {
    chunks: u64,
    reported: u64,
    last: Option<Instant>,
}

impl PrivateProgress {
    fn publish(&mut self, run: &SwarmRunGuard, flush: bool) {
        if self.chunks == self.reported || run.state.local_swarm_tx.receiver_count() == 0
            || (!flush && self.last.is_some_and(|at| at.elapsed() < Duration::from_millis(100)))
        {
            return;
        }
        let _ = run.state.local_swarm_tx.send(SwarmEvent::PrivateProgress {
            ts_ms: now_epoch_ms(), request_id: run.request_id.clone(), chunks: self.chunks,
        });
        self.last = Some(Instant::now());
        self.reported = self.chunks;
    }
}

pub(super) async fn serve(
    state: Arc<DaemonState>, client_ip: Option<SocketAddr>, headers: HeaderMap, raw_body: Bytes,
) -> Response {
    let Some(person) = client_ip.filter(|peer| peer.ip().is_loopback()).and_then(|_| peer_name(&headers)) else {
        return refuse(StatusCode::FORBIDDEN, "project_off");
    };
    let Some(mut body) = private_payload(&raw_body) else {
        return refuse(StatusCode::BAD_REQUEST, "invalid_request");
    };
    let model = body["model"].as_str().unwrap().to_owned();
    let stream = body.get("stream").and_then(Value::as_bool).unwrap_or(false);
    let probe = state.prober.probe_all(&state.config, false).await;
    let Some(kind) = own_backend(&state, &probe.probes, &model) else {
        return refuse(StatusCode::NOT_FOUND, "unavailable");
    };
    let Some(url) = endpoint(backend_base_url(&state.config, kind), state.config.port) else {
        return refuse(StatusCode::SERVICE_UNAVAILABLE, "unavailable");
    };
    let Some(mut slot) = state.enter_private() else {
        return refuse(StatusCode::TOO_MANY_REQUESTS, "owner_busy");
    };

    // Neither environment HTTP proxies nor a redirect from a local engine
    // may carry private input out of this process to a different endpoint.
    let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(Duration::from_secs(5))
        .read_timeout(Duration::from_secs(300))
        .build()
    else {
        return refuse(StatusCode::SERVICE_UNAVAILABLE, "unavailable");
    };
    normalize_upstream_thinking_flags(&mut body, Some(kind), url.as_str(), &model);
    let mut request = client.post(url).json(&body);
    // Only the local engine's own key, and only to its validated numeric
    // loopback origin. Never copy incoming credentials or headers.
    if kind == BackendKind::Unsloth
        && let Some(key) = state.config.resolve_unsloth_api_key()
        && !key.is_empty()
    {
        request = request.bearer_auth(key.expose());
    }
    let id = format!("private-{}", state.next_request_id());
    let mut run = SwarmRunGuard::new(
        Arc::clone(&state), id.clone(), id.clone(), "local".into(), model.clone(), None, Instant::now(),
    );
    state.record_swarm_event(dispatch(id, &person, kind, model, stream, peer_access(&headers)));
    let result = tokio::select! {
        biased;
        _ = slot.cancelled() => {
            run.set_error(Some(429), "owner_busy");
            return refuse(StatusCode::TOO_MANY_REQUESTS, "owner_busy");
        }
        result = request.send() => result,
    };
    let response = match result {
        Ok(response) if response.status().is_success() => response,
        _ => {
            // Upstream messages and headers may echo private input.
            run.set_error(Some(503), "unavailable");
            return refuse(StatusCode::SERVICE_UNAVAILABLE, "unavailable");
        }
    };

    // Count non-empty transport chunks without decoding, buffering, or
    // retaining private bytes. This is not a token count. Throttle only
    // telemetry, never the actual stream. A final flush precedes Complete.
    let progress = PrivateProgress::default();
    // Drop the upstream body, completion guard and owner slot together. A
    // downstream disconnect cancels inference without an independent reader.
    let status = response.status();
    let bytes = futures_util::stream::unfold(
        Some((response.bytes_stream(), run, slot, progress)),
        move |next| async move {
            let (mut input, mut run, mut slot, mut progress) = next?;
            let chunk = tokio::select! {
                biased;
                _ = slot.cancelled() => {
                    run.set_error(Some(429), "owner_busy");
                    return Some((Err(std::io::Error::other("Private stream interrupted.")), None));
                }
                chunk = input.next() => chunk,
            };
            match chunk {
                Some(Ok(chunk)) => {
                    if stream && !chunk.is_empty() {
                        progress.chunks = progress.chunks.saturating_add(1);
                        progress.publish(&run, false);
                    }
                    Some((Ok(chunk), Some((input, run, slot, progress))))
                }
                Some(Err(_)) => {
                    run.set_error(Some(503), "unavailable");
                    Some((Err(std::io::Error::other("Private stream interrupted.")), None))
                }
                None => {
                    progress.publish(&run, true);
                    run.set_status(status.as_u16());
                    None
                }
            }
        },
    );
    let content = if stream { "text/event-stream" } else { "application/json" };
    (status, [(header::CONTENT_TYPE, content), (header::CACHE_CONTROL, "no-store")], Body::from_stream(bytes))
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use murmur_core::BackendProbeState;
    use serde_json::json;

    #[test]
    fn both_headers_must_be_unique_and_the_display_name_must_decode_cleanly() {
        let mut headers = HeaderMap::new();
        headers.insert("x-murmur-peer", HeaderValue::from_static("Ren%C3%A9%20Smith"));
        assert!(peer_name(&headers).is_none());
        headers.insert("x-murmur-private", HeaderValue::from_static("1"));
        assert_eq!(peer_name(&headers).as_deref(), Some("René Smith"));
        headers.append("x-murmur-private", HeaderValue::from_static("1"));
        assert!(peer_name(&headers).is_none());
        headers.insert("x-murmur-private", HeaderValue::from_static("1"));
        headers.append("x-murmur-peer", HeaderValue::from_static("another"));
        assert!(peer_name(&headers).is_none());
        headers.insert("x-murmur-peer", HeaderValue::from_static("Alex%20%282%29"));
        assert_eq!(peer_name(&headers).as_deref(), Some("Alex (2)"));
        for name in ["", "Alex%20%28x%29", "%20", "a%", "%ff", "A%0aB", "a%2Fb", "a%00b", "a%E2%80%AEb"] {
            headers.insert("x-murmur-peer", HeaderValue::from_static(name));
            assert!(peer_name(&headers).is_none(), "{name}");
        }
    }

    #[test]
    fn incomplete_or_ambiguous_peer_counts_are_unknown() {
        let mut h = HeaderMap::new();
        assert_eq!(peer_access(&h), None);
        h.insert("x-murmur-peer-nodes", HeaderValue::from_static("1"));
        assert_eq!(peer_access(&h), None);
        for value in ["", "0", "-1", "+2", "1,2", "65536", "private text"] {
            h.insert("x-murmur-peer-models", HeaderValue::from_static(value));
            assert_eq!(peer_access(&h), None);
        }
        h.insert("x-murmur-peer-models", HeaderValue::from_static("2"));
        assert_eq!(peer_access(&h), Some(PeerAccess { nodes: 1, models: 2 }));
        h.append("x-murmur-peer-nodes", HeaderValue::from_static("6"));
        assert_eq!(peer_access(&h), None);
    }

    #[test]
    fn only_numeric_loopback_origins_can_receive_private_input() {
        for base in [
            "http://lan:11434", "https://example.com", "http://192.168.0.22",
            "http://localhost:8080", "http://127.0.0.1:11435", "http://[::1]:11435",
            "http://127.0.0.1:8080/proxy", "http://127.0.0.1?x", "http://user@127.0.0.1",
        ] {
            assert!(endpoint(base, 11435).is_none(), "{base}");
        }
        for base in ["http://127.0.0.1:11434", "http://[::1]:8080"] {
            let url = endpoint(base, 11435).unwrap();
            assert_eq!(url.as_str(), format!("{base}/v1/chat/completions"));
        }
    }

    #[test]
    fn private_selection_never_guesses_an_engine_or_expands_an_alias() {
        let mut probes = BackendProbes {
            ollama: BackendProbeState {
                online: true, models: vec!["Coder".into(), "coder:cloud".into(), "auto".into()],
                loaded_models: vec!["stale".into()],
            },
            remote: BackendProbeState {
                online: true, models: vec!["remote-only".into()], ..Default::default()
            },
            ..Default::default()
        };
        for id in ["coder", "Coder ", "ollama/Coder", "coder:cloud", "auto", "remote-only", "stale"] {
            assert!(exact_backend(&probes, id).is_none());
        }
        assert_eq!(exact_backend(&probes, "Coder"), Some(BackendKind::Ollama));
        probes.vllm = probes.ollama.clone();
        assert!(exact_backend(&probes, "Coder").is_none());
        probes.ollama.online = false;
        assert_eq!(exact_backend(&probes, "Coder"), Some(BackendKind::Vllm));
        probes.vllm.online = false;
        assert!(exact_backend(&probes, "Coder").is_none());
    }

    #[test]
    fn swarm_metadata_has_no_previews_or_trace_context() {
        let event = dispatch("private-1".into(), "Taylor", BackendKind::LmStudio, "Coder".into(), true, None);
        let SwarmEvent::Dispatch {
            orchestrator, prompt_preview, agent_name, system_preview, trace_id, span_id,
            parent_request_id, route_reason, model, ..
        } = event else { panic!("expected dispatch") };
        assert_eq!(orchestrator, "Thisbe · Taylor");
        assert_eq!(model, "Coder");
        assert!(prompt_preview.is_empty());
        assert!([agent_name, system_preview, trace_id, span_id, parent_request_id, route_reason]
            .iter().all(Option::is_none));
    }

    #[test]
    fn private_payload_allows_text_and_tool_results_without_transport_fields() {
        let mut req = json!({
            "model":"Coder", "messages":[
                {"role":"user","content":[{"type":"text","text":"Private request"}]},
                {"role":"assistant","content":null,"tool_calls":[]},
                {"role":"tool","content":"result"}
            ],
            "frequency_penalty":0.3, "presence_penalty":0.5,
            "stream":true, "api_key":"not-for-model", "metadata":{"id":"trace"}, "user":"someone"
        });
        let parse = |value: &Value| private_payload(&serde_json::to_vec(value).unwrap());
        let accepted = parse(&req).unwrap();
        assert_eq!(accepted.len(), 5);
        assert_eq!(accepted["frequency_penalty"], 0.3);
        assert_eq!(accepted["presence_penalty"], 0.5);
        assert_eq!(accepted["messages"], req["messages"]);
        for bad in [json!({}), json!({"role":"user","content":[{"type":"image_url"}]}),
                    json!({"role":"user","content":"text","audio":{}})] {
            req["messages"][0] = bad;
            assert!(parse(&req).is_none());
        }
    }
}
