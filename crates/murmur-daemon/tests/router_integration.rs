#![forbid(unsafe_code)]

use std::fs;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Json, Response};
use axum::routing::{get, post};
use bytes::Bytes;
use futures_util::StreamExt;
use murmur_core::{
    AliasesResponse, AppConfig, BackendConfig, BackendKind, BenchmarkRunResponse,
    BenchmarksResponse, CodingEvalAppendResponse, CodingEvalRecord, CodingEvalsResponse,
    DashboardSnapshot, MURMUR_HDR_AGENT, MURMUR_HDR_ATTEMPT, MURMUR_HDR_CORRELATION, MURMUR_HDR_GOAL,
    MURMUR_HDR_ORCHESTRATOR, MURMUR_HDR_PARENT, MURMUR_HDR_REASON, MURMUR_HDR_TASK, HealthResponse,
    HistoryResponse, SwarmEvent, SwarmEventIngestResponse, SwarmPhase, SwarmSnapshotResponse,
    SwarmTokenKind, ModelActionResponse, ModelsListResponse, ProvidersResponse, RemoteNode,
    RemoteProtocol, SlotResidencyStatus, StreamEvent, TelemetryCollector, TelemetrySample,
    TelemetryStore, TraceAnalyticsResponse, TraceDetailResponse, TracePruneResponse,
    TracesListResponse, WakeLockMode, append_coding_eval,
};
use murmur_daemon::{DaemonState, build_router};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::{Notify, mpsc};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;

#[derive(Default)]
struct MockBackendLog {
    auth_headers: Mutex<Vec<(String, Option<String>)>>,
    ollama_generate_bodies: Mutex<Vec<Value>>,
    unsloth_chat_models: Mutex<Vec<String>>,
    strata_chat_models: Mutex<Vec<String>>,
    ollama_chat_models: Mutex<Vec<String>>,
}

#[derive(Clone)]
struct MockUnslothState {
    log: Arc<MockBackendLog>,
    sse_gate: Arc<Notify>,
    sse_first_chunk_sent: Arc<Notify>,
}

async fn spawn_axum(app: Router) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local addr");
    let url = format!("http://{addr}");
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (url, handle)
}

fn record_auth(log: &MockBackendLog, tag: &str, headers: &HeaderMap) {
    let auth = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    log.auth_headers
        .lock()
        .expect("lock")
        .push((tag.to_string(), auth));
}

fn mock_unsloth_router(state: MockUnslothState) -> Router {
    Router::new()
        .route(
            "/v1/models",
            get(|State(st): State<MockUnslothState>, headers: HeaderMap| async move {
                record_auth(&st.log, "unsloth:/v1/models", &headers);
                Json(json!({
                    "object": "list",
                    "data": [
                        {
                            "id": "Qwen4-35B-A3B/UD-Q4_K_XL",
                            "loaded": true,
                            "size_gb": 19.5,
                            "vram_gb": 19.5,
                            "context_length": 65536
                        },
                        {
                            "id": "Inkling-2-Mini/UD-Q4_K_XL",
                            "loaded": false,
                            "size_gb": 8.0
                        },
                        {
                            "id": "Inkling-2-Mini/vae",
                            "loaded": false
                        },
                        {
                            "id": "Strata-Qwen4-35B-A3B",
                            "loaded": false
                        }
                    ]
                }))
            }),
        )
        .route(
            "/v1/chat/completions",
            post(
                |State(st): State<MockUnslothState>, headers: HeaderMap, Json(body): Json<Value>| async move {
                    record_auth(&st.log, "unsloth:/v1/chat/completions", &headers);
                    let model = body
                        .get("model")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    st.log
                        .unsloth_chat_models
                        .lock()
                        .expect("lock")
                        .push(model.clone());

                    let wants_stream = body
                        .get("stream")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    if !wants_stream {
                        return Json(json!({
                            "id": "chatcmpl-test",
                            "object": "chat.completion",
                            "model": model,
                            "choices": [{"index": 0, "message": {"role": "assistant", "content": "ok"}, "finish_reason": "stop"}]
                        }))
                        .into_response();
                    }

                    let gated = body
                        .get("messages")
                        .and_then(Value::as_array)
                        .and_then(|arr| arr.first())
                        .and_then(|m| m.get("content"))
                        .and_then(Value::as_str)
                        .is_some_and(|c| c.contains("GATE_TEST"));

                    let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(8);
                    let gate = Arc::clone(&st.sse_gate);
                    let first_sent = Arc::clone(&st.sse_first_chunk_sent);
                    tokio::spawn(async move {
                        let c1 = format!(
                            "data: {}\n\n",
                            json!({"choices":[{"delta":{"content":"first"}}]})
                        );
                        let _ = tx.send(Ok(Bytes::from(c1))).await;
                        first_sent.notify_waiters();
                        if gated {
                            gate.notified().await;
                        }
                        let c2 = format!(
                            "data: {}\n\n",
                            json!({
                                "choices":[{"delta":{"content":" second"}}],
                                "usage":{"prompt_tokens":12,"completion_tokens":2}
                            })
                        );
                        let _ = tx.send(Ok(Bytes::from(c2))).await;
                        let _ = tx.send(Ok(Bytes::from_static(b"data: [DONE]\n\n"))).await;
                    });

                    let stream = futures_util::stream::unfold(rx, |mut r| async move {
                        r.recv().await.map(|item| (item, r))
                    });
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "text/event-stream")
                        .body(Body::from_stream(stream))
                        .expect("sse response")
                },
            ),
        )
        .route(
            "/v1/load",
            post(|headers: HeaderMap, State(st): State<MockUnslothState>, Json(body): Json<Value>| async move {
                record_auth(&st.log, "unsloth:/v1/load", &headers);
                let model_path = body.get("model_path").and_then(Value::as_str).unwrap_or("");
                if model_path.is_empty() {
                    return (StatusCode::UNPROCESSABLE_ENTITY, Json(json!({"detail": "model_path required"}))).into_response();
                }
                (StatusCode::OK, Json(json!({"status": "loaded", "model": model_path}))).into_response()
            }),
        )
        .route(
            "/v1/unload",
            post(|headers: HeaderMap, State(st): State<MockUnslothState>, Json(body): Json<Value>| async move {
                record_auth(&st.log, "unsloth:/v1/unload", &headers);
                let model_path = body.get("model_path").and_then(Value::as_str).unwrap_or("");
                if model_path.is_empty() {
                    return (StatusCode::UNPROCESSABLE_ENTITY, Json(json!({"detail": "model_path required"}))).into_response();
                }
                (StatusCode::OK, Json(json!({"status": "unloaded", "model": model_path}))).into_response()
            }),
        )
        .with_state(state)
}

fn mock_ollama_router(log: Arc<MockBackendLog>) -> Router {
    Router::new()
        .route(
            "/api/tags",
            get(|State(log): State<Arc<MockBackendLog>>, headers: HeaderMap| async move {
                record_auth(&log, "ollama:/api/tags", &headers);
                Json(json!({
                    "models": [
                        { "name": "qwen3:14b", "size": 9_000_000_000u64 },
                        { "name": "nomic-embed-text:latest", "size": 274_000_000u64 }
                    ]
                }))
            }),
        )
        .route(
            "/api/ps",
            get(|State(log): State<Arc<MockBackendLog>>, headers: HeaderMap| async move {
                record_auth(&log, "ollama:/api/ps", &headers);
                Json(json!({
                    "models": [
                        {
                            "name": "qwen3:14b",
                            "size": 9_000_000_000u64,
                            "size_vram": 8_500_000_000u64,
                            "context_length": 40960
                        }
                    ]
                }))
            }),
        )
        .route(
            "/api/generate",
            post(
                |State(log): State<Arc<MockBackendLog>>, headers: HeaderMap, Json(body): Json<Value>| async move {
                    record_auth(&log, "ollama:/api/generate", &headers);
                    log.ollama_generate_bodies
                        .lock()
                        .expect("lock")
                        .push(body);
                    Json(json!({ "done": true }))
                },
            ),
        )
        .route(
            "/v1/chat/completions",
            post(
                |State(log): State<Arc<MockBackendLog>>, headers: HeaderMap, Json(body): Json<Value>| async move {
                    record_auth(&log, "ollama:/v1/chat/completions", &headers);
                    let model = body
                        .get("model")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    log.ollama_chat_models
                        .lock()
                        .expect("lock")
                        .push(model.clone());
                    let wants_stream = body
                        .get("stream")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    if wants_stream {
                        let body_sse = concat!(
                            "data: {\"choices\":[{\"delta\":{\"content\":\"hello\"}}]}\n\n",
                            "data: {\"choices\":[{\"delta\":{\"content\":\" world\"}}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":2}}\n\n",
                            "data: [DONE]\n\n"
                        );
                        return Response::builder()
                            .status(StatusCode::OK)
                            .header(header::CONTENT_TYPE, "text/event-stream")
                            .body(Body::from(body_sse))
                            .expect("sse");
                    }
                    Json(json!({
                        "id": "chatcmpl-ollama",
                        "object": "chat.completion",
                        "model": model,
                        "choices": [{"index": 0, "message": {"role": "assistant", "content": "hi"}, "finish_reason": "stop"}]
                    }))
                    .into_response()
                },
            ),
        )
        .with_state(log)
}

fn mock_strata_router(log: Arc<MockBackendLog>) -> Router {
    Router::new()
        .route(
            "/v1/models",
            get(|State(log): State<Arc<MockBackendLog>>, headers: HeaderMap| async move {
                record_auth(&log, "strata:/v1/models", &headers);
                Json(json!({
                    "object": "list",
                    "data": [
                        { "id": "Strata-Ling-3.2-Air/SQ-96", "loaded": true }
                    ]
                }))
            }),
        )
        .route(
            "/v1/load",
            post(|State(log): State<Arc<MockBackendLog>>, headers: HeaderMap, Json(body): Json<Value>| async move {
                record_auth(&log, "strata:/v1/load", &headers);
                let model = body.get("model").and_then(Value::as_str).unwrap_or("");
                if model != "Strata-Ling-3.2-Air/SQ-96" {
                    return (StatusCode::NOT_FOUND, Json(json!({"error": {"message": "model not found"}}))).into_response();
                }
                (StatusCode::OK, Json(json!({"status": "loaded"}))).into_response()
            }),
        )
        .route(
            "/v1/unload",
            post(|State(log): State<Arc<MockBackendLog>>, headers: HeaderMap, Json(body): Json<Value>| async move {
                record_auth(&log, "strata:/v1/unload", &headers);
                let model = body.get("model").and_then(Value::as_str).unwrap_or("");
                if model != "Strata-Ling-3.2-Air/SQ-96" {
                    return (StatusCode::NOT_FOUND, Json(json!({"error": {"message": "model not found"}}))).into_response();
                }
                (StatusCode::OK, Json(json!({"status": "unloaded"}))).into_response()
            }),
        )
        .route(
            "/v1/chat/completions",
            post(
                |State(log): State<Arc<MockBackendLog>>, headers: HeaderMap, Json(body): Json<Value>| async move {
                    record_auth(&log, "strata:/v1/chat/completions", &headers);
                    let model = body
                        .get("model")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    log.strata_chat_models
                        .lock()
                        .expect("lock")
                        .push(model.clone());
                    Json(json!({
                        "id": "chatcmpl-strata",
                        "object": "chat.completion",
                        "model": model,
                        "choices": [{"index": 0, "message": {"role": "assistant", "content": "ling"}, "finish_reason": "stop"}]
                    }))
                },
            ),
        )
        .with_state(log)
}

/// A different URL each time, where nothing listens. The ports are below 1024, so the system
/// never hands one of them to a server that another test starts.
fn closed_local_url() -> String {
    static NEXT: std::sync::atomic::AtomicU16 = std::sync::atomic::AtomicU16::new(0);
    let port = 700 + NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) % 200;
    format!("http://127.0.0.1:{port}")
}

fn sample_test_aliases() -> Vec<murmur_core::ModelRegistryEntry> {
    vec![
        murmur_core::ModelRegistryEntry::new(
            "qwen4",
            "Qwen4-35B-A3B",
            BackendKind::Unsloth,
            &["qwen4-35b", "qwen4-gguf"],
            "Test alias",
            murmur_core::ModelType::Chat,
        ),
        murmur_core::ModelRegistryEntry::new(
            "ornith",
            "Ornith-1.5-35B-A3B",
            BackendKind::Unsloth,
            &["ornith-1.5"],
            "Test alias",
            murmur_core::ModelType::Chat,
        ),
        murmur_core::ModelRegistryEntry::new(
            "qwen4-strata",
            "Strata-Qwen4-35B-A3B",
            BackendKind::Strata,
            &["strata-qwen4", "qwen4-35b-a3b-ultra"],
            "Test strata alias",
            murmur_core::ModelType::Chat,
        ),
        murmur_core::ModelRegistryEntry::new(
            "inkling",
            "Inkling-2-Mini",
            BackendKind::Unsloth,
            &["inkling-2"],
            "Test alias",
            murmur_core::ModelType::Chat,
        ),
        murmur_core::ModelRegistryEntry::new(
            "ling",
            "Strata-Ling-3.2-Air",
            BackendKind::Strata,
            &["ling-3.2"],
            "Test ling alias",
            murmur_core::ModelType::Chat,
        ),
    ]
}

fn build_test_daemon(
    unsloth_url: String,
    strata_url: String,
    ollama_url: String,
    secrets_env_path: std::path::PathBuf,
) -> Arc<DaemonState> {
    let config = AppConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        backends: BackendConfig {
            unsloth_url,
            llama_server_url: closed_local_url(),
            strata_url,
            ollama_url,
            ..BackendConfig::default()
        },
        models_dir: None,
        secrets_env_path,
        wake_lock: Some(WakeLockMode::Off),
        custom_aliases: sample_test_aliases(),
        storage: murmur_core::StorageConfig {
            db_path: std::path::PathBuf::from(":memory:"),
            benchmarks_path: std::env::temp_dir().join(format!(
                "murmur-test-benchmarks-{}.json",
                std::process::id()
            )),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut store = TelemetryStore::open_in_memory().expect("in-memory sqlite");
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_secs_f64();
    store
        .insert_sample(&TelemetrySample {
            ts: now - 10.0,
            cpu_busy: 12.5,
            gpu_busy: 5.0,
            system_mem_gb: 20.0,
            ..Default::default()
        })
        .expect("seed sample");
    let collector = TelemetryCollector::new();
    Arc::new(DaemonState::new(config, store, collector))
}

#[tokio::test]
async fn full_router_api_routing_auth_sse_ws_actions_and_benchmarks() {
    let dir = tempfile::tempdir().expect("tempdir");
    let env_file = dir.path().join(".env");
    let test_secret = "qa-dummy-unsloth-bearer-token-0001";
    fs::write(&env_file, format!("UNSLOTH_STUDIO_API_KEY=\"{test_secret}\"\n")).expect("write env");

    let log = Arc::new(MockBackendLog::default());
    let sse_gate = Arc::new(Notify::new());
    let sse_first_chunk_sent = Arc::new(Notify::new());

    let (unsloth_url, _u_h) = spawn_axum(mock_unsloth_router(MockUnslothState {
        log: Arc::clone(&log),
        sse_gate: Arc::clone(&sse_gate),
        sse_first_chunk_sent: Arc::clone(&sse_first_chunk_sent),
    }))
    .await;
    let (ollama_url, _o_h) = spawn_axum(mock_ollama_router(Arc::clone(&log))).await;
    let offline_strata_url = closed_local_url();

    let state = build_test_daemon(unsloth_url, offline_strata_url, ollama_url, env_file);
    let (daemon_url, _d_h) = spawn_axum(build_router(Arc::clone(&state))).await;
    let client = reqwest::Client::new();

    // 1. GET /health & GET /api/aliases
    let health: HealthResponse = client
        .get(format!("{daemon_url}/health"))
        .send()
        .await
        .expect("health")
        .error_for_status()
        .expect("200")
        .json()
        .await
        .expect("json");
    assert_eq!(health.status, "ok");
    assert_eq!(health.provider, "local");
    assert_eq!(health.aliases_count, sample_test_aliases().len());
    assert!(health.backends["unsloth"].online);
    assert_eq!(health.backends["unsloth"].models, 2); // /vae auxiliary excluded
    assert!(!health.backends["strata"].online);
    assert!(health.backends["ollama"].online);
    assert_eq!(health.backends["ollama"].models, 2);

    let aliases: AliasesResponse = client
        .get(format!("{daemon_url}/api/aliases"))
        .send()
        .await
        .expect("aliases")
        .error_for_status()
        .expect("200")
        .json()
        .await
        .expect("json");
    assert_eq!(aliases.aliases.len(), sample_test_aliases().len());

    // 2. GET /v1/models verifies real loaded residency
    let models_resp: ModelsListResponse = client
        .get(format!("{daemon_url}/v1/models"))
        .send()
        .await
        .expect("models")
        .error_for_status()
        .expect("200")
        .json()
        .await
        .expect("json");
    let qwen4 = models_resp.data.iter().find(|m| m.id == "qwen4").expect("qwen4");
    assert!(qwen4.loaded);
    assert_eq!(qwen4.backend, BackendKind::Unsloth);
    let inkling = models_resp.data.iter().find(|m| m.id == "inkling").expect("inkling");
    assert!(!inkling.loaded);
    let qwen3 = models_resp.data.iter().find(|m| m.id == "qwen3:14b").expect("qwen3:14b");
    assert!(qwen3.loaded);
    assert_eq!(qwen3.backend, BackendKind::Ollama);
    let embed = models_resp
        .data
        .iter()
        .find(|m| m.id == "nomic-embed-text:latest")
        .expect("embed");
    assert!(!embed.loaded);
    assert!(models_resp.data.iter().all(|m| !m.id.ends_with("/vae")));

    // 3. Routing regression: `ling` -> 503 backend_unavailable (never Inkling!), unknown -> 404
    let ling_resp = client
        .post(format!("{daemon_url}/v1/chat/completions"))
        .json(&json!({"model": "ling", "messages": [{"role": "user", "content": "hi"}]}))
        .send()
        .await
        .expect("ling");
    assert_eq!(ling_resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    let ling_body: Value = ling_resp.json().await.expect("json");
    assert_eq!(ling_body["error"]["code"], "backend_unavailable");
    assert!(
        log.unsloth_chat_models.lock().expect("lock").is_empty(),
        "ling must NEVER route to Unsloth/Inkling"
    );

    let unknown_resp = client
        .post(format!("{daemon_url}/v1/chat/completions"))
        .json(&json!({"model": "nonexistent-model-qa", "messages": [{"role": "user", "content": "hi"}]}))
        .send()
        .await
        .expect("unknown");
    assert_eq!(unknown_resp.status(), StatusCode::NOT_FOUND);
    let unknown_body: Value = unknown_resp.json().await.expect("json");
    assert_eq!(unknown_body["error"]["code"], "model_not_found");

    // 4. Auth hygiene + X-Local-AI-Backend header
    let unsloth_chat = client
        .post(format!("{daemon_url}/v1/chat/completions"))
        .header(header::AUTHORIZATION, "Bearer client-supplied-secret")
        .json(&json!({"model": "qwen4", "messages": [{"role": "user", "content": "ping"}]}))
        .send()
        .await
        .expect("qwen4 chat");
    assert_eq!(unsloth_chat.status(), StatusCode::OK);
    assert_eq!(
        unsloth_chat
            .headers()
            .get("x-murmur-backend")
            .and_then(|v| v.to_str().ok()),
        Some("unsloth")
    );

    let ollama_chat = client
        .post(format!("{daemon_url}/v1/chat/completions"))
        .header(header::AUTHORIZATION, "Bearer client-supplied-secret")
        .json(&json!({"model": "qwen3:14b", "messages": [{"role": "user", "content": "ping"}]}))
        .send()
        .await
        .expect("ollama chat");
    assert_eq!(ollama_chat.status(), StatusCode::OK);
    assert_eq!(
        ollama_chat
            .headers()
            .get("x-murmur-backend")
            .and_then(|v| v.to_str().ok()),
        Some("ollama")
    );

    {
        let auths = log.auth_headers.lock().expect("lock");
        let unsloth_auth = auths
            .iter()
            .find(|(tag, _)| tag == "unsloth:/v1/chat/completions")
            .expect("unsloth auth recorded");
        assert_eq!(
            unsloth_auth.1.as_deref(),
            Some(format!("Bearer {test_secret}").as_str())
        );
        let ollama_auth = auths
            .iter()
            .find(|(tag, _)| tag == "ollama:/v1/chat/completions")
            .expect("ollama auth recorded");
        assert_eq!(
            ollama_auth.1, None,
            "client Authorization header must be stripped for Ollama"
        );
    }

    // 5. WebSocket stream + Zero-buffering SSE pass-through + TokenPeek
    let ws_url = format!(
        "{}/api/v1/stream",
        daemon_url.replacen("http://", "ws://", 1)
    );
    let (mut ws_stream, _) = connect_async(&ws_url).await.expect("ws connect");
    let first_ws = tokio::time::timeout(Duration::from_secs(3), ws_stream.next())
        .await
        .expect("ws initial timeout")
        .expect("ws frame")
        .expect("ws ok");
    match first_ws {
        WsMessage::Text(txt) => {
            let ev: StreamEvent = serde_json::from_str(&txt).expect("parse StreamEvent");
            assert!(matches!(ev, StreamEvent::Snapshot { .. }));
        }
        other => panic!("expected text frame, got {other:?}"),
    }

    let sse_resp = client
        .post(format!("{daemon_url}/v1/chat/completions"))
        .json(&json!({
            "model": "qwen4",
            "stream": true,
            "messages": [{"role": "user", "content": "GATE_TEST"}]
        }))
        .send()
        .await
        .expect("sse send");
    assert_eq!(sse_resp.status(), StatusCode::OK);
    assert_eq!(
        sse_resp
            .headers()
            .get("x-murmur-backend")
            .and_then(|v| v.to_str().ok()),
        Some("unsloth")
    );
    let mut byte_stream = sse_resp.bytes_stream();
    // First chunk must arrive BEFORE we notify sse_gate (proving zero buffering).
    let chunk1 = tokio::time::timeout(Duration::from_secs(2), byte_stream.next())
        .await
        .expect("first SSE chunk must stream without waiting for upstream EOF")
        .expect("chunk1 present")
        .expect("chunk1 ok");
    let chunk1_str = String::from_utf8_lossy(&chunk1);
    assert!(chunk1_str.contains("first"), "got: {chunk1_str}");

    sse_gate.notify_waiters();
    let mut rest = String::new();
    while let Some(c) = byte_stream.next().await {
        rest.push_str(&String::from_utf8_lossy(&c.expect("chunk")));
    }
    assert!(rest.contains("second") && rest.contains("[DONE]"), "rest: {rest}");

    let mut saw_token_peek = false;
    let mut saw_done_peek = false;
    for _ in 0..10 {
        if let Ok(Some(Ok(WsMessage::Text(txt)))) =
            tokio::time::timeout(Duration::from_millis(500), ws_stream.next()).await
            && let Ok(StreamEvent::TokenPeek { token, done, .. }) = serde_json::from_str(&txt)
        {
            if token == "first" {
                saw_token_peek = true;
            }
            if done {
                saw_done_peek = true;
                break;
            }
        }
    }
    assert!(saw_token_peek, "expected TokenPeek for 'first' over WS");
    assert!(saw_done_peek, "expected done TokenPeek over WS");

    // 6. Snapshot, history (valid + invalid), benchmarks
    let snap: DashboardSnapshot = client
        .get(format!("{daemon_url}/api/v1/snapshot"))
        .send()
        .await
        .expect("snapshot")
        .error_for_status()
        .expect("200")
        .json()
        .await
        .expect("json");
    assert!(!snap.slots.is_empty());

    let hist: HistoryResponse = client
        .get(format!("{daemon_url}/api/v1/history?window=1m"))
        .send()
        .await
        .expect("history")
        .error_for_status()
        .expect("200")
        .json()
        .await
        .expect("json");
    assert_eq!(hist.window, "1m");
    assert!(!hist.buckets.is_empty());

    let bad_hist = client
        .get(format!("{daemon_url}/api/v1/history?window=invalid_window"))
        .send()
        .await
        .expect("bad history");
    assert_eq!(bad_hist.status(), StatusCode::BAD_REQUEST);

    // 7. Model load/unload on Ollama + truthful 501 on Unsloth 404
    let load_ollama: ModelActionResponse = client
        .post(format!("{daemon_url}/api/v1/models/load"))
        .json(&json!({"model": "qwen3:14b"}))
        .send()
        .await
        .expect("load ollama")
        .error_for_status()
        .expect("200")
        .json()
        .await
        .expect("json");
    assert!(load_ollama.ok);
    assert_eq!(load_ollama.backend, BackendKind::Ollama);

    let unload_ollama: ModelActionResponse = client
        .post(format!("{daemon_url}/api/v1/models/unload"))
        .json(&json!({"model": "qwen3:14b"}))
        .send()
        .await
        .expect("unload ollama")
        .error_for_status()
        .expect("200")
        .json()
        .await
        .expect("json");
    assert!(unload_ollama.ok);

    {
        let gens = log.ollama_generate_bodies.lock().expect("lock");
        assert_eq!(gens.len(), 2);
        assert_eq!(gens[0]["keep_alive"], "10m");
        assert_eq!(gens[1]["keep_alive"], 0);
    }

    let load_unsloth = client
        .post(format!("{daemon_url}/api/v1/models/load"))
        .json(&json!({"model": "qwen4"}))
        .send()
        .await
        .expect("load unsloth");
    assert_eq!(load_unsloth.status(), StatusCode::OK);
    let load_unsloth_body: ModelActionResponse = load_unsloth.json().await.expect("json");
    assert!(load_unsloth_body.ok);
    assert_eq!(load_unsloth_body.backend, BackendKind::Unsloth);

    let unload_unsloth = client
        .post(format!("{daemon_url}/api/v1/models/unload"))
        .json(&json!({"model": "qwen4"}))
        .send()
        .await
        .expect("unload unsloth");
    assert_eq!(unload_unsloth.status(), StatusCode::OK);
    let unload_unsloth_body: ModelActionResponse = unload_unsloth.json().await.expect("json");
    assert!(unload_unsloth_body.ok);

    // 8. POST /api/v1/benchmarks/run persists & broadcasts BenchmarkProgress
    let bench_resp: BenchmarkRunResponse = client
        .post(format!("{daemon_url}/api/v1/benchmarks/run"))
        .json(&json!({"model": "qwen3:14b", "max_tokens": 16, "prompt": "say hi"}))
        .send()
        .await
        .expect("bench run")
        .error_for_status()
        .expect("200")
        .json()
        .await
        .expect("json");
    assert!(bench_resp.ok);
    assert_eq!(bench_resp.record.model_id, "qwen3:14b");
    assert_eq!(bench_resp.record.status, "PASSED");

    let list_bench: BenchmarksResponse = client
        .get(format!("{daemon_url}/api/v1/benchmarks"))
        .send()
        .await
        .expect("list bench")
        .error_for_status()
        .expect("200")
        .json()
        .await
        .expect("json");
    assert_eq!(list_bench.benchmarks.len(), 1);
    assert_eq!(list_bench.benchmarks[0].model_id, "qwen3:14b");

    let mut saw_bench_complete = false;
    for _ in 0..10 {
        if let Ok(Some(Ok(WsMessage::Text(txt)))) =
            tokio::time::timeout(Duration::from_millis(500), ws_stream.next()).await
            && let Ok(StreamEvent::BenchmarkProgress { stage, .. }) = serde_json::from_str(&txt)
            && stage == "complete"
        {
            saw_bench_complete = true;
            break;
        }
    }
    assert!(saw_bench_complete, "expected BenchmarkProgress(complete) over WS");
}

#[tokio::test]
async fn strata_online_strips_unsloth_auth_header() {
    let dir = tempfile::tempdir().expect("tempdir");
    let env_file = dir.path().join(".env");
    fs::write(&env_file, "UNSLOTH_STUDIO_API_KEY=\"qa-dummy-secret-2\"\n").expect("write env");

    let log = Arc::new(MockBackendLog::default());
    let (strata_url, _s_h) = spawn_axum(mock_strata_router(Arc::clone(&log))).await;
    let state = build_test_daemon(closed_local_url(), strata_url, closed_local_url(), env_file);
    let (daemon_url, _d_h) = spawn_axum(build_router(state)).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{daemon_url}/v1/chat/completions"))
        .header(header::AUTHORIZATION, "Bearer client-secret")
        .json(&json!({"model": "ling", "messages": [{"role": "user", "content": "hi"}]}))
        .send()
        .await
        .expect("strata chat");
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get("x-murmur-backend")
            .and_then(|v| v.to_str().ok()),
        Some("strata")
    );

    let load_strata = client
        .post(format!("{daemon_url}/api/v1/models/load"))
        .json(&json!({"model": "ling", "backend": "strata"}))
        .send()
        .await
        .expect("strata load");
    assert_eq!(load_strata.status(), StatusCode::OK);

    let unload_strata = client
        .post(format!("{daemon_url}/api/v1/models/unload"))
        .json(&json!({"model": "ling", "backend": "strata"}))
        .send()
        .await
        .expect("strata unload");
    assert_eq!(unload_strata.status(), StatusCode::OK);

    let auths = log.auth_headers.lock().expect("lock");
    assert!(
        auths
            .iter()
            .filter(|(tag, _)| tag.starts_with("strata:"))
            .all(|(_, auth)| auth.is_none()),
        "Authorization must be stripped for Strata: {auths:?}"
    );
}

#[tokio::test]
async fn llama_server_router_mode_and_models_dir_discovery() {
    let dir = tempfile::tempdir().expect("tempdir");
    let models_dir = dir.path().join("models");
    let falcon_dir = models_dir.join("Falcon-H1R-7B");
    fs::create_dir_all(&falcon_dir).expect("mkdir");
    fs::File::create(falcon_dir.join("Falcon-H1R-7B-Q4_K_M.gguf"))
        .expect("create gguf")
        .set_len(51 * 1024 * 1024)
        .expect("set_len");

    let loaded_flag = Arc::new(Mutex::new(false));
    let loaded_for_models = Arc::clone(&loaded_flag);
    let loaded_for_load = Arc::clone(&loaded_flag);
    let loaded_for_unload = Arc::clone(&loaded_flag);

    let mock_llama = Router::new()
        .route(
            "/v1/models",
            get(move || {
                let is_loaded = *loaded_for_models.lock().expect("lock");
                async move {
                    Json(json!({
                        "object": "list",
                        "data": [
                            {
                                "id": "Falcon-H1R-7B",
                                "status": { "value": if is_loaded { "loaded" } else { "unloaded" } }
                            }
                        ]
                    }))
                }
            }),
        )
        .route(
            "/models/load",
            post(move |Json(body): Json<Value>| {
                let flag = Arc::clone(&loaded_for_load);
                async move {
                    assert_eq!(body.get("model").and_then(Value::as_str), Some("Falcon-H1R-7B"));
                    *flag.lock().expect("lock") = true;
                    Json(json!({ "success": true }))
                }
            }),
        )
        .route(
            "/models/unload",
            post(move |Json(body): Json<Value>| {
                let flag = Arc::clone(&loaded_for_unload);
                async move {
                    assert_eq!(body.get("model").and_then(Value::as_str), Some("Falcon-H1R-7B"));
                    *flag.lock().expect("lock") = false;
                    Json(json!({ "success": true }))
                }
            }),
        )
        .route(
            "/v1/chat/completions",
            post(|Json(body): Json<Value>| async move {
                Json(json!({
                    "id": "chatcmpl-llama",
                    "object": "chat.completion",
                    "model": body.get("model").cloned().unwrap_or(json!("")),
                    "choices": [{"index": 0, "message": {"role": "assistant", "content": "router-ok"}, "finish_reason": "stop"}]
                }))
            }),
        );

    let (llama_url, _l_h) = spawn_axum(mock_llama).await;
    let config = AppConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        backends: BackendConfig {
            unsloth_url: closed_local_url(),
            llama_server_url: llama_url,
            strata_url: closed_local_url(),
            ollama_url: closed_local_url(),
            ..BackendConfig::default()
        },
        models_dir: Some(models_dir),
        secrets_env_path: dir.path().join("missing.env"),
        wake_lock: Some(WakeLockMode::Off),
        ..Default::default()
    };
    let store = TelemetryStore::open_in_memory().expect("in-memory sqlite");
    let state = Arc::new(DaemonState::new(config, store, TelemetryCollector::new()));
    let (daemon_url, _d_h) = spawn_axum(build_router(state)).await;
    let client = reqwest::Client::new();

    // /health exposes llama-server online
    let health: HealthResponse = client
        .get(format!("{daemon_url}/health"))
        .send()
        .await
        .expect("health")
        .error_for_status()
        .expect("200")
        .json()
        .await
        .expect("json");
    assert!(health.backends["llama-server"].online);
    assert_eq!(health.backends["llama-server"].models, 1);

    // /api/v1/snapshot includes auto-discovered Falcon-H1R-7B
    let snap: DashboardSnapshot = client
        .get(format!("{daemon_url}/api/v1/snapshot"))
        .send()
        .await
        .expect("snapshot")
        .error_for_status()
        .expect("200")
        .json()
        .await
        .expect("json");
    let falcon = snap
        .models
        .iter()
        .find(|m| m.id == "Falcon-H1R-7B")
        .expect("Falcon-H1R-7B auto-discovered");
    assert_eq!(falcon.backend, BackendKind::LlamaServer);
    assert!(falcon.backend_online);
    assert!(!falcon.loaded);

    // Load model via daemon
    let load_resp: ModelActionResponse = client
        .post(format!("{daemon_url}/api/v1/models/load"))
        .json(&json!({"model": "Falcon-H1R-7B", "backend": "llama-server"}))
        .send()
        .await
        .expect("load")
        .error_for_status()
        .expect("200")
        .json()
        .await
        .expect("json");
    assert!(load_resp.ok);

    // Route chat completion to llama-server
    let chat_resp = client
        .post(format!("{daemon_url}/v1/chat/completions"))
        .json(&json!({"model": "Falcon-H1R-7B", "messages": [{"role": "user", "content": "hi"}]}))
        .send()
        .await
        .expect("chat");
    assert_eq!(chat_resp.status(), StatusCode::OK);
    assert_eq!(
        chat_resp
            .headers()
            .get("x-murmur-backend")
            .and_then(|v| v.to_str().ok()),
        Some("llama-server")
    );

    // Snapshot now shows loaded
    let snap2: DashboardSnapshot = client
        .get(format!("{daemon_url}/api/v1/snapshot"))
        .send()
        .await
        .expect("snapshot2")
        .error_for_status()
        .expect("200")
        .json()
        .await
        .expect("json");
    assert!(
        snap2
            .models
            .iter()
            .find(|m| m.id == "Falcon-H1R-7B")
            .expect("falcon")
            .loaded
    );

    // Unload model via daemon
    let unload_resp: ModelActionResponse = client
        .post(format!("{daemon_url}/api/v1/models/unload"))
        .json(&json!({"model": "Falcon-H1R-7B", "backend": "llama-server"}))
        .send()
        .await
        .expect("unload")
        .error_for_status()
        .expect("200")
        .json()
        .await
        .expect("json");
    assert!(unload_resp.ok);
}

