//! Owner-side Thisbe requests. Every server, including the "hosted" node, is a
//! loopback fixture. Peer addresses are supplied by the same extractor as production.
use super::*;

const MODEL: &str = "fixture-local:8b";
const CANARY: &str = "PRIVATE_FIXTURE_";
const CHAT: &str = "/v1/chat/completions";

#[derive(Default)]
struct Upstream {
    seen: Mutex<Vec<(String, bool)>>,
    disconnected: Notify,
}

async fn answer(
    State(mock): State<Arc<Upstream>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let model = body["model"].as_str().unwrap().to_owned();
    let leaked = headers.contains_key("x-murmur-private")
        || headers.keys().any(|k| k.as_str().starts_with("x-murmur-peer"));
    mock.seen.lock().unwrap().push((model.clone(), leaked));
    let input = body["messages"][0]["content"].as_str().unwrap();
    if input.ends_with("FAIL") {
        return (StatusCode::BAD_GATEWAY, Json(json!({"error":{"message":"PRIVATE_FIXTURE_ERROR"}}))).into_response();
    }
    let usage = json!({"prompt_tokens":9,"completion_tokens":4,"total_tokens":13});
    let content = if input.starts_with(CANARY) { "PRIVATE_FIXTURE_OUTPUT" } else { "ordinary" };
    if body["stream"] != true {
        return Json(json!({
            "model":model, "usage":usage,
            "choices":[{"message":{"role":"assistant", "content":content, "reasoning_content":"PRIVATE_FIXTURE_REASON"}}]
        })).into_response();
    }
    let hold = input.ends_with("HOLD");
    let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(4);
    tokio::spawn(async move {
        let first = json!({"choices":[{"delta":{"content":content}}]});
        if tx.send(Ok(format!("data: {first}\n\n").into())).await.is_err() { return; }
        if hold {
            // There is no next token. Only closing the HTTP stream releases this task.
            tx.closed().await;
            mock.disconnected.notify_one();
            return;
        }
        let last = json!({"choices":[{"delta":{"reasoning_content":"PRIVATE_FIXTURE_REASON"}}],"usage":usage});
        let _ = tx.send(Ok(format!("data: {last}\n\ndata: [DONE]\n\n").into())).await;
    });
    let stream = futures_util::stream::unfold(rx, |mut r| async move {
        r.recv().await.map(|item| (item, r))
    });
    Response::builder().header(header::CONTENT_TYPE, "text/event-stream")
        .body(Body::from_stream(stream)).unwrap()
}

struct Fixture {
    client: reqwest::Client,
    url: String,
    state: Arc<DaemonState>,
    mock: Arc<Upstream>,
    _dir: tempfile::TempDir,
}

