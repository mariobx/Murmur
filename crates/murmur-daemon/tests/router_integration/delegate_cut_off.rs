//! Answers that are cut off must not be reported as finished work.
use super::*;

const HALF: &str = r#"{"choices":[{"delta":{"content":"half"}}]}"#;
const STOP: &str = r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#;
const LENGTH: &str = r#"{"choices":[{"delta":{},"finish_reason":"length"}]}"#;

struct Setup {
    daemon: String,
    /// What the model was asked, in order.
    seen: Arc<Mutex<Vec<String>>>,
    dir: tempfile::TempDir,
    _tasks: [tokio::task::JoinHandle<()>; 2],
}

/// A model that gives these answers in turn, and then keeps giving the last one. `data:` lines are
/// made from a list, and an object is sent as it is.
async fn setup(answers: Vec<Value>) -> Setup {
    let dir = tempfile::tempdir().unwrap();
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let log = Arc::clone(&seen);
    let model = Router::new()
        .route("/v1/models", get(|| async { Json(json!({ "data": [{ "id": "coder" }] })) }))
        .route("/v1/chat/completions", post(move |Json(body): Json<Value>| async move {
            let mut log = log.lock().unwrap();
            let answer = &answers[log.len().min(answers.len() - 1)];
            log.push(body["messages"].to_string());
            let Some(lines) = answer.as_array() else { return Json(answer.clone()).into_response() };
            let text: String = lines.iter().map(|line| format!("data: {}\n\n", line.as_str().unwrap())).collect();
            ([(header::CONTENT_TYPE, "text/event-stream")], text).into_response()
        }));
    let (url, model) = spawn_axum(model).await;
    let base = build_test_daemon(closed_local_url(), closed_local_url(), closed_local_url(), dir.path().join("secrets.env"));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mut config = base.config.clone();
    config.port = addr.port();
    let store = TelemetryStore::open_in_memory().unwrap();
    let state = Arc::new(DaemonState::new(config, store, TelemetryCollector::new()));
    state.upsert_remote_node(murmur_core::RemoteNode {
        name: "gpu".into(), url: format!("{url}/v1"), ephemeral: true, api_key_env: None,
        protocol: murmur_core::RemoteProtocol::OpenAi,
    });
    let app = build_router(state);
    let daemon = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Setup { daemon: format!("http://{addr}"), seen, dir, _tasks: [model, daemon] }
}

impl Setup {
    async fn run(&self, tool: &str, args: Value) -> (bool, Value) {
        let (_, body) = call_mcp_tool(&reqwest::Client::new(), &self.daemon, None, tool, args).await;
        let text = body["result"]["content"][0]["text"].as_str().unwrap();
        (body["result"]["isError"] == true, serde_json::from_str(text).unwrap_or(json!(text)))
    }

    async fn delegate(&self, extra: Value) -> (bool, Value) {
        let mut args = json!({ "prompt": "Write it", "model": "gpu/coder" });
        args.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        self.run("delegate", args).await
    }
}

fn whole(content: &str, reason: &str) -> Value {
    json!({ "choices": [{ "message": { "content": content }, "finish_reason": reason }] })
}

#[tokio::test]
async fn a_finished_answer_is_a_success_however_the_server_ends_it() {
    for answer in [json!([HALF, STOP, "[DONE]"]), json!([HALF, STOP]), json!([HALF, "[DONE]"]), whole("half", "stop")] {
        let (error, reply) = setup(vec![answer.clone()]).await.delegate(json!({})).await;
        assert!(!error && reply["ok"] == true && reply.get("error").is_none(), "{answer}: {reply}");
        assert_eq!(reply["content"], "half", "{answer}");
    }
}

#[tokio::test]
async fn an_answer_that_breaks_off_is_an_error_and_keeps_its_text() {
    let setup = setup(vec![json!([HALF])]).await;
    for extra in [json!({}), json!({ "verify_cmd": "true" })] {
        let (error, reply) = setup.delegate(extra).await;
        assert!(error && reply["ok"] == false, "{reply}");
        assert!(reply["error"].as_str().unwrap().contains("broke off"), "{reply}");
        assert_eq!(reply["content"], "half");
        assert_ne!(reply["verified"], true);
    }
}

#[tokio::test]
async fn an_answer_cut_off_at_the_length_limit_is_an_error_and_keeps_its_text() {
    for answer in [json!([HALF, LENGTH, "[DONE]"]), whole("half", "length"), whole("half", "LENGTH")] {
        let (error, reply) = setup(vec![answer.clone()]).await.delegate(json!({ "max_tokens": 5 })).await;
        assert!(error && reply["ok"] == false, "{answer}: {reply}");
        assert_eq!((&reply["finish_reason"], &reply["content"]), (&json!("length"), &json!("half")));
        assert!(reply["error"].as_str().unwrap().contains("max_tokens"), "{reply}");
    }
}

#[tokio::test]
async fn a_cut_off_answer_never_passes_its_check_but_is_tried_again() {
    let cut = json!([HALF, LENGTH, "[DONE]"]);
    let setup_one = setup(vec![cut.clone(), json!([HALF, STOP, "[DONE]"])]).await;
    let (error, reply) = setup_one.delegate(json!({ "verify_cmd": "grep -q half answer.txt" })).await;
    assert!(!error, "{reply}");
    assert_eq!((&reply["verified"], &reply["attempts"]), (&json!(true), &json!(2)));
    let seen = setup_one.seen.lock().unwrap().clone();
    assert!(seen.len() == 2 && seen[1].contains("cut off at the length limit"), "{seen:?}");

    let always = setup(vec![cut]).await;
    let (error, reply) = always.delegate(json!({ "verify_cmd": "true", "retries": 1 })).await;
    assert!(error && reply["ok"] == false, "{reply}");
    assert_eq!((&reply["verified"], &reply["attempts"]), (&json!(false), &json!(2)));
    assert_eq!(always.seen.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn a_batch_counts_cut_off_answers_as_failed() {
    let setup = setup(vec![json!([HALF, LENGTH, "[DONE]"]), json!([HALF, STOP]), json!([HALF])]).await;
    let task = json!({ "prompt": "Write it", "model": "gpu/coder" });
    let (_, batch) = setup.run("delegate_parallel", json!({ "tasks": [task, task, task] })).await;
    assert_eq!(batch["succeeded"], 1, "{batch}");
}

#[tokio::test]
async fn a_file_is_never_written_from_an_answer_that_broke_off() {
    let first = r#"{"choices":[{"delta":{"content":"```\nfirst line\n"}}]}"#;
    let all = r#"{"choices":[{"delta":{"content":"```\nfirst line\nlast line\n```"}}]}"#;
    for (answers, written) in [(vec![json!([first])], false), (vec![json!([first]), json!([all, STOP])], true)] {
        let setup = setup(answers).await;
        let workspace = setup.dir.path().join("ws");
        fs::create_dir_all(workspace.join(".git")).unwrap();
        let (_, reply) = setup.run("orchestrate_file", json!({
            "workspace": workspace, "target": "out.txt", "spec": "Write two lines",
            "node": "gpu", "model": "coder", "verify_cmd": "grep -q 'first line' out.txt", "retries": 1,
        })).await;
        let file = fs::read_to_string(workspace.join("out.txt")).ok();
        if written {
            assert!(file.is_some_and(|text| text.contains("last line")), "{reply}");
        } else {
            assert!(file.is_none() && reply["ok"] != true, "{file:?} {reply}");
            assert!(reply.to_string().contains("broke off"), "{reply}");
        }
    }
}
