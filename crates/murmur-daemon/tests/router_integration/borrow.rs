//! Requester side. Thisbe is an isolated loopback fixture with synthetic grants.
use super::*;

const CHILD: &str = "MURMUR_TEST_THISBE_REQUESTER";
const KEY: &str = "fixture-only-thisbe-key";
const PRIVATE: &str = "BORROW_PRIVATE_";
const EXACT: &str = "thisbe/alex/box/named";
const AUTO: &str = "thisbe/alex/box/chosen";

struct Fake {
    folder: String,
    requests: Mutex<Vec<(String, bool)>>,
}

impl Fake {
    fn allowed(&self, headers: &HeaderMap) -> bool {
        headers.get(header::AUTHORIZATION).is_some_and(|v| v == format!("Bearer {KEY}").as_str())
            && headers.get("x-thisbe-folder").is_some_and(|v| v == self.folder.as_str())
    }
}

async fn peers(State(fake): State<Arc<Fake>>, headers: HeaderMap) -> Response {
    if !fake.allowed(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    ([("x-thisbe-project", "project")], Json(json!({"peers":[
        {"id":"alex","person":"Fixture Alex","online":true,"models":[
            {"id":"box/named","project":"project","available":true,"auto":false},
            {"id":"box/disabled","project":"project","available":false,"auto":true},
            {"id":"box/wrong","project":"elsewhere","available":true,"auto":true},
            {"id":"box/chosen","project":"project","available":true,"auto":true}
        ]}
    ]}))).into_response()
}

async fn answer(State(fake): State<Arc<Fake>>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    let model = body["model"].as_str().unwrap().to_owned();
    let automatic = headers.get("x-thisbe-auto").is_some_and(|v| v == "1");
    fake.requests.lock().unwrap().push((model.clone(), automatic));
    assert!(fake.allowed(&headers));
    assert!(body.get("workspace").is_none());
    let prompt = body["messages"].as_array().unwrap().last().unwrap()["content"].as_str().unwrap();
    if prompt == "BORROW_PRIVATE_BUSY" {
        return (StatusCode::TOO_MANY_REQUESTS, Json(json!({
            "error":{"code":"owner_busy","message":"BORROW_PRIVATE_FAILURE"}
        }))).into_response();
    }
    assert_eq!(prompt, "BORROW_PRIVATE_INPUT");
    let out = "BORROW_PRIVATE_OUTPUT";
    let mut builder = Response::builder()
        .header("x-thisbe-person", "Fixture%20Alex")
        .header("x-thisbe-model", &model);
    let usage = json!({"prompt_tokens":7,"completion_tokens":3,"total_tokens":10});
    let content = if body["stream"] == true {
        builder = builder.header(header::CONTENT_TYPE, "text/event-stream");
        let chunk = json!({"choices":[{"index":0,"delta":{"content":out},"finish_reason":"stop"}],"usage":usage});
        format!("data: {chunk}\n\ndata: [DONE]\n\n")
    } else {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
        json!({
            "id":"fixture-id","model":model,"usage":usage,
            "choices":[{"index":0,"message":{"role":"assistant","content":out},"finish_reason":"stop"}]
        }).to_string()
    };
    builder.body(Body::from(content)).unwrap()
}

fn metadata(text: &str) {
    assert!(!text.contains(PRIVATE), "private message in metadata");
    assert!(!text.contains(KEY), "Thisbe key in metadata");
}

#[tokio::test]
async fn project_scoped_peer_mcp() {
    // Isolate THISBE_HOME and all per-user caches without changing another test's environment.
    let Some(home) = std::env::var_os(CHILD) else {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "borrow::project_scoped_peer_mcp", "--nocapture"])
            .current_dir(&home)
            .env_clear()
            .env(CHILD, &home)
            .env("HOME", &home)
            .env("THISBE_HOME", &home)
            .env("XDG_CONFIG_HOME", home.join("config"))
            .status().unwrap();
        assert!(status.success() && home.join("tested").is_file());
        return;
    };
    let home = std::path::PathBuf::from(home);
    let folder = home.join("project with spaces");
    fs::create_dir(&folder).unwrap();
    let fake = Arc::new(Fake {
        folder: percent_encoding::utf8_percent_encode(
            folder.to_str().unwrap(), percent_encoding::NON_ALPHANUMERIC,
        ).to_string(),
        requests: Mutex::default(),
    });
    let app = Router::new()
        .route("/v1/peers", get(peers))
        .route("/v1/peers/alex/chat/completions", post(answer))
        .with_state(Arc::clone(&fake));
    let (url, _server) = spawn_axum(app).await;
    let mut file = tempfile::NamedTempFile::new_in(&home).unwrap();
    serde_json::to_writer(&mut file, &json!({"version":1, "url":url, "key":KEY})).unwrap();
    file.persist(home.join("models.json")).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mut state = build_test_daemon(
        closed_local_url(), closed_local_url(), closed_local_url(), home.join("secrets.env"),
    );
    // MCP sends its completion request back through the local gateway.
    Arc::get_mut(&mut state).unwrap().config.port = addr.port();
    let mut events = state.events_tx.subscribe();
    let daemon = |ip: [u8; 4]| {
        let peer = std::net::SocketAddr::from((ip, 40001));
        build_router(Arc::clone(&state)).layer(axum::Extension(axum::extract::ConnectInfo(peer)))
    };
    let local = format!("http://{addr}");
    let local_app = daemon([127, 0, 0, 1]);
    let _local = tokio::spawn(async move { axum::serve(listener, local_app).await });
    let (remote, _remote) = spawn_axum(daemon([192, 0, 2, 44])).await;
    let client = reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(10)).build().unwrap();
    let run = async |url: &str, tool: &str, args: Value| {
        let (status, response) = call_mcp_tool(&client, url, None, tool, args).await;
        assert_eq!(status, StatusCode::OK);
        assert!(!response.to_string().contains(KEY));
        let result = &response["result"];
        let text = result["content"][0]["text"].as_str().unwrap();
        (result["isError"] == true, serde_json::from_str::<Value>(text).unwrap_or(json!(text)))
    };
    for compact in [false, true] {
        let args = json!({"workspace":folder,"compact":compact});
        let (failed, fleet) = run(&local, "list_fleet", args.clone()).await;
        assert!(!failed);
        let entries = fleet["peer_models"].as_array().unwrap();
        for (model, automatic) in [(EXACT, false), (AUTO, true)] {
            assert!(entries.iter().any(|e| e["model"] == model && e["person"] == "Fixture Alex"
                && e["auto"] == automatic && e["available"] == true && e["place"] == "peer"));
        }
        assert!(!fleet.to_string().contains("box/wrong"));
        for (url, options) in [
            (&remote, args),
            (&local, json!({})),
            (&local, json!({"workspace":folder,"stay_home":true})),
        ] {
            let (err, result) = run(url, "list_fleet", options).await;
            assert!(!err);
            assert!(!result.to_string().contains("Fixture Alex"));
            assert!(result["peer_models"].as_array().is_none_or(Vec::is_empty));
        }
    }

    // A batch-level restriction must take precedence over any per-task choice.
    let task = json!({"workspace":folder,"model":EXACT,"prompt":"BORROW_PRIVATE_INPUT","stay_home":false});
    for (url, stay) in [(&remote, false), (&local, true)] {
        let (error, refusal) = run(url, "delegate_parallel", json!({
            "stay_home":stay, "tasks":[task]
        })).await;
        assert!(error);
        metadata(&refusal.to_string());
    }
    for suffix in ["wrong", "disabled", "unknown"] {
        let (error, refusal) = run(&local, "delegate", json!({
            "workspace":folder, "model":format!("thisbe/alex/box/{suffix}"), "prompt":"BORROW_PRIVATE_INPUT"
        })).await;
        assert!(error);
        metadata(&refusal.to_string());
    }
    assert!(fake.requests.lock().unwrap().is_empty());

    for model in [EXACT, "thisbe/auto"] {
        let request = json!({"workspace":folder,"model":model,"prompt":"BORROW_PRIVATE_INPUT"});
        let mut stay = request.clone();
        stay["stay_home"] = json!(true);
        let mut missing = request.clone();
        missing.as_object_mut().unwrap().remove("workspace");
        for (url, args) in [(&remote, request.clone()), (&local, stay), (&local, missing)] {
            let (error, refusal) = run(url, "delegate", args).await;
            assert!(error, "out-of-scope request succeeded");
            metadata(&refusal.to_string());
        }
        let (error, answer) = run(&local, "delegate", request).await;
        assert!(!error, "{answer}");
        assert_eq!(answer["person"], "Fixture Alex");
        assert_eq!(answer["model"], if model == EXACT { EXACT } else { AUTO });
        assert_eq!(answer["content"], "BORROW_PRIVATE_OUTPUT");
    }
    let (err, refusal) = run(&local, "delegate", json!({
        "workspace":folder,"model":"thisbe/auto","prompt":"BORROW_PRIVATE_BUSY"
    })).await;
    assert!(err);
    metadata(&refusal.to_string());
    assert_eq!(*fake.requests.lock().unwrap(), vec![
        ("box/named".to_owned(), false),
        ("box/chosen".to_owned(), true),
        ("box/chosen".to_owned(), true),
    ], "unexpected retry or out-of-scope POST");
    let snapshot = serde_json::to_string(&state.swarm_snapshot()).unwrap();
    metadata(&snapshot);
    assert!(snapshot.contains("Fixture Alex"));
    while let Ok(event) = events.try_recv() {
        metadata(&serde_json::to_string(&event).unwrap());
    }
    fs::write(home.join("tested"), "ok").unwrap();
}