impl Fixture {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mock = Arc::new(Upstream::default());
        let backend = Router::new()
            .route("/v1/models", get(|| async { Json(json!({"data":[
                {"id":MODEL,"loaded":true},
                {"id":"Qwen4-35B-A3B/UD-Q4_K_XL","loaded":true}
            ]})) }))
            .route(CHAT, post(answer))
            .with_state(Arc::clone(&mock));
        let (local, _) = spawn_axum(backend.clone()).await;
        let (remote, _) = spawn_axum(backend).await;
        let config = AppConfig {
            host: "127.0.0.1".into(),
            port: 0,
            backends: BackendConfig {
                lmstudio_url: local,
                llama_server_url: closed_local_url(),
                ollama_url: closed_local_url(),
                strata_url: closed_local_url(),
                unsloth_url: closed_local_url(),
                vllm_url: closed_local_url(),
                sglang_url: closed_local_url(),
                mlx_url: closed_local_url(),
            },
            remote_nodes: vec![RemoteNode {
                name: "hosted".into(), url: format!("{remote}/v1"),
                ephemeral: false, api_key_env: None, protocol: RemoteProtocol::OpenAi,
            }],
            custom_aliases: sample_test_aliases(),
            secrets_env_path: dir.path().join("secrets.env"),
            storage: murmur_core::StorageConfig {
                dynamic_nodes_path: dir.path().join("nodes"),
                coding_evals_path: dir.path().join("evals"),
                model_profiles_path: dir.path().join("profiles"),
                ..Default::default()
            },
            wake_lock: Some(WakeLockMode::Off),
            ..Default::default()
        };
        let state = Arc::new(DaemonState::new(
            config, TelemetryStore::open_in_memory().unwrap(), TelemetryCollector::new(),
        ).with_local_key("local-fixture"));
        let url = Self::serve(&state, [127, 0, 0, 1]).await;
        let client = reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(8)).build().unwrap();
        Self { client, url, state, mock, _dir: dir }
    }

    async fn serve(state: &Arc<DaemonState>, ip: [u8; 4]) -> String {
        let peer = std::net::SocketAddr::from((ip, 41000));
        let app = build_router(Arc::clone(state)).layer(axum::Extension(axum::extract::ConnectInfo(peer)));
        spawn_axum(app).await.0
    }

    async fn get(&self, path: &str) -> Value {
        self.client.get(format!("{}{path}", self.url)).send().await.unwrap()
            .error_for_status().unwrap().json().await.unwrap()
    }

    fn request(&self, url: &str, model: &str, input: &str, stream: bool) -> reqwest::RequestBuilder {
        self.client.post(format!("{url}{CHAT}")).json(&json!({
            "model":model, "stream":stream, "messages":[{"role":"user", "content":input}]
        }))
    }

    fn private(&self, url: &str, model: &str, input: &str, stream: bool) -> reqwest::RequestBuilder {
        self.request(url, model, input, stream)
            .header("X-Murmur-Private", "1").header("X-Murmur-Peer", "Fixture%20Reviewer")
    }

    async fn cancel(&self, response: reqwest::Response) {
        drop(response);
        tokio::time::timeout(Duration::from_secs(3), async {
            self.mock.disconnected.notified().await;
            while self.state.runtime.lock().unwrap().total_active_requests > 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.expect("disconnect must close inference and release the active slot");
    }
}

#[tokio::test]
async fn lending_requires_a_known_local_caller_with_the_local_key() {
    let f = Fixture::new().await;
    let remote = Fixture::serve(&f.state, [192, 168, 1, 22]).await;
    let unknown = spawn_axum(build_router(Arc::clone(&f.state))).await.0;
    let get = |url: &str| f.client.get(format!("{url}/api/v1/swarm/lending"));
    for request in [
        get(&remote),
        get(&unknown),
        get(&f.url).header(header::ORIGIN, "http://localhost:5000"),
        get(&f.url).header("sec-fetch-site", "cross-site"),
    ] {
        let response = request.bearer_auth("local-fixture").send().await.unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    }
    for request in [get(&f.url), get(&f.url).bearer_auth("wrong")] {
        let response = request.send().await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    }
}

#[tokio::test]
async fn owner_offers_only_exact_local_models_and_rejects_remote_callers() {
    let f = Fixture::new().await;
    assert_eq!(f.get("/health").await["private_requests"], 1);
    let inventory = f.get("/v1/models").await;
    let models = inventory["data"].as_array().unwrap();
    for (id, place) in [(MODEL, "own"), ("qwen4", "hosted"), ("hosted/fixture-local:8b", "hosted")] {
        let entry = models.iter().find(|m| m["id"] == id).unwrap_or_else(|| panic!("{id} missing: {models:?}"));
        assert_eq!(entry["place"], place, "{entry}");
    }
    let outside = Fixture::serve(&f.state, [192, 168, 1, 22]).await;
    let untrusted = f.private(&outside, MODEL, "PRIVATE_FIXTURE_REJECT", false).send().await.unwrap();
    assert_eq!(untrusted.status(), StatusCode::FORBIDDEN);
    for (key, value) in [("X-Murmur-Private", "1"), ("X-Murmur-Peer", "Reviewer")] {
        let incomplete = f.request(&f.url, MODEL, "PRIVATE_FIXTURE_REJECT", false)
            .header(key, value).send().await.unwrap();
        assert!(incomplete.status().is_client_error(), "a lone {key} must not invoke ordinary routing");
    }
    for name in ["qwen4", "qwen4-gguf", "hosted/fixture-local:8b", "fixture-local:8B", "missing"] {
        let resp = f.private(&f.url, name, "PRIVATE_FIXTURE_REJECT", false).send().await.unwrap();
        assert!(matches!(resp.status(), StatusCode::NOT_FOUND | StatusCode::SERVICE_UNAVAILABLE),
            "{name} returned {}", resp.status());
    }
    assert!(f.mock.seen.lock().unwrap().is_empty(), "a refused request reached inference");
}

#[tokio::test]
async fn only_private_dispatch_and_snapshot_receive_the_peer_counts() {
    let f = Fixture::new().await;
    let mut events = f.state.events_tx.subscribe();
    let expected = murmur_core::PeerAccess { nodes: 1, models: 2 };
    let response = f.private(&f.url, MODEL, "PRIVATE_FIXTURE_PROMPT", false)
        .header("x-murmur-peer-nodes", "1")
        .header("x-murmur-peer-models", "2")
        .send().await.unwrap().error_for_status().unwrap();
    assert!(!response.headers().contains_key("x-murmur-peer-models"));
    assert_eq!(*f.mock.seen.lock().unwrap(), vec![(MODEL.to_owned(), false)]);
    let snapshot = f.state.swarm_snapshot();
    assert_eq!(snapshot.runs.len(), 1);
    assert_eq!(snapshot.runs[0].peer_access, Some(expected));
    assert_eq!(snapshot.runs[0].orchestrator, "Thisbe · Fixture Reviewer");
    assert_ne!(snapshot.orchestrator.name, snapshot.runs[0].orchestrator);
    assert!(snapshot.orchestrators.iter().any(|o| o.name == snapshot.runs[0].orchestrator));
    let mut seen = false;
    while let Ok(event) = events.try_recv() {
        if let StreamEvent::Swarm { event: SwarmEvent::Dispatch { peer_access, .. } } = event {
            assert_eq!(peer_access, Some(expected));
            seen = true;
        }
    }
    assert!(seen);
}

fn metadata_only(text: &str) {
    assert!(!text.contains(CANARY), "private fixture text escaped into telemetry");
}

#[tokio::test]
async fn private_json_stream_and_errors_keep_text_out_of_swarm_events_and_traces() {
    let f = Fixture::new().await;
    let mut events = f.state.events_tx.subscribe();
    for stream in [false, true] {
        let response = f.private(&f.url, MODEL, "PRIVATE_FIXTURE_PROMPT", stream)
            .header(MURMUR_HDR_GOAL, "PRIVATE_FIXTURE_GOAL")
            .send().await.unwrap().error_for_status().unwrap();
        let answer = response.text().await.unwrap();
        assert!(answer.contains("PRIVATE_FIXTURE_OUTPUT"));
        if stream { assert!(answer.contains("[DONE]")); }
    }
    let failed = f.private(&f.url, MODEL, "PRIVATE_FIXTURE_FAIL", false).send().await.unwrap();
    assert!(failed.status().is_server_error());
    metadata_only(&failed.text().await.unwrap());
    assert_eq!(*f.mock.seen.lock().unwrap(), vec![(MODEL.to_owned(), false); 3]);
    let swarm = serde_json::to_string(&f.state.swarm_snapshot()).unwrap();
    metadata_only(&swarm);
    assert!(swarm.contains("Fixture Reviewer"), "decoded peer missing from Swarm");
    while let Ok(event) = events.try_recv() {
        metadata_only(&serde_json::to_string(&event).unwrap());
    }

    // A FIFO marker lets SQLite drain without sleeps or requiring private requests
    // to create any trace at all. Inspect the full span, including replay fields.
    let marker = "00112233445566778899aabbccddeeff";
    f.state.trace_tx.send(murmur_core::LlmSpanRecord {
        trace_id: marker.into(), span_id: "0011223344556677".into(),
        ..Default::default()
    }).await.unwrap();
    let list = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let list = f.get("/api/v1/traces").await;
            if list["spans"].as_array().unwrap().iter().any(|s| s["trace_id"] == marker) {
                break list;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.expect("trace writer did not drain");
    metadata_only(&list.to_string());
    for span in list["spans"].as_array().unwrap() {
        let id = span["trace_id"].as_str().unwrap();
        metadata_only(&f.get(&format!("/api/v1/traces/{id}")).await.to_string());
    }
}

#[tokio::test]
async fn local_owner_has_priority_and_cancel_closes_private_stream() {
    let f = Fixture::new().await;
    let mut ordinary = f.request(&f.url, MODEL, "ordinary HOLD", true)
        .send().await.unwrap().error_for_status().unwrap();
    assert!(ordinary.chunk().await.unwrap().is_some());
    let busy = f.private(&f.url, MODEL, "PRIVATE_FIXTURE_REJECT", false).send().await.unwrap();
    assert_eq!(busy.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(busy.json::<Value>().await.unwrap()["error"]["code"], "owner_busy");
    assert_eq!(f.mock.seen.lock().unwrap().len(), 1);
    f.cancel(ordinary).await;

    let mut stream = f.private(&f.url, MODEL, "PRIVATE_FIXTURE_HOLD", true)
        .send().await.unwrap().error_for_status().unwrap();
    let first = stream.chunk().await.unwrap().expect("first chunk before cancellation");
    assert!(String::from_utf8_lossy(&first).contains("PRIVATE_FIXTURE_OUTPUT"));
    metadata_only(&serde_json::to_string(&f.state.swarm_snapshot()).unwrap());
    f.cancel(stream).await;
    let snapshot = f.state.swarm_snapshot();
    metadata_only(&serde_json::to_string(&snapshot).unwrap());
    assert!(snapshot.runs.iter().all(|r| r.phase.is_terminal()), "cancel left an active run");
    let retry = f.private(&f.url, MODEL, "PRIVATE_FIXTURE_RETRY", false).send().await.unwrap();
    assert_eq!(retry.status(), StatusCode::OK);
}

#[tokio::test]
async fn arriving_owner_preempts_a_private_stream_already_in_progress() {
    let f = Fixture::new().await;
    let mut stream = f.private(&f.url, MODEL, "PRIVATE_FIXTURE_HOLD", true)
        .send().await.unwrap().error_for_status().unwrap();
    assert!(stream.chunk().await.unwrap().is_some());
    let owner = f.request(&f.url, MODEL, "ordinary", false)
        .send().await.unwrap().error_for_status().unwrap();
    assert!(owner.text().await.unwrap().contains("ordinary"));
    tokio::time::timeout(Duration::from_secs(3), f.mock.disconnected.notified())
        .await.expect("local work must cancel upstream peer inference");
    assert!(stream.chunk().await.is_err(), "an interrupted answer must not report a clean finish");
    assert_eq!(f.mock.seen.lock().unwrap().len(), 2, "no silent retry after the first token");
}

#[tokio::test]
async fn private_progress_is_local_metadata_before_the_reply_finishes() {
    let f = Fixture::new().await;
    let mut shared = f.state.events_tx.subscribe();
    let url = format!("{}/api/v1/stream", f.url.replacen("http://", "ws://", 1));
    let (mut socket, _) = connect_async(url).await.unwrap();
    assert!(matches!(socket.next().await.unwrap().unwrap(), WsMessage::Text(_)));
    let mut response = f.private(&f.url, MODEL, "PRIVATE_FIXTURE_HOLD", true)
        .send().await.unwrap().error_for_status().unwrap();
    assert!(response.chunk().await.unwrap().is_some());
    tokio::time::timeout(Duration::from_secs(3), async {
        let mut dispatched = None;
        loop {
            let WsMessage::Text(frame) = socket.next().await.unwrap().unwrap() else { continue };
            metadata_only(&frame);
            let StreamEvent::Swarm { event } = serde_json::from_str(&frame).unwrap() else { continue };
            match event {
                SwarmEvent::Dispatch { request_id, .. } => dispatched = Some(request_id),
                SwarmEvent::PrivateProgress { request_id, chunks, .. } => {
                    assert_eq!(dispatched, Some(request_id));
                    assert_eq!(chunks, 1);
                    break;
                }
                SwarmEvent::Token { .. } | SwarmEvent::Complete { .. } => panic!("unexpected frame"),
                _ => {}
            }
        }
    }).await.expect("progress must be visible during inference");
    f.cancel(response).await;
    while let Ok(event) = shared.try_recv() {
        metadata_only(&serde_json::to_string(&event).unwrap());
        assert!(!matches!(event, StreamEvent::Swarm {
            event: SwarmEvent::PrivateProgress { .. } | SwarmEvent::Token { .. }
        }));
    }
}
