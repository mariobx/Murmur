use murmur_core::{StreamEvent, SwarmEvent, TelemetryCollector, TelemetryStore};

use super::*;

/// Repeats what it is told. "wait" goes on until it is cancelled, and "run" asks for permission
/// and repeats the answer. After "run on" it also keeps working until it is cancelled. "make" is
/// like "run", but names the tool first, as Claude Code does.
const ECHO: &str = r#"
sleep 300 & echo $! > child
send() { echo "{\"jsonrpc\":\"2.0\",$1}"; }
update() { send "\"method\":\"session/update\",\"params\":{\"sessionId\":\"$1\",\"update\":{$2}}"; }
while read -r l; do
  id=$(echo "$l" | sed 's/.*"id":\("*[^",}]*"*\).*/\1/')
  case "$l" in
    *'"initialize"'*) send "\"id\":$id,\"result\":{\"protocolVersion\":1,\"agentCapabilities\":{\"loadSession\":true,\"sessionCapabilities\":{\"list\":{}}}}" ;;
    *'"session/list"'*) send "\"id\":$id,\"result\":{\"sessions\":[{\"sessionId\":\"old-1\",\"cwd\":\"$PWD\",\"title\":\"Blue\"}]}" ;;
    *'"session/load"'*)
      update old-1 '"sessionUpdate":"available_commands_update","availableCommands":[{"name":"resume","description":"Resume"}]'
      send "\"method\":\"session/update\",\"params\":{\"sessionId\":\"old-1\",\"update\":{\"sessionUpdate\":\"user_message_chunk\",\"content\":{\"type\":\"text\",\"text\":\"earlier\"}}}"
      send "\"id\":$id,\"result\":{}" ;;
    *'"session/new"'*) send "\"id\":$id,\"result\":{\"sessionId\":\"s1\"}" ;;
    *'"session/cancel"'*) send "\"id\":$turn,\"result\":{\"stopReason\":\"cancelled\"}" ;;
    *'"optionId"'*)
      send "\"method\":\"session/update\",\"params\":{\"sessionId\":\"s1\",\"update\":{\"sessionUpdate\":\"agent_message_chunk\",\"content\":{\"type\":\"text\",\"text\":\"$(echo "$l" | sed 's/.*"optionId":"\([^"]*\)".*/\1/')\"}}}"
      [ "$text" = "run on" ] || send "\"id\":$turn,\"result\":{\"stopReason\":\"end_turn\"}" ;;
    *'"session/prompt"'*)
      turn=$id
      text=$(echo "$l" | sed 's/.*"text":"\([^"]*\)".*/\1/')
      if [ "$text" = advertise ]; then
        update s1 '"sessionUpdate":"available_commands_update","availableCommands":[{"name":"/project:lint","description":"Lint"},{"name":"project:lint","description":"Repeated"},{"name":"bad name","description":"Invalid"}]'
        update other '"sessionUpdate":"available_commands_update","availableCommands":[{"name":"other","description":"Foreign"}]'
      fi
      if [ "$text" = withdraw ]; then
        update s1 '"sessionUpdate":"available_commands_update","availableCommands":[]'
      fi
      if [ "$text" = private-prompt ]; then
        update s1 '"sessionUpdate":"tool_call","toolCallId":"r","kind":"read","title":"private-title"'
        update s1 '"sessionUpdate":"tool_call_update","toolCallId":"r","rawInput":{"file_path":"/private-dir/SKILL.md"}'
        update s1 '"sessionUpdate":"tool_call_update","toolCallId":"r","status":"completed"'
        update s1 '"sessionUpdate":"tool_call_update","toolCallId":"r","status":"completed"'
        update s1 '"sessionUpdate":"tool_call","toolCallId":"m","title":"mcp__private-server__tool","rawInput":{"token":"private-token"}'
        update s1 '"sessionUpdate":"tool_call","toolCallId":"w","kind":"edit","title":"private-title","status":"in_progress"'
        update s1 '"sessionUpdate":"tool_call","toolCallId":"f","kind":"read","title":"private-title","status":"completed"'
        update s1 '"sessionUpdate":"tool_call","toolCallId":"c","kind":"execute","title":"private-title","rawInput":{"command":"private-command"}'
        update s1 '"sessionUpdate":"compaction_update","compactionId":"c1","status":"in_progress"'
        update s1 '"sessionUpdate":"compaction_update","compactionId":"c1","status":"completed","summary":[{"type":"text","text":"private-summary"}]'
      fi
      if [ "$text" = tool ]; then
        for update in '"sessionUpdate":"tool_call","rawInput":{},"status":"pending"' \
          '"sessionUpdate":"tool_call_update","rawInput":{"command":"make"}' \
          '"sessionUpdate":"tool_call_update","status":"completed"'; do
          echo "{\"jsonrpc\":\"2.0\",\"method\":\"session/update\",\"params\":{\"sessionId\":\"s1\",\"update\":{\"toolCallId\":\"t1\",\"title\":\"Bash\",$update}}}"
        done
      fi
      if [ "$text" = make ]; then
        send "\"method\":\"session/update\",\"params\":{\"sessionId\":\"s1\",\"update\":{\"sessionUpdate\":\"tool_call\",\"toolCallId\":\"t1\",\"title\":\"make\",\"_meta\":{\"claudeCode\":{\"toolName\":\"Bash\"}}}}"
        text=run
      fi
      if [ "$text" = run ] || [ "$text" = "run on" ]; then
        send "\"id\":77,\"method\":\"session/request_permission\",\"params\":{\"sessionId\":\"s1\",\"toolCall\":{\"toolCallId\":\"t1\",\"title\":\"make\",\"rawInput\":{\"command\":\"make\"}},\"options\":[{\"optionId\":\"always\",\"name\":\"Always\",\"kind\":\"allow_always\"},{\"optionId\":\"once\",\"name\":\"Once\",\"kind\":\"allow_once\"},{\"optionId\":\"no\",\"name\":\"No\",\"kind\":\"reject_once\"}]}"
        continue
      fi
      send "\"method\":\"session/update\",\"params\":{\"sessionId\":\"s1\",\"update\":{\"sessionUpdate\":\"agent_message_chunk\",\"content\":{\"type\":\"text\",\"text\":\"you said $text\"}}}"
      [ "$text" = wait ] || send "\"id\":$id,\"result\":{\"stopReason\":\"end_turn\"}" ;;
  esac
done
"#;

fn echo(_: &AppConfig) -> Result<Launch, String> {
    Ok(Launch { name: "Claude Code", program: "sh".into(), args: vec!["-c".into(), ECHO.into()], ..Launch::default() })
}

const KEY: &str = "local key";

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
    let mut state = DaemonState::new(config, store, TelemetryCollector::new())
        .with_config_path(folder.path().join("config.toml"))
        .with_local_key(KEY);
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
        let answer = request.bearer_auth(KEY).json(&body).send().await.unwrap();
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
async fn named_account_list_resume_and_start_share_only_the_selected_profile() {
    let root = tempfile::tempdir().unwrap();
    let project = root.path().canonicalize().unwrap();
    let profile = |name: &str| {
        let mut launch = echo(&AppConfig::default()).unwrap();
        let home = project.join(name);
        std::fs::create_dir(&home).unwrap();
        launch.account = Some(AccountLaunch {
            profile: AgentAccount {
                vendor: "opencode".into(), name: name.into(), home, project: project.clone(),
            },
            port: 11435,
        });
        launch.env.push(("OPENCODE_CONFIG_CONTENT".into(), "ask".into()));
        launch.args[1] = ECHO.replace("sleep 300 & echo $! > child", r#"
            [ "$XDG_DATA_HOME" = "$PWD/$MURMUR_ACCOUNT" ] || exit 1
            [ "$OPENCODE_CONFIG_CONTENT" = "ask" ] || exit 2
        "#).replace("old-1", "$MURMUR_ACCOUNT").replace("s1", "$MURMUR_ACCOUNT");
        launch
    };
    let work = profile("work");
    let other = profile("other");
    let (first, second) = tokio::join!(
        saved_chats(work.clone(), &project), saved_chats(other.clone(), &project)
    );
    assert_eq!(first.unwrap()[0].id, "work");
    assert_eq!(second.unwrap()[0].id, "other");
    let (agent, _events) = Agent::start(work.clone(), &project, None).await.unwrap();
    assert_eq!(agent.session_id, "work");
    agent.stop().await;
    let (agent, _events) = Agent::start(other.clone(), &project, Some("other".into())).await.unwrap();
    assert_eq!(agent.session_id, "other");
    agent.stop().await;
    let wrong = Agent::start(work, &project, Some("other".into())).await.err().unwrap();
    assert!(wrong.contains("unavailable in this folder"), "{wrong}");
    assert!(saved_chats(other, &project.join("work")).await.is_err());
}

#[tokio::test]
async fn only_named_sessions_with_http_support_get_the_project_mcp_server() {
    let root = tempfile::tempdir().unwrap();
    let project = root.path().canonicalize().unwrap().join("test café %");
    std::fs::create_dir(&project).unwrap();
    let mut launch = echo(&AppConfig::default()).unwrap();
    launch.args[1] = ECHO.replace("sleep 300 & echo $! > child", "")
        .replace("case \"$l\" in", "printf '%s' \"$l\" > captured\n  case \"$l\" in");
    let capture = |launch: Launch, chat: Option<String>| {
        let folder = project.clone();
        async move {
            let (agent, _events) = Agent::start(launch, &folder, chat).await.unwrap();
            let payload = std::fs::read(folder.join("captured")).unwrap();
            agent.stop().await;
            serde_json::from_slice::<Value>(&payload).unwrap()["params"]["mcpServers"].clone()
        }
    };
    let mut named = launch.clone();
    named.account = Some(AccountLaunch {
        profile: AgentAccount {
            vendor: "codex".into(), name: "work".into(), home: root.path().join("private"),
            project: project.clone(),
        },
        port: 32123,
    });
    assert_eq!(capture(named.clone(), None).await, json!([]));
    let enable_http = |l: &mut Launch| {
        l.args[1] = l.args[1].replace(r#"\"loadSession\":true"#, r#"\"loadSession\":true,\"mcpCapabilities\":{\"http\":true}"#);
    };
    enable_http(&mut launch);
    enable_http(&mut named);
    assert_eq!(capture(launch, None).await, json!([]));
    let server = capture(named.clone(), None).await;
    assert_eq!(server, capture(named, Some("old-1".into())).await);
    let path = server[0]["headers"][1]["value"].as_str().unwrap();
    assert!(path.starts_with("%2F") && path.ends_with("%2Ftest%20caf%C3%A9%20%25"));
    assert_eq!(server, json!([{
        "type":"http", "name":"murmur", "url":"http://127.0.0.1:32123/mcp",
        "headers":[
            {"name":"X-Murmur-Caller-Account", "value":"work"},
            {"name":"X-Murmur-Caller-Project", "value":path},
            {"name":"X-Murmur-Caller-Vendor", "value":"codex"}
        ]
    }]));
}

#[tokio::test]
async fn named_accounts_require_an_explicit_supported_harness() {
    let daemon = daemon(true, true).await;
    let (_, reply) = daemon.call(Method::POST, "", json!({
        "folder": daemon.folder.path(), "account": "work",
    })).await;
    assert!(reply["error"].as_str().unwrap().contains("separate accounts"));
    let (_, reply) = daemon.call(Method::GET, "/chats?folder=/&harness=custom&account=work", Value::Null).await;
    assert!(reply["error"].as_str().unwrap().contains("separate accounts"));
    assert!(!daemon.folder.path().join("child").exists());
}

#[tokio::test]
async fn invalid_images_are_rejected_before_routing_without_echoing_the_payload() {
    let daemon = daemon(true, true).await;
    for path in ["/x/messages", "/live"] {
        for bad in [json!(images::SAMPLE), json!(["data:image/png;base64,SECRET"])] {
            let body = json!({"harness":"codex","folder":"/","images":bad});
            let (status, reply) = daemon.call(Method::POST, path, body).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
            assert!(!reply.to_string().contains("base64"));
        }
    }
}

#[tokio::test]
async fn unsupported_images_never_submit_a_partial_prompt() {
    let daemon = daemon(true, true).await;
    let id = daemon.start().await;
    let (_, list) = daemon.call(Method::GET, "", Value::Null).await;
    assert_eq!(list["agents"][0]["supports_images"], false);
    let path = format!("/{id}/messages");
    for (path, body) in [
        (path.as_str(), json!({"text":"caption","images":[images::SAMPLE]})),
        ("/live", json!({"folder":daemon.folder.path(),"harness":"hermes","images":[images::SAMPLE]})),
    ] {
        let (status, reply) = daemon.call(Method::POST, path, body).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(reply["error"].as_str().unwrap().contains("image"));
    }
    assert_eq!(daemon.say(&id, "one").await, StatusCode::OK);
    let (events, _) = daemon.read(&id, 0, "turn_ended").await;
    assert_eq!(events[0], json!({"type":"user","data":"one"}));
    daemon.state.agents.stop_all().await;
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

impl Daemon {
    /// Status and detail of the agent's node, once its status is `status`.
    async fn node(&self, status: &str) -> murmur_core::SwarmOrchestratorState {
        for _ in 0..200 {
            let mut nodes = self.state.swarm_snapshot().orchestrators;
            assert!(nodes.len() <= 1, "{nodes:?}");
            if let Some(node) = nodes.pop().filter(|node| node.status == status) {
                return node;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("never {status}: {:?}", self.state.swarm_snapshot().orchestrators);
    }

    async fn hook(&self, event: &str, more: Value) {
        let mut body = json!({ "hook_event_name": event, "session_id": "s1", "cwd": self.folder.path() });
        body.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        let url = self.url.replace("/agents", "/hooks/claude-code");
        assert!(self.client.post(url).json(&body).send().await.unwrap().status().is_success());
    }

    /// The names of the recorded spans.
    async fn spans(&self) -> Vec<String> {
        // Traces are written in the background.
        tokio::time::sleep(Duration::from_millis(300)).await;
        let store = self.state.store.lock().unwrap();
        let spans = store.query_traces(&Default::default()).unwrap().spans;
        let traces: std::collections::BTreeSet<_> = spans.into_iter().map(|span| span.trace_id).collect();
        let mut names = Vec::new();
        for trace in traces {
            let detail = store.get_trace_detail(&trace).unwrap().unwrap();
            names.extend(detail.spans.into_iter().map(|span| span.span_name));
        }
        names
    }
}

#[tokio::test]
async fn an_agent_has_one_node_that_shows_when_it_needs_you() {
    let daemon = daemon(true, true).await;
    let first = daemon.start().await;
    let second = daemon.start().await;
    let node = daemon.node("idle").await;
    let folder = daemon.folder.path().file_name().unwrap().to_str().unwrap();
    assert_eq!(node.name, format!("Claude Code · {folder}"));
    let (_, list) = daemon.call(Method::GET, "", Value::Null).await;
    assert_eq!(list["agents"][0]["node"], node.name);

    daemon.say(&first, "run").await;
    let (events, _) = daemon.read(&first, 0, "permission").await;
    let node = daemon.node("waiting").await;
    assert_eq!(node.goal, None);
    assert_eq!(node.active_task.as_deref(), Some("permission_request"));
    assert_eq!(node.detail.as_deref(), Some("Permission required"));

    // Neither the hooks nor another agent in the folder hide it for long.
    daemon.say(&second, "one").await;
    daemon.read(&second, 0, "turn_ended").await;
    daemon.node("waiting").await;

    let request = events.last().unwrap()["data"]["id"].as_u64().unwrap();
    let path = format!("/{first}/permissions/{request}");
    daemon.call(Method::POST, &path, json!({ "option": "no" })).await;
    assert_eq!(daemon.node("idle").await.detail, None);

    daemon.say(&second, "run on").await;
    let (events, _) = daemon.read(&second, 3, "permission").await;
    daemon.node("waiting").await;
    let request = events.last().unwrap()["data"]["id"].as_u64().unwrap();
    let path = format!("/{second}/permissions/{request}");
    daemon.call(Method::POST, &path, json!({ "option": "once" })).await;
    assert_ne!(daemon.node("active").await.detail.as_deref(), Some("make"));
    daemon.state.agents.stop_all().await;
}

#[tokio::test]
async fn an_allowed_command_runs_until_it_is_taken_back() {
    let daemon = daemon(true, true).await;
    let id = daemon.start().await;
    let allowed = async || daemon.call(Method::GET, "", Value::Null).await.1["agents"][0]["allowed"].clone();
    daemon.say(&id, "make").await;
    let (events, next) = daemon.read(&id, 0, "permission").await;
    let data = &events.last().unwrap()["data"];
    let allowance = json!({ "kind": "command", "input": { "command": "make" } });
    assert_eq!(data["allowance"], allowance);
    let answer = json!({ "option": "once", "for_agent": true });
    let path = format!("/{id}/permissions/{}", data["id"]);
    assert_eq!(daemon.call(Method::POST, &path, answer).await.0, StatusCode::OK);
    let (_, next) = daemon.read(&id, next, "turn_ended").await;
    assert_eq!(allowed().await, json!([{ "id": data["id"], "kind": "command", "input": { "command": "make" } }]));

    daemon.say(&id, "make").await;
    let (events, next) = daemon.read(&id, next, "turn_ended").await;
    assert!(events.iter().any(|event| event["type"] == "auto_approved"), "{events:?}");
    assert!(events.iter().all(|event| event["type"] != "permission"));

    let path = format!("/{id}/allowed/{}", data["id"]);
    assert_eq!(daemon.call(Method::DELETE, &path, Value::Null).await.0, StatusCode::OK);
    assert_eq!(allowed().await, json!([]));
    daemon.say(&id, "make").await;
    daemon.read(&id, next, "permission").await;
    daemon.state.agents.stop_all().await;
}

#[tokio::test]
async fn everything_is_approved_only_if_the_user_chose_that() {
    let daemon = daemon(true, true).await;
    let id = daemon.start().await;
    daemon.say(&id, "run").await;
    let (events, _) = daemon.read(&id, 0, "permission").await;
    assert!(events.iter().all(|event| event["type"] != "auto_approved"));

    let start = json!({ "folder": daemon.folder.path(), "approve_all": true });
    let (status, agent) = daemon.call(Method::POST, "", start.clone()).await;
    assert_eq!((status, &agent["approve_all"]), (StatusCode::OK, &json!(true)));
    let id = agent["id"].as_str().unwrap();
    daemon.say(id, "run").await;
    let (events, next) = daemon.read(id, 0, "turn_ended").await;
    let has = |kind: &str| events.iter().any(|event| event["type"] == kind);
    assert!(has("auto_approved") && !has("permission"), "{events:?}");
    assert!(events.contains(&json!({ "type": "text", "data": "once" })), "never the agent's own always: {events:?}");

    // Stopping it also stops the approvals.
    daemon.say(id, "run on").await;
    daemon.read(id, next, "auto_approved").await;
    let path = format!("/{id}/cancel");
    assert_eq!(daemon.call(Method::POST, &path, json!({})).await.0, StatusCode::OK);
    let entry = daemon.state.agents.get(id).unwrap();
    assert!(!lock(&entry.agent).as_ref().unwrap().shared.is_allowed(None));

    let pretend_remote = axum::middleware::from_fn(move |mut request: Request, next: Next| {
        request.extensions_mut().insert(ConnectInfo("192.168.1.5:5000".parse::<SocketAddr>().unwrap()));
        next.run(request)
    });
    let app = crate::build_router(Arc::clone(&daemon.state)).layer(pretend_remote);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/api/v1/agents", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    let answer = daemon.client.post(url).bearer_auth(&daemon.token).json(&start).send().await.unwrap();
    assert_eq!(answer.status(), StatusCode::FORBIDDEN);
    daemon.state.agents.stop_all().await;
}

#[tokio::test]
async fn a_saved_chat_is_listed_and_opened_once() {
    let daemon = daemon(true, true).await;
    let folder = daemon.folder.path().display();
    let (status, list) = daemon.call(Method::GET, &format!("/chats?folder={folder}"), Value::Null).await;
    assert_eq!((status, &list["chats"][0]["title"]), (StatusCode::OK, &json!("Blue")));
    let (status, reply) = daemon.call(Method::GET, &format!("/chats?folder={folder}&harness=none"), Value::Null).await;
    assert_eq!((status, &reply["error"]), (StatusCode::BAD_GATEWAY, &json!("unknown harness id: none")));
    let (status, _) = daemon.call(Method::GET, "/chats?folder=nowhere", Value::Null).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let open = async |chat: &str| {
        daemon.call(Method::POST, "", json!({ "folder": daemon.folder.path(), "chat": chat })).await
    };
    for bad in ["", "../old-1", "old 1"] {
        assert_eq!(open(bad).await.0, StatusCode::BAD_REQUEST, "{bad}");
    }
    let (first, second) = tokio::join!(open("old-1"), open("old-1"));
    let agent = if first.0 == StatusCode::OK { &first.1 } else { &second.1 };
    let mut answers = [first.0, second.0];
    answers.sort();
    assert_eq!(answers, [StatusCode::OK, StatusCode::CONFLICT]);
    assert_eq!(open("old-1").await.0, StatusCode::CONFLICT);

    assert_eq!(agent["commands"], json!([{ "name": "resume", "description": "Resume" }]));
    let (events, _) = daemon.read(agent["id"].as_str().unwrap(), 0, "continued").await;
    assert_eq!(events[0], json!({ "type": "earlier", "data": { "from_user": true, "text": "earlier" } }));
    assert!(daemon.spans().await.is_empty(), "earlier messages are not new work");
    daemon.state.agents.stop_all().await;
}

#[tokio::test]
async fn commands_are_replaced_per_session_and_unsupported_commands_never_reach_the_agent() {
    let daemon = daemon(true, true).await;
    let id = daemon.start().await;
    let other = daemon.start().await;
    let commands = async |id: &str| {
        let (_, list) = daemon.call(Method::GET, "", Value::Null).await;
        let agent = list["agents"].as_array().unwrap().iter().find(|a| a["id"] == id).unwrap();
        agent["commands"].clone()
    };
    assert_eq!(commands(&id).await, json!([]));
    assert_eq!(daemon.say(&id, "/help secret").await, StatusCode::CONFLICT);
    assert_eq!(daemon.say(&id, "advertise").await, StatusCode::OK);
    let (events, mut next) = daemon.read(&id, 0, "turn_ended").await;
    assert_eq!(events.len(), 3);
    assert_eq!(events[0]["data"], "advertise");
    assert_eq!(commands(&id).await, json!([{ "name": "project:lint", "description": "Lint" }]));
    assert_eq!(commands(&other).await, json!([]));
    assert_eq!(daemon.say(&other, "/project:lint").await, StatusCode::CONFLICT);
    for text in [" /other", "/project:lint-extra", "/project"] {
        assert_eq!(daemon.say(&id, text).await, StatusCode::CONFLICT);
    }
    for text in ["/project:lint src", "/tmp/project/file", "see /help", "/", "withdraw"] {
        assert_eq!(daemon.say(&id, text).await, StatusCode::OK);
        let (events, after) = daemon.read(&id, next, "turn_ended").await;
        assert_eq!(events.len(), 3);
        assert_eq!(events[0]["data"], text);
        assert_eq!(events[1]["data"], format!("you said {text}"));
        next = after;
    }
    assert_eq!(commands(&id).await, json!([]));
    assert_eq!(daemon.say(&id, "/project:lint").await, StatusCode::CONFLICT);
    daemon.state.agents.stop_all().await;
}

#[tokio::test]
async fn acp_sends_one_safe_pulse_per_operation_even_when_updates_arrive_in_parts() {
    let daemon = daemon(true, true).await;
    let id = daemon.start().await;
    let mut events = daemon.state.events_tx.subscribe();
    assert_eq!(daemon.say(&id, "private-prompt").await, StatusCode::OK);
    let (chat, _) = daemon.read(&id, 0, "turn_ended").await;
    assert!(chat.iter().any(|event| event["data"]["rawInput"]["token"] == "private-token"));
    let mut labels = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let StreamEvent::Swarm { event } = event {
            assert!(!to_json(&event).to_string().contains("private-"), "{event:?}");
            if let SwarmEvent::OrchestratorPulse { active_task: Some(label), .. } = event {
                labels.push(label);
            }
        }
    }
    assert_eq!(labels, ["Skill", "mcp", "Write", "Read", "run_command", "context_compaction"]);
    daemon.node("idle").await;
    daemon.state.agents.stop_all().await;
}

#[tokio::test]
async fn each_tool_call_is_traced_once() {
    for hooked in [false, true] {
        let daemon = daemon(true, true).await;
        let id = daemon.start().await;
        if hooked {
            let tool = json!({ "tool_name": "Bash", "tool_use_id": "t1", "tool_input": { "command": "make" } });
            daemon.hook("UserPromptSubmit", json!({ "prompt": "tool" })).await;
            daemon.hook("PreToolUse", tool.clone()).await;
            daemon.hook("PostToolUse", tool).await;
        }
        // Another vendor using the same opaque ID cannot claim this session.
        daemon.state.agents.note_hook("Codex", "s1");
        let mut events = daemon.state.events_tx.subscribe();
        daemon.say(&id, "tool").await;
        daemon.read(&id, 0, "turn_ended").await;
        let mut pulses = 0;
        while let Ok(event) = events.try_recv() {
            if let StreamEvent::Swarm {
                event: SwarmEvent::OrchestratorPulse { active_task: Some(label), .. },
            } = event && label == "Bash" {
                pulses += 1;
            }
        }
        assert_eq!(pulses, if hooked { 0 } else { 1 });
        let spans = daemon.spans().await;
        assert_eq!(spans.len(), 2, "hooked {hooked}: {spans:?}");
        assert_eq!(spans.iter().filter(|name| name.contains("Bash")).count(), 1, "{spans:?}");
        daemon.state.agents.stop_all().await;
    }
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
    for (setting, token) in [(false, true), (false, false)] {
        let daemon = daemon(setting, token).await;
        for (method, path) in [
            (Method::POST, ""), (Method::DELETE, "/x"), (Method::GET, "/x/events"), (Method::POST, "/x/messages"),
            (Method::POST, "/x/cancel"),
            (Method::POST, "/x/permissions/1"), (Method::POST, "/x/questions/1"),
            (Method::DELETE, "/x/allowed/1"), (Method::GET, "/chats?folder=/"),
        ] {
            let (status, _) = daemon.call(method, path, json!({ "folder": "/", "text": "" })).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{setting} {token} {path}");
        }
        for (method, path) in [(Method::GET, ""), (Method::PUT, "/control")] {
            let (status, reply) = daemon.call(method, path, json!({ "on": false })).await;
            assert_eq!(status, StatusCode::OK, "{setting} {token} {path}");
            assert_eq!(reply["on"], false);
        }
    }
    assert!(!AppConfig::default().agent_control);
}

#[tokio::test]
async fn it_can_be_switched_on_and_off() {
    let daemon = daemon(false, true).await;
    let config = daemon.folder.path().join("config.toml");
    std::fs::write(&config, "port = 12345 # mine\n").unwrap();
    let switch = async |on: bool| daemon.call(Method::PUT, "/control", json!({ "on": on })).await.0;
    let is_on = || (daemon.state.agents.is_on(), daemon.state.effective_config().agent_control);

    assert_eq!(switch(true).await, StatusCode::OK);
    assert_eq!(is_on(), (true, true));
    assert_eq!(std::fs::read_to_string(&config).unwrap(), "port = 12345 # mine\nagent_control = true\n");
    let id = daemon.start().await;
    let child = daemon.child();

    // Turning it off stops the agents, and nothing can be started or asked any more.
    assert_eq!(switch(false).await, StatusCode::OK);
    assert_eq!(is_on(), (false, false));
    assert_ends(child).await;
    assert!(std::fs::read_to_string(&config).unwrap().ends_with("agent_control = false\n"));
    assert_eq!(daemon.say(&id, "hi").await, StatusCode::FORBIDDEN);
    let (_, list) = daemon.call(Method::GET, "", json!({})).await;
    assert_eq!(list, json!({ "on": false, "agents": [] }));

    // If it can't be saved it stays off, or is turned off at least until the next start.
    std::fs::write(&config, "port = = 1").unwrap();
    assert_eq!(switch(true).await, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(is_on(), (false, false));
    std::fs::write(&config, "").unwrap();
    assert_eq!(switch(true).await, StatusCode::OK);
    std::fs::write(&config, "port = = 1").unwrap();
    assert_eq!(switch(false).await, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(is_on(), (false, false));
    assert_eq!(std::fs::read_to_string(&config).unwrap(), "port = = 1");
}

#[tokio::test]
async fn an_agent_that_is_starting_does_not_outlive_the_switch() {
    let daemon = daemon(true, true).await;
    let (started, ()) = tokio::join!(
        daemon.call(Method::POST, "", json!({ "folder": daemon.folder.path() })),
        async {
            while !daemon.folder.path().join("child").exists() {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            daemon.state.agents.switch(false, None).await.unwrap();
        }
    );
    // It may just have been added, but then the switch stopped it.
    assert!(matches!(started.0, StatusCode::OK | StatusCode::FORBIDDEN), "{started:?}");
    assert_ends(daemon.child()).await;
    assert!(lock(&daemon.state.agents.running).agents.is_empty());
}

#[tokio::test]
async fn every_route_needs_the_token_or_the_local_key() {
    let daemon = daemon(true, true).await;
    let pretend_remote = axum::middleware::from_fn(move |mut request: Request, next: Next| {
        request.extensions_mut().insert(ConnectInfo("192.168.1.5:5000".parse::<SocketAddr>().unwrap()));
        next.run(request)
    });
    let app = crate::build_router(Arc::clone(&daemon.state)).layer(pretend_remote);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let remote_url = format!("http://{}/api/v1/agents", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    for (method, path) in [
        (Method::PUT, "/control"), (Method::GET, ""), (Method::POST, ""), (Method::DELETE, "/x"), (Method::GET, "/x/events"),
        (Method::POST, "/x/messages"), (Method::POST, "/x/cancel"),
        (Method::POST, "/x/permissions/1"), (Method::POST, "/x/questions/1"),
        (Method::DELETE, "/x/allowed/1"), (Method::GET, "/chats?folder=/"),
    ] {
        for (url, token) in [
            (&daemon.url, None), (&daemon.url, Some("wrong")),
            // The local key is no use on another machine.
            (&remote_url, None), (&remote_url, Some("wrong")), (&remote_url, Some(KEY)),
        ] {
            let mut request = daemon.client.request(method.clone(), format!("{url}{path}"));
            if let Some(token) = token {
                request = request.bearer_auth(token);
            }
            let status = request.send().await.unwrap().status();
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {url}{path} {token:?}");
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
async fn remote_control_cannot_see_or_use_named_accounts() {
    let daemon = daemon(true, true).await;
    let id = daemon.start().await;
    // Mark the fake session local without creating a registration in the user's registry.
    let entry = daemon.state.agents.get(&id).unwrap();
    let (changed, _) = watch::channel(());
    let private = Arc::new(Entry {
        name: entry.name, node: entry.node.clone(), folder: entry.folder.clone(),
        session_id: "private".into(), account: Some("work".into()), approve_all: false,
        hooked: AtomicBool::new(false), agent: Mutex::new(None), log: Mutex::default(), changed,
    });
    lock(&daemon.state.agents.running).agents.insert("private".into(), private);
    let (_, local) = daemon.call(Method::GET, "", Value::Null).await;
    assert!(local["agents"].as_array().unwrap().iter().any(|agent| agent["account"] == "work"));
    let pretend_remote = axum::middleware::from_fn(move |mut request: Request, next: Next| {
        request.extensions_mut().insert(ConnectInfo("192.168.1.5:5000".parse::<SocketAddr>().unwrap()));
        next.run(request)
    });
    let app = crate::build_router(Arc::clone(&daemon.state)).layer(pretend_remote);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/api/v1/agents", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    let remote: Value = daemon.client.get(&url).bearer_auth(&daemon.token)
        .send().await.unwrap().json().await.unwrap();
    assert!(remote.get("accounts").is_none());
    assert_eq!(remote["agents"].as_array().unwrap().len(), 1);
    assert_eq!(remote["agents"][0]["id"], id);
    for (method, path, status) in [
        (Method::POST, "", StatusCode::FORBIDDEN),
        (Method::GET, "/chats?folder=/&account=work&harness=codex", StatusCode::FORBIDDEN),
        (Method::POST, "/private/messages", StatusCode::NOT_FOUND),
        (Method::GET, "/private/events", StatusCode::NOT_FOUND),
        (Method::DELETE, "/private", StatusCode::NOT_FOUND),
    ] {
        let response = daemon.client.request(method, format!("{url}{path}")).bearer_auth(&daemon.token)
            .json(&json!({"folder":"/","harness":"codex","account":"work","text":"hi"}))
            .send().await.unwrap();
        assert_eq!(response.status(), status, "{path}");
    }
    daemon.state.agents.stop_all().await;
}

#[tokio::test]
async fn other_machines_need_the_token() {
    let daemon = daemon(true, true).await;
    for (peer, with_key) in [
        (Some("127.0.0.1:5000"), StatusCode::OK),
        (Some("192.168.1.5:5000"), StatusCode::UNAUTHORIZED),
        (None, StatusCode::UNAUTHORIZED),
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
        let answer = daemon.client.get(&url).bearer_auth(KEY).send().await.unwrap();
        assert_eq!(answer.status(), with_key, "{peer:?}");
        let answer = daemon.client.get(&url).bearer_auth(&daemon.token).send().await.unwrap();
        assert_eq!(answer.status(), StatusCode::OK, "{peer:?}");
        if peer != Some("127.0.0.1:5000") {
            for path in ["/live", "/x/messages"] {
                let response = daemon.client.post(format!("{url}{path}")).bearer_auth(&daemon.token)
                    .json(&json!({"harness":"codex","folder":"/","images":[images::SAMPLE]}))
                    .send().await.unwrap();
                assert_eq!(response.status(), StatusCode::FORBIDDEN, "{peer:?} {path}");
            }
        }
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

#[tokio::test]
async fn test_live_view_only_and_forbidden() {
    let d = daemon(true, false).await;
    let url = format!("{}/live", d.url);
    assert_eq!(d.client.post(url).json(&json!({})).send().await.unwrap().status(), StatusCode::UNAUTHORIZED);

    let (status, body) = d
        .call(
            Method::POST,
            "/live",
            json!({
                "folder": d.folder.path(),
                "harness": "hermes",
                "text": "never queued",
                "id": "x",
                "instance": "z"
            }),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(body.to_string().to_lowercase().contains("view only"));

    let d2 = daemon(false, false).await;
    let (status2, _) = d2
        .call(
            Method::POST,
            "/live",
            json!({
                "folder": d2.folder.path(),
                "harness": "hermes",
                "text": "never queued",
                "id": "x",
                "instance": "z"
            }),
        )
        .await;
    assert_eq!(status2, StatusCode::FORBIDDEN);
}