#[tokio::test]
async fn remote_node_prefix_routes_and_emits_otlp_protobuf() {
    let dir = tempfile::tempdir().expect("tempdir");
    let env_file = dir.path().join(".env");
    fs::write(&env_file, "").expect("write env");

    let seen_model = Arc::new(Mutex::new(None::<String>));
    let seen_model_srv = Arc::clone(&seen_model);
    let mock_remote = Router::new().route(
        "/v1/chat/completions",
        post(move |Json(body): Json<Value>| {
            let seen_model_srv = Arc::clone(&seen_model_srv);
            async move {
                let model = body
                    .get("model")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                *seen_model_srv.lock().expect("lock") = Some(model.clone());
                Json(json!({
                    "id": "chatcmpl-remote",
                    "object": "chat.completion",
                    "model": model,
                    "choices": [{
                        "index": 0,
                        "message": {"role": "assistant", "content": "REMOTE_PROXY_OK"},
                        "finish_reason": "stop"
                    }],
                    "usage": {"prompt_tokens": 5, "completion_tokens": 2, "total_tokens": 7}
                }))
            }
        }),
    );
    let (mock_remote_url, _r_h) = spawn_axum(mock_remote).await;

    let otlp_seen = Arc::new(Mutex::new(None::<(String, usize)>));
    let otlp_notify = Arc::new(Notify::new());
    let otlp_seen_srv = Arc::clone(&otlp_seen);
    let otlp_notify_srv = Arc::clone(&otlp_notify);
    let mock_otlp = Router::new().route(
        "/v1/traces",
        post(move |headers: HeaderMap, body: bytes::Bytes| {
            let otlp_seen_srv = Arc::clone(&otlp_seen_srv);
            let otlp_notify_srv = Arc::clone(&otlp_notify_srv);
            async move {
                let ct = headers
                    .get("content-type")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                *otlp_seen_srv.lock().expect("lock") = Some((ct, body.len()));
                otlp_notify_srv.notify_one();
                StatusCode::OK
            }
        }),
    );
    let (mock_otlp_url, _o_h) = spawn_axum(mock_otlp).await;

    let config = AppConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        backends: BackendConfig {
            unsloth_url: closed_local_url(),
            llama_server_url: closed_local_url(),
            strata_url: closed_local_url(),
            ollama_url: closed_local_url(),
            ..BackendConfig::default()
        },
        models_dir: None,
        secrets_env_path: env_file,
        wake_lock: Some(WakeLockMode::Off),
        otlp_traces_endpoint: Some(format!("{mock_otlp_url}/v1/traces")),
        otlp_project_name: "test-project".to_string(),
        remote_nodes: vec![murmur_core::RemoteNode {
            name: "RemoteBox".to_string(),
            url: mock_remote_url,
            ephemeral: false,
            api_key_env: None,
            protocol: RemoteProtocol::OpenAi,
        }],
        ..Default::default()
    };
    let store = TelemetryStore::open_in_memory().expect("in-memory sqlite");
    let state = Arc::new(DaemonState::new(config, store, TelemetryCollector::new()));
    let (daemon_url, _d_h) = spawn_axum(build_router(state)).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{daemon_url}/v1/chat/completions"))
        .json(&json!({
            "model": "remotebox/test-35b",
            "messages": [{"role": "user", "content": "ping"}]
        }))
        .send()
        .await
        .expect("send");
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get("x-murmur-backend")
            .and_then(|v| v.to_str().ok()),
        Some("remote:RemoteBox")
    );
    let body: Value = resp.json().await.expect("json");
    assert_eq!(
        body["choices"][0]["message"]["content"],
        "REMOTE_PROXY_OK"
    );
    assert_eq!(
        seen_model.lock().expect("lock").as_deref(),
        Some("test-35b")
    );

    tokio::time::timeout(std::time::Duration::from_secs(2), otlp_notify.notified())
        .await
        .expect("OTLP trace should arrive within 2s");
    let (ct, len) = otlp_seen
        .lock()
        .expect("lock")
        .clone()
        .expect("otlp payload");
    assert_eq!(ct, "application/x-protobuf");
    assert!(len > 0);
}

