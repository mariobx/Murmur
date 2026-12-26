use murmur_core::{TelemetryCollector, TelemetryStore};

use super::*;

/// Repeats what it is told. "wait" goes on until it is cancelled, and "run" asks for permission
/// and repeats the answer.
const ECHO: &str = r#"
sleep 300 & echo $! > child
send() { echo "{\"jsonrpc\":\"2.0\",$1}"; }
while read -r l; do
  id=$(echo "$l" | sed 's/.*"id":\("[^"]*"\|[0-9]*\).*/\1/')
  case "$l" in
    *'"initialize"'*) send "\"id\":$id,\"result\":{\"protocolVersion\":1}" ;;
    *'"session/new"'*) send "\"id\":$id,\"result\":{\"sessionId\":\"s1\"}" ;;
    *'"session/cancel"'*) send "\"id\":$turn,\"result\":{\"stopReason\":\"cancelled\"}" ;;
    *'"optionId"'*)
      send "\"method\":\"session/update\",\"params\":{\"sessionId\":\"s1\",\"update\":{\"sessionUpdate\":\"agent_message_chunk\",\"content\":{\"type\":\"text\",\"text\":\"$(echo "$l" | sed 's/.*"optionId":"\([^"]*\)".*/\1/')\"}}}"
      send "\"id\":$turn,\"result\":{\"stopReason\":\"end_turn\"}" ;;
    *'"session/prompt"'*)
      turn=$id
      text=$(echo "$l" | sed 's/.*"text":"\([^"]*\)".*/\1/')
      if [ "$text" = run ]; then
        send "\"id\":77,\"method\":\"session/request_permission\",\"params\":{\"sessionId\":\"s1\",\"toolCall\":{\"toolCallId\":\"t1\",\"rawInput\":{\"command\":\"make\"}},\"options\":[{\"optionId\":\"always\",\"name\":\"Always\",\"kind\":\"allow_always\"},{\"optionId\":\"once\",\"name\":\"Once\",\"kind\":\"allow_once\"},{\"optionId\":\"no\",\"name\":\"No\",\"kind\":\"reject_once\"}]}"
        continue
      fi
      send "\"method\":\"session/update\",\"params\":{\"sessionId\":\"s1\",\"update\":{\"sessionUpdate\":\"agent_message_chunk\",\"content\":{\"type\":\"text\",\"text\":\"you said $text\"}}}"
      [ "$text" = wait ] || send "\"id\":$id,\"result\":{\"stopReason\":\"end_turn\"}" ;;
  esac
done
"#;

fn echo(_: &AppConfig) -> Result<Launch, String> {
    Ok(Launch { program: "sh".into(), args: vec!["-c".into(), ECHO.into()], ..Launch::default() })
}

struct Daemon {
    url: String,
    token: String,
    folder: tempfile::TempDir,
    state: Arc<DaemonState>,
    client: reqwest::Client,
}

async fn daemon(agent_control: bool, with_token: bool) -> Daemon {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("token");
    let token = AgentToken::create(&path).unwrap();
    let config = AppConfig {
        agent_control,
        allowed_origins: vec!["https://chat.example.com".into()],
        ..AppConfig::default()
    };
    let store = TelemetryStore::open_in_memory().unwrap();
    let mut state = DaemonState::new(config, store, TelemetryCollector::new());
    if with_token {
        state = state.with_agent_token(AgentToken::load(&path));
    }
    state.agents.launch = echo;
    let state = Arc::new(state);
    let app = crate::build_router(Arc::clone(&state));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/api/v1/agents", listener.local_addr().unwrap());
    let app = app.into_make_service_with_connect_info::<SocketAddr>();
    tokio::spawn(async move { axum::serve(listener, app).await });
    Daemon { url, token, folder, state, client: reqwest::Client::new() }
}

impl Daemon {
    async fn call(&self, method: Method, path: &str, body: Value) -> (StatusCode, Value) {
        let request = self.client.request(method, format!("{}{path}", self.url));
        let answer = request.bearer_auth(&self.token).json(&body).send().await.unwrap();
        (answer.status(), answer.json().await.unwrap())
    }

    async fn start(&self) -> String {
        let (status, agent) = self.call(Method::POST, "", json!({ "folder": self.folder.path() })).await;
        assert_eq!(status, StatusCode::OK, "{agent}");
        agent["id"].as_str().unwrap().to_string()
    }

    async fn say(&self, id: &str, text: &str) -> StatusCode {
        self.call(Method::POST, &format!("/{id}/messages"), json!({ "text": text })).await.0
    }

    /// Reads events from `after` until one of type `last`.
    async fn read(&self, id: &str, mut after: u64, last: &str) -> (Vec<Value>, u64) {
        let mut events = Vec::new();
        while events.last().is_none_or(|event: &Value| event["type"] != last) {
            let path = format!("/{id}/events?after={after}");
            let (status, page) = self.call(Method::GET, &path, Value::Null).await;
            assert_eq!(status, StatusCode::OK);
            events.extend(page["events"].as_array().unwrap().clone());
            after = page["next"].as_u64().unwrap();
        }
        (events, after)
    }

    fn child(&self) -> rustix::process::Pid {
        let id = std::fs::read_to_string(self.folder.path().join("child")).unwrap();
        rustix::process::Pid::from_raw(id.trim().parse().unwrap()).unwrap()
    }
}

/// Waits for the process to go: the one that started it is gone too, so init has to clean it up.
async fn assert_ends(child: rustix::process::Pid) {
    for _ in 0..100 {
        if rustix::process::test_kill_process(child).is_err() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("still running");
}

#[tokio::test]
async fn an_agent_can_be_started_messaged_cancelled_and_removed() {
    let daemon = daemon(true, true).await;
    let id = daemon.start().await;
    assert_eq!(daemon.say(&id, "one").await, StatusCode::OK);
    let (events, next) = daemon.read(&id, 0, "turn_ended").await;
    assert_eq!(
        events,
        [
            json!({ "type": "user", "data": "one" }),
            json!({ "type": "text", "data": "you said one" }),
            json!({ "type": "turn_ended", "data": { "reason": "end_turn" } }),
        ]
    );

    assert_eq!(daemon.say(&id, "wait").await, StatusCode::OK);
    assert_eq!(daemon.say(&id, "too early").await, StatusCode::CONFLICT);
    let (_, list) = daemon.call(Method::GET, "", Value::Null).await;
    assert_eq!(list["agents"][0]["working"], true);
    assert_eq!(list["agents"][0]["session_id"], "s1");
    daemon.call(Method::POST, &format!("/{id}/cancel"), Value::Null).await;
    let (events, next) = daemon.read(&id, next, "turn_ended").await;
    assert_eq!(events.last().unwrap()["data"]["reason"], "cancelled");
    assert!(events.iter().all(|event| event["data"] != "too early"));

    // A request that is waiting for events learns that the agent stopped.
    let child = daemon.child();
    let path = format!("/{id}");
    let (ended, removed) =
        tokio::join!(daemon.read(&id, next, "ended"), daemon.call(Method::DELETE, &path, Value::Null));
    assert_eq!(ended.0.len(), 1);
    assert_eq!(removed.0, StatusCode::OK);
    assert_ends(child).await;
    assert_eq!(daemon.say(&id, "gone").await, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_permission_request_waits_for_one_answer() {
    let daemon = daemon(true, true).await;
    let id = daemon.start().await;
    let mut next = 0;
    for (option, given) in [(json!("once"), "once"), (json!("no"), "no"), (Value::Null, "no")] {
        daemon.say(&id, "run").await;
        let (events, after) = daemon.read(&id, next, "permission").await;
        let request = events.last().unwrap();
        assert_eq!(request["data"]["call"]["rawInput"]["command"], "make");
        assert_eq!(request["data"]["options"].as_array().unwrap().len(), 2);
        let (_, list) = daemon.call(Method::GET, "", Value::Null).await;
        assert_eq!(list["agents"][0]["waiting"], json!([request]));

        let number = request["data"]["id"].as_u64().unwrap();
        let answer = |kind: &str, number: u64, body| {
            let path = format!("/{id}/{kind}/{number}");
            let daemon = &daemon;
            async move { daemon.call(Method::POST, &path, body).await.0 }
        };
        for wrong in [
            answer("permissions", number, json!({ "option": "always" })).await,
            answer("permissions", number + 1, json!({ "option": "once" })).await,
            answer("questions", number, json!({ "answers": {} })).await,
        ] {
            assert_eq!(wrong, StatusCode::CONFLICT);
        }
        assert_eq!(answer("permissions", number, json!({ "option": option })).await, StatusCode::OK);
        assert_eq!(answer("permissions", number, json!({ "option": "once" })).await, StatusCode::CONFLICT);

        let (events, after) = daemon.read(&id, after, "turn_ended").await;
        assert_eq!(events[0], json!({ "type": "settled", "data": { "id": number, "answer": option } }));
        assert_eq!(events[1]["data"], given);
        let (_, list) = daemon.call(Method::GET, "", Value::Null).await;
        assert_eq!(list["agents"][0]["waiting"], json!([]));
        next = after;
    }
    daemon.state.agents.stop_all().await;
}

#[tokio::test]
async fn stopping_the_daemon_stops_its_agents() {
    let daemon = daemon(true, true).await;
    daemon.start().await;
    let child = daemon.child();
    daemon.state.agents.stop_all().await;
    assert_ends(child).await;
    let (status, _) = daemon.call(Method::POST, "", json!({ "folder": daemon.folder.path() })).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn bad_folders_and_too_many_agents_are_refused() {
    let daemon = daemon(true, true).await;
    for folder in ["", ".", "/no/such/folder", "/etc/hostname"] {
        let (status, _) = daemon.call(Method::POST, "", json!({ "folder": folder })).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{folder}");
    }
    for _ in 0..MAX_AGENTS {
        daemon.start().await;
    }
    let (status, _) = daemon.call(Method::POST, "", json!({ "folder": daemon.folder.path() })).await;
    assert_eq!(status, StatusCode::CONFLICT);
    daemon.state.agents.stop_all().await;
}

#[tokio::test]
async fn it_is_off_without_the_setting_or_a_token() {
    for (setting, token) in [(false, true), (true, false), (false, false)] {
        let daemon = daemon(setting, token).await;
        for (method, path) in [
            (Method::GET, ""), (Method::POST, ""), (Method::DELETE, "/x"), (Method::GET, "/x/events"),
            (Method::POST, "/x/messages"), (Method::POST, "/x/cancel"),
            (Method::POST, "/x/permissions/1"), (Method::POST, "/x/questions/1"),
        ] {
            let (status, _) = daemon.call(method, path, json!({ "folder": "/", "text": "" })).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{setting} {token} {path}");
        }
    }
    assert!(!AppConfig::default().agent_control);
}

#[tokio::test]
async fn every_route_needs_the_token() {
    let daemon = daemon(true, true).await;
    for (method, path) in [
        (Method::GET, ""), (Method::POST, ""), (Method::DELETE, "/x"), (Method::GET, "/x/events"),
        (Method::POST, "/x/messages"), (Method::POST, "/x/cancel"),
        (Method::POST, "/x/permissions/1"), (Method::POST, "/x/questions/1"),
    ] {
        for token in [None, Some("wrong")] {
            let mut request = daemon.client.request(method.clone(), format!("{}{path}", daemon.url));
            if let Some(token) = token {
                request = request.bearer_auth(token);
            }
            let status = request.send().await.unwrap().status();
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {path}");
        }
    }
}

#[tokio::test]
async fn only_murmurs_own_page_may_ask() {
    let daemon = daemon(true, true).await;
    let own = daemon.url.strip_suffix("/api/v1/agents").unwrap();
    let port = own.rsplit_once(':').unwrap().1;
    for (headers, allowed) in [
        (vec![], true),
        (vec![("origin", own)], true),
        (vec![("sec-fetch-site", "same-origin")], true),
        (vec![("host", &*format!("localhost:{port}")), ("origin", &*format!("http://localhost:{port}"))], true),
        (vec![("origin", "http://localhost:3000")], false),
        (vec![("origin", "https://chat.example.com")], false),
        (vec![("origin", "null")], false),
        (vec![("origin", own), ("origin", own)], false),
        (vec![("sec-fetch-site", "same-site")], false),
        (vec![("sec-fetch-site", "cross-site")], false),
        (vec![("host", "murmur")], false),
        (vec![("host", "192.168.1.5:11435")], false),
        (vec![("host", "localhost.example.com")], false),
    ] {
        let mut request = daemon.client.get(&daemon.url).bearer_auth(&daemon.token);
        for (name, value) in &headers {
            request = request.header(*name, *value);
        }
        let expected = if allowed { StatusCode::OK } else { StatusCode::FORBIDDEN };
        assert_eq!(request.send().await.unwrap().status(), expected, "{headers:?}");
    }
}

#[tokio::test]
async fn other_machines_are_refused() {
    let daemon = daemon(true, true).await;
    for (peer, expected) in [
        (Some("127.0.0.1:5000"), StatusCode::OK),
        (Some("192.168.1.5:5000"), StatusCode::FORBIDDEN),
        (None, StatusCode::FORBIDDEN),
    ] {
        // Makes the requests look as if they came from `peer`.
        let pretend = axum::middleware::from_fn(move |mut request: Request, next: Next| {
            request.extensions_mut().remove::<ConnectInfo<SocketAddr>>();
            if let Some(peer) = peer {
                request.extensions_mut().insert(ConnectInfo(peer.parse::<SocketAddr>().unwrap()));
            }
            next.run(request)
        });
        let app = crate::build_router(Arc::clone(&daemon.state)).layer(pretend);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/api/v1/agents", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        let answer = daemon.client.get(url).bearer_auth(&daemon.token).send().await.unwrap();
        assert_eq!(answer.status(), expected, "{peer:?}");
    }
}

#[test]
fn a_long_conversation_drops_its_oldest_events() {
    let mut log = Log::default();
    for _ in 0..10 {
        log.push(AgentEvent::Text("x".repeat(MAX_LOG_BYTES / 4)));
    }
    assert!(log.bytes <= MAX_LOG_BYTES);
    let page = log.after(0);
    assert!(page.missed && page.events.len() == 3 && page.next == 10);
    let page = log.after(9);
    assert!(!page.missed && page.events.len() == 1);
    assert!(log.after(10).events.is_empty() && log.after(99).events.is_empty());
}
