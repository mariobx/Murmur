//! A single mock provider serves twenty distinct accounts on the same model.
#![cfg(unix)]

use super::*;
use murmur_core::ApiAccount;

const CHILD: &str = "MURMUR_TEST_VENDOR_ACCOUNT_HOME";
const MODEL: &str = "shared-coder";
type Requests = Arc<Mutex<Vec<String>>>;

async fn answer(
    State(requests): State<Requests>, headers: HeaderMap, Json(body): Json<Value>,
) -> Result<Json<Value>, StatusCode> {
    assert!(!headers.contains_key("x-murmur-api-account"));
    assert!(!headers.contains_key("x-murmur-api-project"));
    let prompt = body["messages"][0]["content"].as_str().unwrap_or_default();
    requests.lock().unwrap().push(prompt.to_string());
    let account = prompt.strip_prefix("Ask ").ok_or(StatusCode::BAD_REQUEST)?;
    let authorization = headers.get(header::AUTHORIZATION).and_then(|h| h.to_str().ok());
    if body["model"] != MODEL || authorization != Some(format!("Bearer fixture-{account}").as_str()) {
        return Err(StatusCode::BAD_REQUEST);
    }
    // Vary the reply time so returning results in completion order cannot pass.
    if account.starts_with("kimi") {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    Ok(Json(json!({
        "choices": [{"message":{"role":"assistant","content":format!("Answered {account}")}}]
    })))
}

#[tokio::test]
async fn ten_kimi_and_ten_deepseek_accounts() {
    let Some(home) = std::env::var_os(CHILD) else {
        // The account registry and dummy keys must be isolated from other tests and real clients.
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "vendor_accounts::ten_kimi_and_ten_deepseek_accounts", "--nocapture"])
            .current_dir(&home)
            .env_clear()
            .env(CHILD, &home)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", home.join("config"))
            .env("XDG_DATA_HOME", home.join("data"))
            .status()
            .unwrap();
        assert!(status.success());
        assert!(home.join("checked").exists(), "isolated test did not run");
        return;
    };

    let home = std::path::PathBuf::from(home);
    let workspace = home.join("first/project");
    let other = home.join("second/project");
    fs::create_dir_all(&workspace).unwrap();
    fs::create_dir_all(&other).unwrap();
    let requests = Requests::default();
    let provider = Router::new()
        .route("/v1/models", get(|| async { Json(json!({"data":[{"id":MODEL}]})) }))
        .route("/v1/chat/completions", post(answer))
        .with_state(Arc::clone(&requests));
    let (url, provider_task) = spawn_axum(provider).await;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let env_file = home.join("secrets.env");
    let mut state = build_test_daemon(
        closed_local_url(), closed_local_url(), closed_local_url(), env_file.clone(),
    );
    let config = &mut Arc::get_mut(&mut state).unwrap().config;
    config.port = addr.port();
    config.backends.lmstudio_url = closed_local_url();
    config.backends.vllm_url = closed_local_url();
    config.backends.mlx_url = closed_local_url();
    config.backends.sglang_url = closed_local_url();

    let mut accounts = Vec::new();
    let mut keys = String::new();
    for n in 1..=10 {
        for vendor in ["kimi", "deepseek"] {
            let name = format!("{vendor}-{n:02}");
            let connection = format!("{name}-api");
            let key = format!("TEST_{}_KEY_{n}", vendor.to_uppercase());
            keys.push_str(&format!("{key}=fixture-{name}\n"));
            state.upsert_remote_node(RemoteNode {
                name: connection.clone(), url: format!("{url}/v1"), ephemeral: true,
                api_key_env: Some(key), protocol: RemoteProtocol::OpenAi,
            });
            let account = ApiAccount {
                name, connection, project: workspace.clone(), model: MODEL.into(),
            };
            account.save().unwrap();
            accounts.push(account);
        }
    }
    fs::write(&env_file, keys).unwrap();

    let app = build_router(Arc::clone(&state)).layer(axum::Extension(axum::extract::ConnectInfo(addr)));
    let daemon = tokio::spawn(async move { axum::serve(listener, app).await });
    let local = format!("http://{addr}");
    let client = reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(20)).build().unwrap();
    let run = async |tool: &str, args: Value| {
        let (status, response) = call_mcp_tool(&client, &local, None, tool, args).await;
        assert_eq!(status, StatusCode::OK);
        assert!(!response.to_string().contains("fixture-"), "MCP exposed a fixture key");
        let result = &response["result"];
        let text = result["content"][0]["text"].as_str().unwrap();
        (result["isError"] == true, serde_json::from_str::<Value>(text).unwrap_or(json!(text)))
    };

    let model = |a: &ApiAccount| format!("{}/{}", a.connection, a.model);
    let (err, fleet) = run("list_fleet", json!({"workspace":workspace})).await;
    assert!(!err, "{fleet}");
    let entries = fleet["project_accounts"].as_array().unwrap();
    assert_eq!(entries.len(), 20);
    for account in &accounts {
        assert!(entries.iter().any(|e| e["name"] == account.name
            && e["vendor"] == account.connection && e["model"] == model(account)), "{entries:?}");
    }
    let (_, filtered) = run("list_fleet", json!({
        "workspace":workspace, "caller_account":"KIMI-01"
    })).await;
    let others = filtered["project_accounts"].as_array().unwrap();
    assert_eq!(others.len(), 19);
    assert!(others.iter().all(|e| e["name"] != "kimi-01"));

    // Submit all twenty together in reverse registration order.
    let tasks: Vec<_> = accounts.iter().rev().map(|a| json!({
        "account":a.name, "model":model(a), "prompt":format!("Ask {}",a.name)
    })).collect();
    let (err, batch) = run("delegate_parallel", json!({
        "workspace":workspace, "tasks":tasks
    })).await;
    assert!(!err, "{batch}");
    assert_eq!(batch["total"], 20);
    assert_eq!(batch["succeeded"], 20);
    let answers = batch["results"].as_array().unwrap();
    assert_eq!(answers.len(), 20);
    for (reply, a) in answers.iter().zip(accounts.iter().rev()) {
        assert_eq!(reply["model"], model(a));
        assert_eq!(reply["account"], a.name);
        assert_eq!(reply["content"], format!("Answered {}", a.name));
    }
    let mut actual = requests.lock().unwrap().clone();
    let mut expected: Vec<_> = accounts.iter().map(|a| format!("Ask {}", a.name)).collect();
    actual.sort();
    expected.sort();
    assert_eq!(actual, expected, "expected exactly one request per account");

    let task = |a: &ApiAccount| json!({
        "workspace":workspace, "account":a.name, "model":model(a), "prompt":format!("Ask {}",a.name)
    });
    let refused = async |args: Value| {
        let (err, reply) = run("delegate", args.clone()).await;
        assert!(err, "unexpected success for {args}: {reply}");
        assert_eq!(requests.lock().unwrap().len(), 20, "invalid grant reached the provider");
    };
    for (field, value) in [
        ("workspace", json!(other)), ("caller_account", json!("KIMI-01")),
        ("account", json!(accounts[1].name)), ("account", json!("unknown")),
        ("model", json!(format!("{}/different", accounts[0].connection))),
        ("model", json!(model(&accounts[1]))), ("model", json!("auto")),
    ] {
        let mut bad = task(&accounts[0]);
        bad[field] = value;
        refused(bad).await;
    }
    // Simulate removal after MCP validation and before gateway routing.
    let gateway = async |a: &ApiAccount| {
        let folder = workspace.to_str().unwrap();
        let encoded = percent_encoding::utf8_percent_encode(folder, percent_encoding::NON_ALPHANUMERIC);
        let status = client.post(format!("{local}/v1/chat/completions"))
            .header("x-murmur-api-account", &a.name)
            .header("x-murmur-api-project", encoded.to_string())
            .json(&json!({"model":model(a),"messages":[{"role":"user","content":"stale"}]}))
            .send().await.unwrap().status();
        assert_eq!(status, StatusCode::FORBIDDEN);
    };
    accounts[0].remove().unwrap();
    gateway(&accounts[0]).await;
    refused(task(&accounts[0])).await;
    assert!(state.remove_remote_node(&accounts[1].connection));
    gateway(&accounts[1]).await;
    refused(task(&accounts[1])).await;
    fs::write(&env_file, "").unwrap();
    gateway(&accounts[2]).await;
    refused(task(&accounts[2])).await;

    provider_task.abort();
    daemon.abort();
    fs::write(home.join("checked"), "ok").unwrap();
}