#[tokio::test]
async fn non_streaming_chat_completion_emits_token_peek_and_updates_tps() {
    let mock_upstream = Router::new()
        .route(
            "/v1/models",
            get(|| async {
                Json(json!({
                    "object": "list",
                    "data": [{
                        "id": "Ornith-1.5-35B-A3B/UD-Q4_K_XL",
                        "loaded": true
                    }]
                }))
            }),
        )
        .route(
            "/v1/chat/completions",
        post(|| async {
            Json(json!({
                "id": "chatcmpl-dspy-1",
                "choices": [{
                    "index": 0,
                    "message": {
                        "role": "assistant",
                        "content": "```python\nprint('dspy ok')\n```"
                    },
                    "finish_reason": "stop"
                }],
                "usage": {
                    "prompt_tokens": 32,
                    "completion_tokens": 64,
                    "total_tokens": 96
                },
                "timings": {
                    "predicted_per_second": 99.5,
                    "prompt_per_second": 850.0
                }
            }))
        }),
    );
    let (mock_url, _m_h) = spawn_axum(mock_upstream).await;

    let tmp_dir = tempfile::tempdir().expect("tmp");
    let config = AppConfig {
        backends: BackendConfig {
            unsloth_url: mock_url,
            llama_server_url: "http://127.0.0.1:9".to_string(),
            strata_url: "http://127.0.0.1:9".to_string(),
            ollama_url: "http://127.0.0.1:9".to_string(),
            ..BackendConfig::default()
        },
        custom_aliases: sample_test_aliases(),
        storage: murmur_core::StorageConfig {
            benchmarks_path: tmp_dir.path().join("bench.json"),
            ..Default::default()
        },
        ..Default::default()
    };
    let store = TelemetryStore::open_in_memory().expect("in-memory sqlite");
    let state = Arc::new(DaemonState::new(config, store, TelemetryCollector::new()));
    let mut events_rx = state.events_tx.subscribe();
    let (daemon_url, _d_h) = spawn_axum(build_router(Arc::clone(&state))).await;

    let resp = reqwest::Client::new()
        .post(format!("{daemon_url}/v1/chat/completions"))
        .json(&json!({
            "model": "unsloth/ornith",
            "stream": false,
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .send()
        .await
        .expect("send");
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = resp.json().await.expect("json");
    assert_eq!(
        body["choices"][0]["message"]["content"],
        "```python\nprint('dspy ok')\n```"
    );

    let mut saw_peek = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        let ev = tokio::time::timeout(Duration::from_millis(500), events_rx.recv())
            .await
            .expect("TokenPeek event emitted")
            .expect("channel ok");
        if let StreamEvent::TokenPeek {
            model,
            backend,
            token,
            decode_tps,
            done,
            request_id,
            source_label,
            node,
        } = ev
        {
            assert_eq!(backend, BackendKind::Unsloth);
            assert_eq!(model, "Ornith-1.5-35B-A3B/UD-Q4_K_XL");
            assert!(token.contains("print('dspy ok')"));
            assert!((decode_tps - 99.5).abs() < 0.01);
            assert!(done);
            assert!(request_id.as_deref().is_some_and(|id| id.contains('#')));
            assert!(source_label.as_deref().is_some_and(|l| l.contains('#')));
            assert_eq!(node, None);
            saw_peek = true;
            break;
        }
    }
    assert!(saw_peek, "expected TokenPeek event on events_rx");

    let rt = state.runtime.lock().expect("runtime lock");
    assert!((rt.decode_tps - 99.5).abs() < 0.01);
    assert!((rt.prefill_tps - 850.0).abs() < 0.01);
}

#[tokio::test]
async fn ephemeral_remote_nodes_probe_auth_stream_peek_otlp_and_503_when_offline() {
    let seen_models_auth: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let seen_chat_auth: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let seen_chat_model: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));

    let m_auth = Arc::clone(&seen_models_auth);
    let c_auth = Arc::clone(&seen_chat_auth);
    let c_model = Arc::clone(&seen_chat_model);

    let mock_remote = Router::new()
        .route(
            "/v1/models",
            get(move |headers: HeaderMap| {
                let m_auth = Arc::clone(&m_auth);
                async move {
                    *m_auth.lock().expect("lock") = headers
                        .get(header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_string);
                    Json(json!({
                        "object": "list",
                        "data": [{"id": "demo-org/Remote-122B", "object": "model"}]
                    }))
                }
            }),
        )
        .route(
            "/v1/chat/completions",
            post(move |headers: HeaderMap, Json(body): Json<Value>| {
                let c_auth = Arc::clone(&c_auth);
                let c_model = Arc::clone(&c_model);
                async move {
                    *c_auth.lock().expect("lock") = headers
                        .get(header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_string);
                    *c_model.lock().expect("lock") =
                        body.get("model").and_then(Value::as_str).map(str::to_string);

                    let chunks = vec![
                        Ok::<Bytes, std::io::Error>(Bytes::from(
                            "data: {\"id\":\"rem-1\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"remote \"}}]}\n\n",
                        )),
                        Ok(Bytes::from(
                            "data: {\"id\":\"rem-1\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"stream\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":14,\"completion_tokens\":9,\"total_tokens\":23}}\n\n",
                        )),
                        Ok(Bytes::from("data: [DONE]\n\n")),
                    ];
                    let stream = futures_util::stream::iter(chunks);
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "text/event-stream")
                        .body(Body::from_stream(stream))
                        .expect("sse response")
                }
            }),
        );
    let (mock_remote_url, _r_h) = spawn_axum(mock_remote).await;

    let otlp_seen: Arc<Mutex<Option<(String, usize)>>> = Arc::new(Mutex::new(None));
    let otlp_notify = Arc::new(Notify::new());
    let otlp_seen_c = Arc::clone(&otlp_seen);
    let otlp_notify_c = Arc::clone(&otlp_notify);
    let mock_otlp = Router::new().route(
        "/v1/traces",
        post(move |headers: HeaderMap, body: Bytes| {
            let otlp_seen = Arc::clone(&otlp_seen_c);
            let otlp_notify = Arc::clone(&otlp_notify_c);
            async move {
                let ct = headers
                    .get(header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                *otlp_seen.lock().expect("lock") = Some((ct, body.len()));
                otlp_notify.notify_one();
                StatusCode::OK
            }
        }),
    );
    let (mock_otlp_url, _o_h) = spawn_axum(mock_otlp).await;

    let dir = tempfile::tempdir().expect("tmp");
    let env_file = dir.path().join(".env");
    fs::write(&env_file, "MOCK_EPHEMERAL_TOKEN=secret-remote-bearer\n").expect("write env");
    let nodes_file = dir.path().join("nodes.json");
    let closed_url = closed_local_url();
    fs::write(
        &nodes_file,
        serde_json::to_string(&json!([
            {
                "name": "tunnel",
                "url": format!("{mock_remote_url}/v1"),
                "kind": "ephemeral",
                "api_key_env": "MOCK_EPHEMERAL_TOKEN"
            },
            {
                "name": "down-gpu",
                "url": format!("{closed_url}/v1"),
                "kind": "ephemeral",
                "api_key_env": ""
            }
        ]))
        .expect("json"),
    )
    .expect("write nodes.json");

    let config = AppConfig {
        backends: BackendConfig {
            unsloth_url: closed_local_url(),
            llama_server_url: closed_local_url(),
            strata_url: closed_local_url(),
            ollama_url: closed_local_url(),
            ..BackendConfig::default()
        },
        storage: murmur_core::StorageConfig {
            benchmarks_path: dir.path().join("bench.json"),
            dynamic_nodes_path: nodes_file,
            coding_evals_path: dir.path().join("evals.jsonl"),
            model_profiles_path: dir.path().join("profiles.json"),
            ..Default::default()
        },
        models_dir: None,
        secrets_env_path: env_file,
        wake_lock: Some(WakeLockMode::Off),
        otlp_traces_endpoint: Some(format!("{mock_otlp_url}/v1/traces")),
        otlp_project_name: "remote-test".to_string(),
        ..Default::default()
    };
    let store = TelemetryStore::open_in_memory().expect("sqlite");
    let state = Arc::new(DaemonState::new(config, store, TelemetryCollector::new()));
    let mut events_rx = state.events_tx.subscribe();
    let (daemon_url, _d_h) = spawn_axum(build_router(state)).await;

    let client = reqwest::Client::new();

    // 1. GET /v1/models lists online remote model prefixed `<node>/<model_id>` with tags.
    let models_resp: ModelsListResponse = client
        .get(format!("{daemon_url}/v1/models"))
        .send()
        .await
        .expect("models")
        .json()
        .await
        .expect("models json");
    assert_eq!(
        seen_models_auth.lock().expect("lock").as_deref(),
        Some("Bearer secret-remote-bearer")
    );
    let remote_m = models_resp
        .data
        .iter()
        .find(|m| m.id == "tunnel/demo-org/Remote-122B")
        .expect("remote model in /v1/models");
    assert_eq!(remote_m.backend, BackendKind::Remote);
    assert_eq!(remote_m.node.as_deref(), Some("tunnel"));
    assert!(remote_m.ephemeral);
    assert_eq!(remote_m.online, Some(true));
    assert!(models_resp.backends["remote:tunnel"].online);
    assert!(!models_resp.backends["remote:down-gpu"].online);

    // 2. GET /api/v1/snapshot reflects both dynamic nodes cleanly.
    let snap: DashboardSnapshot = client
        .get(format!("{daemon_url}/api/v1/snapshot"))
        .send()
        .await
        .expect("snap")
        .json()
        .await
        .expect("snap json");
    assert_eq!(snap.remote_nodes.len(), 2);
    let tunnel_st = snap
        .remote_nodes
        .iter()
        .find(|n| n.name == "tunnel")
        .expect("tunnel status");
    assert!(tunnel_st.online && tunnel_st.ephemeral && tunnel_st.dynamic);
    assert_eq!(tunnel_st.models, vec!["demo-org/Remote-122B"]);
    let down_st = snap
        .remote_nodes
        .iter()
        .find(|n| n.name == "down-gpu")
        .expect("down-gpu status");
    assert!(!down_st.online && down_st.ephemeral && down_st.dynamic);

    // 3. Proxied SSE stream attaches Bearer auth, feeds Token Peek with `node`, and sends OTLP.
    let sse_resp = client
        .post(format!("{daemon_url}/v1/chat/completions"))
        .json(&json!({
            "model": "tunnel/demo-org/Remote-122B",
            "stream": true,
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .send()
        .await
        .expect("sse send");
    assert_eq!(sse_resp.status(), StatusCode::OK);
    let sse_text = sse_resp.text().await.expect("sse body");
    assert!(sse_text.contains("remote "));
    assert!(sse_text.contains("stream"));
    assert_eq!(
        seen_chat_auth.lock().expect("lock").as_deref(),
        Some("Bearer secret-remote-bearer")
    );
    assert_eq!(
        seen_chat_model.lock().expect("lock").as_deref(),
        Some("demo-org/Remote-122B")
    );

    let mut saw_remote_token = false;
    let mut saw_remote_done = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline && !(saw_remote_token && saw_remote_done) {
        if let Ok(Ok(ev)) =
            tokio::time::timeout(Duration::from_millis(300), events_rx.recv()).await
            && let StreamEvent::TokenPeek {
                backend,
                token,
                done,
                source_label,
                node,
                ..
            } = ev
            && node.as_deref() == Some("tunnel")
        {
            assert_eq!(backend, BackendKind::Remote);
            assert!(
                source_label
                    .as_deref()
                    .is_some_and(|l| l.starts_with("[tunnel]"))
            );
            if token.contains("remote") || token.contains("stream") {
                saw_remote_token = true;
            }
            if done {
                saw_remote_done = true;
            }
        }
    }
    assert!(saw_remote_token, "expected remote TokenPeek token event");
    assert!(saw_remote_done, "expected remote TokenPeek done event");

    tokio::time::timeout(Duration::from_secs(2), otlp_notify.notified())
        .await
        .expect("OTLP trace for remote stream");
    let (ct, len) = otlp_seen
        .lock()
        .expect("lock")
        .clone()
        .expect("otlp payload");
    assert_eq!(ct, "application/x-protobuf");
    assert!(len > 0);

    // 4. Offline ephemeral remote node returns clean 503 Service Unavailable JSON.
    let offline_resp = client
        .post(format!("{daemon_url}/v1/chat/completions"))
        .json(&json!({
            "model": "down-gpu/demo-org/Remote-122B",
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .send()
        .await
        .expect("offline send");
    assert_eq!(offline_resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    let err_json: Value = offline_resp.json().await.expect("503 json");
    assert_eq!(err_json["error"]["code"], "ephemeral_node_offline");
}

#[tokio::test]
async fn coding_evals_get_post_and_external_mtime_live_reload() {
    let dir = tempfile::tempdir().expect("tmp");
    let evals_path = dir.path().join("coding_evals.jsonl");
    let profiles_path = dir.path().join("model_profiles.json");
    fs::write(
        &profiles_path,
        r#"{
  "Remote-122B": {
    "aliases": ["demo-org/Remote-122B"],
    "notes": "Seeded profile for coding evals test.",
    "prefer_no_think": false,
    "scores": {"fix": 0.90, "security": 0.92},
    "source": "seeded",
    "updated_at": "2026-12-25T00:00:00Z"
  }
}"#,
    )
    .expect("write profiles");

    let config = AppConfig {
        backends: BackendConfig {
            unsloth_url: closed_local_url(),
            llama_server_url: closed_local_url(),
            strata_url: closed_local_url(),
            ollama_url: closed_local_url(),
            ..BackendConfig::default()
        },
        storage: murmur_core::StorageConfig {
            benchmarks_path: dir.path().join("bench.json"),
            coding_evals_path: evals_path.clone(),
            model_profiles_path: profiles_path,
            dynamic_nodes_path: dir.path().join("nodes.json"),
            ..Default::default()
        },
        models_dir: None,
        wake_lock: Some(WakeLockMode::Off),
        ..Default::default()
    };
    let store = TelemetryStore::open_in_memory().expect("sqlite");
    let state = Arc::new(DaemonState::new(config, store, TelemetryCollector::new()));
    let (daemon_url, _d_h) = spawn_axum(build_router(state)).await;
    let client = reqwest::Client::new();

    // Missing jsonl file is a clean no-op while model_profiles.json still loads.
    let initial: CodingEvalsResponse = client
        .get(format!("{daemon_url}/api/v1/coding-evals"))
        .send()
        .await
        .expect("get evals")
        .json()
        .await
        .expect("evals json");
    assert_eq!(initial.total_records, 0);
    assert_eq!(initial.summaries.len(), 1);
    assert_eq!(initial.summaries[0].model_id, "Remote-122B");
    assert_eq!(initial.summaries[0].runs, 0);

    // POST appends one JSONL record and refreshes immediately.
    let post_resp: CodingEvalAppendResponse = client
        .post(format!("{daemon_url}/api/v1/coding-evals"))
        .json(&CodingEvalRecord {
            ts: "2026-12-25T02:00:00Z".to_string(),
            node: "tunnel".to_string(),
            model_id: "demo-org/Remote-122B".to_string(),
            backend: "openai".to_string(),
            task_type: "fix".to_string(),
            no_think: false,
            attempts: 1,
            attempt_1_pass: true,
            final_pass: true,
            elapsed_s: 3.5,
            prompt_tokens: 400,
            completion_tokens: 280,
            effective_tok_s: 42.0,
            verify_cmd: "cargo test".to_string(),
        })
        .send()
        .await
        .expect("post eval")
        .json()
        .await
        .expect("post json");
    assert!(post_resp.ok);
    assert_eq!(post_resp.total_records, 1);

    // Simulate out-of-band external append (as written by `local-coder`), verify live mtime/size reload.
    append_coding_eval(
        &evals_path,
        &CodingEvalRecord {
            ts: "2026-12-25T02:05:00Z".to_string(),
            node: "tunnel".to_string(),
            model_id: "demo-org/Remote-122B".to_string(),
            backend: "openai".to_string(),
            task_type: "security".to_string(),
            no_think: false,
            attempts: 2,
            attempt_1_pass: false,
            final_pass: true,
            elapsed_s: 5.0,
            prompt_tokens: 600,
            completion_tokens: 320,
            effective_tok_s: 38.0,
            verify_cmd: "cargo clippy".to_string(),
        },
    )
    .expect("external append");

    let reloaded: CodingEvalsResponse = client
        .get(format!("{daemon_url}/api/v1/coding-evals"))
        .send()
        .await
        .expect("reload evals")
        .json()
        .await
        .expect("reload json");
    assert_eq!(reloaded.total_records, 2);
    let summary = reloaded
        .summaries
        .iter()
        .find(|s| s.model_id == "Remote-122B")
        .expect("Remote-122B");
    assert_eq!(summary.runs, 2);
    assert!((summary.attempt_1_pass_rate - 0.5).abs() < 0.001);
    assert!((summary.final_pass_rate - 1.0).abs() < 0.001);
    assert_eq!(summary.total_output_tokens, 600);
    assert_eq!(summary.by_task["fix"].runs, 1);
    assert_eq!(summary.by_task["security"].runs, 1);
}

#[tokio::test]
async fn benchmark_runner_supports_online_remote_ephemeral_models_and_503_offline() {
    let mock_remote = Router::new()
        .route(
            "/v1/models",
            get(|| async {
                Json(json!({
                    "object": "list",
                    "data": [{"id": "demo-org/Remote-122B"}]
                }))
            }),
        )
        .route(
            "/v1/chat/completions",
            post(|| async {
                let chunks = vec![
                    Ok::<Bytes, std::io::Error>(Bytes::from(
                        "data: {\"choices\":[{\"delta\":{\"content\":\"one \"}}]}\n\n",
                    )),
                    Ok(Bytes::from(
                        "data: {\"choices\":[{\"delta\":{\"content\":\"two \"}}]}\n\n",
                    )),
                    Ok(Bytes::from(
                        "data: {\"choices\":[{\"delta\":{\"content\":\"three\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":20,\"completion_tokens\":32,\"total_tokens\":52},\"timings\":{\"predicted_per_second\":44.5,\"prompt_per_second\":610.0}}\n\n",
                    )),
                    Ok(Bytes::from("data: [DONE]\n\n")),
                ];
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .body(Body::from_stream(futures_util::stream::iter(chunks)))
                    .expect("sse")
            }),
        );
    let (mock_remote_url, _r_h) = spawn_axum(mock_remote).await;

    let dir = tempfile::tempdir().expect("tmp");
    let nodes_file = dir.path().join("nodes.json");
    let closed_url = closed_local_url();
    fs::write(
        &nodes_file,
        serde_json::to_string(&json!([
            {"name": "gpu-a", "url": format!("{mock_remote_url}/v1"), "kind": "ephemeral", "api_key_env": ""},
            {"name": "gpu-off", "url": format!("{closed_url}/v1"), "kind": "ephemeral", "api_key_env": ""}
        ]))
        .expect("json"),
    )
    .expect("write nodes");

    let config = AppConfig {
        backends: BackendConfig {
            unsloth_url: closed_local_url(),
            llama_server_url: closed_local_url(),
            strata_url: closed_local_url(),
            ollama_url: closed_local_url(),
            ..BackendConfig::default()
        },
        storage: murmur_core::StorageConfig {
            benchmarks_path: dir.path().join("bench.json"),
            dynamic_nodes_path: nodes_file,
            coding_evals_path: dir.path().join("evals.jsonl"),
            model_profiles_path: dir.path().join("profiles.json"),
            ..Default::default()
        },
        models_dir: None,
        wake_lock: Some(WakeLockMode::Off),
        ..Default::default()
    };
    let store = TelemetryStore::open_in_memory().expect("sqlite");
    let state = Arc::new(DaemonState::new(config, store, TelemetryCollector::new()));
    let (daemon_url, _d_h) = spawn_axum(build_router(state)).await;
    let client = reqwest::Client::new();

    // Online remote model benchmark succeeds and stores `remote:gpu-a` record.
    let run_resp = client
        .post(format!("{daemon_url}/api/v1/benchmarks/run"))
        .json(&json!({
            "model": "gpu-a/demo-org/Remote-122B",
            "max_tokens": 32
        }))
        .send()
        .await
        .expect("run remote bench");
    assert_eq!(run_resp.status(), StatusCode::OK);
    let body: BenchmarkRunResponse = run_resp.json().await.expect("bench json");
    assert!(body.ok);
    assert_eq!(body.record.engine, "remote:gpu-a");
    assert_eq!(body.record.model_id, "demo-org/Remote-122B");
    assert_eq!(body.record.display_name, "gpu-a/demo-org/Remote-122B");
    assert!(body.record.decode_tok_s > 0.0);
    assert!(body.record.ttft_ms >= 0.0);

    let list: BenchmarksResponse = client
        .get(format!("{daemon_url}/api/v1/benchmarks"))
        .send()
        .await
        .expect("list benches")
        .json()
        .await
        .expect("list json");
    assert!(
        list.benchmarks
            .iter()
            .any(|b| b.engine == "remote:gpu-a" && b.model_id == "demo-org/Remote-122B")
    );

    // Offline ephemeral node benchmark fails cleanly with 503.
    let off_resp = client
        .post(format!("{daemon_url}/api/v1/benchmarks/run"))
        .json(&json!({
            "model": "gpu-off/demo-org/Remote-122B",
            "max_tokens": 16
        }))
        .send()
        .await
        .expect("run offline bench");
    assert_eq!(off_resp.status(), StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn remote_ephemeral_active_slot_and_always_on_local_trace_capture_without_phoenix() {
    let gate = Arc::new(Notify::new());
    let first_chunk_sent = Arc::new(Notify::new());
    let gate_c = Arc::clone(&gate);
    let sent_c = Arc::clone(&first_chunk_sent);

    let mock_remote = Router::new()
        .route(
            "/v1/models",
            get(|| async {
                Json(json!({
                    "object": "list",
                    "data": [{"id": "demo-org/Remote-122B"}]
                }))
            }),
        )
        .route(
            "/v1/chat/completions",
            post(move |Json(body): Json<Value>| {
                let gate = Arc::clone(&gate_c);
                let sent = Arc::clone(&sent_c);
                async move {
                    let is_stream = body.get("stream").and_then(Value::as_bool).unwrap_or(false);
                    if !is_stream {
                        return Json(json!({
                            "id": "rem-nonstream",
                            "choices": [{
                                "index": 0,
                                "message": {
                                    "role": "assistant",
                                    "content": "<think>checking cache</think>NONSTREAM_REMOTE_OK"
                                },
                                "finish_reason": "stop"
                            }],
                            "usage": {"prompt_tokens": 42, "completion_tokens": 18, "total_tokens": 60},
                            "timings": {"predicted_per_second": 52.0}
                        }))
                        .into_response();
                    }

                    let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(4);
                    tokio::spawn(async move {
                        let _ = tx
                            .send(Ok(Bytes::from(
                                "data: {\"id\":\"rem-s1\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"live \"}}]}\n\n",
                            )))
                            .await;
                        sent.notify_one();
                        gate.notified().await;
                        let _ = tx
                            .send(Ok(Bytes::from(
                                "data: {\"id\":\"rem-s1\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"slot\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":30,\"completion_tokens\":12,\"total_tokens\":42}}\n\n",
                            )))
                            .await;
                        let _ = tx.send(Ok(Bytes::from("data: [DONE]\n\n"))).await;
                    });
                    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
                        rx.recv().await.map(|item| (item, rx))
                    });
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "text/event-stream")
                        .body(Body::from_stream(stream))
                        .expect("sse")
                }
            }),
        );
    let (mock_remote_url, _r_h) = spawn_axum(mock_remote).await;

    let dir = tempfile::tempdir().expect("tmp");
    let nodes_file = dir.path().join("nodes.json");
    fs::write(
        &nodes_file,
        serde_json::to_string(&json!([
            {"name": "tunnel", "url": format!("{mock_remote_url}/v1"), "kind": "ephemeral", "api_key_env": ""}
        ]))
        .expect("json"),
    )
    .expect("write nodes");

    // Deliberately leave `otlp_traces_endpoint: None` to verify always-on local SQLite tracing!
    let config = AppConfig {
        backends: BackendConfig {
            unsloth_url: closed_local_url(),
            llama_server_url: closed_local_url(),
            strata_url: closed_local_url(),
            ollama_url: closed_local_url(),
            ..BackendConfig::default()
        },
        storage: murmur_core::StorageConfig {
            benchmarks_path: dir.path().join("bench.json"),
            dynamic_nodes_path: nodes_file,
            coding_evals_path: dir.path().join("evals.jsonl"),
            model_profiles_path: dir.path().join("profiles.json"),
            ..Default::default()
        },
        models_dir: None,
        wake_lock: Some(WakeLockMode::Off),
        otlp_traces_endpoint: None,
        ..Default::default()
    };

    let mut store = TelemetryStore::open_in_memory().expect("sqlite");
    let now_s = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64();
    let hw = TelemetrySample {
        ts: now_s,
        gpu_temp: 66.0,
        power_w: 78.0,
        gpu_busy: 72.0,
        ..Default::default()
    };
    store.insert_sample(&hw).expect("insert sample");

    let state = Arc::new(DaemonState::new(config, store, TelemetryCollector::new()));
    let mut events_rx = state.events_tx.subscribe();
    let (daemon_url, _d_h) = spawn_axum(build_router(Arc::clone(&state))).await;
    let client = reqwest::Client::new();

    // 1. Start streaming remote request and hold gate mid-flight to verify live remote Slot!
    let stream_url = format!("{daemon_url}/v1/chat/completions");
    let stream_client = client.clone();
    let stream_task = tokio::spawn(async move {
        let resp = stream_client
            .post(&stream_url)
            .json(&json!({
                "model": "tunnel/demo-org/Remote-122B",
                "stream": true,
                "messages": [{"role": "user", "content": "Verify live remote active slot"}]
            }))
            .send()
            .await
            .expect("send stream");
        assert_eq!(resp.status(), StatusCode::OK);
        resp.text().await.expect("body")
    });

    tokio::time::timeout(Duration::from_secs(3), first_chunk_sent.notified())
        .await
        .expect("first SSE chunk sent");
    tokio::time::sleep(Duration::from_millis(50)).await;

    let snap_mid: DashboardSnapshot = client
        .get(format!("{daemon_url}/api/v1/snapshot"))
        .send()
        .await
        .expect("snap mid")
        .json()
        .await
        .expect("snap mid json");
    let remote_slot = snap_mid
        .slots
        .iter()
        .find(|s| s.backend == BackendKind::Remote && s.node.as_deref() == Some("tunnel"))
        .expect("expected live BackendKind::Remote slot for in-flight ephemeral request");
    assert_eq!(remote_slot.status, SlotResidencyStatus::Hot);
    assert!(remote_slot.ephemeral);
    assert_eq!(remote_slot.active_requests, 1);
    let tunnel_node = snap_mid
        .remote_nodes
        .iter()
        .find(|n| n.name == "tunnel")
        .expect("tunnel remote node");
    assert_eq!(tunnel_node.active_requests, 1);

    // Release gate and wait for SSE stream completion.
    gate.notify_one();
    let body_text = stream_task.await.expect("join");
    assert!(body_text.contains("slot"));

    // 2. Also send a non-streaming remote request and verify Token Peek + Reasoning extraction.
    let ns_resp = client
        .post(format!("{daemon_url}/v1/chat/completions"))
        .json(&json!({
            "model": "tunnel/demo-org/Remote-122B",
            "stream": false,
            "messages": [{"role": "user", "content": "Non-streaming remote check"}]
        }))
        .send()
        .await
        .expect("non-stream");
    assert_eq!(ns_resp.status(), StatusCode::OK);

    let mut saw_nonstream_peek = false;
    let peek_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < peek_deadline && !saw_nonstream_peek {
        if let Ok(Ok(StreamEvent::TokenPeek {
            node,
            source_label,
            token,
            done,
            ..
        })) = tokio::time::timeout(Duration::from_millis(200), events_rx.recv()).await
            && node.as_deref() == Some("tunnel")
            && source_label
                .as_deref()
                .is_some_and(|l| l.starts_with("[tunnel]"))
            && token.contains("NONSTREAM_REMOTE_OK")
            && done
        {
            saw_nonstream_peek = true;
        }
    }
    assert!(
        saw_nonstream_peek,
        "expected non-streaming remote response to feed Token Peek with [tunnel] badge"
    );

    // 3. Verify BOTH proxy spans were persisted automatically into local SQLite (no Phoenix needed!).
    let mut list = TracesListResponse::default();
    for _ in 0..25 {
        list = client
            .get(format!("{daemon_url}/api/v1/traces"))
            .send()
            .await
            .expect("list traces")
            .json()
            .await
            .expect("list traces json");
        if list.total >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert_eq!(list.total, 2);
    assert!(list.spans.iter().all(|s| s.node == "tunnel" && s.source == "proxy"));

    // Inspect detail of non-streaming span -> verify inline <think> split + hardware correlation!
    let ns_summary = list
        .spans
        .iter()
        .find(|s| s.output_preview.contains("NONSTREAM_REMOTE_OK"))
        .expect("nonstream summary");
    let detail: TraceDetailResponse = client
        .get(format!("{daemon_url}/api/v1/traces/{}", ns_summary.trace_id))
        .send()
        .await
        .expect("detail")
        .json()
        .await
        .expect("detail json");
    assert_eq!(detail.spans.len(), 1);
    assert_eq!(detail.spans[0].reasoning_content, "checking cache");
    assert_eq!(detail.spans[0].output_content, "NONSTREAM_REMOTE_OK");
    let hw_ctx = detail.hardware.expect("hardware correlated with samples_raw");
    assert!((hw_ctx.avg_gpu_temp_c - 66.0).abs() < 0.01);
}

#[tokio::test]
async fn otlp_http_ingest_query_fts_analytics_export_and_prune() {
    let dir = tempfile::tempdir().expect("tmp");
    let config = AppConfig {
        backends: BackendConfig {
            unsloth_url: closed_local_url(),
            llama_server_url: closed_local_url(),
            strata_url: closed_local_url(),
            ollama_url: closed_local_url(),
            ..BackendConfig::default()
        },
        storage: murmur_core::StorageConfig {
            benchmarks_path: dir.path().join("bench.json"),
            dynamic_nodes_path: dir.path().join("nodes.json"),
            coding_evals_path: dir.path().join("evals.jsonl"),
            model_profiles_path: dir.path().join("profiles.json"),
            ..Default::default()
        },
        models_dir: None,
        wake_lock: Some(WakeLockMode::Off),
        ..Default::default()
    };
    let store = TelemetryStore::open_in_memory().expect("sqlite");
    let state = Arc::new(DaemonState::new(config, store, TelemetryCollector::new()));
    let (daemon_url, _d_h) = spawn_axum(build_router(state)).await;
    let client = reqwest::Client::new();

    let now_ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64;
    let otlp_json = json!({
        "resourceSpans": [{
            "resource": {
                "attributes": [
                    {"key": "openinference.project.name", "value": {"stringValue": "fuzzer-llm"}}
                ]
            },
            "scopeSpans": [{
                "spans": [
                    {
                        "traceId": "aaaa1111bbbb2222cccc3333dddd4444",
                        "spanId": "1111222233334444",
                        "name": "DSPy.Chain",
                        "startTimeUnixNano": (now_ns - 2_000_000_000).to_string(),
                        "endTimeUnixNano": (now_ns - 500_000_000).to_string(),
                        "status": {"code": 1},
                        "attributes": [
                            {"key": "openinference.span.kind", "value": {"stringValue": "CHAIN"}},
                            {"key": "llm.model_name", "value": {"stringValue": "model-alpha"}},
                            {"key": "llm.token_count.prompt", "value": {"intValue": "2000"}},
                            {"key": "llm.token_count.completion", "value": {"intValue": "500"}},
                            {"key": "input.value", "value": {"stringValue": "Fuzz parser state machine"}},
                            {"key": "output.value", "value": {"stringValue": "Synthesized libFuzzer harness"}},
                            {"key": "metadata", "value": {"stringValue": "{\"node\":\"nyx\"}"}}
                        ]
                    },
                    {
                        "traceId": "aaaa1111bbbb2222cccc3333dddd4444",
                        "spanId": "5555666677778888",
                        "parentSpanId": "1111222233334444",
                        "name": "DSPy.Verify",
                        "startTimeUnixNano": (now_ns - 1_200_000_000).to_string(),
                        "endTimeUnixNano": (now_ns - 600_000_000).to_string(),
                        "status": {"code": 2, "message": "sanitizer timeout"},
                        "attributes": [
                            {"key": "openinference.span.kind", "value": {"stringValue": "LLM"}},
                            {"key": "llm.model_name", "value": {"stringValue": "model-beta"}},
                            {"key": "llm.token_count.prompt", "value": {"intValue": "1000"}},
                            {"key": "llm.token_count.completion", "value": {"intValue": "250"}},
                            {"key": "input.value", "value": {"stringValue": "Validate harness crash"}},
                            {"key": "output.value", "value": {"stringValue": ""}},
                            {"key": "local_ai.node", "value": {"stringValue": "colab"}}
                        ]
                    }
                ]
            }]
        }]
    });

    // 1. Ingest via POST /v1/traces (Phoenix-compatible OTLP/HTTP JSON)
    let ingest_resp = client
        .post(format!("{daemon_url}/v1/traces"))
        .header(header::CONTENT_TYPE, "application/json")
        .json(&otlp_json)
        .send()
        .await
        .expect("post /v1/traces");
    assert_eq!(ingest_resp.status(), StatusCode::OK);
    let ingest_val: Value = ingest_resp.json().await.expect("ingest json");
    assert_eq!(ingest_val["acceptedSpans"], 2);

    // 2. Query with FTS5 search + project filter
    let fts_list: TracesListResponse = client
        .get(format!("{daemon_url}/api/v1/traces?project=fuzzer-llm&q=libFuzzer"))
        .send()
        .await
        .expect("fts query")
        .json()
        .await
        .expect("fts json");
    assert_eq!(fts_list.total, 1);
    assert_eq!(fts_list.spans[0].node, "nyx");
    assert_eq!(fts_list.spans[0].source, "otlp_ingest");

    // 3. Trace tree detail returns parent + child span in order
    let det: TraceDetailResponse = client
        .get(format!("{daemon_url}/api/v1/traces/aaaa1111bbbb2222cccc3333dddd4444"))
        .send()
        .await
        .expect("trace detail")
        .json()
        .await
        .expect("detail json");
    assert_eq!(det.spans.len(), 2);
    assert_eq!(det.spans[1].parent_span_id.as_deref(), Some("1111222233334444"));
    assert!(!det.spans[1].status_ok);

    // 4. Analytics computes error rate, tokens, per-node/per-model breakdown & cloud spend saved
    let an: TraceAnalyticsResponse = client
        .get(format!("{daemon_url}/api/v1/traces/analytics?window=24h"))
        .send()
        .await
        .expect("analytics")
        .json()
        .await
        .expect("analytics json");
    assert_eq!(an.total_calls, 2);
    assert_eq!(an.error_calls, 1);
    assert!((an.error_rate_pct - 50.0).abs() < 0.01);
    assert_eq!(an.prompt_tokens, 3_000);
    assert_eq!(an.completion_tokens, 750);
    assert_eq!(an.by_node.len(), 2);
    assert!(an.cloud_savings.len() >= 3);

    // 5. Export JSONL and CSV
    let csv = client
        .get(format!("{daemon_url}/api/v1/traces/export?format=csv"))
        .send()
        .await
        .expect("export csv")
        .text()
        .await
        .expect("csv text");
    assert!(csv.contains("sanitizer timeout"));
    assert_eq!(csv.lines().count(), 3); // header + 2 spans

    // 6. Prune with max_rows=1 deletes 1 oldest span
    let prune: TracePruneResponse = client
        .delete(format!("{daemon_url}/api/v1/traces/prune?retention_days=365&max_rows=1"))
        .send()
        .await
        .expect("prune")
        .json()
        .await
        .expect("prune json");
    assert!(prune.ok);
    assert_eq!(prune.deleted, 1);
}

#[tokio::test]
async fn mutual_remote_peer_probe_does_not_amplify_or_reexport_remote_models() {
    let saw_probe_header = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let saw_hdr_srv = Arc::clone(&saw_probe_header);

    // Mock peer returns both its own local model AND an already-proxied remote model
    // (simulating an older peer daemon that ignores X-Murmur-Probe).
    let mock_peer = Router::new().route(
        "/v1/models",
        get(move |headers: axum::http::HeaderMap| {
            let saw_hdr_srv = Arc::clone(&saw_hdr_srv);
            async move {
                if headers.contains_key("x-murmur-probe") {
                    saw_hdr_srv.store(true, std::sync::atomic::Ordering::SeqCst);
                }
                Json(json!({
                    "object": "list",
                    "data": [
                        {"id": "gemma-4-26B-A4B-it", "owned_by": "llama-server", "backend": "llama-server"},
                        {"id": "Ananke/ornith", "owned_by": "remote", "backend": "remote", "node": "Ananke"},
                        {"id": "Ananke/NYX/qwen4", "node": "Ananke"}
                    ]
                }))
            }
        }),
    );
    let (mock_peer_url, _p_h) = spawn_axum(mock_peer).await;

    let tmp_dir = tempfile::tempdir().expect("tmp");
    let config = AppConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        backends: BackendConfig {
            unsloth_url: closed_local_url(),
            llama_server_url: closed_local_url(),
            strata_url: closed_local_url(),
            ollama_url: closed_local_url(),
            ..BackendConfig::default()
        },
        models_dir: None,
        secrets_env_path: tmp_dir.path().join("missing.env"),
        wake_lock: Some(WakeLockMode::Off),
        remote_nodes: vec![murmur_core::RemoteNode {
            name: "NYX".to_string(),
            url: mock_peer_url,
            ephemeral: false,
            api_key_env: None,
            protocol: RemoteProtocol::OpenAi,
        }],
        storage: murmur_core::StorageConfig {
            benchmarks_path: tmp_dir.path().join("bench.json"),
            coding_evals_path: tmp_dir.path().join("coding_evals.jsonl"),
            model_profiles_path: tmp_dir.path().join("profiles.json"),
            dynamic_nodes_path: tmp_dir.path().join("missing-nodes.json"),
            ..Default::default()
        },
        ..Default::default()
    };
    let store = TelemetryStore::open_in_memory().expect("in-memory sqlite");
    let state = Arc::new(DaemonState::new(config, store, TelemetryCollector::new()));
    let (daemon_url, _d_h) = spawn_axum(build_router(state)).await;

    let client = reqwest::Client::new();

    // 1. Normal /v1/models includes ONLY the peer's local model (NYX/gemma-4-26B-A4B-it),
    // never NYX/Ananke/ornith or NYX/Ananke/NYX/qwen4.
    let body: Value = client
        .get(format!("{daemon_url}/v1/models"))
        .send()
        .await
        .expect("get /v1/models")
        .json()
        .await
        .expect("json");
    assert!(
        saw_probe_header.load(std::sync::atomic::Ordering::SeqCst),
        "RemoteNodeProber must send X-Murmur-Probe header"
    );
    let remote_ids: Vec<String> = body["data"]
        .as_array()
        .expect("data array")
        .iter()
        .filter(|m| m.get("node").and_then(Value::as_str) == Some("NYX"))
        .filter_map(|m| m.get("id").and_then(Value::as_str).map(ToString::to_string))
        .collect();
    assert_eq!(remote_ids, vec!["NYX/gemma-4-26B-A4B-it".to_string()]);

    // 2. Peer-probe /v1/models (X-Murmur-Probe: 1) omits remote nodes entirely.
    let probe_body: Value = client
        .get(format!("{daemon_url}/v1/models"))
        .header("x-murmur-probe", "1")
        .send()
        .await
        .expect("get probe /v1/models")
        .json()
        .await
        .expect("probe json");
    let probe_remote_count = probe_body["data"]
        .as_array()
        .expect("data array")
        .iter()
        .filter(|m| m.get("node").and_then(Value::as_str).is_some())
        .count();
    assert_eq!(probe_remote_count, 0);

    // 3. ?local_only=true also omits remote nodes.
    let local_body: Value = client
        .get(format!("{daemon_url}/v1/models?local_only=true"))
        .send()
        .await
        .expect("get local_only /v1/models")
        .json()
        .await
        .expect("local_only json");
    let local_remote_count = local_body["data"]
        .as_array()
        .expect("data array")
        .iter()
        .filter(|m| m.get("node").and_then(Value::as_str).is_some())
        .count();
    assert_eq!(local_remote_count, 0);
}

#[tokio::test]
async fn swarm_ingest_endpoints_broadcast_and_hydrate_state() {
    let dir = tempfile::tempdir().expect("tmp");
    let config = AppConfig {
        backends: BackendConfig {
            unsloth_url: closed_local_url(),
            llama_server_url: closed_local_url(),
            strata_url: closed_local_url(),
            ollama_url: closed_local_url(),
            ..BackendConfig::default()
        },
        storage: murmur_core::StorageConfig {
            benchmarks_path: dir.path().join("bench.json"),
            dynamic_nodes_path: dir.path().join("nodes.json"),
            coding_evals_path: dir.path().join("evals.jsonl"),
            model_profiles_path: dir.path().join("profiles.json"),
            ..Default::default()
        },
        models_dir: None,
        wake_lock: Some(WakeLockMode::Off),
        ..Default::default()
    };
    let store = TelemetryStore::open_in_memory().expect("sqlite");
    let state = Arc::new(DaemonState::new(config, store, TelemetryCollector::new()));
    let (daemon_url, _d_h) = spawn_axum(build_router(state)).await;
    let client = reqwest::Client::new();

    // Connect WebSocket to verify live StreamEvent::Swarm delivery.
    let ws_url = format!(
        "{}/api/v1/stream",
        daemon_url.replacen("http://", "ws://", 1)
    );
    let (mut ws_stream, _) = connect_async(&ws_url).await.expect("ws connect");
    let _ = tokio::time::timeout(Duration::from_secs(2), ws_stream.next())
        .await
        .expect("initial snapshot");

    // 1. Publish OrchestratorPulse
    let pulse_resp: SwarmEventIngestResponse = client
        .post(format!("{daemon_url}/api/v1/swarm/events"))
        .json(&json!({
            "kind": "orchestrator_pulse",
            "orchestrator": "CoordinatorX",
            "goal": "Ship Swarm visualizer",
            "active_task": "daemon-protocol",
            "detail": "dispatching workers",
            "session_id": "sess-99"
        }))
        .send()
        .await
        .expect("pulse")
        .error_for_status()
        .expect("200")
        .json()
        .await
        .expect("json");
    assert!(pulse_resp.ok);
    assert_eq!(pulse_resp.kind, "orchestrator_pulse");

    // 2. Publish Dispatch -> Token (thinking + output) -> Complete
    let dispatch_resp: SwarmEventIngestResponse = client
        .post(format!("{daemon_url}/api/v1/swarm/events"))
        .json(&json!({
            "kind": "dispatch",
            "request_id": "ext-req-1",
            "correlation_id": "ext-corr-1",
            "orchestrator": "CoordinatorX",
            "agent_name": "worker-alpha",
            "node": "remote-a",
            "backend": "remote",
            "model": "demo-coder",
            "task_type": "fix",
            "route_reason": "best pass@1",
            "attempt": 1,
            "prompt_preview": "Fix parser bug",
            "system_preview": "Be precise."
        }))
        .send()
        .await
        .expect("dispatch")
        .error_for_status()
        .expect("200")
        .json()
        .await
        .expect("json");
    assert!(dispatch_resp.ok);
    assert_eq!(dispatch_resp.kind, "dispatch");

    let tok_think: SwarmEventIngestResponse = client
        .post(format!("{daemon_url}/api/v1/swarm/events"))
        .json(&json!({
            "kind": "token",
            "request_id": "ext-req-1",
            "node": "remote-a",
            "model": "demo-coder",
            "token_kind": "thinking",
            "text": "checking edge cases",
            "decode_tps": 48.0
        }))
        .send()
        .await
        .expect("tok think")
        .error_for_status()
        .expect("200")
        .json()
        .await
        .expect("json");
    assert!(tok_think.ok);
    assert_eq!(tok_think.kind, "token");

    let tok_out: SwarmEventIngestResponse = client
        .post(format!("{daemon_url}/api/v1/swarm/events"))
        .json(&json!({
            "kind": "token",
            "request_id": "ext-req-1",
            "node": "remote-a",
            "model": "demo-coder",
            "token_kind": "output",
            "text": "patch applied",
            "decode_tps": 52.5
        }))
        .send()
        .await
        .expect("tok out")
        .error_for_status()
        .expect("200")
        .json()
        .await
        .expect("json");
    assert!(tok_out.ok);

    let done_resp: SwarmEventIngestResponse = client
        .post(format!("{daemon_url}/api/v1/swarm/events"))
        .json(&json!({
            "kind": "complete",
            "request_id": "ext-req-1",
            "node": "remote-a",
            "model": "demo-coder",
            "ok": true,
            "status_code": 200,
            "latency_ms": 420.0,
            "ttft_ms": 55.0,
            "decode_tps": 52.5,
            "prompt_tokens": 120,
            "completion_tokens": 35,
            "reasoning_tokens": 10
        }))
        .send()
        .await
        .expect("complete")
        .error_for_status()
        .expect("200")
        .json()
        .await
        .expect("json");
    assert!(done_resp.ok);
    assert_eq!(done_resp.kind, "complete");

    // 3. Invalid kind and missing request_id return 400 Bad Request.
    let bad_kind = client
        .post(format!("{daemon_url}/api/v1/swarm/events"))
        .json(&json!({"kind": "bogus_event_kind"}))
        .send()
        .await
        .expect("bad kind");
    assert_eq!(bad_kind.status(), StatusCode::BAD_REQUEST);

    let missing_rid = client
        .post(format!("{daemon_url}/api/v1/swarm/events"))
        .json(&json!({"kind": "token", "text": "orphan"}))
        .send()
        .await
        .expect("missing rid");
    assert_eq!(missing_rid.status(), StatusCode::BAD_REQUEST);

    // 4. GET /api/v1/swarm/state returns hydrated orchestrator + run.
    let snap: SwarmSnapshotResponse = client
        .get(format!("{daemon_url}/api/v1/swarm/state"))
        .send()
        .await
        .expect("hive state")
        .error_for_status()
        .expect("200")
        .json()
        .await
        .expect("json");
    assert_eq!(snap.orchestrator.name, "CoordinatorX");
    assert_eq!(
        snap.orchestrator.goal.as_deref(),
        Some("Ship Swarm visualizer")
    );
    assert_eq!(
        snap.orchestrator.active_task.as_deref(),
        Some("daemon-protocol")
    );
    assert_eq!(snap.runs.len(), 1);
    let run = &snap.runs[0];
    assert_eq!(run.request_id, "ext-req-1");
    assert_eq!(run.correlation_id.as_deref(), Some("ext-corr-1"));
    assert_eq!(run.phase, SwarmPhase::Done);
    assert_eq!(run.prompt_preview, "Fix parser bug");
    assert_eq!(run.system_preview.as_deref(), Some("Be precise."));
    assert_eq!(run.thinking_preview, "checking edge cases");
    assert_eq!(run.output_preview, "patch applied");
    assert_eq!(run.prompt_tokens, 120);
    assert_eq!(run.completion_tokens, 35);
    assert_eq!(run.reasoning_tokens, 10);

    // 5. Verify WS received all 5 Swarm events.
    let mut swarm_kinds = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline && swarm_kinds.len() < 5 {
        if let Ok(Some(Ok(WsMessage::Text(txt)))) =
            tokio::time::timeout(Duration::from_millis(300), ws_stream.next()).await
            && let Ok(StreamEvent::Swarm { event }) = serde_json::from_str(&txt)
        {
            swarm_kinds.push(event.kind_str());
        }
    }
    assert_eq!(
        swarm_kinds,
        vec!["orchestrator_pulse", "dispatch", "token", "token", "complete"]
    );
}

#[tokio::test]
async fn swarm_proxy_headers_sse_tokens_remote_correlation_and_error_completion() {
    #[derive(Default)]
    struct CapturedPeerHeaders {
        correlation_ids: Mutex<Vec<Option<String>>>,
        orchestrators: Mutex<Vec<Option<String>>>,
        agents: Mutex<Vec<Option<String>>>,
        parents: Mutex<Vec<Option<String>>>,
        tasks: Mutex<Vec<Option<String>>>,
        reasons: Mutex<Vec<Option<String>>>,
    }

    let captured = Arc::new(CapturedPeerHeaders::default());
    let cap_srv = Arc::clone(&captured);

    let mock_peer = Router::new()
        .route(
            "/v1/models",
            get(|| async {
                Json(json!({
                    "object": "list",
                    "data": [{"id": "demo-reasoner"}]
                }))
            }),
        )
        .route(
            "/v1/chat/completions",
            post(move |headers: HeaderMap, Json(body): Json<Value>| {
                let cap = Arc::clone(&cap_srv);
                async move {
                    let hdr = |k: &str| {
                        headers
                            .get(k)
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_string)
                    };
                    cap.correlation_ids
                        .lock()
                        .expect("lock")
                        .push(hdr(MURMUR_HDR_CORRELATION));
                    cap.orchestrators
                        .lock()
                        .expect("lock")
                        .push(hdr(MURMUR_HDR_ORCHESTRATOR));
                    cap.agents.lock().expect("lock").push(hdr(MURMUR_HDR_AGENT));
                    cap.parents
                        .lock()
                        .expect("lock")
                        .push(hdr(MURMUR_HDR_PARENT));
                    cap.tasks.lock().expect("lock").push(hdr(MURMUR_HDR_TASK));
                    cap.reasons
                        .lock()
                        .expect("lock")
                        .push(hdr(MURMUR_HDR_REASON));

                    let is_stream = body.get("stream").and_then(Value::as_bool).unwrap_or(false);
                    if !is_stream {
                        return Json(json!({
                            "id": "peer-ns",
                            "choices": [{
                                "index": 0,
                                "message": {
                                    "role": "assistant",
                                    "reasoning_content": "quick thought",
                                    "content": "non-stream answer"
                                },
                                "finish_reason": "stop"
                            }],
                            "usage": {
                                "prompt_tokens": 18,
                                "completion_tokens": 9,
                                "completion_tokens_details": {"reasoning_tokens": 4}
                            },
                            "timings": {"predicted_per_second": 77.0}
                        }))
                        .into_response();
                    }

                    let chunks = vec![
                        Ok::<Bytes, std::io::Error>(Bytes::from(
                            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"analyzing graph\"}}]}\n\n",
                        )),
                        Ok(Bytes::from(
                            "data: {\"choices\":[{\"delta\":{\"content\":\"ready!\"}}]}\n\n",
                        )),
                        Ok(Bytes::from(
                            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"name\":\"verify\",\"arguments\":\"{}\"}}]}}],\"usage\":{\"prompt_tokens\":40,\"completion_tokens\":15,\"completion_tokens_details\":{\"reasoning_tokens\":6}}}\n\n",
                        )),
                        Ok(Bytes::from("data: [DONE]\n\n")),
                    ];
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "text/event-stream")
                        .body(Body::from_stream(futures_util::stream::iter(chunks)))
                        .expect("sse")
                }
            }),
        );
    let (peer_url, _p_h) = spawn_axum(mock_peer).await;

    let mock_503_peer = Router::new().route(
        "/v1/chat/completions",
        post(|| async {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({"error": {"message": "upstream overloaded"}})),
            )
        }),
    );
    let (peer_503_url, _e_h) = spawn_axum(mock_503_peer).await;

    let dir = tempfile::tempdir().expect("tmp");
    let config = AppConfig {
        backends: BackendConfig {
            unsloth_url: closed_local_url(),
            llama_server_url: closed_local_url(),
            strata_url: closed_local_url(),
            ollama_url: closed_local_url(),
            ..BackendConfig::default()
        },
        remote_nodes: vec![
            murmur_core::RemoteNode {
                name: "PeerA".to_string(),
                url: peer_url,
                ephemeral: false,
                api_key_env: None,
                protocol: RemoteProtocol::OpenAi,
            },
            murmur_core::RemoteNode {
                name: "OfflineGpu".to_string(),
                url: closed_local_url(),
                ephemeral: true,
                api_key_env: None,
                protocol: RemoteProtocol::OpenAi,
            },
            murmur_core::RemoteNode {
                name: "BusyGpu".to_string(),
                url: peer_503_url,
                ephemeral: false,
                api_key_env: None,
                protocol: RemoteProtocol::OpenAi,
            },
        ],
        storage: murmur_core::StorageConfig {
            benchmarks_path: dir.path().join("bench.json"),
            dynamic_nodes_path: dir.path().join("nodes.json"),
            coding_evals_path: dir.path().join("evals.jsonl"),
            model_profiles_path: dir.path().join("profiles.json"),
            ..Default::default()
        },
        models_dir: None,
        wake_lock: Some(WakeLockMode::Off),
        ..Default::default()
    };
    let store = TelemetryStore::open_in_memory().expect("sqlite");
    let state = Arc::new(DaemonState::new(config, store, TelemetryCollector::new()));
    let (daemon_url, _d_h) = spawn_axum(build_router(state)).await;
    let client = reqwest::Client::new();

    // Connect WebSocket stream before issuing requests.
    let ws_url = format!(
        "{}/api/v1/stream",
        daemon_url.replacen("http://", "ws://", 1)
    );
    let (mut ws_stream, _) = connect_async(&ws_url).await.expect("ws connect");
    let _ = tokio::time::timeout(Duration::from_secs(2), ws_stream.next())
        .await
        .expect("initial snapshot");

    // 1. Streaming remote call with X-Murmur-* headers (no X-Murmur-Correlation-Id -> auto-generated & propagated).
    let sse_resp = client
        .post(format!("{daemon_url}/v1/chat/completions"))
        .header(MURMUR_HDR_ORCHESTRATOR, "BossAgent")
        .header(MURMUR_HDR_AGENT, "coder-1")
        .header(MURMUR_HDR_PARENT, "root-req-0")
        .header(MURMUR_HDR_TASK, "code")
        .header(MURMUR_HDR_GOAL, "Verify Swarm SSE")
        .header(MURMUR_HDR_REASON, "highest throughput")
        .header(MURMUR_HDR_ATTEMPT, "2")
        .json(&json!({
            "model": "PeerA/demo-reasoner",
            "stream": true,
            "messages": [
                {"role": "system", "content": "You are a concise engineer."},
                {"role": "user", "content": "Analyze the topology graph."}
            ]
        }))
        .send()
        .await
        .expect("sse send");
    assert_eq!(sse_resp.status(), StatusCode::OK);
    let _ = sse_resp.text().await.expect("sse body");

    // Peer must have received generated X-Murmur-Correlation-Id and propagated X-Murmur-* headers.
    let propagated_corr = captured
        .correlation_ids
        .lock()
        .expect("lock")
        .first()
        .cloned()
        .flatten()
        .expect("X-Murmur-Correlation-Id propagated to remote peer");
    assert!(propagated_corr.starts_with("hive-"));
    assert_eq!(
        captured.orchestrators.lock().expect("lock")[0].as_deref(),
        Some("BossAgent")
    );
    assert_eq!(
        captured.agents.lock().expect("lock")[0].as_deref(),
        Some("coder-1")
    );
    assert_eq!(
        captured.parents.lock().expect("lock")[0].as_deref(),
        Some("root-req-0")
    );
    assert_eq!(
        captured.tasks.lock().expect("lock")[0].as_deref(),
        Some("code")
    );
    assert_eq!(
        captured.reasons.lock().expect("lock")[0].as_deref(),
        Some("highest throughput")
    );

    // Collect WS Swarm events for the SSE call.
    let mut saw_pulse = false;
    let mut saw_dispatch = false;
    let mut saw_thinking = false;
    let mut saw_output = false;
    let mut saw_tool = false;
    let mut saw_complete = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline && !saw_complete {
        if let Ok(Some(Ok(WsMessage::Text(txt)))) =
            tokio::time::timeout(Duration::from_millis(300), ws_stream.next()).await
            && let Ok(StreamEvent::Swarm { event }) = serde_json::from_str(&txt)
        {
            match event {
                SwarmEvent::OrchestratorPulse {
                    orchestrator, goal, ..
                } => {
                    assert_eq!(orchestrator, "BossAgent");
                    assert_eq!(goal.as_deref(), Some("Verify Swarm SSE"));
                    saw_pulse = true;
                }
                SwarmEvent::Dispatch {
                    correlation_id,
                    parent_request_id,
                    orchestrator,
                    agent_name,
                    node,
                    task_type,
                    route_reason,
                    attempt,
                    prompt_preview,
                    system_preview,
                    trace_id,
                    ..
                } => {
                    assert_eq!(correlation_id.as_deref(), Some(propagated_corr.as_str()));
                    assert_eq!(parent_request_id.as_deref(), Some("root-req-0"));
                    assert_eq!(orchestrator, "BossAgent");
                    assert_eq!(agent_name.as_deref(), Some("coder-1"));
                    assert_eq!(node, "PeerA");
                    assert_eq!(task_type.as_deref(), Some("code"));
                    assert_eq!(route_reason.as_deref(), Some("highest throughput"));
                    assert_eq!(attempt, Some(2));
                    assert_eq!(prompt_preview, "Analyze the topology graph.");
                    assert_eq!(system_preview.as_deref(), Some("You are a concise engineer."));
                    assert!(trace_id.is_some());
                    saw_dispatch = true;
                }
                SwarmEvent::Token {
                    correlation_id,
                    token_kind,
                    text,
                    ..
                } => {
                    assert_eq!(correlation_id.as_deref(), Some(propagated_corr.as_str()));
                    match token_kind {
                        SwarmTokenKind::Thinking if text.contains("analyzing graph") => {
                            saw_thinking = true;
                        }
                        SwarmTokenKind::Output if text.contains("ready!") => {
                            saw_output = true;
                        }
                        SwarmTokenKind::ToolCall if text.contains("verify") => {
                            saw_tool = true;
                        }
                        _ => {}
                    }
                }
                SwarmEvent::Complete {
                    correlation_id,
                    ok,
                    status_code,
                    prompt_tokens,
                    completion_tokens,
                    reasoning_tokens,
                    trace_id,
                    ..
                } => {
                    assert_eq!(correlation_id.as_deref(), Some(propagated_corr.as_str()));
                    assert!(ok);
                    assert_eq!(status_code, 200);
                    assert_eq!(prompt_tokens, 40);
                    assert_eq!(completion_tokens, 15);
                    assert_eq!(reasoning_tokens, 6);
                    assert!(trace_id.is_some());
                    saw_complete = true;
                }
                SwarmEvent::TaskOrb { .. } => {}
                SwarmEvent::PrivateProgress { .. } => panic!("ordinary request emitted private progress"),
                SwarmEvent::WorkerPrompt { .. } => panic!("local prompt leaked into shared stream"),
            }
        }
    }
    assert!(saw_pulse, "expected OrchestratorPulse from X-Murmur-Goal");
    assert!(saw_dispatch, "expected SwarmEvent::Dispatch");
    assert!(saw_thinking, "expected SwarmTokenKind::Thinking");
    assert!(saw_output, "expected SwarmTokenKind::Output");
    assert!(saw_tool, "expected SwarmTokenKind::ToolCall");
    assert!(saw_complete, "expected SwarmEvent::Complete");

    // 2. Non-streaming call reuses explicit X-Murmur-Correlation-Id and emits Thinking + Output + Complete.
    let ns_resp = client
        .post(format!("{daemon_url}/v1/chat/completions"))
        .header(MURMUR_HDR_CORRELATION, "explicit-corr-777")
        .json(&json!({
            "model": "PeerA/demo-reasoner",
            "stream": false,
            "messages": [{"role": "user", "content": "Quick check"}]
        }))
        .send()
        .await
        .expect("ns send");
    assert_eq!(ns_resp.status(), StatusCode::OK);
    let _ = ns_resp.text().await.expect("ns body");
    assert_eq!(
        captured.correlation_ids.lock().expect("lock")[1].as_deref(),
        Some("explicit-corr-777")
    );

    // 3. Offline ephemeral remote node (503) emits SwarmEvent::Complete { ok: false, status_code: 503 }.
    let off_resp = client
        .post(format!("{daemon_url}/v1/chat/completions"))
        .header(MURMUR_HDR_CORRELATION, "offline-corr-503")
        .json(&json!({
            "model": "OfflineGpu/demo-reasoner",
            "messages": [{"role": "user", "content": "Hello offline"}]
        }))
        .send()
        .await
        .expect("offline send");
    assert_eq!(off_resp.status(), StatusCode::SERVICE_UNAVAILABLE);

    // 4. Upstream HTTP 503 JSON error emits SwarmEvent::Complete { ok: false, status_code: 503, error: Some("upstream overloaded") }.
    let busy_resp = client
        .post(format!("{daemon_url}/v1/chat/completions"))
        .header(MURMUR_HDR_CORRELATION, "busy-corr-503")
        .json(&json!({
            "model": "BusyGpu/demo-reasoner",
            "messages": [{"role": "user", "content": "Hello busy"}]
        }))
        .send()
        .await
        .expect("busy send");
    assert_eq!(busy_resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    let _ = busy_resp.text().await.expect("busy body");

    let mut saw_offline_err = false;
    let mut saw_busy_err = false;
    let deadline2 = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline2 && !(saw_offline_err && saw_busy_err) {
        if let Ok(Some(Ok(WsMessage::Text(txt)))) =
            tokio::time::timeout(Duration::from_millis(300), ws_stream.next()).await
            && let Ok(StreamEvent::Swarm {
                event:
                    SwarmEvent::Complete {
                        correlation_id,
                        ok,
                        status_code,
                        error,
                        ..
                    },
            }) = serde_json::from_str(&txt)
        {
            if correlation_id.as_deref() == Some("offline-corr-503") {
                assert!(!ok);
                assert_eq!(status_code, 503);
                assert!(error.is_some());
                saw_offline_err = true;
            } else if correlation_id.as_deref() == Some("busy-corr-503") {
                assert!(!ok);
                assert_eq!(status_code, 503);
                assert_eq!(error.as_deref(), Some("upstream overloaded"));
                saw_busy_err = true;
            }
        }
    }
    assert!(saw_offline_err, "expected SwarmEvent::Complete(ok=false) for offline 503");
    assert!(saw_busy_err, "expected SwarmEvent::Complete(ok=false) for upstream 503");

    // Verify GET /api/v1/swarm/state has all 4 runs with exact final phases (none stuck in Prompting!).
    let swarm_snap: SwarmSnapshotResponse = client
        .get(format!("{daemon_url}/api/v1/swarm/state"))
        .send()
        .await
        .expect("hive state")
        .json()
        .await
        .expect("hive json");
    assert!(swarm_snap.runs.iter().all(|r| r.phase.is_terminal()));
    let ns_run = swarm_snap
        .runs
        .iter()
        .find(|r| r.correlation_id.as_deref() == Some("explicit-corr-777"))
        .expect("non-streaming run in snapshot");
    assert_eq!(ns_run.phase, SwarmPhase::Done);
    assert_eq!(ns_run.thinking_preview, "quick thought");
    assert_eq!(ns_run.output_preview, "non-stream answer");
    assert_eq!(ns_run.reasoning_tokens, 4);
}

#[tokio::test]
async fn otlp_traces_ingest_emits_linked_parent_child_swarm_events() {
    let dir = tempfile::tempdir().expect("tmp");
    let config = AppConfig {
        backends: BackendConfig {
            unsloth_url: closed_local_url(),
            llama_server_url: closed_local_url(),
            strata_url: closed_local_url(),
            ollama_url: closed_local_url(),
            ..BackendConfig::default()
        },
        storage: murmur_core::StorageConfig {
            benchmarks_path: dir.path().join("bench.json"),
            dynamic_nodes_path: dir.path().join("nodes.json"),
            coding_evals_path: dir.path().join("evals.jsonl"),
            model_profiles_path: dir.path().join("profiles.json"),
            ..Default::default()
        },
        models_dir: None,
        wake_lock: Some(WakeLockMode::Off),
        ..Default::default()
    };
    let store = TelemetryStore::open_in_memory().expect("sqlite");
    let state = Arc::new(DaemonState::new(config, store, TelemetryCollector::new()));
    let mut events_rx = state.events_tx.subscribe();
    let (daemon_url, _d_h) = spawn_axum(build_router(state)).await;
    let client = reqwest::Client::new();

    let now_ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64;
    let otlp_json = json!({
        "resourceSpans": [{
            "resource": {
                "attributes": [
                    {"key": "openinference.project.name", "value": {"stringValue": "dspy-tree"}}
                ]
            },
            "scopeSpans": [{
                "spans": [
                    {
                        "traceId": "1111aaaa2222bbbb3333cccc4444dddd",
                        "spanId": "aaaa000011110000",
                        "name": "DSPy.Planner",
                        "startTimeUnixNano": (now_ns - 1_500_000_000).to_string(),
                        "endTimeUnixNano": (now_ns - 400_000_000).to_string(),
                        "status": {"code": 1},
                        "attributes": [
                            {"key": "openinference.span.kind", "value": {"stringValue": "CHAIN"}},
                            {"key": "llm.model_name", "value": {"stringValue": "planner-model"}},
                            {"key": "input.value", "value": {"stringValue": "Plan module split"}}
                        ]
                    },
                    {
                        "traceId": "1111aaaa2222bbbb3333cccc4444dddd",
                        "spanId": "bbbb000022220000",
                        "parentSpanId": "aaaa000011110000",
                        "name": "DSPy.Worker",
                        "startTimeUnixNano": (now_ns - 1_000_000_000).to_string(),
                        "endTimeUnixNano": (now_ns - 500_000_000).to_string(),
                        "status": {"code": 2, "message": "compile error"},
                        "attributes": [
                            {"key": "openinference.span.kind", "value": {"stringValue": "LLM"}},
                            {"key": "llm.model_name", "value": {"stringValue": "worker-model"}},
                            {"key": "input.value", "value": {"stringValue": "Implement submodule"}},
                            {"key": "local_ai.node", "value": {"stringValue": "node-b"}}
                        ]
                    }
                ]
            }]
        }]
    });

    let resp = client
        .post(format!("{daemon_url}/v1/traces"))
        .header(header::CONTENT_TYPE, "application/json")
        .json(&otlp_json)
        .send()
        .await
        .expect("post /v1/traces");
    assert_eq!(resp.status(), StatusCode::OK);

    // Collect the 4 emitted Swarm events (Dispatch + Complete for parent and child).
    let mut swarm_events = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline && swarm_events.len() < 4 {
        if let Ok(Ok(StreamEvent::Swarm { event })) =
            tokio::time::timeout(Duration::from_millis(300), events_rx.recv()).await
        {
            swarm_events.push(event);
        }
    }
    assert_eq!(swarm_events.len(), 4);

    let snap: SwarmSnapshotResponse = client
        .get(format!("{daemon_url}/api/v1/swarm/state"))
        .send()
        .await
        .expect("hive state")
        .json()
        .await
        .expect("hive json");
    assert_eq!(snap.orchestrator.name, "dspy-tree");
    assert_eq!(snap.runs.len(), 2);

    let parent = snap
        .runs
        .iter()
        .find(|r| r.request_id == "aaaa000011110000")
        .expect("parent span run");
    assert_eq!(parent.parent_request_id, None);
    assert_eq!(parent.orchestrator, "dspy-tree");
    assert_eq!(parent.agent_name.as_deref(), Some("DSPy.Planner"));
    assert_eq!(parent.phase, SwarmPhase::Done);

    let child = snap
        .runs
        .iter()
        .find(|r| r.request_id == "bbbb000022220000")
        .expect("child span run");
    assert_eq!(child.parent_request_id.as_deref(), Some("aaaa000011110000"));
    assert_eq!(child.orchestrator, "dspy-tree");
    assert_eq!(child.agent_name.as_deref(), Some("DSPy.Worker"));
    assert_eq!(child.node, "node-b");
    assert_eq!(child.phase, SwarmPhase::Error);
    assert_eq!(child.error.as_deref(), Some("compile error"));
}

async fn wait_for_trace_count(
    client: &reqwest::Client,
    daemon_url: &str,
    min_count: usize,
) -> TracesListResponse {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let resp: TracesListResponse = client
            .get(format!("{daemon_url}/api/v1/traces?limit=50"))
            .send()
            .await
            .expect("get traces")
            .error_for_status()
            .expect("200")
            .json()
            .await
            .expect("traces json");
        if resp.spans.len() >= min_count || tokio::time::Instant::now() >= deadline {
            return resp;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

fn mock_reasoning_openai_router() -> Router {
    Router::new()
        .route(
            "/v1/models",
            get(|| async {
                Json(json!({
                    "object": "list",
                    "data": [
                        {
                            "id": "Qwen4-35B-A3B/UD-Q4_K_XL",
                            "loaded": true,
                            "size_gb": 19.5,
                            "vram_gb": 19.5,
                            "context_length": 65536
                        }
                    ]
                }))
            }),
        )
        .route(
            "/v1/chat/completions",
            post(|Json(body): Json<Value>| async move {
                let model = body
                    .get("model")
                    .and_then(Value::as_str)
                    .unwrap_or("qwen4")
                    .to_string();
                let wants_stream = body
                    .get("stream")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if !wants_stream {
                    return Json(json!({
                        "id": "chatcmpl-reason-ns",
                        "object": "chat.completion",
                        "model": model,
                        "choices": [{
                            "index": 0,
                            "message": {
                                "role": "assistant",
                                "reasoning_content": "careful analysis",
                                "content": "final answer"
                            },
                            "finish_reason": "stop"
                        }],
                        "usage": {
                            "prompt_tokens": 15,
                            "completion_tokens": 7,
                            "total_tokens": 22,
                            "completion_tokens_details": { "reasoning_tokens": 3 }
                        }
                    }))
                    .into_response();
                }

                let chunks = vec![
                    Ok::<Bytes, std::io::Error>(Bytes::from(
                        "data: {\"choices\":[{\"index\":0,\"delta\":{\"reasoning_content\":\"stream thought\"}}]}\n\n",
                    )),
                    Ok(Bytes::from(
                        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hello \"}}]}\n\n",
                    )),
                    Ok(Bytes::from(
                        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"world\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":20,\"completion_tokens\":10,\"completion_tokens_details\":{\"reasoning_tokens\":4}}}\n\n",
                    )),
                    Ok(Bytes::from("data: [DONE]\n\n")),
                ];
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .body(Body::from_stream(futures_util::stream::iter(chunks)))
                    .expect("sse response")
            }),
        )
}

#[tokio::test]
async fn changing_anthropic_key_refreshes_discovery_and_permissions_only_for_that_account() {
    let dir = tempfile::tempdir().unwrap();
    let app = Router::new().route("/v1/models", get(|headers: HeaderMap| async move {
        assert_eq!(headers["anthropic-version"], "2023-06-01");
        if headers.get("x-api-key").is_some_and(|v| v == "fixture-new") {
            Json(json!({"data": [{"id": "claude-fixture"}]})).into_response()
        } else {
            (StatusCode::UNAUTHORIZED, "private diagnostic").into_response()
        }
    }));
    let (url, _host) = spawn_axum(app).await;
    let env = "MURMUR_TEST_ANTHROPIC_REFRESH";
    let mut config = AppConfig {
        secrets_env_path: dir.path().join("secrets.env"),
        extra_env_paths: vec![],
        remote_nodes: vec![RemoteNode {
            name: "Claude-Test".into(),
            url: format!("{url}/v1/"),
            ephemeral: true,
            api_key_env: Some(env.into()),
            protocol: RemoteProtocol::Anthropic,
        }],
        ..Default::default()
    };
    config.storage.dynamic_nodes_path = dir.path().join("nodes.json");
    fs::write(&config.secrets_env_path, format!("{env}=fixture-old\n")).unwrap();
    let state = Arc::new(DaemonState::new(config, TelemetryStore::open_in_memory().unwrap(), TelemetryCollector::new()));
    let (daemon, _server) = spawn_axum(build_router(state.clone())).await;
    let probe = || state.remote_prober.probe_all(&state.config, false);
    let first = probe().await;
    assert!(!first[0].online);
    let error = first[0].error.as_deref().unwrap();
    assert!(error.contains("401") && !error.contains("private"));
    state.mark_model_forbidden("claude-test", "claude-fixture");
    state.mark_model_forbidden("other", "claude-fixture");
    let http = reqwest::Client::new();
    let secrets = format!("{daemon}/api/v1/secrets");
    let saved = http.post(&secrets).json(&json!({"env_key":env,"value":"fixture-new"})).send().await.unwrap();
    assert!(saved.status().is_success());
    assert!(!saved.text().await.unwrap().contains("fixture-new"));
    assert!(!state.is_model_forbidden("claude-test", "claude-fixture"));
    assert!(state.is_model_forbidden("other", "claude-fixture"));
    let updated = probe().await;
    assert!(updated[0].online);
    assert_eq!(updated[0].models, ["claude-fixture"]);
    let deleted = http.delete(format!("{secrets}/{env}")).send().await.unwrap();
    assert!(deleted.status().is_success());
    assert!(!probe().await[0].online);
}

#[tokio::test]
async fn providers_endpoint_detects_secret_env_keys_without_leaking_secrets() {
    let dir = tempfile::tempdir().expect("tmp");
    let env_file = dir.path().join(".env");
    let kimi_secret = "sk-kimi-super-secret-do-not-leak";
    let anth_secret = "sk-ant-super-secret-do-not-leak";
    let gem_secret = "dummy-gemini-placeholder-do-not-leak";
    fs::write(
        &env_file,
        format!(
            "KIMI_API_KEY={kimi_secret}\nANTHROPIC_API_KEY={anth_secret}\nGEMINI_API_KEY={gem_secret}\n"
        ),
    )
    .expect("write env");

    let config = AppConfig {
        host: "127.0.0.1".to_string(),
        port: 11435,
        backends: BackendConfig {
            unsloth_url: closed_local_url(),
            llama_server_url: closed_local_url(),
            strata_url: closed_local_url(),
            ollama_url: closed_local_url(),
            ..BackendConfig::default()
        },
        secrets_env_path: env_file,
        remote_nodes: vec![RemoteNode {
            name: "anthropic".to_string(),
            url: "https://api.anthropic.com".to_string(),
            ephemeral: false,
            api_key_env: Some("ANTHROPIC_API_KEY".to_string()),
            protocol: RemoteProtocol::Anthropic,
        }],
        storage: murmur_core::StorageConfig {
            benchmarks_path: dir.path().join("bench.json"),
            dynamic_nodes_path: dir.path().join("nodes.json"),
            coding_evals_path: dir.path().join("evals.jsonl"),
            model_profiles_path: dir.path().join("profiles.json"),
            ..Default::default()
        },
        wake_lock: Some(WakeLockMode::Off),
        ..Default::default()
    };
    let store = TelemetryStore::open_in_memory().expect("sqlite");
    let state = Arc::new(DaemonState::new(config, store, TelemetryCollector::new()));
    let (daemon_url, _d_h) = spawn_axum(build_router(state)).await;

    let client = reqwest::Client::new();
    let raw = client
        .get(format!("{daemon_url}/api/v1/providers"))
        .send()
        .await
        .expect("get providers")
        .error_for_status()
        .expect("200")
        .text()
        .await
        .expect("text");

    assert!(!raw.contains(kimi_secret), "KIMI secret must never leak");
    assert!(!raw.contains(anth_secret), "Anthropic secret must never leak");
    assert!(!raw.contains(gem_secret), "Gemini secret must never leak");

    let resp: ProvidersResponse = serde_json::from_str(&raw).expect("parse ProvidersResponse");
    assert_eq!(resp.gateway_base_url, "http://127.0.0.1:11435");
    assert!(resp.sdk_snippets.len() >= 4);

    let kimi = resp
        .providers
        .iter()
        .find(|p| p.preset.id == "kimi")
        .expect("kimi");
    assert!(kimi.key_detected);
    assert_eq!(kimi.detected_env_key.as_deref(), Some("KIMI_API_KEY"));
    assert!(!kimi.configured);

    let anth = resp
        .providers
        .iter()
        .find(|p| p.preset.id == "anthropic")
        .expect("anthropic");
    assert!(anth.key_detected);
    assert_eq!(anth.detected_env_key.as_deref(), Some("ANTHROPIC_API_KEY"));
    assert!(anth.configured);

    let gem = resp
        .providers
        .iter()
        .find(|p| p.preset.id == "gemini")
        .expect("gemini");
    assert!(gem.key_detected);
    assert_eq!(gem.detected_env_key.as_deref(), Some("GEMINI_API_KEY"));
}

#[tokio::test]
async fn anthropic_messages_endpoint_routes_to_local_openai_json_and_sse_with_swarm_and_traces() {
    let dir = tempfile::tempdir().expect("tmp");
    let (unsloth_url, _u_h) = spawn_axum(mock_reasoning_openai_router()).await;
    let state = build_test_daemon(
        unsloth_url,
        closed_local_url(),
        closed_local_url(),
        dir.path().join("missing.env"),
    );
    let (daemon_url, _d_h) = spawn_axum(build_router(state)).await;
    let client = reqwest::Client::new();

    // 1. Non-streaming POST /v1/messages -> local OpenAI backend
    let ns_resp = client
        .post(format!("{daemon_url}/v1/messages"))
        .header("x-api-key", "local")
        .header("anthropic-version", "2023-06-01")
        .header(MURMUR_HDR_ORCHESTRATOR, "Claude Code")
        .json(&json!({
            "model": "qwen4",
            "max_tokens": 256,
            "system": [{"type": "text", "text": "You are terse."}],
            "messages": [{"role": "user", "content": "Explain KV cache"}]
        }))
        .send()
        .await
        .expect("anthropic ns");
    assert_eq!(ns_resp.status(), StatusCode::OK);
    assert_eq!(
        ns_resp
            .headers()
            .get("x-murmur-backend")
            .and_then(|v| v.to_str().ok()),
        Some("unsloth")
    );
    let ns_json: Value = ns_resp.json().await.expect("ns json");
    assert_eq!(ns_json["type"], "message");
    assert_eq!(ns_json["role"], "assistant");
    assert_eq!(ns_json["stop_reason"], "end_turn");
    assert_eq!(ns_json["usage"]["input_tokens"], 15);
    assert_eq!(ns_json["usage"]["output_tokens"], 7);
    let blocks = ns_json["content"].as_array().expect("content array");
    assert!(
        blocks
            .iter()
            .any(|b| b["type"] == "thinking" && b["thinking"] == "careful analysis")
    );
    assert!(
        blocks
            .iter()
            .any(|b| b["type"] == "text" && b["text"] == "final answer")
    );

    // 2. Streaming POST /v1/messages -> local OpenAI backend (Anthropic SSE)
    let sse_resp = client
        .post(format!("{daemon_url}/v1/messages"))
        .header("x-api-key", "local")
        .header("anthropic-version", "2023-06-01")
        .json(&json!({
            "model": "qwen4",
            "max_tokens": 256,
            "stream": true,
            "messages": [{"role": "user", "content": "Stream a greeting"}]
        }))
        .send()
        .await
        .expect("anthropic sse");
    assert_eq!(sse_resp.status(), StatusCode::OK);
    assert!(
        sse_resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ct| ct.contains("text/event-stream"))
    );
    let sse_text = sse_resp.text().await.expect("sse text");
    assert!(sse_text.contains("event: message_start"), "got: {sse_text}");
    assert!(
        sse_text.contains("event: content_block_start"),
        "got: {sse_text}"
    );
    assert!(
        sse_text.contains("\"type\":\"thinking_delta\"") && sse_text.contains("stream thought"),
        "got: {sse_text}"
    );
    assert!(
        sse_text.contains("\"type\":\"text_delta\"") && sse_text.contains("hello "),
        "got: {sse_text}"
    );
    assert!(
        sse_text.contains("event: content_block_stop"),
        "got: {sse_text}"
    );
    assert!(sse_text.contains("event: message_delta"), "got: {sse_text}");
    assert!(sse_text.contains("event: message_stop"), "got: {sse_text}");

    // 3. Verify Swarm captured both runs with Thinking + Output + Done phase
    let swarm_snap: SwarmSnapshotResponse = client
        .get(format!("{daemon_url}/api/v1/swarm/state"))
        .send()
        .await
        .expect("hive state")
        .json()
        .await
        .expect("hive json");
    assert_eq!(swarm_snap.runs.len(), 2);
    assert!(swarm_snap.runs.iter().all(|r| r.phase == SwarmPhase::Done));
    assert!(
        swarm_snap
            .runs
            .iter()
            .any(|r| r.thinking_preview.contains("stream thought")
                && r.output_preview.contains("hello world"))
    );

    // 4. Verify SQLite Traces persisted both spans
    let traces = wait_for_trace_count(&client, &daemon_url, 2).await;
    assert_eq!(traces.spans.len(), 2);
    let detail: TraceDetailResponse = client
        .get(format!(
            "{daemon_url}/api/v1/traces/{}",
            traces.spans[0].trace_id
        ))
        .send()
        .await
        .expect("trace detail")
        .json()
        .await
        .expect("detail json");
    assert!(!detail.spans.is_empty());
    assert!(detail.spans[0].status_ok);
    assert!(
        detail.spans[0].output_content.contains("hello world")
            || detail.spans[0].output_content.contains("final answer")
    );
}

#[tokio::test]
async fn openai_to_anthropic_remote_and_native_anthropic_passthrough() {
    type CapturedHeaderQuad = (Option<String>, Option<String>, Option<String>, Option<String>);

    #[derive(Default)]
    struct AnthropicMockLog {
        models_headers: Mutex<Vec<CapturedHeaderQuad>>,
        messages_headers: Mutex<Vec<CapturedHeaderQuad>>,
        received_models: Mutex<Vec<String>>,
    }

    let log = Arc::new(AnthropicMockLog::default());
    let log_m = Arc::clone(&log);
    let log_c = Arc::clone(&log);

    let mock_anthropic = Router::new()
        .route(
            "/v1/models",
            get(move |headers: HeaderMap| {
                let log = Arc::clone(&log_m);
                async move {
                    let h = |k: &str| {
                        headers
                            .get(k)
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_string)
                    };
                    log.models_headers.lock().expect("lock").push((
                        h("x-api-key"),
                        h("anthropic-version"),
                        h("authorization"),
                        h("x-murmur-probe"),
                    ));
                    Json(json!({
                        "data": [
                            {"id": "claude-sonnet-4-20250514", "type": "model"}
                        ]
                    }))
                }
            }),
        )
        .route(
            "/v1/messages",
            post(move |headers: HeaderMap, Json(body): Json<Value>| {
                let log = Arc::clone(&log_c);
                async move {
                    let h = |k: &str| {
                        headers
                            .get(k)
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_string)
                    };
                    log.messages_headers.lock().expect("lock").push((
                        h("x-api-key"),
                        h("anthropic-version"),
                        h("authorization"),
                        h("x-murmur-probe"),
                    ));
                    let model = body
                        .get("model")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    log.received_models.lock().expect("lock").push(model.clone());

                    let wants_stream = body
                        .get("stream")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    if !wants_stream {
                        return Json(json!({
                            "id": "msg_upstream_1",
                            "type": "message",
                            "role": "assistant",
                            "model": model,
                            "content": [
                                {"type": "thinking", "thinking": "claude thought"},
                                {"type": "text", "text": "claude reply"}
                            ],
                            "stop_reason": "end_turn",
                            "usage": {"input_tokens": 21, "output_tokens": 9}
                        }))
                        .into_response();
                    }

                    let chunks = vec![
                        Ok::<Bytes, std::io::Error>(Bytes::from(
                            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_s1\",\"type\":\"message\",\"role\":\"assistant\",\"usage\":{\"input_tokens\":30,\"output_tokens\":0}}}\n\n",
                        )),
                        Ok(Bytes::from(
                            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\"}}\n\n",
                        )),
                        Ok(Bytes::from(
                            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"deep thought\"}}\n\n",
                        )),
                        Ok(Bytes::from(
                            "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
                        )),
                        Ok(Bytes::from(
                            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
                        )),
                        Ok(Bytes::from(
                            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"streamed claude\"}}\n\n",
                        )),
                        Ok(Bytes::from(
                            "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
                        )),
                        Ok(Bytes::from(
                            "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":14}}\n\n",
                        )),
                        Ok(Bytes::from(
                            "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
                        )),
                    ];
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "text/event-stream")
                        .body(Body::from_stream(futures_util::stream::iter(chunks)))
                        .expect("anth sse")
                }
            }),
        );

    let (anth_url, _a_h) = spawn_axum(mock_anthropic).await;
    let dir = tempfile::tempdir().expect("tmp");
    let env_file = dir.path().join(".env");
    fs::write(&env_file, "ANTHROPIC_API_KEY=sk-ant-env-secret\n").expect("write env");

    let config = AppConfig {
        backends: BackendConfig {
            unsloth_url: closed_local_url(),
            llama_server_url: closed_local_url(),
            strata_url: closed_local_url(),
            ollama_url: closed_local_url(),
            ..BackendConfig::default()
        },
        secrets_env_path: env_file,
        remote_nodes: vec![RemoteNode {
            name: "anthropic".to_string(),
            url: anth_url,
            ephemeral: false,
            api_key_env: Some("ANTHROPIC_API_KEY".to_string()),
            protocol: RemoteProtocol::Anthropic,
        }],
        storage: murmur_core::StorageConfig {
            benchmarks_path: dir.path().join("bench.json"),
            dynamic_nodes_path: dir.path().join("nodes.json"),
            coding_evals_path: dir.path().join("evals.jsonl"),
            model_profiles_path: dir.path().join("profiles.json"),
            ..Default::default()
        },
        wake_lock: Some(WakeLockMode::Off),
        ..Default::default()
    };
    let store = TelemetryStore::open_in_memory().expect("sqlite");
    let state = Arc::new(DaemonState::new(config, store, TelemetryCollector::new()));
    let (daemon_url, _d_h) = spawn_axum(build_router(state)).await;
    let client = reqwest::Client::new();

    // 1. RemoteNodeProber probes Anthropic with x-api-key + anthropic-version (never Bearer or Probe header)
    let models: ModelsListResponse = client
        .get(format!("{daemon_url}/v1/models"))
        .send()
        .await
        .expect("models")
        .error_for_status()
        .expect("200")
        .json()
        .await
        .expect("json");
    assert!(
        models
            .data
            .iter()
            .any(|m| m.id == "anthropic/claude-sonnet-4-20250514")
    );
    {
        let mh = log.models_headers.lock().expect("lock");
        assert_eq!(mh.len(), 1);
        assert_eq!(mh[0].0.as_deref(), Some("sk-ant-env-secret"));
        assert_eq!(mh[0].1.as_deref(), Some("2023-06-01"));
        assert_eq!(mh[0].2, None, "Anthropic probe must never send Authorization");
        assert_eq!(mh[0].3, None, "Anthropic probe must never send X-Murmur-Probe");
    }

    // 2. Outbound POST /v1/chat/completions -> RemoteProtocol::Anthropic (non-stream)
    let oa_ns = client
        .post(format!("{daemon_url}/v1/chat/completions"))
        .json(&json!({
            "model": "anthropic/claude-sonnet-4-20250514",
            "messages": [
                {"role": "system", "content": "Be brief"},
                {"role": "user", "content": "Hi Claude"}
            ]
        }))
        .send()
        .await
        .expect("oa->anth ns");
    assert_eq!(oa_ns.status(), StatusCode::OK);
    assert_eq!(
        oa_ns
            .headers()
            .get("x-murmur-backend")
            .and_then(|v| v.to_str().ok()),
        Some("remote:anthropic")
    );
    let oa_ns_json: Value = oa_ns.json().await.expect("oa json");
    assert_eq!(oa_ns_json["object"], "chat.completion");
    assert_eq!(oa_ns_json["choices"][0]["message"]["content"], "claude reply");
    assert_eq!(
        oa_ns_json["choices"][0]["message"]["reasoning_content"],
        "claude thought"
    );
    assert_eq!(oa_ns_json["usage"]["prompt_tokens"], 21);
    assert_eq!(oa_ns_json["usage"]["completion_tokens"], 9);

    // 3. Outbound POST /v1/chat/completions -> RemoteProtocol::Anthropic (streaming SSE)
    let oa_sse = client
        .post(format!("{daemon_url}/v1/chat/completions"))
        .json(&json!({
            "model": "anthropic/claude-sonnet-4-20250514",
            "stream": true,
            "messages": [{"role": "user", "content": "Stream Claude"}]
        }))
        .send()
        .await
        .expect("oa->anth sse");
    assert_eq!(oa_sse.status(), StatusCode::OK);
    let oa_sse_text = oa_sse.text().await.expect("sse text");
    assert!(oa_sse_text.contains("\"reasoning_content\":\"deep thought\""));
    assert!(oa_sse_text.contains("\"content\":\"streamed claude\""));
    assert!(oa_sse_text.contains("data: [DONE]"));

    // 4. Native POST /v1/messages with implicit `claude-*` routing + `x-api-key: local` fallback
    let native_sse = client
        .post(format!("{daemon_url}/v1/messages"))
        .header("x-api-key", "local")
        .header("anthropic-version", "2023-06-01")
        .json(&json!({
            "model": "claude-sonnet-4-20250514",
            "max_tokens": 128,
            "stream": true,
            "messages": [{"role": "user", "content": "Native stream"}]
        }))
        .send()
        .await
        .expect("native anth sse");
    assert_eq!(native_sse.status(), StatusCode::OK);
    let native_sse_text = native_sse.text().await.expect("native sse");
    assert!(native_sse_text.contains("thinking_delta"));
    assert!(native_sse_text.contains("streamed claude"));

    // 5. Native POST /v1/messages with explicit BYOK `x-api-key` overrides env fallback
    let byok_ns = client
        .post(format!("{daemon_url}/v1/messages"))
        .header("x-api-key", "sk-ant-byok-override")
        .header("anthropic-version", "2023-06-01")
        .json(&json!({
            "model": "claude-sonnet-4-20250514",
            "max_tokens": 128,
            "messages": [{"role": "user", "content": "BYOK key check"}]
        }))
        .send()
        .await
        .expect("byok anth");
    assert_eq!(byok_ns.status(), StatusCode::OK);

    {
        let hdrs = log.messages_headers.lock().expect("lock");
        assert_eq!(hdrs.len(), 4);
        for (i, (api_key, version, auth, _)) in hdrs.iter().enumerate() {
            assert_eq!(
                version.as_deref(),
                Some("2023-06-01"),
                "call {i} must send anthropic-version"
            );
            assert_eq!(*auth, None, "call {i} must NEVER send Authorization Bearer");
            if i < 3 {
                assert_eq!(api_key.as_deref(), Some("sk-ant-env-secret"));
            } else {
                assert_eq!(api_key.as_deref(), Some("sk-ant-byok-override"));
            }
        }
        let models_seen = log.received_models.lock().expect("lock");
        assert!(
            models_seen
                .iter()
                .all(|m| m == "claude-sonnet-4-20250514")
        );
    }

    // Verify Swarm & SQLite Traces recorded all 4 calls
    let swarm_snap: SwarmSnapshotResponse = client
        .get(format!("{daemon_url}/api/v1/swarm/state"))
        .send()
        .await
        .expect("swarm")
        .json()
        .await
        .expect("hive json");
    assert_eq!(swarm_snap.runs.len(), 4);
    assert!(swarm_snap.runs.iter().all(|r| r.phase == SwarmPhase::Done));
    assert!(
        swarm_snap
            .runs
            .iter()
            .any(|r| r.thinking_preview.contains("deep thought")
                && r.output_preview.contains("streamed claude")
                && r.prompt_tokens == 30
                && r.completion_tokens == 14)
    );

    let traces = wait_for_trace_count(&client, &daemon_url, 4).await;
    assert_eq!(traces.spans.len(), 4);
}

#[tokio::test]
async fn openai_responses_endpoint_json_and_sse_with_swarm_and_traces() {
    let dir = tempfile::tempdir().expect("tmp");
    let (unsloth_url, _u_h) = spawn_axum(mock_reasoning_openai_router()).await;
    let state = build_test_daemon(
        unsloth_url,
        closed_local_url(),
        closed_local_url(),
        dir.path().join("missing.env"),
    );
    let (daemon_url, _d_h) = spawn_axum(build_router(state)).await;
    let client = reqwest::Client::new();

    // 1. Non-stream POST /v1/responses
    let ns_resp = client
        .post(format!("{daemon_url}/v1/responses"))
        .header(MURMUR_HDR_ORCHESTRATOR, "Codex")
        .json(&json!({
            "model": "qwen4",
            "instructions": "Respond concisely.",
            "input": "Summarize the patch.",
            "max_output_tokens": 128
        }))
        .send()
        .await
        .expect("responses ns");
    assert_eq!(ns_resp.status(), StatusCode::OK);
    assert_eq!(
        ns_resp
            .headers()
            .get("x-murmur-backend")
            .and_then(|v| v.to_str().ok()),
        Some("unsloth")
    );
    let ns_json: Value = ns_resp.json().await.expect("ns json");
    assert_eq!(ns_json["object"], "response");
    assert_eq!(ns_json["status"], "completed");
    assert_eq!(ns_json["model"], "qwen4");
    assert_eq!(ns_json["usage"]["input_tokens"], 15);
    assert_eq!(ns_json["usage"]["output_tokens"], 7);
    let output_arr = ns_json["output"].as_array().expect("output array");
    let msg_item = output_arr
        .iter()
        .find(|item| item["type"] == "message")
        .expect("message output item");
    assert_eq!(msg_item["role"], "assistant");
    assert_eq!(msg_item["content"][0]["type"], "output_text");
    assert_eq!(msg_item["content"][0]["text"], "final answer");

    // 2. Streaming POST /v1/responses
    let sse_resp = client
        .post(format!("{daemon_url}/v1/responses"))
        .json(&json!({
            "model": "qwen4",
            "stream": true,
            "input": [{"role": "user", "content": [{"type": "input_text", "text": "Write code"}]}]
        }))
        .send()
        .await
        .expect("responses sse");
    assert_eq!(sse_resp.status(), StatusCode::OK);
    let sse_text = sse_resp.text().await.expect("sse text");
    assert!(
        sse_text.contains("event: response.created"),
        "got: {sse_text}"
    );
    assert!(
        sse_text.contains("event: response.reasoning_summary_text.delta")
            && sse_text.contains("stream thought"),
        "got: {sse_text}"
    );
    assert!(
        sse_text.contains("event: response.output_text.delta") && sse_text.contains("hello "),
        "got: {sse_text}"
    );
    assert!(
        sse_text.contains("event: response.completed"),
        "got: {sse_text}"
    );

    // 3. Swarm + SQLite Traces verified
    let swarm_snap: SwarmSnapshotResponse = client
        .get(format!("{daemon_url}/api/v1/swarm/state"))
        .send()
        .await
        .expect("swarm")
        .json()
        .await
        .expect("hive json");
    assert_eq!(swarm_snap.runs.len(), 2);
    assert!(swarm_snap.runs.iter().all(|r| r.phase == SwarmPhase::Done));

    let traces = wait_for_trace_count(&client, &daemon_url, 2).await;
    assert_eq!(traces.spans.len(), 2);
}

#[tokio::test]
async fn gemini_native_and_openai_compat_routing_json_and_sse() {
    let dir = tempfile::tempdir().expect("tmp");
    let (unsloth_url, _u_h) = spawn_axum(mock_reasoning_openai_router()).await;

    // Mock Gemini OpenAI-compatible server mounted under `/v1beta/openai/*`
    let oa_compat_hits = Arc::new(Mutex::new(Vec::<String>::new()));
    let oa_compat_hits_c = Arc::clone(&oa_compat_hits);
    let mock_gemini_oa = Router::new()
        .route(
            "/v1beta/openai/models",
            get(|| async {
                Json(json!({
                    "object": "list",
                    "data": [
                        {"id": "models/gemini-2.5-flash", "object": "model"}
                    ]
                }))
            }),
        )
        .route(
            "/v1beta/openai/chat/completions",
            post(move |Json(body): Json<Value>| {
                let hits = Arc::clone(&oa_compat_hits_c);
                async move {
                    let m = body
                        .get("model")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    hits.lock().expect("lock").push(m.clone());
                    Json(json!({
                        "id": "chatcmpl-gem-oa",
                        "object": "chat.completion",
                        "model": m,
                        "choices": [{
                            "index": 0,
                            "message": {"role": "assistant", "content": "from gemini openai compat"},
                            "finish_reason": "stop"
                        }],
                        "usage": {"prompt_tokens": 5, "completion_tokens": 4}
                    }))
                }
            }),
        );
    let (gem_oa_root, _goa_h) = spawn_axum(mock_gemini_oa).await;

    // Mock Native Gemini server mounted at `/v1beta/models` and `/v1beta/models/{*action}`
    let gem_native_keys = Arc::new(Mutex::new(Vec::<(String, Option<String>, Option<String>)>::new()));
    let gem_keys_m = Arc::clone(&gem_native_keys);
    let gem_keys_p = Arc::clone(&gem_native_keys);
    let mock_gemini_native = Router::new()
        .route(
            "/v1beta/models",
            get(move |headers: HeaderMap| {
                let keys = Arc::clone(&gem_keys_m);
                async move {
                    keys.lock().expect("lock").push((
                        "GET /v1beta/models".to_string(),
                        headers
                            .get("x-goog-api-key")
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_string),
                        headers
                            .get(header::AUTHORIZATION)
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_string),
                    ));
                    Json(json!({
                        "models": [
                            {"name": "models/gemini-2.5-pro"}
                        ]
                    }))
                }
            }),
        )
        .route(
            "/v1beta/models/{*action}",
            post(
                move |axum::extract::Path(action): axum::extract::Path<String>,
                      uri: axum::extract::OriginalUri,
                      headers: HeaderMap| {
                    let keys = Arc::clone(&gem_keys_p);
                    async move {
                        let tag = match uri.query() {
                            Some(q) => format!("POST /v1beta/models/{action}?{q}"),
                            None => format!("POST /v1beta/models/{action}"),
                        };
                        keys.lock().expect("lock").push((
                            tag,
                            headers
                                .get("x-goog-api-key")
                                .and_then(|v| v.to_str().ok())
                                .map(str::to_string),
                            headers
                                .get(header::AUTHORIZATION)
                                .and_then(|v| v.to_str().ok())
                                .map(str::to_string),
                        ));
                        if action.ends_with(":streamGenerateContent") {
                            let chunks = vec![
                                Ok::<Bytes, std::io::Error>(Bytes::from(
                                    "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"gem thought\",\"thought\":true}]},\"index\":0}]}\n\n",
                                )),
                                Ok(Bytes::from(
                                    "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"gem answer\"}]},\"finishReason\":\"STOP\",\"index\":0}],\"usageMetadata\":{\"promptTokenCount\":11,\"candidatesTokenCount\":6,\"thoughtsTokenCount\":2,\"totalTokenCount\":17}}\n\n",
                                )),
                            ];
                            return Response::builder()
                                .status(StatusCode::OK)
                                .header(header::CONTENT_TYPE, "text/event-stream")
                                .body(Body::from_stream(futures_util::stream::iter(chunks)))
                                .expect("gem sse");
                        }
                        Json(json!({
                            "candidates": [{
                                "content": {
                                    "role": "model",
                                    "parts": [
                                        {"text": "native gem reply"}
                                    ]
                                },
                                "finishReason": "STOP",
                                "index": 0
                            }],
                            "usageMetadata": {
                                "promptTokenCount": 9,
                                "candidatesTokenCount": 3,
                                "totalTokenCount": 12
                            }
                        }))
                        .into_response()
                    }
                },
            ),
        );
    let (gem_native_url, _gn_h) = spawn_axum(mock_gemini_native).await;

    let env_file = dir.path().join(".env");
    fs::write(&env_file, "GEMINI_API_KEY=dummy-test-gemini-key\n").expect("write env");

    let config = AppConfig {
        backends: BackendConfig {
            unsloth_url,
            llama_server_url: closed_local_url(),
            strata_url: closed_local_url(),
            ollama_url: closed_local_url(),
            ..BackendConfig::default()
        },
        custom_aliases: sample_test_aliases(),
        secrets_env_path: env_file,
        remote_nodes: vec![
            RemoteNode {
                name: "gemini-oa".to_string(),
                url: format!("{gem_oa_root}/v1beta/openai"),
                ephemeral: false,
                api_key_env: Some("GEMINI_API_KEY".to_string()),
                protocol: RemoteProtocol::OpenAi,
            },
            RemoteNode {
                name: "gemini-native".to_string(),
                url: gem_native_url,
                ephemeral: false,
                api_key_env: Some("GEMINI_API_KEY".to_string()),
                protocol: RemoteProtocol::Gemini,
            },
        ],
        storage: murmur_core::StorageConfig {
            benchmarks_path: dir.path().join("bench.json"),
            dynamic_nodes_path: dir.path().join("nodes.json"),
            coding_evals_path: dir.path().join("evals.jsonl"),
            model_profiles_path: dir.path().join("profiles.json"),
            ..Default::default()
        },
        wake_lock: Some(WakeLockMode::Off),
        ..Default::default()
    };
    let store = TelemetryStore::open_in_memory().expect("sqlite");
    let state = Arc::new(DaemonState::new(config, store, TelemetryCollector::new()));
    let (daemon_url, _d_h) = spawn_axum(build_router(state)).await;
    let client = reqwest::Client::new();

    // 1. GET /v1/models probes BOTH `/v1beta/openai/models` and native `/v1beta/models`, stripping `models/` prefix
    let models: ModelsListResponse = client
        .get(format!("{daemon_url}/v1/models"))
        .send()
        .await
        .expect("models")
        .error_for_status()
        .expect("200")
        .json()
        .await
        .expect("json");
    assert!(
        models
            .data
            .iter()
            .any(|m| m.id == "gemini-oa/gemini-2.5-flash"),
        "expected models/ stripped from OpenAI-compat Gemini probe: {:?}",
        models.data.iter().map(|m| &m.id).collect::<Vec<_>>()
    );
    assert!(
        models
            .data
            .iter()
            .any(|m| m.id == "gemini-native/gemini-2.5-pro"),
        "expected models/ stripped from native Gemini probe"
    );

    // 2. POST /v1/chat/completions -> Gemini OpenAI-compat `/v1beta/openai/chat/completions`
    let compat_resp = client
        .post(format!("{daemon_url}/v1/chat/completions"))
        .json(&json!({
            "model": "gemini-oa/gemini-2.5-flash",
            "messages": [{"role": "user", "content": "Hello compat"}]
        }))
        .send()
        .await
        .expect("compat chat");
    assert_eq!(compat_resp.status(), StatusCode::OK);
    let compat_json: Value = compat_resp.json().await.expect("compat json");
    assert_eq!(
        compat_json["choices"][0]["message"]["content"],
        "from gemini openai compat"
    );
    assert_eq!(
        *oa_compat_hits.lock().expect("lock"),
        vec!["gemini-2.5-flash".to_string()]
    );

    // 3. POST /v1beta/models/qwen4:generateContent -> local Unsloth backend
    let loc_gem = client
        .post(format!("{daemon_url}/v1beta/models/qwen4:generateContent"))
        .json(&json!({
            "systemInstruction": {"parts": [{"text": "Be concise"}]},
            "contents": [{"role": "user", "parts": [{"text": "Say hi"}]}]
        }))
        .send()
        .await
        .expect("local gemini ns");
    assert_eq!(loc_gem.status(), StatusCode::OK);
    let loc_gem_json: Value = loc_gem.json().await.expect("json");
    assert_eq!(loc_gem_json["candidates"][0]["content"]["role"], "model");
    assert_eq!(loc_gem_json["candidates"][0]["finishReason"], "STOP");
    assert_eq!(loc_gem_json["usageMetadata"]["promptTokenCount"], 15);
    let parts = loc_gem_json["candidates"][0]["content"]["parts"]
        .as_array()
        .expect("parts");
    assert!(
        parts
            .iter()
            .any(|p| p["text"] == "careful analysis" && p["thought"] == true)
    );
    assert!(parts.iter().any(|p| p["text"] == "final answer"));

    // 4. POST /v1beta/models/qwen4:streamGenerateContent?alt=sse -> local Unsloth backend
    let loc_gem_sse = client
        .post(format!(
            "{daemon_url}/v1beta/models/qwen4:streamGenerateContent?alt=sse"
        ))
        .json(&json!({
            "contents": [{"role": "user", "parts": [{"text": "Stream hi"}]}]
        }))
        .send()
        .await
        .expect("local gemini sse");
    assert_eq!(loc_gem_sse.status(), StatusCode::OK);
    let loc_gem_sse_text = loc_gem_sse.text().await.expect("sse text");
    assert!(
        loc_gem_sse_text.contains("\"thought\":true")
            && loc_gem_sse_text.contains("stream thought"),
        "got: {loc_gem_sse_text}"
    );
    assert!(
        loc_gem_sse_text.contains("\"text\":\"hello \"")
            && loc_gem_sse_text.contains("\"finishReason\":\"STOP\""),
        "got: {loc_gem_sse_text}"
    );

    // 5. Outbound POST /v1/chat/completions -> RemoteProtocol::Gemini
    let oa_to_gem = client
        .post(format!("{daemon_url}/v1/chat/completions"))
        .json(&json!({
            "model": "gemini-native/gemini-2.5-pro",
            "messages": [{"role": "user", "content": "Outbound gemini"}]
        }))
        .send()
        .await
        .expect("oa->gem");
    assert_eq!(oa_to_gem.status(), StatusCode::OK);
    let oa_to_gem_json: Value = oa_to_gem.json().await.expect("json");
    assert_eq!(
        oa_to_gem_json["choices"][0]["message"]["content"],
        "native gem reply"
    );

    // 6. Native Gemini passthrough POST /v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse
    let nat_gem_sse = client
        .post(format!(
            "{daemon_url}/v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse"
        ))
        .json(&json!({
            "contents": [{"role": "user", "parts": [{"text": "Native stream"}]}]
        }))
        .send()
        .await
        .expect("native gem sse");
    assert_eq!(nat_gem_sse.status(), StatusCode::OK);
    let nat_gem_text = nat_gem_sse.text().await.expect("text");
    assert!(nat_gem_text.contains("gem thought"));
    assert!(nat_gem_text.contains("gem answer"));

    {
        let keys = gem_native_keys.lock().expect("lock");
        assert!(keys.len() >= 3);
        for (tag, goog_key, auth) in keys.iter() {
            assert_eq!(
                goog_key.as_deref(),
                Some("dummy-test-gemini-key"),
                "{tag} must send x-goog-api-key"
            );
            assert_eq!(
                *auth, None,
                "{tag} must NEVER send Authorization Bearer"
            );
        }
        assert!(
            keys.iter()
                .any(|(tag, _, _)| tag == "POST /v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse"),
            "expected ?alt=sse preserved on native Gemini stream: {keys:?}"
        );
    }

    // Verify Swarm & SQLite Traces captured Gemini thoughts + outputs
    let swarm_snap: SwarmSnapshotResponse = client
        .get(format!("{daemon_url}/api/v1/swarm/state"))
        .send()
        .await
        .expect("swarm")
        .json()
        .await
        .expect("hive json");
    assert!(
        swarm_snap
            .runs
            .iter()
            .any(|r| r.thinking_preview.contains("gem thought")
                && r.output_preview.contains("gem answer")
                && r.prompt_tokens == 11
                && r.completion_tokens == 6
                && r.reasoning_tokens == 2)
    );

    let traces = wait_for_trace_count(&client, &daemon_url, 5).await;
    assert!(traces.spans.len() >= 5);
}

#[tokio::test]
async fn mcp_server_hooks_secrets_engines_and_csrf_guard_end_to_end() {
    let dir = tempfile::tempdir().expect("tmp");
    let secrets_path = dir.path().join("secrets.env");
    let (mock_url, _m_h) = spawn_axum(mock_reasoning_openai_router()).await;

    let config = AppConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        backends: BackendConfig {
            ollama_url: closed_local_url(),
            lmstudio_url: mock_url,
            llama_server_url: closed_local_url(),
            vllm_url: closed_local_url(),
            sglang_url: closed_local_url(),
            mlx_url: closed_local_url(),
            unsloth_url: closed_local_url(),
            strata_url: closed_local_url(),
        },
        secrets_env_path: secrets_path.clone(),
        wake_lock: Some(WakeLockMode::Off),
        storage: murmur_core::StorageConfig {
            db_path: std::path::PathBuf::from(":memory:"),
            benchmarks_path: dir.path().join("bench.json"),
            dynamic_nodes_path: dir.path().join("nodes.json"),
            coding_evals_path: dir.path().join("evals.jsonl"),
            model_profiles_path: dir.path().join("profiles.json"),
            ..Default::default()
        },
        ..Default::default()
    };
    let store = TelemetryStore::open_in_memory().expect("sqlite");
    let state = Arc::new(DaemonState::new(config, store, TelemetryCollector::new()));
    let (daemon_url, _d_h) = spawn_axum(build_router(Arc::clone(&state))).await;
    let client = reqwest::Client::new();

    // 1. GET /api/v1/engines returns all 8 engines with LM Studio online + official install_url
    let engines: Vec<murmur_core::LocalEngineStatus> = client
        .get(format!("{daemon_url}/api/v1/engines?force=true"))
        .send()
        .await
        .expect("engines")
        .error_for_status()
        .expect("200")
        .json()
        .await
        .expect("json");
    assert_eq!(engines.len(), 8);
    assert!(engines.iter().any(|e| e.id == "lmstudio" && e.online));
    assert!(engines.iter().all(|e| e.install_url.starts_with("https://")));

    // 2. POST /api/v1/secrets saves 0600 secret & GET returns ONLY key names (never raw value!)
    let secret_val = "sk-nous-secret-never-echo-1234";
    let save_resp = client
        .post(format!("{daemon_url}/api/v1/secrets"))
        .json(&json!({ "env_key": "NOUS_API_KEY", "value": secret_val }))
        .send()
        .await
        .expect("save secret");
    assert_eq!(save_resp.status(), StatusCode::OK);

    let list_body = client
        .get(format!("{daemon_url}/api/v1/secrets"))
        .send()
        .await
        .expect("list secrets")
        .text()
        .await
        .expect("text");
    assert!(list_body.contains("NOUS_API_KEY"));
    assert!(!list_body.contains(secret_val), "raw secret must NEVER leak");

    // 3. Cross-origin browser Origin header is BLOCKED with 403 Forbidden (CSRF guard)
    let csrf_resp = client
        .post(format!("{daemon_url}/api/v1/secrets"))
        .header("Origin", "https://evil.example.com")
        .json(&json!({ "env_key": "EVIL_KEY", "value": "nope" }))
        .send()
        .await
        .expect("csrf check");
    assert_eq!(csrf_resp.status(), StatusCode::FORBIDDEN);

    // 4. DELETE /api/v1/secrets/NOUS_API_KEY removes it cleanly
    let del_resp = client
        .delete(format!("{daemon_url}/api/v1/secrets/NOUS_API_KEY"))
        .send()
        .await
        .expect("del secret");
    assert_eq!(del_resp.status(), StatusCode::OK);

    // 5. MCP Streamable HTTP: GET /mcp, initialize, tools/list, list_fleet, report_status
    let mcp_info: Value = client
        .get(format!("{daemon_url}/mcp"))
        .send()
        .await
        .expect("mcp get")
        .error_for_status()
        .expect("200")
        .json()
        .await
        .expect("json");
    assert_eq!(mcp_info["name"], "murmur");

    let init_resp: Value = client
        .post(format!("{daemon_url}/mcp"))
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "clientInfo": { "name": "Cursor" } }
        }))
        .send()
        .await
        .expect("mcp init")
        .json()
        .await
        .expect("json");
    assert_eq!(init_resp["result"]["serverInfo"]["name"], "murmur");

    let list_tools: Value = client
        .post(format!("{daemon_url}/mcp"))
        .json(&json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} }))
        .send()
        .await
        .expect("tools/list")
        .json()
        .await
        .expect("json");
    let tools_arr = list_tools["result"]["tools"].as_array().unwrap();
    assert_eq!(tools_arr.len(), 12);
    let tool_names: Vec<&str> = tools_arr
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    for expected in [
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
    ] {
        assert!(tool_names.contains(&expected), "missing MCP tool {expected}");
    }

    let fleet_res: Value = client
        .post(format!("{daemon_url}/mcp"))
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": { "name": "list_fleet", "arguments": { "online_only": true } }
        }))
        .send()
        .await
        .expect("list_fleet")
        .json()
        .await
        .expect("json");
    let fleet_txt = fleet_res["result"]["content"][0]["text"].as_str().unwrap();
    assert!(fleet_txt.contains("lmstudio"));

    // 6. Lifecycle hooks for BOTH Antigravity & Claude Code populate Multi-Core orchestrators + subagents!
    let agy_resp = client
        .post(format!("{daemon_url}/api/v1/hooks/antigravity"))
        .json(&json!({
            "hookEventName": "PreToolUse",
            "conversationId": "conv-a",
            "lastUserInput": "Build Murmur",
            "toolCall": {
                "id": "sub-1",
                "name": "invoke_subagent",
                "args": { "Role": "Security Auditor", "Prompt": "Audit CSRF guards" }
            }
        }))
        .send()
        .await
        .expect("agy hook");
    assert_eq!(agy_resp.status(), StatusCode::OK);
    assert_eq!(agy_resp.json::<Value>().await.unwrap(), json!({}));

    let cc_resp = client
        .post(format!("{daemon_url}/api/v1/hooks/claude-code"))
        .json(&json!({
            "hook_event_name": "SubagentStart",
            "session_id": "cc-s1",
            "agent_id": "cc-1",
            "agent_type": "Explore",
            "prompt": "Map endpoints",
            "model": "claude-sonnet-4"
        }))
        .send()
        .await
        .expect("cc hook");
    assert_eq!(cc_resp.status(), StatusCode::OK);

    let swarm_state: SwarmSnapshotResponse = client
        .get(format!("{daemon_url}/api/v1/swarm/state"))
        .send()
        .await
        .expect("swarm state")
        .json()
        .await
        .expect("json");
    assert!(
        swarm_state.orchestrators.iter().any(|o| o.name == "Antigravity"),
        "Antigravity Core must be tracked"
    );
    assert!(
        swarm_state.orchestrators.iter().any(|o| o.name == "Claude Code"),
        "Claude Code Core must be tracked simultaneously for Multi-Core"
    );
    assert!(
        swarm_state.runs.iter().any(|r| r.request_id == "agy-sub-sub-1"),
        "Antigravity subagent must appear in runs"
    );
    assert!(
        swarm_state.runs.iter().any(|r| r.request_id == "cc-sub-cc-1"),
        "Claude Code subagent must appear in runs"
    );

    // 7. Live remote node hot-reload: POST /api/v1/providers/nodes + DELETE + CSRF guard
    let node_csrf = client
        .post(format!("{daemon_url}/api/v1/providers/nodes"))
        .header("Origin", "https://attacker.example")
        .json(&json!({
            "name": "nous",
            "url": "https://inference-api.nousresearch.com/v1",
            "ephemeral": true,
            "api_key_env": "NOUS_API_KEY",
            "protocol": "openai"
        }))
        .send()
        .await
        .expect("node csrf");
    assert_eq!(node_csrf.status(), StatusCode::FORBIDDEN);

    let add_node = client
        .post(format!("{daemon_url}/api/v1/providers/nodes"))
        .json(&json!({
            "name": "custom-lab",
            "url": "https://inference-api.nousresearch.com/v1",
            "ephemeral": true,
            "api_key_env": "NOUS_API_KEY",
            "protocol": "openai"
        }))
        .send()
        .await
        .expect("add node");
    assert_eq!(add_node.status(), StatusCode::OK);
    assert!(
        state
            .effective_config()
            .remote_nodes
            .iter()
            .any(|n| n.name == "custom-lab"),
        "newly added remote node must be immediately active in DaemonState"
    );

    let del_node = client
        .delete(format!("{daemon_url}/api/v1/providers/nodes/custom-lab"))
        .send()
        .await
        .expect("del node");
    assert_eq!(del_node.status(), StatusCode::OK);
    assert!(
        !state
            .effective_config()
            .remote_nodes
            .iter()
            .any(|n| n.name == "custom-lab"),
        "removed remote node must be immediately evicted from DaemonState"
    );
}

#[tokio::test]
async fn remote_proxy_overrides_caller_user_agent_with_gateway_header() {
    use axum::http::HeaderMap as AxumHeaderMap;

    let captured_ua = Arc::new(std::sync::Mutex::new(String::new()));
    let cap_clone = Arc::clone(&captured_ua);

    let mock_cloud = Router::new().route(
        "/v1/chat/completions",
        axum::routing::post(move |headers: AxumHeaderMap| {
            let cap = Arc::clone(&cap_clone);
            async move {
                let ua = headers
                    .get(axum::http::header::USER_AGENT)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                *cap.lock().expect("lock") = ua.clone();
                if ua.to_ascii_lowercase().contains("python")
                    || ua.to_ascii_lowercase().contains("urllib")
                    || !ua.starts_with("murmur-gateway/")
                {
                    return (StatusCode::FORBIDDEN, "error code: 1010").into_response();
                }
                Json(json!({
                    "id": "chatcmpl-ua-ok",
                    "object": "chat.completion",
                    "model": "k3.1-pro",
                    "choices": [{
                        "index": 0,
                        "message": {"role": "assistant", "content": "OK"},
                        "finish_reason": "stop"
                    }],
                    "usage": {"prompt_tokens": 5, "completion_tokens": 1, "total_tokens": 6}
                }))
                .into_response()
            }
        }),
    );
    let (mock_url, _mock_h) = spawn_axum(mock_cloud).await;

    let dir = tempfile::tempdir().expect("tmp");
    let config = AppConfig {
        host: "127.0.0.1".to_string(),
        port: 11435,
        backends: BackendConfig {
            unsloth_url: closed_local_url(),
            llama_server_url: closed_local_url(),
            strata_url: closed_local_url(),
            ollama_url: closed_local_url(),
            ..BackendConfig::default()
        },
        remote_nodes: vec![RemoteNode {
            name: "kimi".to_string(),
            url: format!("{mock_url}/v1"),
            ephemeral: true,
            api_key_env: None,
            protocol: RemoteProtocol::OpenAi,
        }],
        storage: murmur_core::StorageConfig {
            benchmarks_path: dir.path().join("bench.json"),
            dynamic_nodes_path: dir.path().join("nodes.json"),
            coding_evals_path: dir.path().join("evals.jsonl"),
            model_profiles_path: dir.path().join("profiles.json"),
            ..Default::default()
        },
        wake_lock: Some(WakeLockMode::Off),
        ..Default::default()
    };
    let store = TelemetryStore::open_in_memory().expect("sqlite");
    let state = Arc::new(DaemonState::new(config, store, TelemetryCollector::new()));
    let (daemon_url, _d_h) = spawn_axum(build_router(state)).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{daemon_url}/v1/chat/completions"))
        .header(reqwest::header::USER_AGENT, "Python-urllib/3.12")
        .json(&json!({
            "model": "kimi/k3.1-pro",
            "messages": [{"role": "user", "content": "ping"}],
            "max_tokens": 4
        }))
        .send()
        .await
        .expect("proxy request");

    assert_eq!(resp.status(), StatusCode::OK);
    let upstream_ua = captured_ua.lock().expect("lock").clone();
    assert!(
        upstream_ua.starts_with("murmur-gateway/"),
        "expected clean murmur-gateway UA upstream, got '{upstream_ua}'"
    );
    assert!(
        !upstream_ua.contains("Python-urllib"),
        "caller Python-urllib UA must never leak upstream"
    );
}

#[tokio::test]
async fn remote_http_peer_sanitizes_non_ascii_murmur_headers_without_502() {
    let captured_headers: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let cap_clone = Arc::clone(&captured_headers);
    let mock_peer = Router::new().route(
        "/v1/chat/completions",
        post(move |headers: HeaderMap, Json(_body): Json<Value>| {
            let cap = Arc::clone(&cap_clone);
            async move {
                let mut recorded = cap.lock().expect("lock");
                for (name, val) in &headers {
                    if name.as_str().starts_with("x-murmur-") {
                        recorded.push((
                            name.as_str().to_string(),
                            val.to_str().unwrap_or("<non-ascii>").to_string(),
                        ));
                    }
                }
                Json(json!({
                    "id": "chatcmpl-peer-ok",
                    "object": "chat.completion",
                    "model": "Ornith-1.5-35B-A3B",
                    "choices": [{
                        "index": 0,
                        "message": {"role": "assistant", "content": "peer ok"},
                        "finish_reason": "stop"
                    }],
                    "usage": {"prompt_tokens": 5, "completion_tokens": 2, "total_tokens": 7}
                }))
                .into_response()
            }
        }),
    );
    let (mock_url, _mock_h) = spawn_axum(mock_peer).await;

    let dir = tempfile::tempdir().expect("tmp");
    let config = AppConfig {
        host: "127.0.0.1".to_string(),
        port: 11435,
        backends: BackendConfig {
            unsloth_url: closed_local_url(),
            llama_server_url: closed_local_url(),
            strata_url: closed_local_url(),
            ollama_url: closed_local_url(),
            ..BackendConfig::default()
        },
        remote_nodes: vec![RemoteNode {
            name: "NYX".to_string(),
            url: format!("{mock_url}/v1"),
            ephemeral: false,
            api_key_env: None,
            protocol: RemoteProtocol::OpenAi,
        }],
        storage: murmur_core::StorageConfig {
            benchmarks_path: dir.path().join("bench.json"),
            dynamic_nodes_path: dir.path().join("nodes.json"),
            coding_evals_path: dir.path().join("evals.jsonl"),
            model_profiles_path: dir.path().join("profiles.json"),
            ..Default::default()
        },
        wake_lock: Some(WakeLockMode::Off),
        ..Default::default()
    };
    let store = TelemetryStore::open_in_memory().expect("sqlite");
    let state = Arc::new(DaemonState::new(config, store, TelemetryCollector::new()));
    // Seed an active workspace Core containing UTF-8 middle dot `·` (`Antigravity · FuzzerLLM`)
    // so smart correlation assigns it to the outgoing peer request!
    state.record_swarm_event(SwarmEvent::OrchestratorPulse {
        ts_ms: 0,
        orchestrator: "Antigravity · FuzzerLLM".to_string(),
        goal: Some("Fix 🚀 parser — retry → step 2…".to_string()),
        status: "active".to_string(),
        active_task: Some("local-coder".to_string()),
        detail: None,
        session_id: Some("sess-fuzz".to_string()),
    });
    let (daemon_url, _d_h) = spawn_axum(build_router(state)).await;

    // Send raw non-ASCII UTF-8 bytes in x-murmur-goal / x-murmur-reason alongside an
    // unattributed Python-urllib client that correlates to `Antigravity · FuzzerLLM`!
    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{daemon_url}/v1/chat/completions"))
        .header(reqwest::header::USER_AGENT, "Python-urllib/3.12")
        .header(
            MURMUR_HDR_GOAL,
            reqwest::header::HeaderValue::from_bytes("Fix 🚀 “bug” — retry → step 2…".as_bytes())
                .expect("raw utf8 header bytes"),
        )
        .header(
            MURMUR_HDR_REASON,
            reqwest::header::HeaderValue::from_bytes("route · NYX → Ornith".as_bytes())
                .expect("raw utf8 reason bytes"),
        )
        .json(&json!({
            "model": "NYX/Ornith-1.5-35B-A3B",
            "messages": [{"role": "user", "content": "Fix fuzzer_llm/harness.py"}],
            "max_tokens": 8
        }))
        .send()
        .await
        .expect("proxy to http peer");

    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "proxying to http:// peer NYX with UTF-8 middle dot / goal must NEVER fail with 502 builder error"
    );

    let forwarded = captured_headers.lock().expect("lock").clone();
    let orch = forwarded
        .iter()
        .find(|(k, _)| k == MURMUR_HDR_ORCHESTRATOR)
        .map(|(_, v)| v.as_str());
    assert_eq!(orch, Some("Antigravity - FuzzerLLM"));
    let goal = forwarded
        .iter()
        .find(|(k, _)| k == MURMUR_HDR_GOAL)
        .map(|(_, v)| v.as_str());
    assert_eq!(goal, Some("Fix \"bug\" - retry -> step 2..."));
    for (k, v) in &forwarded {
        assert!(
            v.bytes().all(|b| (0x20..=0x7E).contains(&b)),
            "forwarded header {k} must be strictly printable ASCII, got '{v}'"
        );
    }
}

#[tokio::test]
async fn multi_project_hooks_and_murmur_run_preserve_single_core_and_bounded_tasks() {
    let mock_ollama = Router::new()
        .route(
            "/api/tags",
            get(|| async {
                Json(json!({
                    "models": [
                        { "name": "qwen3:14b", "size": 9_000_000_000u64 }
                    ]
                }))
            }),
        )
        .route(
            "/api/ps",
            get(|| async {
                Json(json!({
                    "models": [
                        { "name": "qwen3:14b", "size": 9_000_000_000u64, "size_vram": 8_500_000_000u64 }
                    ]
                }))
            }),
        )
        .route(
            "/v1/chat/completions",
            post(|Json(body): Json<Value>| async move {
                let model = body
                    .get("model")
                    .and_then(Value::as_str)
                    .unwrap_or("qwen3:14b")
                    .to_string();
                Json(json!({
                    "id": "chatcmpl-fuzzer-ok",
                    "object": "chat.completion",
                    "model": model,
                    "choices": [{
                        "index": 0,
                        "message": {"role": "assistant", "content": "done"},
                        "finish_reason": "stop"
                    }],
                    "usage": {"prompt_tokens": 10, "completion_tokens": 2, "total_tokens": 12}
                }))
            }),
        );
    let (ollama_url, _o_h) = spawn_axum(mock_ollama).await;

    let dir = tempfile::tempdir().expect("tmp");
    let config = AppConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        backends: BackendConfig {
            unsloth_url: closed_local_url(),
            llama_server_url: closed_local_url(),
            strata_url: closed_local_url(),
            ollama_url,
            ..BackendConfig::default()
        },
        storage: murmur_core::StorageConfig {
            benchmarks_path: dir.path().join("bench.json"),
            dynamic_nodes_path: dir.path().join("nodes.json"),
            coding_evals_path: dir.path().join("evals.jsonl"),
            model_profiles_path: dir.path().join("profiles.json"),
            ..Default::default()
        },
        wake_lock: Some(WakeLockMode::Off),
        ..Default::default()
    };
    let store = TelemetryStore::open_in_memory().expect("sqlite");
    let state = Arc::new(DaemonState::new(config, store, TelemetryCollector::new()));
    let (daemon_url, _d_h) = spawn_axum(build_router(state)).await;
    let client = reqwest::Client::new();

    // 1. POST confirmed schedule results for Local-AI-Dash creating 2 standing crons
    for (id, remote, name, cron, prompt) in [
        ("cron-log", "conv-dash/task-1", "Log Scanner (5m)", "*/5 * * * *", "Log Scanner (5m): scan logs"),
        ("cron-fix", "conv-dash/task-2", "Issue Fixer (20m)", "*/20 * * * *", "Issue Fixer (20m): fix issues"),
    ] {
        let mut payload = json!({
            "hookEventName": "PreToolUse",
            "conversationId": "conv-dash",
            "workspace": "/home/mario/Work/Local-AI-Dash",
            "toolCall": {
                "id": id,
                "name": "schedule",
                "args": {
                    "CronExpression": cron,
                    "IsDaemon": true,
                    "Prompt": prompt,
                    "Name": name
                }
            }
        });
        for event in ["PreToolUse", "PostToolUse"] {
            if event == "PostToolUse" {
                payload["hookEventName"] = json!(event);
                payload["result"] = json!(format!("Created schedule {remote}"));
            }
            let resp = client
                .post(format!("{daemon_url}/api/v1/hooks/antigravity"))
                .json(&payload)
                .send()
                .await
                .expect("schedule hook");
            assert_eq!(resp.status(), StatusCode::OK);
        }
    }

    // 2. POST PreInvocation for FuzzerLLM waking Antigravity · FuzzerLLM
    let pre_inv = client
        .post(format!("{daemon_url}/api/v1/hooks/antigravity"))
        .json(&json!({
            "hookEventName": "PreInvocation",
            "conversationId": "conv-fuzzer",
            "workspace": "/home/mario/Work/FuzzerLLM",
            "lastUserInput": "Run fuzzing campaign"
        }))
        .send()
        .await
        .expect("pre invocation");
    assert_eq!(pre_inv.status(), StatusCode::OK);

    // 3. POST 6 PreToolUse(run_command) calls for FuzzerLLM running `murmur run ...`
    for i in 0..6 {
        let resp = client
            .post(format!("{daemon_url}/api/v1/hooks/antigravity"))
            .json(&json!({
                "hookEventName": "PreToolUse",
                "conversationId": "conv-fuzzer",
                "workspace": "/home/mario/Work/FuzzerLLM",
                "toolCall": {
                    "id": format!("murmur-cmd-{i}"),
                    "name": "run_command",
                    "args": {
                        "CommandLine": format!("murmur run --workspace /home/mario/Work/FuzzerLLM \"step {i}\""),
                        "toolSummary": format!("Murmur run {i}"),
                        "WaitMsBeforeAsync": 500
                    }
                }
            }))
            .send()
            .await
            .expect("murmur run hook");
        assert_eq!(resp.status(), StatusCode::OK);
    }

    // Verify ZERO ext-cmd-* tasks created for `murmur run`
    let state_after_murmur: SwarmSnapshotResponse = client
        .get(format!("{daemon_url}/api/v1/swarm/state"))
        .send()
        .await
        .expect("swarm state")
        .json()
        .await
        .expect("json");
    let ext_cmds_after_murmur: Vec<_> = state_after_murmur
        .runs
        .iter()
        .filter(|r| r.request_id.starts_with("ext-cmd-"))
        .collect();
    assert!(
        ext_cmds_after_murmur.is_empty(),
        "expected zero ext-cmd-* tasks for `murmur run`, got: {:?}",
        ext_cmds_after_murmur
            .iter()
            .map(|r| &r.request_id)
            .collect::<Vec<_>>()
    );

    // 4. POST a real /v1/chat/completions with X-Murmur-Orchestrator: murmur-daemon
    //    and X-Murmur-Workspace: /home/mario/Work/FuzzerLLM
    let chat_resp = client
        .post(format!("{daemon_url}/v1/chat/completions"))
        .header(MURMUR_HDR_ORCHESTRATOR, "murmur-daemon")
        .header("x-murmur-workspace", "/home/mario/Work/FuzzerLLM")
        .json(&json!({
            "model": "qwen3:14b",
            "messages": [{"role": "user", "content": "ping"}],
            "max_tokens": 8
        }))
        .send()
        .await
        .expect("chat completion");
    assert_eq!(chat_resp.status(), StatusCode::OK);

    let state_after_chat: SwarmSnapshotResponse = client
        .get(format!("{daemon_url}/api/v1/swarm/state"))
        .send()
        .await
        .expect("swarm state")
        .json()
        .await
        .expect("json");
    let core_names: Vec<&str> = state_after_chat
        .orchestrators
        .iter()
        .map(|o| o.name.as_str())
        .collect();
    assert!(
        core_names.contains(&"Antigravity · Local-AI-Dash"),
        "expected Antigravity · Local-AI-Dash in {core_names:?}"
    );
    assert!(
        core_names.contains(&"Antigravity · FuzzerLLM"),
        "expected Antigravity · FuzzerLLM in {core_names:?}"
    );
    assert!(
        !core_names.iter().any(|n| n.contains("murmur-daemon")),
        "must NOT create duplicate murmur-daemon core, got {core_names:?}"
    );
    assert_eq!(
        state_after_chat.orchestrators.len(),
        2,
        "expected exactly 2 orchestrator cores, got {core_names:?}"
    );
    let llm_run = state_after_chat
        .runs
        .iter()
        .find(|r| r.model == "qwen3:14b")
        .expect("expected LLM run for qwen3:14b");
    assert_eq!(
        llm_run.orchestrator,
        "Antigravity · FuzzerLLM",
        "LLM run must anchor to Antigravity · FuzzerLLM"
    );

    // 5. POST 6 real non-Murmur background shell PreToolUse + PostToolUse calls for FuzzerLLM
    for i in 0..6 {
        let cmd_id = format!("bg-sh-{i}");
        let pre = client
            .post(format!("{daemon_url}/api/v1/hooks/antigravity"))
            .json(&json!({
                "hookEventName": "PreToolUse",
                "conversationId": "conv-fuzzer",
                "workspace": "/home/mario/Work/FuzzerLLM",
                "toolCall": {
                    "id": cmd_id,
                    "name": "run_command",
                    "args": {
                        "CommandLine": format!("python3 fuzz_worker_{i}.py"),
                        "toolSummary": format!("Fuzz worker {i}"),
                        "WaitMsBeforeAsync": 500
                    }
                }
            }))
            .send()
            .await
            .expect("pre bg shell");
        assert_eq!(pre.status(), StatusCode::OK);

        let post = client
            .post(format!("{daemon_url}/api/v1/hooks/antigravity"))
            .json(&json!({
                "hookEventName": "PostToolUse",
                "conversationId": "conv-fuzzer",
                "workspace": "/home/mario/Work/FuzzerLLM",
                "toolCall": {
                    "id": cmd_id,
                    "name": "run_command",
                    "args": {
                        "CommandLine": format!("python3 fuzz_worker_{i}.py"),
                        "toolSummary": format!("Fuzz worker {i}"),
                        "WaitMsBeforeAsync": 500
                    }
                },
                "toolResponse": {
                    "output": format!("Command is still running in background (task-{i})")
                }
            }))
            .send()
            .await
            .expect("post bg shell");
        assert_eq!(post.status(), StatusCode::OK);
    }

    let state_after_bg: SwarmSnapshotResponse = client
        .get(format!("{daemon_url}/api/v1/swarm/state"))
        .send()
        .await
        .expect("swarm state")
        .json()
        .await
        .expect("json");
    let running_ext_cmds = state_after_bg
        .runs
        .iter()
        .filter(|r| {
            r.request_id.starts_with("ext-cmd-")
                && !matches!(r.phase, SwarmPhase::Done | SwarmPhase::Error)
        })
        .count();
    assert!(
        running_ext_cmds <= 4,
        "expected active ext-cmd-* count <= 4, got {running_ext_cmds}"
    );

    // 6. POST Stop with fullyIdle: true for FuzzerLLM
    let stop_resp = client
        .post(format!("{daemon_url}/api/v1/hooks/antigravity"))
        .json(&json!({
            "hookEventName": "Stop",
            "conversationId": "conv-fuzzer",
            "workspace": "/home/mario/Work/FuzzerLLM",
            "fullyIdle": true
        }))
        .send()
        .await
        .expect("stop hook");
    assert_eq!(stop_resp.status(), StatusCode::OK);

    let final_state: SwarmSnapshotResponse = client
        .get(format!("{daemon_url}/api/v1/swarm/state"))
        .send()
        .await
        .expect("final swarm state")
        .json()
        .await
        .expect("json");
    for r in final_state
        .runs
        .iter()
        .filter(|r| r.request_id.starts_with("ext-cmd-"))
    {
        assert!(
            matches!(r.phase, SwarmPhase::Done | SwarmPhase::Error),
            "expected ext-cmd-* {} to be Done/Error after Stop(fullyIdle), got {:?}",
            r.request_id,
            r.phase
        );
    }
    let standing_crons: Vec<_> = final_state
        .tasks
        .iter()
        .filter(|t| !t.id.starts_with("ext-cmd-"))
        .collect();
    assert_eq!(
        standing_crons.len(),
        2,
        "expected Local-AI-Dash's 2 standing crons to remain, got {:?}",
        standing_crons.iter().map(|t| &t.name).collect::<Vec<_>>()
    );
    for t in &standing_crons {
        assert_eq!(
            t.orchestrator,
            "Antigravity · Local-AI-Dash",
            "standing cron {} must stay anchored to Antigravity · Local-AI-Dash",
            t.name
        );
        assert_eq!(
            t.state,
            murmur_core::TaskOrbState::Armed,
            "standing cron {} must remain Armed",
            t.name
        );
    }
}

#[tokio::test]
async fn google_colab_one_paste_connect_saves_secret_probes_and_updates_status() {
    // Mock authenticated Colab OpenAI endpoint requiring Bearer auth.
    let expected_key = "ColabTestBearerKey987654";
    let expected_auth = format!("Bearer {expected_key}");
    let auth_header_expect = expected_auth.clone();
    let mock_colab = Router::new().route(
        "/v1/models",
        get(move |headers: axum::http::HeaderMap| {
            let want = auth_header_expect.clone();
            async move {
                let got = headers
                    .get(axum::http::header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                if got == want {
                    (
                        StatusCode::OK,
                        Json(json!({
                            "object": "list",
                            "data": [{"id": "Qwen3.8-27B-Coder390", "object": "model"}]
                        })),
                    )
                } else {
                    (
                        StatusCode::UNAUTHORIZED,
                        Json(json!({"error": "missing or invalid api key"})),
                    )
                }
            }
        }),
    );
    let (colab_url, _colab_task) = spawn_axum(mock_colab).await;

    let tmp = tempfile::tempdir().unwrap();
    let mut cfg = AppConfig {
        secrets_env_path: tmp.path().join("secrets.env"),
        ..Default::default()
    };
    cfg.storage.dynamic_nodes_path = tmp.path().join("nodes.json");
    let cfg_path = tmp.path().join("config.toml");
    let store = TelemetryStore::open_in_memory().unwrap();
    let state = Arc::new(
        DaemonState::new(cfg, store, TelemetryCollector::new()).with_config_path(cfg_path.clone()),
    );
    let (daemon_url, _daemon_task) = spawn_axum(build_router(state)).await;
    let client = reqwest::Client::new();

    // Connect using our 1-line `murmur-colab://` URI.
    let uri = format!("murmur-colab://{colab_url}/v1#{expected_key}");
    let resp: murmur_core::ColabConnectResponse = client
        .post(format!("{daemon_url}/api/v1/google/colab/connect"))
        .json(&murmur_core::ColabConnectRequest {
            input: uri,
            node_name: None,
        })
        .send()
        .await
        .expect("connect colab")
        .error_for_status()
        .expect("200")
        .json()
        .await
        .expect("json");
    assert!(resp.ok);
    assert!(resp.key_saved);
    assert!(resp.online);
    assert_eq!(resp.node, "colab");
    assert_eq!(resp.models, vec!["Qwen3.8-27B-Coder390".to_string()]);
    assert!(
        !resp.message.contains(expected_key),
        "response message must never echo raw API key"
    );

    // Verify /api/v1/google/status now reports Colab online with the live model name.
    let status: murmur_core::GoogleCloudStatusResponse = client
        .get(format!("{daemon_url}/api/v1/google/status"))
        .send()
        .await
        .expect("google status")
        .error_for_status()
        .expect("200")
        .json()
        .await
        .expect("json");
    assert!(status.colab_local_online);
    assert_eq!(
        status.colab_models,
        vec!["Qwen3.8-27B-Coder390".to_string()]
    );
    assert!(
        status.colab_presets.len() >= 10,
        "google status should include curated 2026 Colab presets"
    );

    // Verify /api/v1/google/colab/presets exposes modern 2026 coding models (never Qwen2.5-Coder)
    let presets_resp: murmur_core::ColabPresetsResponse = client
        .get(format!("{daemon_url}/api/v1/google/colab/presets"))
        .send()
        .await
        .expect("colab presets")
        .error_for_status()
        .expect("200")
        .json()
        .await
        .expect("json");
    assert!(presets_resp.install_cmd.contains("google-colab-cli"));
    assert!(presets_resp.auth_cmd.contains("colaboratory"));
    assert!(presets_resp.presets.iter().all(|p| !p.label.to_ascii_lowercase().contains("qwen2.5")));

    // Verify /api/v1/google/colab/launch rejects invalid GPU arguments with 400
    let bad_launch = client
        .post(format!("{daemon_url}/api/v1/google/colab/launch"))
        .json(&murmur_core::ColabLaunchRequest {
            gpu: "BAD_GPU;whoami".to_string(),
            model: "auto".to_string(),
            engine: "auto".to_string(),
            tunnel: "ssh".to_string(),
            session: None,
            node_name: None,
            high_mem: false,
        })
        .send()
        .await
        .expect("bad launch");
    assert_eq!(bad_launch.status(), StatusCode::BAD_REQUEST);

    // Verify /api/v1/google/colab/stop rejects invalid session names with 400
    let bad_stop = client
        .post(format!("{daemon_url}/api/v1/google/colab/stop"))
        .json(&murmur_core::ColabStopRequest {
            session: Some("bad session;rm".to_string()),
        })
        .send()
        .await
        .expect("bad stop");
    assert_eq!(bad_stop.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn a_provider_is_removed_only_if_the_settings_file_can_be_changed() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("config.toml");
    let mine = "# mine\nport = 11435\n";
    std::fs::write(&path, mine).unwrap();
    let mut cfg = AppConfig::default();
    cfg.storage.dynamic_nodes_path = tmp.path().join("nodes.json");
    let store = TelemetryStore::open_in_memory().unwrap();
    let state = Arc::new(
        DaemonState::new(cfg, store, TelemetryCollector::new()).with_config_path(path.clone()),
    );
    let (daemon_url, _task) = spawn_axum(build_router(Arc::clone(&state))).await;
    let nodes = format!("{daemon_url}/api/v1/providers/nodes");
    let client = reqwest::Client::new();
    let listed = || state.effective_config().remote_nodes.iter().any(|n| n.name == "laptop");
    let node = json!({ "name": "laptop", "url": "http://127.0.0.1:9" });
    assert_eq!(client.post(&nodes).json(&node).send().await.unwrap().status(), StatusCode::OK);
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(listed() && saved.starts_with(mine) && saved.contains("laptop"));

    let remove = || client.delete(format!("{nodes}/laptop")).send();
    std::fs::write(&path, "port = = 1").unwrap();
    let failed = remove().await.unwrap();
    assert_eq!(failed.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(failed.json::<Value>().await.unwrap()["ok"], false);
    assert!(listed(), "a failed removal must not look done");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "port = = 1");

    std::fs::write(&path, &saved).unwrap();
    for removed in [true, false] {
        let done = remove().await.unwrap();
        assert_eq!(done.status(), StatusCode::OK);
        assert_eq!(done.json::<Value>().await.unwrap()["removed"], removed);
        assert!(!listed());
    }
    assert_eq!(std::fs::read_to_string(&path).unwrap(), mine);
}

fn shell_task_args(marker: &std::path::Path) -> Value {
    json!({
        "name": "guard-check",
        "trigger_kind": "one_shot",
        "action_kind": "shell",
        "command": format!("touch '{}'", marker.display()),
        "delay_secs": 86_400
    })
}

async fn call_mcp_tool(
    client: &reqwest::Client,
    daemon_url: &str,
    origin: Option<&str>,
    tool: &str,
    arguments: Value,
) -> (StatusCode, Value) {
    let mut req = client.post(format!("{daemon_url}/mcp")).json(&json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": { "name": tool, "arguments": arguments }
    }));
    if let Some(origin) = origin {
        req = req.header(header::ORIGIN, origin);
    }
    let resp = req.send().await.expect("mcp call");
    let status = resp.status();
    (status, resp.json().await.expect("mcp json"))
}

#[tokio::test]
async fn mcp_and_admin_endpoints_reject_cross_origin_requests() {
    let dir = tempfile::tempdir().expect("tmp");
    let marker = dir.path().join("marker");
    let state = build_test_daemon(
        closed_local_url(),
        closed_local_url(),
        closed_local_url(),
        dir.path().join("secrets.env"),
    );
    let (daemon_url, _d_h) = spawn_axum(build_router(Arc::clone(&state))).await;
    let client = reqwest::Client::new();

    for origin in [
        "https://evil.example",
        "http://localhost.evil.example",
        "http://127.0.0.1.evil.example",
        "null",
    ] {
        let (status, _) = call_mcp_tool(
            &client,
            &daemon_url,
            Some(origin),
            "schedule_task",
            shell_task_args(&marker),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "/mcp must reject {origin}");

        let rest = client
            .post(format!("{daemon_url}/api/v1/tasks"))
            .header(header::ORIGIN, origin)
            .json(&shell_task_args(&marker))
            .send()
            .await
            .expect("rest call");
        assert_eq!(
            rest.status(),
            StatusCode::FORBIDDEN,
            "/api/v1/tasks must reject {origin}"
        );
    }
    assert!(state.list_all_tasks().is_empty(), "no task may be created");

    // MCP clients send no Origin; local web tools send a loopback one.
    for origin in [None, Some("http://localhost:3000")] {
        let (status, body) = call_mcp_tool(
            &client,
            &daemon_url,
            origin,
            "schedule_task",
            shell_task_args(&marker),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["result"]["isError"], false, "{body}");
    }
    assert_eq!(state.list_all_tasks().len(), 2);
}

#[tokio::test]
async fn mcp_limits_remote_peers_to_tools_without_local_side_effects() {
    let dir = tempfile::tempdir().expect("tmp");
    let marker = dir.path().join("marker");
    let state = build_test_daemon(
        closed_local_url(),
        closed_local_url(),
        closed_local_url(),
        dir.path().join("secrets.env"),
    );
    // Present every request as coming from another machine on the network.
    let peer = std::net::SocketAddr::from(([192, 168, 1, 50], 40_000));
    let app = build_router(Arc::clone(&state))
        .layer(axum::Extension(axum::extract::ConnectInfo(peer)));
    let (daemon_url, _d_h) = spawn_axum(app).await;
    let client = reqwest::Client::new();

    for tool in [
        "schedule_task",
        "manage_scheduled_task",
        "orchestrate_file",
        "orchestrate_batch",
        "orchestrate_jobs",
        "orchestrator_mode",
        "profile_model",
    ] {
        let (status, body) =
            call_mcp_tool(&client, &daemon_url, None, tool, shell_task_args(&marker)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["result"]["isError"], true, "{tool}: {body}");
        let text = body["result"]["content"][0]["text"].as_str().unwrap_or("");
        assert!(text.contains("restricted to loopback"), "{tool}: {text}");
    }
    assert!(state.list_all_tasks().is_empty(), "no task may be created");

    // delegate is allowed, but not with a command to run on this machine.
    let task = json!({ "prompt": "hi", "verify_cmd": format!("touch {}", marker.display()) });
    for (tool, args) in [
        ("delegate", task.clone()),
        ("delegate_parallel", json!({ "tasks": [{ "prompt": "hi" }, task] })),
    ] {
        let (_, body) = call_mcp_tool(&client, &daemon_url, None, tool, args).await;
        assert_eq!(body["result"]["isError"], true, "{tool}: {body}");
        let text = body["result"]["content"][0]["text"].as_str().unwrap_or("");
        assert!(text.contains("verify_cmd is restricted to loopback"), "{tool}: {text}");
    }
    assert!(!marker.exists(), "no command may run");

    for tool in ["list_fleet", "route_task"] {
        let (_, body) = call_mcp_tool(&client, &daemon_url, None, tool, json!({})).await;
        assert_ne!(body["result"]["isError"], true, "{tool}: {body}");
    }
}

#[tokio::test]
async fn browser_guard_covers_gateway_traces_and_stream() {
    let dir = tempfile::tempdir().expect("tmp");
    let base = build_test_daemon(
        closed_local_url(),
        closed_local_url(),
        closed_local_url(),
        dir.path().join("secrets.env"),
    );
    let mut config = base.config.clone();
    config.allowed_origins = vec!["https://chat.example.com".to_string()];
    let store = TelemetryStore::open_in_memory().expect("sqlite");
    let state = Arc::new(DaemonState::new(config, store, TelemetryCollector::new()));
    let (daemon_url, _d_h) = spawn_axum(build_router(state)).await;
    let client = reqwest::Client::new();

    let get = |path: &str, name: header::HeaderName, value: &str| {
        let req = client.get(format!("{daemon_url}{path}")).header(name, value);
        async move { req.send().await.expect("get") }
    };

    for path in ["/v1/models", "/api/v1/traces", "/api/v1/traces/export", "/api/v1/snapshot"] {
        let evil = get(path, header::ORIGIN, "https://evil.example").await;
        assert_eq!(evil.status(), StatusCode::FORBIDDEN, "{path}");
        assert!(evil.headers().get(header::ACCESS_CONTROL_ALLOW_ORIGIN).is_none());

        let rebound = get(path, header::HOST, "evil.example:11435").await;
        assert_eq!(rebound.status(), StatusCode::FORBIDDEN, "rebinding {path}");

        for origin in ["http://localhost:3000", "https://chat.example.com"] {
            let ok = get(path, header::ORIGIN, origin).await;
            assert_eq!(ok.status(), StatusCode::OK, "{path} from {origin}");
            assert_eq!(ok.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN], origin);
        }
        let plain = client.get(format!("{daemon_url}{path}")).send().await.expect("get");
        assert_eq!(plain.status(), StatusCode::OK, "{path} without Origin");
    }

    // A form or text/plain POST needs no preflight, so the request itself must be refused.
    let prompt = client
        .post(format!("{daemon_url}/v1/chat/completions"))
        .header(header::ORIGIN, "https://evil.example")
        .header(header::CONTENT_TYPE, "text/plain")
        .body(r#"{"model":"x","messages":[]}"#)
        .send()
        .await
        .expect("post");
    assert_eq!(prompt.status(), StatusCode::FORBIDDEN);

    let preflight = |origin: &'static str| {
        client
            .request(reqwest::Method::OPTIONS, format!("{daemon_url}/v1/chat/completions"))
            .header(header::ORIGIN, origin)
            .header(header::ACCESS_CONTROL_REQUEST_METHOD, "POST")
            .header(header::ACCESS_CONTROL_REQUEST_HEADERS, "authorization,content-type")
            .send()
    };
    assert_eq!(
        preflight("https://evil.example").await.expect("preflight").status(),
        StatusCode::FORBIDDEN
    );
    let allowed = preflight("https://chat.example.com").await.expect("preflight");
    assert_eq!(allowed.status(), StatusCode::OK);
    assert_eq!(
        allowed.headers()[header::ACCESS_CONTROL_ALLOW_HEADERS],
        "authorization,content-type"
    );

    // An allowed site may use the gateway but not the localhost-only tools.
    let (status, _) = call_mcp_tool(
        &client,
        &daemon_url,
        Some("https://chat.example.com"),
        "list_fleet",
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let ws_url = format!("{}/api/v1/stream", daemon_url.replacen("http", "ws", 1));
    let connect = |origin: Option<&'static str>| {
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;
        let mut req = ws_url.as_str().into_client_request().expect("ws request");
        if let Some(origin) = origin {
            req.headers_mut().insert("origin", origin.parse().expect("origin"));
        }
        connect_async(req)
    };
    assert!(connect(Some("https://evil.example")).await.is_err());
    assert!(connect(Some("https://chat.example.com")).await.is_ok());
    assert!(connect(None).await.is_ok());
}

#[tokio::test]
async fn mcp_background_orchestrate_live_remote_node_and_no_think_translation() {
    use axum::body::Body;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let dir = tempfile::tempdir().expect("tmp");
    let workspace = dir.path().join("ws");
    // Keep the worker inside this fixture even when the temp directory is in a checkout.
    std::fs::create_dir_all(workspace.join(".git")).expect("ws dir");

    let captured_bodies: Arc<std::sync::Mutex<Vec<Value>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let captured_for_mock = Arc::clone(&captured_bodies);
    let call_count = Arc::new(AtomicUsize::new(0));
    let call_count_mock = Arc::clone(&call_count);

    // Mock Ollama-like remote node serving /v1/models and streaming /v1/chat/completions.
    let mock_app = axum::Router::new()
        .route(
            "/v1/models",
            axum::routing::get(|| async {
                axum::Json(json!({
                    "object": "list",
                    "data": [
                        { "id": "coder-390" },
                        { "id": "forbidden-403" },
                        { "id": "runaway-thinker" },
                        { "id": "patch-worker" },
                        { "id": "stub-worker" },
                        { "id": "refusal-worker" },
                        { "id": "broken-verify-worker" },
                        { "id": "slice-worker" },
                        { "id": "length-trunc-worker" }
                    ]
                }))
            }),
        )
        .route(
            "/v1/chat/completions",
            axum::routing::post(move |axum::Json(body): axum::Json<Value>| {
                let captured = Arc::clone(&captured_for_mock);
                let count = Arc::clone(&call_count_mock);
                async move {
                    count.fetch_add(1, Ordering::SeqCst);
                    let model = body["model"].as_str().unwrap_or("").to_string();
                    let req_max_tokens = body["max_tokens"].as_u64().unwrap_or(4096);
                    captured.lock().unwrap().push(body);

                    if model == "length-trunc-worker" {
                        let sse = if req_max_tokens <= 4096 {
                            concat!(
                                "data: {\"choices\":[{\"delta\":{\"content\":\"```rust\\npub fn incomplete(\"},\"finish_reason\":\"length\"}]}\n\n",
                                "data: [DONE]\n\n"
                            )
                        } else {
                            concat!(
                                "data: {\"choices\":[{\"delta\":{\"content\":\"```rust\\npub fn complete() -> u32 { 77 }\\n```\"},\"finish_reason\":\"stop\"}]}\n\n",
                                "data: [DONE]\n\n"
                            )
                        };
                        return axum::response::Response::builder()
                            .status(StatusCode::OK)
                            .header(header::CONTENT_TYPE, "text/event-stream")
                            .body(Body::from(sse))
                            .unwrap();
                    }

                    if model == "slice-worker" {
                        let sse = concat!(
                            "data: {\"choices\":[{\"delta\":{\"content\":\"```python\\ndef func_0250(value: int) -> int:\\n    return value + 25000\\n```\"}}]}\n\n",
                            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":30,\"completion_tokens\":14}}\n\n",
                            "data: [DONE]\n\n"
                        );
                        return axum::response::Response::builder()
                            .status(StatusCode::OK)
                            .header(header::CONTENT_TYPE, "text/event-stream")
                            .body(Body::from(sse))
                            .unwrap();
                    }

                    if model == "refusal-worker" {
                        let sse = concat!(
                            "data: {\"choices\":[{\"delta\":{\"content\":\"I cannot complete this request. The file content provided is truncated.\"}}]}\n\n",
                            "data: [DONE]\n\n"
                        );
                        return axum::response::Response::builder()
                            .status(StatusCode::OK)
                            .header(header::CONTENT_TYPE, "text/event-stream")
                            .body(Body::from(sse))
                            .unwrap();
                    }
                    if model == "broken-verify-worker" {
                        let sse = concat!(
                            "data: {\"choices\":[{\"delta\":{\"content\":\"```rust\\npub fn broken() { 999 }\\n```\"}}]}\n\n",
                            "data: [DONE]\n\n"
                        );
                        return axum::response::Response::builder()
                            .status(StatusCode::OK)
                            .header(header::CONTENT_TYPE, "text/event-stream")
                            .body(Body::from(sse))
                            .unwrap();
                    }

                    if model == "forbidden-403" {
                        return (
                            StatusCode::FORBIDDEN,
                            axum::Json(json!({"error":{"message":"tier does not allow model"}})),
                        )
                            .into_response();
                    }
                    if model == "runaway-thinker" {
                        let chunk = format!(
                            "data: {{\"choices\":[{{\"delta\":{{\"reasoning_content\":\"{}\"}}}}]}}\n\n",
                            "r".repeat(12_000)
                        );
                        return axum::response::Response::builder()
                            .status(StatusCode::OK)
                            .header(header::CONTENT_TYPE, "text/event-stream")
                            .body(Body::from(format!("{chunk}data: [DONE]\n\n")))
                            .unwrap();
                    }
                    if model == "patch-worker" {
                        let sse = concat!(
                            "data: {\"choices\":[{\"delta\":{\"content\":\"<<<<<<< SEARCH\\ndef f5(): return 5\\n=======\\ndef f5(): return 555\\n>>>>>>> REPLACE\"}}]}\n\n",
                            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":15,\"completion_tokens\":10}}\n\n",
                            "data: [DONE]\n\n"
                        );
                        return axum::response::Response::builder()
                            .status(StatusCode::OK)
                            .header(header::CONTENT_TYPE, "text/event-stream")
                            .body(Body::from(sse))
                            .unwrap();
                    }
                    if model == "stub-worker" {
                        let sse = concat!(
                            "data: {\"choices\":[{\"delta\":{\"content\":\"```python\\ndef f0(): return 0\\n# ... existing body unchanged ...\\n```\"}}]}\n\n",
                            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":15,\"completion_tokens\":10}}\n\n",
                            "data: [DONE]\n\n"
                        );
                        return axum::response::Response::builder()
                            .status(StatusCode::OK)
                            .header(header::CONTENT_TYPE, "text/event-stream")
                            .body(Body::from(sse))
                            .unwrap();
                    }
                    let sse = concat!(
                        "data: {\"choices\":[{\"delta\":{\"content\":\"```rust\\npub fn answer() -> u32 { 42 }\\n```\"}}]}\n\n",
                        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":20,\"completion_tokens\":12}}\n\n",
                        "data: [DONE]\n\n"
                    );
                    axum::response::Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "text/event-stream")
                        .body(Body::from(sse))
                        .unwrap()
                }
            }),
        );

    let (mock_url, _mock_h) = spawn_axum(mock_app).await;

    let base = build_test_daemon(
        closed_local_url(),
        closed_local_url(),
        closed_local_url(),
        dir.path().join("secrets.env"),
    );
    let mut cfg = base.config.clone();
    // Bind daemon to an ephemeral port and update cfg.port so loopback worker calls hit it!
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind daemon");
    let addr = listener.local_addr().expect("local addr");
    cfg.port = addr.port();
    let store = TelemetryStore::open_in_memory().expect("sqlite");
    let state = Arc::new(DaemonState::new(cfg, store, TelemetryCollector::new()));

    // Register remote node dynamically AFTER DaemonState::new (reproduces runtime-added 3090ti/colab!).
    state.upsert_remote_node(murmur_core::RemoteNode {
        name: "dyn-gpu".to_string(),
        url: format!("{mock_url}/v1"),
        ephemeral: true,
        api_key_env: None,
        protocol: murmur_core::RemoteProtocol::OpenAi,
    });

    let app = build_router(Arc::clone(&state));
    let _daemon_h = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let daemon_url = format!("http://{addr}");
    let client = reqwest::Client::new();

    // 1. Verify dynamically added remote node is immediately visible to route_task!
    let (st, route_body) = call_mcp_tool(
        &client,
        &daemon_url,
        None,
        "route_task",
        json!({ "task_type": "code", "routing_scope": "local_only" }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let route_txt = route_body["result"]["content"][0]["text"].as_str().unwrap();
    let route_json: Value = serde_json::from_str(route_txt).unwrap();
    let cands = route_json["candidates"].as_array().unwrap();
    assert!(
        cands.iter().any(|c| c["node"] == "dyn-gpu" && c["asked_model"] == "dyn-gpu/coder-390"),
        "dynamically added remote node must appear in route_task: {route_json}"
    );

    // 2. Spawn background orchestrate_file targeting dyn-gpu/coder-390 with no_think=true
    let (st, spawn_body) = call_mcp_tool(
        &client,
        &daemon_url,
        None,
        "orchestrate_file",
        json!({
            "workspace": workspace.to_string_lossy(),
            "target": "src/answer.rs",
            "spec": "Return 42",
            "model": "dyn-gpu/coder-390",
            "no_think": true,
            "background": true,
            "retries": 1
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let spawn_txt = spawn_body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(!spawn_txt.contains("\n  "), "MCP replies must be compact JSON");
    let spawn_json: Value = serde_json::from_str(spawn_txt).unwrap();
    assert_eq!(spawn_json["background"], true);
    let job_id = spawn_json["job_id"].as_str().unwrap().to_string();

    // 3. Await via orchestrate_jobs(action="wait", wait_mode="all")
    let (st, wait_body) = call_mcp_tool(
        &client,
        &daemon_url,
        None,
        "orchestrate_jobs",
        json!({
            "action": "wait",
            "job_ids": [job_id],
            "wait_mode": "all",
            "timeout_secs": 15
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let wait_json: Value =
        serde_json::from_str(wait_body["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(wait_json["completed_count"], 1, "{wait_json}");
    assert_eq!(wait_json["running_count"], 0);
    assert!(
        wait_json["jobs"][0].get("result").is_none(),
        "compact wait must omit full result blob"
    );
    assert!(wait_json["jobs"][0]["lines_written"].as_u64().unwrap_or(0) > 0);
    let written = std::fs::read_to_string(workspace.join("src/answer.rs")).expect("file written");
    assert!(written.contains("pub fn answer() -> u32 { 42 }"));

    // Confirm single-job status defaults to full (non-compact) result blob
    let (_, status_body) = call_mcp_tool(
        &client,
        &daemon_url,
        None,
        "orchestrate_jobs",
        json!({ "action": "status", "job_id": wait_json["jobs"][0]["job_id"] }),
    )
    .await;
    let status_json: Value =
        serde_json::from_str(status_body["result"]["content"][0]["text"].as_str().unwrap())
            .unwrap();
    assert!(status_json["jobs"][0]["result"].is_object());

    // Confirm non-standard top-level "no_think" was stripped before forwarding upstream!
    {
        let bodies = captured_bodies.lock().unwrap();
        let last = bodies.last().expect("upstream request captured");
        assert!(last.get("no_think").is_none(), "no_think must be stripped upstream");
        assert_eq!(last["chat_template_kwargs"]["enable_thinking"], false);
    }

    // 4. Verify HTTP 403 fails fast after 1 attempt, caches forbidden model, and does not pollute coding_evals
    let before_403 = call_count.load(Ordering::SeqCst);
    let (_, err_403_body) = call_mcp_tool(
        &client,
        &daemon_url,
        None,
        "orchestrate_file",
        json!({
            "workspace": workspace.to_string_lossy(),
            "target": "src/err403.rs",
            "spec": "Fail fast on 403",
            "model": "dyn-gpu/forbidden-403",
            "retries": 3
        }),
    )
    .await;
    let err_403_json: Value =
        serde_json::from_str(err_403_body["result"]["content"][0]["text"].as_str().unwrap())
            .unwrap();
    assert_eq!(err_403_json["ok"], false);
    assert_eq!(err_403_json["attempts"], 1, "403 must fail fast without retries");
    assert_eq!(call_count.load(Ordering::SeqCst) - before_403, 1);
    assert!(state.is_model_forbidden("dyn-gpu", "forbidden-403"));
    let evals_after_403 = state.coding_evals_response();
    assert!(
        evals_after_403
            .summaries
            .iter()
            .all(|s| !s.model_id.contains("forbidden-403")),
        "403 permission errors must not pollute coding_evals"
    );

    // 5. Verify runaway reasoning with no_think=true tries 1 thinking fallback then blacklists (2 attempts, not 4!)
    let before_think = call_count.load(Ordering::SeqCst);
    let (_, think_body) = call_mcp_tool(
        &client,
        &daemon_url,
        None,
        "orchestrate_file",
        json!({
            "workspace": workspace.to_string_lossy(),
            "target": "src/think.rs",
            "spec": "Abort runaway thinking",
            "model": "dyn-gpu/runaway-thinker",
            "no_think": true,
            "retries": 3
        }),
    )
    .await;
    let think_json: Value =
        serde_json::from_str(think_body["result"]["content"][0]["text"].as_str().unwrap())
            .unwrap();
    assert_eq!(think_json["ok"], false);
    assert_eq!(
        think_json["attempts"], 2,
        "no_think runaway should try 1 thinking fallback then stop"
    );
    assert!(
        think_json["error"]
            .as_str()
            .unwrap_or("")
            .contains("runaway reasoning"),
        "{think_json}"
    );
    assert_eq!(call_count.load(Ordering::SeqCst) - before_think, 2);

    // 6. Verify edit_mode='patch', destructive stub-overwrite refusal, post_write_cmd, and batch_verify_cmd
    let big_file = workspace.join("src/big.py");
    let big_content = (0..130)
        .map(|i| format!("def f{i}(): return {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(&big_file, &big_content).expect("write big.py");

    // 6a. Stub worker must be refused BEFORE overwriting big.py!
    let (_, stub_body) = call_mcp_tool(
        &client,
        &daemon_url,
        None,
        "orchestrate_file",
        json!({
            "workspace": workspace.to_string_lossy(),
            "target": "src/big.py",
            "spec": "Update f0",
            "model": "dyn-gpu/stub-worker",
            "retries": 0
        }),
    )
    .await;
    let stub_json: Value =
        serde_json::from_str(stub_body["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(stub_json["ok"], false);
    assert!(
        stub_json["error"]
            .as_str()
            .unwrap_or("")
            .contains("refused destructive"),
        "{stub_json}"
    );
    assert_eq!(
        std::fs::read_to_string(&big_file).unwrap(),
        big_content,
        "original file must stay intact when stub overwrite is refused"
    );

    // 6b. Patch mode applies surgical SEARCH/REPLACE + post_write_cmd cleanly!
    let (_, patch_body) = call_mcp_tool(
        &client,
        &daemon_url,
        None,
        "orchestrate_file",
        json!({
            "workspace": workspace.to_string_lossy(),
            "target": "src/big.py",
            "spec": "Change f5 to return 555",
            "model": "dyn-gpu/patch-worker",
            "edit_mode": "patch",
            "post_write_cmd": "echo formatted-ok",
            "retries": 0
        }),
    )
    .await;
    let patch_json: Value =
        serde_json::from_str(patch_body["result"]["content"][0]["text"].as_str().unwrap())
            .unwrap();
    assert_eq!(patch_json["ok"], true, "{patch_json}");
    let patched = std::fs::read_to_string(&big_file).unwrap();
    assert!(patched.contains("def f5(): return 555"));
    assert!(patched.contains("def f129(): return 129"));

    // 6c. orchestrate_batch runs batch_verify_cmd once at the end and returns compact results
    let (_, batch_body) = call_mcp_tool(
        &client,
        &daemon_url,
        None,
        "orchestrate_batch",
        json!({
            "workspace": workspace.to_string_lossy(),
            "batch_verify_cmd": "test -f src/batch_out.rs && echo batch-ok",
            "tasks": [{
                "target": "src/batch_out.rs",
                "spec": "Return 42",
                "model": "dyn-gpu/coder-390",
                "retries": 0
            }]
        }),
    )
    .await;
    let batch_json: Value =
        serde_json::from_str(batch_body["result"]["content"][0]["text"].as_str().unwrap())
            .unwrap();
    assert_eq!(batch_json["ok"], true, "{batch_json}");
    assert_eq!(batch_json["batch_verify_passed"], true);
    assert!(
        batch_json["batch_verify_output"]
            .as_str()
            .unwrap_or("")
            .contains("batch-ok")
    );
    assert!(
        batch_json["results"][0]["history"]
            .as_array()
            .unwrap()
            .is_empty(),
        "compact sync batch omits per-task history"
    );

    // 7. Verify >12 KB existing target file is passed UNTRUNCATED to the worker (Entry 3 root cause!)
    let large_file = workspace.join("src/large_module.py");
    let mut large_lines: Vec<String> = (0..520)
        .map(|i| format!("def func_{i:04}(value: int) -> int:\n    return value + {i}"))
        .collect();
    large_lines.push("# END_MARKER_520".to_string());
    let large_content = large_lines.join("\n");
    assert!(large_content.len() > 20_000);
    std::fs::write(&large_file, &large_content).expect("write large_module.py");

    let (_, refusal_body) = call_mcp_tool(
        &client,
        &daemon_url,
        None,
        "orchestrate_file",
        json!({
            "workspace": workspace.to_string_lossy(),
            "target": "src/large_module.py",
            "spec": "Inspect end marker",
            "model": "dyn-gpu/refusal-worker",
            "retries": 0
        }),
    )
    .await;
    let refusal_json: Value =
        serde_json::from_str(refusal_body["result"]["content"][0]["text"].as_str().unwrap())
            .unwrap();
    assert_eq!(refusal_json["ok"], false);
    assert!(
        refusal_json["error"]
            .as_str()
            .unwrap_or("")
            .contains("refusal prose"),
        "{refusal_json}"
    );
    assert_eq!(
        std::fs::read_to_string(&large_file).unwrap(),
        large_content,
        "refusal prose must never clobber existing target file"
    );
    {
        let bodies = captured_bodies.lock().unwrap();
        let last = bodies.last().expect("large prompt captured");
        let user_msg = last["messages"][1]["content"].as_str().unwrap_or("");
        assert!(
            user_msg.contains("# END_MARKER_520"),
            "existing >12 KB target file must NOT be truncated in worker prompt"
        );
    }

    // 7b. The time limits for verify commands are adjustable
    let (_, limits) = call_mcp_tool(
        &client,
        &daemon_url,
        None,
        "orchestrate_batch",
        json!({
            "workspace": workspace.to_string_lossy(),
            "tasks": [{
                "target": "src/slow_check.rs",
                "spec": "Create slow_check",
                "model": "dyn-gpu/broken-verify-worker",
                "verify_cmd": "sleep 5",
                "verify_timeout_secs": 1,
                "retries": 0
            }],
            "batch_verify_cmd": "sleep 5",
            "batch_verify_timeout_secs": 1,
            "compact": false
        }),
    )
    .await;
    let limits: Value =
        serde_json::from_str(limits["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let expired = "command timed out after 1s";
    assert_eq!(limits["results"][0]["verify_output"], expired, "{limits}");
    assert_eq!(limits["batch_verify_output"], expired, "{limits}");

    // 8. Verify atomic rollback restores original file bytes when all verify attempts fail
    let rollback_file = workspace.join("src/keep_me.rs");
    let orig_rs = "pub fn original() -> u32 { 7 }\n";
    std::fs::write(&rollback_file, orig_rs).expect("write keep_me.rs");
    let (_, rb_body) = call_mcp_tool(
        &client,
        &daemon_url,
        None,
        "orchestrate_file",
        json!({
            "workspace": workspace.to_string_lossy(),
            "target": "src/keep_me.rs",
            "spec": "Modify keep_me",
            "model": "dyn-gpu/broken-verify-worker",
            "verify_cmd": "exit 1",
            "retries": 0
        }),
    )
    .await;
    let rb_json: Value =
        serde_json::from_str(rb_body["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(rb_json["ok"], false);
    assert_eq!(rb_json["rolled_back"], true, "{rb_json}");
    assert_eq!(
        std::fs::read_to_string(&rollback_file).unwrap(),
        orig_rs,
        "failed verification must atomically restore original pre-existing file"
    );

    // 8b. A file the failed job created is removed, unless the caller asks to keep it
    let new_file = workspace.join("src/brand_new.rs");
    for rollback in [true, false] {
        let (_, body) = call_mcp_tool(
            &client,
            &daemon_url,
            None,
            "orchestrate_file",
            json!({
                "workspace": workspace.to_string_lossy(),
                "target": "src/brand_new.rs",
                "spec": "Create brand_new",
                "model": "dyn-gpu/broken-verify-worker",
                "verify_cmd": "test -s src/brand_new.rs && exit 1",
                "rollback_on_fail": rollback,
                "retries": 0
            }),
        )
        .await;
        let result: Value =
            serde_json::from_str(body["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(result["ok"], false, "{result}");
        assert_eq!(result["rolled_back"].as_bool().unwrap_or(false), rollback, "{result}");
        assert_eq!(new_file.exists(), !rollback, "{result}");
    }

    // 9. Verify explicit no_think=false inside orchestrate_batch is strictly respected (never flipped to true)
    let (_, nt_batch) = call_mcp_tool(
        &client,
        &daemon_url,
        None,
        "orchestrate_batch",
        json!({
            "workspace": workspace.to_string_lossy(),
            "tasks": [{
                "target": "src/think_strict.rs",
                "spec": "Test no_think=false",
                "model": "dyn-gpu/runaway-thinker",
                "no_think": false,
                "retries": 2
            }]
        }),
    )
    .await;
    let nt_json: Value =
        serde_json::from_str(nt_batch["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(nt_json["ok"], false);
    let err_txt = nt_json["results"][0]["error"].as_str().unwrap_or("");
    assert!(
        err_txt.contains("no_think=false"),
        "explicit no_think=false must never be coerced to no_think=true: {nt_json}"
    );

    // 10. Verify target_lines slice edit mode feeds ONLY header + slice and splices cleanly
    let (_, slice_body) = call_mcp_tool(
        &client,
        &daemon_url,
        None,
        "orchestrate_file",
        json!({
            "workspace": workspace.to_string_lossy(),
            "target": "src/large_module.py",
            "spec": "Update func_0250 to add 25000",
            "model": "dyn-gpu/slice-worker",
            "target_lines": [501, 502],
            "retries": 0
        }),
    )
    .await;
    let slice_json: Value =
        serde_json::from_str(slice_body["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(slice_json["ok"], true, "{slice_json}");
    let spliced_disk = std::fs::read_to_string(&large_file).unwrap();
    assert!(spliced_disk.contains("return value + 25000"));
    assert!(spliced_disk.contains("def func_0000("));
    assert!(spliced_disk.contains("# END_MARKER_520"));
    {
        let bodies = captured_bodies.lock().unwrap();
        let last = bodies.last().expect("slice prompt captured");
        let user_msg = last["messages"][1]["content"].as_str().unwrap_or("");
        assert!(
            user_msg.len() < 6_000,
            "target_lines prompt must be compact (got {} bytes)",
            user_msg.len()
        );
    }

    // 11. Verify synchronous orchestrate_batch tasks are ALSO tracked in orchestrate_jobs(list)
    let (_, jobs_list_body) = call_mcp_tool(
        &client,
        &daemon_url,
        None,
        "orchestrate_jobs",
        json!({ "action": "list" }),
    )
    .await;
    let jobs_list_json: Value =
        serde_json::from_str(jobs_list_body["result"]["content"][0]["text"].as_str().unwrap())
            .unwrap();
    let tracked_targets: Vec<&str> = jobs_list_json["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|j| j["target"].as_str())
        .collect();
    assert!(
        tracked_targets.contains(&"src/batch_out.rs"),
        "sync orchestrate_batch tasks must appear in orchestrate_jobs(list): {jobs_list_json}"
    );

    // 12. Verify orchestrate_batch rejects unknown key 'jobs' instead of silently returning 0 jobs
    let (_, bad_batch_body) = call_mcp_tool(
        &client,
        &daemon_url,
        None,
        "orchestrate_batch",
        json!({
            "workspace": workspace.to_string_lossy(),
            "jobs": [{ "target": "src/x.rs", "spec": "x" }]
        }),
    )
    .await;
    assert_eq!(bad_batch_body["result"]["isError"], true);
    let bad_txt = bad_batch_body["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or("");
    assert!(
        bad_txt.contains("jobs") && bad_txt.contains("tasks"),
        "unknown key 'jobs' must return clear error: {bad_txt}"
    );

    // 13. Verify finish_reason=='length' refuses truncated write, auto-bumps max_tokens (4096->8192), and succeeds on retry
    let (_, trunc_body) = call_mcp_tool(
        &client,
        &daemon_url,
        None,
        "orchestrate_file",
        json!({
            "workspace": workspace.to_string_lossy(),
            "target": "src/full_after_bump.rs",
            "spec": "Write complete fn",
            "model": "dyn-gpu/length-trunc-worker",
            "retries": 2
        }),
    )
    .await;
    let trunc_json: Value =
        serde_json::from_str(trunc_body["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(trunc_json["ok"], true, "{trunc_json}");
    assert_eq!(trunc_json["attempts"], 2);
    assert_eq!(trunc_json["attempt_1_pass"], false);
    assert!(
        std::fs::read_to_string(workspace.join("src/full_after_bump.rs"))
            .unwrap()
            .contains("pub fn complete() -> u32 { 77 }")
    );
}

#[cfg(unix)]
#[tokio::test]
async fn mcp_delegate_cli_models() {
    use std::os::unix::fs::PermissionsExt;

    // Run only this test in a child so no other test can see the fake CLIs or HOME.
    const CHILD: &str = "MURMUR_CLI_TEST_HOME";
    let Some(home) = std::env::var_os(CHILD) else {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        let fake = r#"#!/bin/sh
set -eu
[ -z "${MURMUR_TEST_PRIVATE_KEY+x}" ] || exit 77
name=${0##*/}
pwd -P > "$HOME/$name.cwd"
printf '%s\n' "$@" > "$HOME/$name.args"
case "$*" in
    *stream-until-timeout*) while :; do echo '{}'; sleep 0.05; done ;;
    *fail-now*) echo 'fake CLI failed' >&2; exit 1 ;;
    *'expected right'*) word=right ;;
    *) word=wrong ;;
esac
case "$name" in
    codex)
        printf '{"type":"item.completed","item":{"type":"agent_message","text":"%s"}}\n' "$word"
        echo '{"type":"turn.completed","usage":{"input_tokens":5,"output_tokens":2}}' ;;
    agy)
        printf '%s\n' \
            '{"event":"init","conversation_id":"c"}' \
            '{"event":"step_update","step_update":{"conversation_id":"c","step_type":"agent_response","state":"ACTIVE","step_index":2,"text_delta":"from "}}' \
            '{"event":"step_update","step_update":{"conversation_id":"c","step_type":"agent_response","state":"DONE","step_index":2,"text_delta":"antigravity\n"}}' \
            '{"event":"result","result":{"conversation_id":"c","status":"SUCCESS","response":"from antigravity\n"}}' ;;
    claude)
        echo '{"type":"result","result":"from claude","usage":{"input_tokens":3,"output_tokens":1}}' ;;
esac
"#;
        for bin in ["codex", "claude", "agy"] {
            let path = home.join(bin);
            fs::write(&path, fake).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "mcp_delegate_cli_models", "--nocapture"])
            .current_dir(&home)
            .env_clear()
            .env(
                "PATH",
                std::env::join_paths([home.as_path(), "/bin".as_ref(), "/usr/bin".as_ref()]).unwrap(),
            )
            .env("HOME", &home)
            .env(CHILD, &home)
            .env("MURMUR_TEST_PRIVATE_KEY", "fixture")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    };

    let home = std::path::PathBuf::from(home);
    fs::write(home.join("secrets.env"), "MURMUR_TEST_PRIVATE_KEY=fixture").unwrap();
    let state = build_test_daemon(
        closed_local_url(),
        closed_local_url(),
        closed_local_url(),
        home.join("secrets.env"),
    );
    let peer = std::net::SocketAddr::from(([192, 168, 1, 50], 40_000));
    let app = build_router(Arc::clone(&state))
        .layer(axum::Extension(axum::extract::ConnectInfo(peer)));
    let (remote, _remote_handle) = spawn_axum(app).await;
    let (unknown, _unknown_handle) = spawn_axum(build_router(Arc::clone(&state))).await;
    let localhost = std::net::SocketAddr::from(([127, 0, 0, 1], 40_001));
    let app = build_router(Arc::clone(&state))
        .layer(axum::Extension(axum::extract::ConnectInfo(localhost)));
    let (local, _local_handle) = spawn_axum(app).await;
    let client = reqwest::Client::new();
    let run = async |url: &str, tool: &str, args: Value| {
        let (status, body) = call_mcp_tool(&client, url, None, tool, args).await;
        assert_eq!(status, StatusCode::OK);
        let result = &body["result"];
        let text = result["content"][0]["text"].as_str().unwrap();
        (result["isError"] == true, serde_json::from_str::<Value>(text).unwrap_or(json!(text)))
    };

    let codex = json!({"model": "codex-cli/default", "prompt": "--a prompt"});
    let claude = json!({"model": "claude-cli/default", "prompt": "-another prompt"});
    let agy = json!({"model": "antigravity-cli/default", "prompt": "Read chosen workspace"});
    for task in [&codex, &claude, &agy] {
        let mixed = json!({"tasks": [{"model": "gpu/coder", "prompt": "hi"}, task]});
        for (tool, args) in [("delegate", task.clone()), ("delegate_parallel", mixed)] {
            for url in [&remote, &unknown] {
                let (err, result) = run(url, tool, args.clone()).await;
                assert!(
                    err && result.to_string().contains("restricted to loopback"),
                    "{result}"
                );
            }
        }
    }
    for bin in ["codex", "claude", "agy"] {
        assert!(!home.join(format!("{bin}.args")).exists(), "remote peer ran {bin}");
    }

    let workspace = home.join("project folder");
    fs::create_dir(&workspace).unwrap();
    let batch = json!({"orchestrator":"Codex", "workspace": workspace, "tasks": [codex, claude]});
    let (err, result) = run(&local, "delegate_parallel", batch).await;
    assert!(!err, "{result}");
    assert_eq!(result["succeeded"], 2);
    assert_eq!(result["results"][0]["content"], "wrong");
    assert_eq!(result["results"][1]["content"], "from claude");
    let log = |file: &str| fs::read_to_string(home.join(file)).unwrap();
    for (bin, prompt) in [("codex", "--a prompt"), ("claude", "-another prompt")] {
        assert_eq!(log(&format!("{bin}.cwd")).trim(), workspace.to_str().unwrap());
        let args = log(&format!("{bin}.args"));
        assert!(!args.lines().any(|arg| arg == "--model"), "{args}");
        assert!(args.ends_with(&format!("--\n{prompt}\n")), "{args}");
    }

    // Delegate from the Codex run to an isolated fake Antigravity process. The project has
    // a space in its path so the CLI must receive a directory, not a split shell command.
    let parent = result["results"][0]["request_id"].as_str().unwrap();
    let mut task = agy;
    task["workspace"] = json!(workspace);
    task["orchestrator"] = json!("Codex");
    task["parent_request_id"] = json!(parent);
    task["agent_name"] = json!("Workspace reader");
    let mut events = state.events_tx.subscribe();
    let (err, delegated) = run(&local, "delegate", task.clone()).await;
    assert!(!err, "{delegated}");
    assert_eq!(delegated["content"], "from antigravity\n");
    assert_eq!(log("agy.cwd").trim(), workspace.to_str().unwrap());
    let args = log("agy.args");
    // An exact argument list rules out a model override or any permission bypass.
    assert_eq!(
        args.lines().collect::<Vec<_>>(),
        ["--sandbox", "--no-server", "--disable-slash-commands", "--output-format", "stream-json", "--print", "Read chosen workspace"]
    );

    let id = delegated["request_id"].as_str().unwrap();
    let mut lifecycle = Vec::new();
    let mut output = String::new();
    while let Ok(event) = events.try_recv() {
        let StreamEvent::Swarm { event } = event else { continue };
        match event {
            SwarmEvent::Dispatch {
                request_id, parent_request_id, orchestrator, node, agent_name, ..
            } if request_id == id => {
                assert_eq!(parent_request_id.as_deref(), Some(parent));
                assert_eq!(orchestrator, "Codex · project folder");
                assert_eq!(node, "antigravity-cli");
                assert_eq!(agent_name.as_deref(), Some("Workspace reader"));
                lifecycle.push("dispatch");
            }
            SwarmEvent::Token {
                request_id, token_kind: SwarmTokenKind::Output, text, ..
            } if request_id == id => {
                assert_eq!(lifecycle, ["dispatch"]);
                output.push_str(&text);
            }
            SwarmEvent::Complete { request_id, ok, .. } if request_id == id => {
                assert!(ok);
                lifecycle.push("complete");
            }
            _ => {}
        }
    }
    assert_eq!(lifecycle, ["dispatch", "complete"]);
    assert_eq!(output, "from antigravity\n");

    task["prompt"] = json!("--looks-like-a-flag");
    let (err, literal) = run(&local, "delegate", task.clone()).await;
    assert!(!err, "{literal}");
    assert_eq!(
        log("agy.args").lines().collect::<Vec<_>>(),
        ["--sandbox", "--no-server", "--disable-slash-commands", "--output-format", "stream-json", "--print=--looks-like-a-flag"]
    );

    task["prompt"] = json!("fail-now");
    let (err, failed) = run(&local, "delegate", task).await;
    assert!(err && failed["ok"] == false, "{failed}");
    let failed_id = failed["request_id"].as_str().unwrap();
    assert!(state.swarm_snapshot().runs.iter().any(|r| {
        r.request_id == failed_id && r.parent_request_id.as_deref() == Some(parent)
            && r.phase == SwarmPhase::Error && r.ended_at_ms.is_some()
    }), "failed Antigravity run must close under the original Codex parent");

    let (err, result) = run(&local, "delegate", json!({
        "model": "codex-cli/test-model", "prompt": "Say right", "system": "Be brief",
        "verify_cmd": "grep -qx right answer.txt || { echo expected right; exit 1; }",
        "retries": 1
    })).await;
    assert!(!err, "{result}");
    assert_eq!(result["verified"], true);
    assert_eq!(result["attempts"], 2);
    assert_eq!(result["content"], "right");
    assert_eq!(result["usage"]["completion_tokens"], 2);
    let args = log("codex.args");
    assert!(args.contains("--model\ntest-model\n"), "{args}");
    assert!(args.contains("Be brief\n\nSay right"), "{args}");
    assert!(args.contains("expected right"), "{args}");
    let cwd = std::path::PathBuf::from(log("codex.cwd").trim());
    assert!(cwd.is_absolute() && !cwd.exists(), "temporary folder left behind: {cwd:?}");

    let (err, result) = run(&local, "delegate", json!({
        "model": "claude-cli/sonnet", "prompt": "fail-now"
    })).await;
    assert!(err, "{result}");
    assert_eq!(result["ok"], false, "{result}");
    assert!(result.to_string().contains("fake CLI failed"), "{result}");
    assert!(log("claude.args").contains("--model\nsonnet\n"));

    let streaming = run(&local, "delegate", json!({
        "model": "codex-cli/default", "prompt": "stream-until-timeout", "timeout_secs": 1
    }));
    let (err, result) = tokio::time::timeout(Duration::from_secs(5), streaming).await.unwrap();
    assert!(err && result["error"].as_str().unwrap().contains("timed out"), "{result}");
}

#[cfg(unix)]
#[tokio::test]
async fn mcp_project_accounts() {
    use murmur_core::AgentAccount;
    use std::os::unix::fs::PermissionsExt;

    // The child has its own registry, vendor binaries, and dummy ambient overrides.
    // No process-wide environment changes can affect other parallel tests.
    const CHILD: &str = "MURMUR_ACCOUNT_TEST_HOME";
    let Some(home) = std::env::var_os(CHILD) else {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        let fake = r#"#!/bin/sh
set -eu
echo started >> "$HOME/launches"
case "${0##*/}" in
    codex)
        [ -z "${OPENAI_API_KEY+x}${CODEX_API_KEY+x}" ] || exit 77
        read -r name < "$CODEX_HOME/fixture"
        printf '{"type":"item.completed","item":{"type":"agent_message","text":"%s"}}\n' "$name"
        echo '{"type":"turn.completed","usage":{"input_tokens":1,"output_tokens":1}}' ;;
    claude)
        [ -z "${ANTHROPIC_API_KEY+x}${ANTHROPIC_AUTH_TOKEN+x}${CLAUDE_CODE_OAUTH_TOKEN+x}" ] || exit 78
        read -r name < "$CLAUDE_CONFIG_DIR/fixture"
        printf '{"type":"result","result":"%s","usage":{"input_tokens":1,"output_tokens":1}}\n' "$name" ;;
esac
"#;
        for bin in ["codex", "claude"] {
            let path = home.join(bin);
            fs::write(&path, fake).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "mcp_project_accounts", "--nocapture"])
            .current_dir(&home)
            .env_clear()
            .env("PATH", &home)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", home.join("config"))
            .env(CHILD, &home)
            .env("CODEX_HOME", home.join("wrong"))
            .env("CLAUDE_CONFIG_DIR", home.join("wrong"))
            .env("OPENAI_API_KEY", "fixture")
            .env("CODEX_API_KEY", "fixture")
            .env("ANTHROPIC_API_KEY", "fixture")
            .env("ANTHROPIC_AUTH_TOKEN", "fixture")
            .env("CLAUDE_CODE_OAUTH_TOKEN", "fixture")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    };

    let home = std::path::PathBuf::from(home);
    let workspace = home.join("one/project");
    let other = home.join("two/project");
    let profiles = home.join("private profiles");
    for (vendor, name, project) in [
        ("codex", "lead", &workspace),
        ("codex", "writer", &workspace),
        ("codex", "tester", &workspace),
        ("claude", "reviewer", &workspace),
        ("codex", "elsewhere", &other),
    ] {
        let profile = profiles.join(name);
        fs::create_dir_all(&profile).unwrap();
        fs::create_dir_all(project).unwrap();
        fs::write(profile.join("fixture"), format!("{name}\n")).unwrap();
        AgentAccount {
            vendor: vendor.into(),
            name: name.into(),
            home: profile,
            project: project.clone(),
        }
        .save()
        .unwrap();
    }
    let state = build_test_daemon(
        closed_local_url(),
        closed_local_url(),
        closed_local_url(),
        home.join("secrets.env"),
    );
    let app = |ip: [u8; 4]| {
        let peer = std::net::SocketAddr::from((ip, 40_001));
        build_router(Arc::clone(&state)).layer(axum::Extension(axum::extract::ConnectInfo(peer)))
    };
    let (local, _local_handle) = spawn_axum(app([127, 0, 0, 1])).await;
    let (remote, _remote_handle) = spawn_axum(app([192, 168, 1, 50])).await;
    let client = reqwest::Client::new();
    let run = async |url: &str, tool: &str, args: Value| {
        let (status, body) = call_mcp_tool(&client, url, None, tool, args).await;
        assert_eq!(status, StatusCode::OK);
        let result = &body["result"];
        let text = result["content"][0]["text"].as_str().unwrap();
        (result["isError"] == true, serde_json::from_str::<Value>(text).unwrap_or(json!(text)))
    };
    for compact in [true, false] {
        let args = json!({"workspace": workspace, "caller_account": "lead", "compact": compact});
        let (err, fleet) = run(&local, "list_fleet", args.clone()).await;
        assert!(!err, "{fleet}");
        let accounts = fleet["project_accounts"].as_array().unwrap();
        assert_eq!(accounts.len(), 3, "{accounts:?}");
        for (name, vendor) in [("writer", "codex"), ("tester", "codex"), ("reviewer", "claude")] {
            assert!(accounts.iter().any(|a| {
                a["name"] == name && a["vendor"] == vendor && a["model"] == format!("{vendor}-cli/default")
            }), "{accounts:?}");
        }
        assert!(!fleet.to_string().contains(profiles.to_str().unwrap()));
        let (_, remote_fleet) = run(&remote, "list_fleet", args).await;
        assert!(!remote_fleet.to_string().contains("reviewer"), "{remote_fleet}");
    }

    let mut headers = HeaderMap::new();
    headers.insert("x-murmur-caller-account", "lead".parse().unwrap());
    headers.insert("x-murmur-caller-vendor", "codex".parse().unwrap());
    let encoded = percent_encoding::percent_encode(workspace.as_os_str().as_encoded_bytes(),
        percent_encoding::NON_ALPHANUMERIC).to_string();
    headers.insert("x-murmur-caller-project", encoded.parse().unwrap());
    let bound = reqwest::Client::builder().default_headers(headers).build().unwrap();
    let (_, response) = call_mcp_tool(&bound, &local, None, "list_fleet", json!({})).await;
    let bound_fleet: Value = serde_json::from_str(response["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let choices = bound_fleet["project_accounts"].as_array().unwrap();
    assert_eq!(choices.len(), 3);
    assert!(choices.iter().all(|a| a["name"] != "lead"));
    for request in [
        json!({"model":"codex-cli/default","account":"lead","caller_account":"writer","prompt":"Self"}),
        json!({"model":"codex-cli/default","account":"elsewhere","workspace":other,"prompt":"Other"}),
    ] {
        let (_, response) = call_mcp_tool(&bound, &local, None, "delegate", request).await;
        assert_eq!(response["result"]["isError"], true);
    }

    // A rejected profile must never launch the vendor's default account.
    let writer = json!({"model":"codex-cli/default", "prompt":"Write", "account":"writer"});
    for (url, mut task) in [
        (&local, json!({"account":"writer"})),
        (&local, json!({"workspace":workspace, "account":"missing"})),
        (&local, json!({"workspace":workspace, "account":"lead", "caller_account":"lead"})),
        (&local, json!({"workspace":workspace, "account":"reviewer"})),
        (&local, json!({"workspace":other, "account":"writer"})),
        (&remote, json!({"workspace":workspace, "account":"writer"})),
    ] {
        task["model"] = writer["model"].clone();
        task["prompt"] = writer["prompt"].clone();
        let (err, result) = run(url, "delegate", task.clone()).await;
        assert!(err, "{task} unexpectedly succeeded: {result}");
    }
    let (err, result) = run(&local, "delegate_parallel", json!({
        "workspace": workspace, "caller_account": "lead",
        "tasks": [{"model":"codex-cli/default", "prompt":"Test", "account":"lead"}]
    })).await;
    assert!(err, "{result}");
    assert!(!home.join("launches").exists(), "a rejected account launched a CLI");

    let (err, batch) = run(&local, "delegate_parallel", json!({
        "workspace": workspace, "caller_account": "lead", "tasks": [
            {"model":"codex-cli/default", "account":"tester", "prompt":"Test"},
            writer
        ]
    })).await;
    assert!(!err, "{batch}");
    assert_eq!(batch["results"][0]["content"], "tester", "{batch}");
    assert_eq!(batch["results"][1]["content"], "writer", "{batch}");
    let (err, reply) = run(&local, "delegate", json!({
        "workspace": workspace, "caller_account":"lead",
        "model": "claude-cli/sonnet", "account":"reviewer", "prompt":"Review"
    })).await;
    assert!(!err, "{reply}");
    assert_eq!(reply["content"], "reviewer", "{reply}");

    // Revocation must apply to the next request without restarting the daemon.
    AgentAccount::resolve(&workspace, "codex", "writer").unwrap().remove().unwrap();
    let mut revoked = writer;
    revoked["workspace"] = json!(workspace);
    let (err, reply) = run(&local, "delegate", revoked).await;
    assert!(err, "{reply}");
    assert_eq!(fs::read_to_string(home.join("launches")).unwrap().lines().count(), 3);
}

#[tokio::test]
async fn delegate_parallel_keeps_named_accounts_separate_on_the_same_endpoint_and_model() {
    let dir = tempfile::tempdir().expect("tmp");
    let env_file = dir.path().join("secrets.env");
    fs::write(
        &env_file,
        "MURMUR_TEST_ACCOUNT_A=fixture-a\nMURMUR_TEST_ACCOUNT_B=fixture-b\n",
    )
    .expect("write test keys");

    let model = Router::new()
        .route("/v1/models", get(|| async { Json(json!({ "data": [{ "id": "coder" }] })) }))
        .route(
            "/v1/chat/completions",
            post(|headers: HeaderMap, Json(body): Json<Value>| async move {
                let auth = headers.get(header::AUTHORIZATION).and_then(|h| h.to_str().ok());
                let prompt = body["messages"][0]["content"].as_str();
                let content = match (body["model"].as_str(), auth, prompt) {
                    (Some("coder"), Some("Bearer fixture-a"), Some("Review")) => "Reviewed",
                    (Some("coder"), Some("Bearer fixture-b"), Some("Test")) => "Tested",
                    _ => return Err(StatusCode::BAD_REQUEST),
                };
                Ok(Json(json!({
                    "choices": [{ "message": { "role": "assistant", "content": content } }]
                })))
            }),
        );
    let (model_url, model_handle) = spawn_axum(model).await;

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind daemon");
    let addr = listener.local_addr().expect("local addr");
    let mut state = build_test_daemon(
        closed_local_url(),
        closed_local_url(),
        closed_local_url(),
        env_file,
    );
    Arc::get_mut(&mut state).expect("sole owner").config.port = addr.port();
    for (name, key) in [
        ("account-a", "MURMUR_TEST_ACCOUNT_A"),
        ("account-b", "MURMUR_TEST_ACCOUNT_B"),
    ] {
        state.upsert_remote_node(RemoteNode {
            name: name.to_owned(),
            url: format!("{model_url}/v1"),
            ephemeral: true,
            api_key_env: Some(key.to_owned()),
            protocol: RemoteProtocol::OpenAi,
        });
    }
    let app = build_router(state);
    let daemon = tokio::spawn(async move { axum::serve(listener, app).await });
    let (status, body) = call_mcp_tool(
        &reqwest::Client::new(),
        &format!("http://{addr}"),
        None,
        "delegate_parallel",
        json!({ "tasks": [
            { "model": "account-b/coder", "prompt": "Test" },
            { "model": "account-a/coder", "prompt": "Review" }
        ] }),
    )
    .await;
    daemon.abort();
    model_handle.abort();

    assert_eq!(status, StatusCode::OK);
    let text = body["result"]["content"][0]["text"].as_str().expect("MCP text");
    let batch: Value = serde_json::from_str(text).expect("batch result");
    assert_eq!(batch["succeeded"], 2, "{batch}");
    assert_eq!(batch["results"][0]["model"], "account-b/coder");
    assert_eq!(batch["results"][0]["content"], "Tested");
    assert_eq!(batch["results"][1]["model"], "account-a/coder");
    assert_eq!(batch["results"][1]["content"], "Reviewed");
}

/// The model's first answer is wrong. It corrects it once it sees the failed check.
#[tokio::test]
async fn delegate_checks_the_answer_and_retries() {
    let dir = tempfile::tempdir().expect("tmp");
    let seen: Arc<std::sync::Mutex<Vec<Value>>> = Arc::default();
    let seen_by_model = Arc::clone(&seen);
    let model = Router::new()
        .route("/v1/models", get(|| async { Json(json!({ "data": [{ "id": "coder" }] })) }))
        .route(
            "/v1/chat/completions",
            post(move |Json(body): Json<Value>| async move {
                let told = body["messages"].to_string().contains("expected right");
                seen_by_model.lock().unwrap().push(body["messages"].clone());
                let word = if told { "right" } else { "wrong" };
                let content = format!("Here you go:\n```\n{word}\n```");
                Json(json!({ "choices": [{ "message": { "role": "assistant", "content": content } }] }))
            }),
        );
    let (model_url, _model) = spawn_axum(model).await;

    let base = build_test_daemon(
        closed_local_url(),
        closed_local_url(),
        closed_local_url(),
        dir.path().join("secrets.env"),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind daemon");
    let addr = listener.local_addr().expect("local addr");
    let mut cfg = base.config.clone();
    cfg.port = addr.port();
    let store = TelemetryStore::open_in_memory().expect("sqlite");
    let state = Arc::new(DaemonState::new(cfg, store, TelemetryCollector::new()));
    state.upsert_remote_node(murmur_core::RemoteNode {
        name: "gpu".to_string(),
        url: format!("{model_url}/v1"),
        ephemeral: true,
        api_key_env: None,
        protocol: murmur_core::RemoteProtocol::OpenAi,
    });
    let app = build_router(state);
    let _daemon = tokio::spawn(async move { axum::serve(listener, app).await });
    let daemon_url = format!("http://{addr}");
    let client = reqwest::Client::new();

    let run = |tool: &'static str, extra: Value| {
        let mut args = json!({ "prompt": "Say right", "model": "gpu/coder" });
        args.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        if tool == "delegate_parallel" {
            args = json!({ "tasks": [args] });
        }
        let (client, daemon_url) = (&client, &daemon_url);
        async move {
            let (_, body) = call_mcp_tool(client, daemon_url, None, tool, args).await;
            let text = body["result"]["content"][0]["text"].as_str().unwrap().to_string();
            (body["result"]["isError"] == true, serde_json::from_str(&text).unwrap_or(json!(text)))
        }
    };
    // Also checks that each attempt gets a clean folder with only the answer in it.
    let check = r#"test "$(ls)" = word.txt || exit 9; touch leftover; grep -qx right word.txt || { echo expected right; exit 1; }"#;
    let checked = json!({ "verify_cmd": check, "verify_file": "word.txt" });

    let (err, plain) = run("delegate", json!({})).await;
    assert!(!err && plain.get("verified").is_none(), "{plain}");

    seen.lock().unwrap().clear();
    let (err, fixed) = run("delegate", checked.clone()).await;
    assert!(!err, "{fixed}");
    assert_eq!((&fixed["verified"], &fixed["attempts"]), (&json!(true), &json!(2)), "{fixed}");
    assert!(fixed["content"].as_str().unwrap().contains("right"));
    {
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        let retry = seen[1][0]["content"].as_str().unwrap();
        assert!(retry.starts_with("Say right\n"), "the task is repeated: {retry}");
        assert!(!seen[1].to_string().contains("wrong"), "the failed answer is left out: {retry}");
    }

    let mut once = checked.clone();
    once["retries"] = json!(0);
    let (err, failed) = run("delegate", once).await;
    assert!(err, "a failed check is an error: {failed}");
    assert_eq!((&failed["verified"], &failed["attempts"]), (&json!(false), &json!(1)), "{failed}");
    assert_eq!(failed["verify_output"], "expected right");
    assert!(failed["content"].as_str().unwrap().contains("wrong"), "the answer is still returned");

    let (err, all) = run("delegate_parallel", checked).await;
    assert!(!err, "{all}");
    assert_eq!(all["results"][0]["verified"], true, "{all}");

    let slow = json!({ "verify_cmd": "sleep 5", "verify_timeout_secs": 1, "retries": 0 });
    let (_, slow) = run("delegate", slow).await;
    assert_eq!(slow["verify_output"], "command timed out after 1s", "{slow}");

    seen.lock().unwrap().clear();
    for bad in ["../word.txt", "/tmp/word.txt", "a/b", "..", ""] {
        let (err, text) = run("delegate", json!({ "verify_cmd": "true", "verify_file": bad })).await;
        assert!(err && text.to_string().contains("plain file name"), "{bad}: {text}");
    }
    for bad in [json!(""), json!(["true"])] {
        let (err, text) = run("delegate", json!({ "verify_cmd": bad })).await;
        assert!(err && text.to_string().contains("non-empty string"), "{text}");
    }
    assert!(seen.lock().unwrap().is_empty(), "bad options are refused before asking the model");
}

/// Two machines offer the same model and one of them stops answering.
#[tokio::test]
async fn orchestrate_file_uses_another_machine_unless_one_is_named() {
    let dir = tempfile::tempdir().expect("tmp");
    let workspace = dir.path().join("ws");
    std::fs::create_dir_all(workspace.join(".git")).expect("workspace");

    let models = || get(|| async { Json(json!({ "data": [{ "id": "same-coder" }] })) });
    let answer = || async {
        let code = "```rust\npub fn ok() -> bool { true }\n```";
        Json(json!({ "choices": [{ "message": { "role": "assistant", "content": code } }] }))
    };
    let off = Router::new()
        .route("/v1/models", models())
        .route("/v1/chat/completions", post(|| async { StatusCode::SERVICE_UNAVAILABLE }));
    let on = Router::new()
        .route("/v1/models", models())
        .route("/v1/chat/completions", post(answer));
    let (off_url, _off) = spawn_axum(off).await;
    let (on_url, _on) = spawn_axum(on).await;

    let base = build_test_daemon(
        closed_local_url(),
        closed_local_url(),
        closed_local_url(),
        dir.path().join("secrets.env"),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind daemon");
    let addr = listener.local_addr().expect("local addr");
    let mut cfg = base.config.clone();
    cfg.port = addr.port();
    let store = TelemetryStore::open_in_memory().expect("sqlite");
    let state = Arc::new(DaemonState::new(cfg, store, TelemetryCollector::new()));
    for (name, url) in [("gpu-a", &off_url), ("gpu-b", &on_url)] {
        state.upsert_remote_node(murmur_core::RemoteNode {
            name: name.to_string(),
            url: format!("{url}/v1"),
            ephemeral: true,
            api_key_env: None,
            protocol: murmur_core::RemoteProtocol::OpenAi,
        });
    }
    let app = build_router(state);
    let _daemon = tokio::spawn(async move { axum::serve(listener, app).await });
    let daemon_url = format!("http://{addr}");
    let client = reqwest::Client::new();

    let run = |target: &'static str, model: &'static str| {
        let args = json!({
            "workspace": workspace.to_string_lossy(),
            "target": target,
            "spec": "Create ok",
            "model": model,
        });
        let (client, daemon_url) = (&client, &daemon_url);
        async move {
            let (_, body) = call_mcp_tool(client, daemon_url, None, "orchestrate_file", args).await;
            let text = body["result"]["content"][0]["text"].as_str().unwrap().to_string();
            serde_json::from_str::<Value>(&text).unwrap()
        }
    };

    let any = run("src/any.rs", "same-coder").await;
    assert_eq!(any["ok"], true, "{any}");
    assert_eq!(any["history"][0]["node"], "gpu-a", "the machine that is off goes first: {any}");
    assert_eq!(any["node"], "gpu-b", "{any}");

    // A subfolder means the whole repository, unless the caller asks for that folder.
    let demo = workspace.join("demo");
    std::fs::create_dir(&demo).expect("demo");
    for (exact, root) in [(false, &workspace), (true, &demo)] {
        let args = json!({
            "workspace": demo.to_string_lossy(),
            "exact_workspace": exact,
            "tasks": [{
                "target": "src/where.rs",
                "spec": "Create ok",
                "model": "gpu-b/same-coder",
                "verify_cmd": "test -f src/where.rs"
            }],
            "batch_verify_cmd": "pwd",
        });
        let (_, body) = call_mcp_tool(&client, &daemon_url, None, "orchestrate_batch", args).await;
        let text = body["result"]["content"][0]["text"].as_str().unwrap();
        let batch: Value = serde_json::from_str(text).unwrap();
        assert_eq!(batch["ok"], true, "{batch}");
        let root = std::fs::canonicalize(root).unwrap();
        assert_eq!(batch["batch_verify_output"], root.to_str().unwrap());
        assert!(root.join("src/where.rs").is_file(), "exact={exact}");
        std::fs::remove_file(root.join("src/where.rs")).unwrap();
        assert!(!demo.join("src/where.rs").exists() && !workspace.join("src/where.rs").exists());
    }

    let named = run("src/named.rs", "gpu-a/same-coder").await;
    assert_eq!(named["ok"], false, "{named}");
    let history = named["history"].as_array().unwrap();
    assert!(history.iter().all(|h| h["node"] == "gpu-a"), "{named}");
}

/// Verifies Antigravity & Claude Code hook flows (turns, tools, subagents) persist into SQLite
/// `/api/v1/traces` with parent-child waterfall linkage and automatically link proxied LLM calls.
#[tokio::test]
async fn vendor_hooks_persist_hierarchical_traces_and_link_proxied_llm_calls() {
    let dir = tempfile::tempdir().expect("tmp");
    let mock_llm = Router::new()
        .route(
            "/v1/models",
            get(|| async { Json(json!({ "data": [{ "id": "worker-coder" }] })) }),
        )
        .route(
            "/v1/chat/completions",
            post(|| async {
                Json(json!({
                    "id": "cmpl-linked",
                    "choices": [{ "message": { "role": "assistant", "content": "linked ok" }, "finish_reason": "stop" }],
                    "usage": { "prompt_tokens": 12, "completion_tokens": 4, "total_tokens": 16 }
                }))
            }),
        );
    let (mock_url, _mock_task) = spawn_axum(mock_llm).await;

    let base = build_test_daemon(
        closed_local_url(),
        closed_local_url(),
        closed_local_url(),
        dir.path().join("secrets.env"),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind daemon");
    let addr = listener.local_addr().expect("local addr");
    let mut cfg = base.config.clone();
    cfg.port = addr.port();
    let store = TelemetryStore::open_in_memory().expect("sqlite");
    let state = Arc::new(DaemonState::new(cfg, store, TelemetryCollector::new()));
    state.upsert_remote_node(murmur_core::RemoteNode {
        name: "gpu-worker".to_string(),
        url: format!("{mock_url}/v1"),
        ephemeral: true,
        api_key_env: None,
        protocol: murmur_core::RemoteProtocol::OpenAi,
    });
    let app = build_router(state);
    let _daemon = tokio::spawn(async move { axum::serve(listener, app).await });
    let daemon_url = format!("http://{addr}");
    let client = reqwest::Client::new();

    // 1. Antigravity parent turn -> read_file -> call_mcp_tool (with proxied LLM call) -> subagent -> Stop
    let post_hook = |path: &'static str, body: Value| {
        let (client, daemon_url) = (&client, &daemon_url);
        async move {
            let r = client
                .post(format!("{daemon_url}{path}"))
                .json(&body)
                .send()
                .await
                .expect("hook post");
            assert_eq!(r.status(), StatusCode::OK);
        }
    };

    post_hook(
        "/api/v1/hooks/antigravity",
        json!({
            "hookEventName": "PreInvocation",
            "conversationId": "conv-agy-1",
            "workspacePaths": ["/home/mario/Work/Local-AI-Dash"],
            "modelName": "Gemini Neon (High)",
            "lastUserInput": "Fix vendor trace capture"
        }),
    )
    .await;

    post_hook(
        "/api/v1/hooks/antigravity",
        json!({
            "hookEventName": "PreToolUse",
            "conversationId": "conv-agy-1",
            "workspacePaths": ["/home/mario/Work/Local-AI-Dash"],
            "toolCall": { "id": "tc-read", "name": "read_file", "args": { "Path": "crates/murmur-daemon/src/hooks.rs" } }
        }),
    )
    .await;
    post_hook(
        "/api/v1/hooks/antigravity",
        json!({
            "hookEventName": "PostToolUse",
            "conversationId": "conv-agy-1",
            "workspacePaths": ["/home/mario/Work/Local-AI-Dash"],
            "toolCall": { "id": "tc-read", "name": "read_file", "args": { "Path": "crates/murmur-daemon/src/hooks.rs" } }
        }),
    )
    .await;

    post_hook(
        "/api/v1/hooks/antigravity",
        json!({
            "hookEventName": "PreToolUse",
            "conversationId": "conv-agy-1",
            "workspacePaths": ["/home/mario/Work/Local-AI-Dash"],
            "toolCall": {
                "id": "tc-mcp",
                "name": "call_mcp_tool",
                "args": { "ServerName": "murmur", "ToolName": "delegate" }
            }
        }),
    )
    .await;

    // Proxied LLM call with NO explicit traceparent header — must inherit active Antigravity trace!
    let llm_resp = client
        .post(format!("{daemon_url}/v1/chat/completions"))
        .header("X-Murmur-Orchestrator", "Antigravity")
        .header("X-Murmur-Workspace", "/home/mario/Work/Local-AI-Dash")
        .json(&json!({
            "model": "gpu-worker/worker-coder",
            "messages": [{ "role": "user", "content": "hello" }],
            "stream": false
        }))
        .send()
        .await
        .expect("proxy llm");
    assert_eq!(llm_resp.status(), StatusCode::OK);

    post_hook(
        "/api/v1/hooks/antigravity",
        json!({
            "hookEventName": "PostToolUse",
            "conversationId": "conv-agy-1",
            "workspacePaths": ["/home/mario/Work/Local-AI-Dash"],
            "toolCall": {
                "id": "tc-mcp",
                "name": "call_mcp_tool",
                "args": { "ServerName": "murmur", "ToolName": "delegate" }
            }
        }),
    )
    .await;

    // Spawn Antigravity child subagent, run a tool inside it, and finish both subagent & parent turn.
    post_hook(
        "/api/v1/hooks/antigravity",
        json!({
            "hookEventName": "PreToolUse",
            "conversationId": "conv-agy-1",
            "workspacePaths": ["/home/mario/Work/Local-AI-Dash"],
            "toolCall": {
                "id": "tc-sub-1",
                "name": "invoke_subagent",
                "args": { "Role": "Trace Auditor", "Model": "Gemini Helium (Low)", "Prompt": "Audit spans" }
            }
        }),
    )
    .await;
    post_hook(
        "/api/v1/hooks/antigravity",
        json!({
            "hookEventName": "PreToolUse",
            "conversationId": "conv-agy-sub-1",
            "workspacePaths": ["/home/mario/Work/Local-AI-Dash"],
            "lastUserInput": "Audit spans",
            "toolCall": { "id": "tc-sub-cmd", "name": "run_command", "args": { "CommandLine": "cargo test" } }
        }),
    )
    .await;
    post_hook(
        "/api/v1/hooks/antigravity",
        json!({
            "hookEventName": "PostToolUse",
            "conversationId": "conv-agy-sub-1",
            "workspacePaths": ["/home/mario/Work/Local-AI-Dash"],
            "toolCall": { "id": "tc-sub-cmd", "name": "run_command", "args": { "CommandLine": "cargo test" } }
        }),
    )
    .await;
    post_hook(
        "/api/v1/hooks/antigravity",
        json!({
            "hookEventName": "Stop",
            "conversationId": "conv-agy-sub-1",
            "workspacePaths": ["/home/mario/Work/Local-AI-Dash"]
        }),
    )
    .await;
    post_hook(
        "/api/v1/hooks/antigravity",
        json!({
            "hookEventName": "Stop",
            "conversationId": "conv-agy-1",
            "workspacePaths": ["/home/mario/Work/Local-AI-Dash"]
        }),
    )
    .await;

    // 2. Claude Code turn -> Bash tool -> SubagentStart -> SubagentStop -> Stop
    post_hook(
        "/api/v1/hooks/claude-code",
        json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": "cc-sess-1",
            "cwd": "/home/mario/Work/Local-AI-Dash",
            "prompt": "Check parser edge cases",
            "model": "claude-sonnet-4.6"
        }),
    )
    .await;
    post_hook(
        "/api/v1/hooks/claude-code",
        json!({
            "hook_event_name": "PreToolUse",
            "session_id": "cc-sess-1",
            "cwd": "/home/mario/Work/Local-AI-Dash",
            "tool_use_id": "cc-bash-1",
            "tool_name": "Bash",
            "tool_input": { "command": "cargo check" }
        }),
    )
    .await;
    post_hook(
        "/api/v1/hooks/claude-code",
        json!({
            "hook_event_name": "PostToolUse",
            "session_id": "cc-sess-1",
            "cwd": "/home/mario/Work/Local-AI-Dash",
            "tool_use_id": "cc-bash-1",
            "tool_name": "Bash",
            "tool_input": { "command": "cargo check" }
        }),
    )
    .await;
    post_hook(
        "/api/v1/hooks/claude-code",
        json!({
            "hook_event_name": "Stop",
            "session_id": "cc-sess-1",
            "cwd": "/home/mario/Work/Local-AI-Dash"
        }),
    )
    .await;

    // Allow background SQLite batch writer a brief moment to flush.
    let mut list_json = json!({});
    for _ in 0..20 {
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        list_json = client
            .get(format!("{daemon_url}/api/v1/traces?limit=50"))
            .send()
            .await
            .expect("list traces")
            .json()
            .await
            .expect("json");
        if list_json["total"].as_u64().unwrap_or(0) >= 8 {
            break;
        }
    }

    let nodes: Vec<&str> = list_json["facets"]["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(
        nodes.contains(&"antigravity") && nodes.contains(&"anthropic") && nodes.contains(&"gpu-worker"),
        "expected antigravity, anthropic, and gpu-worker in trace facets, got {nodes:?}"
    );

    let spans = list_json["spans"].as_array().unwrap();
    let agy_root = spans
        .iter()
        .find(|s| s["node"] == "antigravity" && s["span_kind"] == "AGENT" && s["parent_span_id"].is_null())
        .expect("Antigravity root AGENT span must exist");
    let agy_trace_id = agy_root["trace_id"].as_str().unwrap();

    // Fetch full waterfall detail for Antigravity's trace_id
    let detail: Value = client
        .get(format!("{daemon_url}/api/v1/traces/{agy_trace_id}"))
        .send()
        .await
        .expect("trace detail")
        .json()
        .await
        .expect("detail json");
    let tree = detail["spans"].as_array().unwrap();
    assert!(
        tree.len() >= 6,
        "expected root AGENT + read_file + mcp tool + linked LLM + subagent AGENT + subagent tool, got {}: {tree:?}",
        tree.len()
    );

    let mcp_tool = tree
        .iter()
        .find(|s| s["span_kind"] == "TOOL" && s["span_name"] == "mcp:murmur.delegate")
        .expect("mcp:murmur.delegate TOOL span");
    let linked_llm = tree
        .iter()
        .find(|s| s["node"] == "gpu-worker" && s["span_kind"] == "LLM")
        .expect("proxied LLM call must attach into active Antigravity trace_id");
    assert_eq!(
        linked_llm["parent_span_id"].as_str(),
        mcp_tool["span_id"].as_str(),
        "proxied LLM span should parent directly under active mcp:murmur.delegate TOOL span"
    );

    let sub_agent = tree
        .iter()
        .find(|s| s["span_kind"] == "AGENT" && s["span_name"] == "Trace Auditor")
        .expect("Trace Auditor subagent AGENT span");
    assert_eq!(
        sub_agent["parent_span_id"].as_str(),
        agy_root["span_id"].as_str()
    );
    let sub_tool = tree
        .iter()
        .find(|s| s["span_kind"] == "TOOL" && s["span_name"] == "run_command")
        .expect("subagent run_command TOOL span");
    assert_eq!(
        sub_tool["parent_span_id"].as_str(),
        sub_agent["span_id"].as_str()
    );

    // Swarm state must carry the real SQLite trace_id on the vendor subagent run so clicking
    // "View in Traces" on a vendor Pod/Petal jumps straight to the connected waterfall.
    let swarm_json: Value = client
        .get(format!("{daemon_url}/api/v1/swarm/state"))
        .send()
        .await
        .expect("swarm state")
        .json()
        .await
        .expect("swarm json");
    let sub_swarm_run = swarm_json["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["agent_name"].as_str() == Some("Trace Auditor"))
        .expect("Trace Auditor run in swarm state");
    assert_eq!(
        sub_swarm_run["trace_id"].as_str(),
        Some(agy_trace_id),
        "vendor subagent Swarm run must carry the real SQLite trace_id"
    );

    // A background proxied LLM call arriving shortly after parent Stop must still connect back
    // into the just-finished Antigravity turn's trace waterfall.
    let bg_llm = client
        .post(format!("{daemon_url}/v1/chat/completions"))
        .header("X-Murmur-Orchestrator", "Antigravity")
        .header("X-Murmur-Workspace", "/home/mario/Work/Local-AI-Dash")
        .json(&json!({
            "model": "gpu-worker/worker-coder",
            "messages": [{ "role": "user", "content": "post-stop background job" }],
            "stream": false
        }))
        .send()
        .await
        .expect("bg proxy llm");
    assert_eq!(bg_llm.status(), StatusCode::OK);
    let mut bg_linked = false;
    for _ in 0..20 {
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        let det2: Value = client
            .get(format!("{daemon_url}/api/v1/traces/{agy_trace_id}"))
            .send()
            .await
            .expect("detail2")
            .json()
            .await
            .expect("detail2 json");
        if det2["spans"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|s| s["node"] == "gpu-worker" && s["span_kind"] == "LLM")
            .count()
            >= 2
        {
            bg_linked = true;
            break;
        }
    }
    assert!(
        bg_linked,
        "post-Stop background LLM call must still link back to parent vendor trace_id"
    );

    // Claude Code trace also persisted cleanly with AGENT root + Bash TOOL child
    let cc_root = spans
        .iter()
        .find(|s| s["node"] == "anthropic" && s["span_kind"] == "AGENT")
        .expect("Claude Code AGENT span must exist");
    let cc_trace_id = cc_root["trace_id"].as_str().unwrap();
    let cc_detail: Value = client
        .get(format!("{daemon_url}/api/v1/traces/{cc_trace_id}"))
        .send()
        .await
        .expect("cc detail")
        .json()
        .await
        .expect("cc detail json");
    let cc_tree = cc_detail["spans"].as_array().unwrap();
    assert!(
        cc_tree
            .iter()
            .any(|s| s["span_kind"] == "TOOL" && s["span_name"] == "Bash"),
        "Claude Code trace must include Bash TOOL span: {cc_tree:?}"
    );
}

#[path = "router_integration/cut_off.rs"]
mod cut_off;

#[path = "router_integration/private.rs"]
mod private;

#[path = "router_integration/borrow.rs"]
mod borrow;

#[path = "router_integration/vendor_accounts.rs"]
mod vendor_accounts;

#[path = "router_integration/delegate_cut_off.rs"]
mod delegate_cut_off;
