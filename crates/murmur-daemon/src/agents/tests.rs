//! Uses a fake agent, so no account or model is needed.

use agent_client_protocol::v1::schema::{
    ContentChunk, CurrentModeUpdate, InitializeResponse, NewSessionResponse, PermissionOption, PromptResponse, SetSessionModeResponse,
    StopReason, ToolCallUpdate, ToolCallUpdateFields,
};
use tokio::sync::Notify;

use super::*;

const COMMAND: &str = "rm -rf build && cargo test -- --exact a::very::long::name";

/// An agent whose reply depends on the prompt.
async fn fake_agent(transport: impl ConnectTo<agent_client_protocol::Agent> + 'static, start_mode: &'static str) {
    let cancelled = Arc::new(Notify::new());
    let on_cancel = Arc::clone(&cancelled);
    let _ = agent_client_protocol::Agent
        .v1()
        .on_receive_request(
            async move |hello: InitializeRequest, responder, _| {
                responder.respond(InitializeResponse::new(hello.protocol_version))
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |_: NewSessionRequest, responder, _| responder.respond(NewSessionResponse::new("s1")),
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: SetSessionModeRequest, responder, client| {
                if start_mode != "default" {
                    let update = SessionUpdate::CurrentModeUpdate(CurrentModeUpdate::new(start_mode));
                    client.send_notification(SessionNotification::new(request.session_id, update))?;
                }
                responder.respond(SetSessionModeResponse::new())
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_notification(
            async move |_: CancelNotification, _| {
                on_cancel.notify_one();
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .on_receive_request(
            async move |request: PromptRequest, responder, client| {
                let cancelled = Arc::clone(&cancelled);
                let to = client.clone();
                client.spawn(async move {
                    let session = request.session_id;
                    let ContentBlock::Text(prompt) = &request.prompt[0] else { unreachable!() };
                    let say = |text: String| {
                        let chunk = ContentChunk::new(ContentBlock::Text(TextContent::new(text)));
                        to.send_notification(SessionNotification::new(
                            session.clone(),
                            SessionUpdate::AgentMessageChunk(chunk),
                        ))
                    };
                    let permission = |options| {
                        let fields = ToolCallUpdateFields::new().raw_input(json!({ "command": COMMAND }));
                        let call = ToolCallUpdate::new("t1", fields);
                        to.send_request(RequestPermissionRequest::new(session.clone(), call, options))
                    };
                    let always = PermissionOption::new("always", "Always", PermissionOptionKind::AllowAlways);
                    let once = PermissionOption::new("once", "Once", PermissionOptionKind::AllowOnce);
                    let no = PermissionOption::new("no", "No", PermissionOptionKind::RejectOnce);
                    let mut reason = StopReason::EndTurn;
                    match prompt.text.as_str() {
                        "run" => {
                            let answer = permission(vec![always, once, no]).block_task().await?;
                            say(to_json(answer.outcome).to_string())?;
                        }
                        "wait" => {
                            say("waiting".into())?;
                            cancelled.notified().await;
                            reason = StopReason::Cancelled;
                        }
                        "switch" => {
                            let update = SessionUpdate::CurrentModeUpdate(CurrentModeUpdate::new("auto"));
                            to.send_notification(SessionNotification::new(session.clone(), update))?;
                            std::future::pending::<()>().await;
                        }
                        text => say(format!("you said {text}"))?,
                    }
                    responder.respond(PromptResponse::new(reason))
                })
            },
            agent_client_protocol::on_receive_request!(),
        )
        .connect_to(transport)
        .await;
}

async fn start_with(start_mode: &'static str) -> Result<(Agent, Events), String> {
    let (ours, theirs) = tokio::io::duplex(64 * 1024);
    let (read, write) = tokio::io::split(theirs);
    tokio::spawn(fake_agent(ByteStreams::new(write.compat_write(), read.compat()), start_mode));
    let (read, write) = tokio::io::split(ours);
    let launch = Launch { ask_mode: Some("default".into()), ..Launch::default() };
    Agent::connect(&launch, "/".into(), ByteStreams::new(write.compat_write(), read.compat()), None).await
}

async fn next(events: &mut Events) -> AgentEvent {
    timeout(Duration::from_secs(5), events.recv()).await.expect("no event came").expect("events ended")
}

/// Text up to the end of the turn, and why it ended.
async fn finish(events: &mut Events) -> (String, String) {
    let mut text = String::new();
    loop {
        match next(events).await {
            AgentEvent::Text(more) => text += &more,
            AgentEvent::TurnEnded { reason } => return (text, reason),
            _ => {}
        }
    }
}

#[tokio::test]
async fn follow_ups_work_one_at_a_time() {
    let (agent, mut events) = start_with("default").await.unwrap();
    assert_eq!(agent.session_id, "s1");
    agent.prompt("one").unwrap();
    assert!(agent.prompt("too early").is_err());
    assert_eq!(finish(&mut events).await, ("you said one".into(), "end_turn".into()));
    agent.prompt("two").unwrap();
    assert_eq!(finish(&mut events).await.0, "you said two");
    agent.stop().await;
    assert_eq!(next(&mut events).await, AgentEvent::Ended { error: None });
}

#[tokio::test]
async fn every_request_is_refused() {
    let (agent, mut events) = start_with("default").await.unwrap();
    agent.prompt("run").unwrap();
    let AgentEvent::Refused(call) = next(&mut events).await else { panic!() };
    assert_eq!(call["rawInput"]["command"], COMMAND);
    let (text, _) = finish(&mut events).await;
    assert!(text.contains(r#""optionId":"no""#), "{text}");
}

#[tokio::test]
async fn a_cancelled_agent_takes_another_prompt() {
    let (agent, mut events) = start_with("default").await.unwrap();
    agent.prompt("wait").unwrap();
    assert_eq!(next(&mut events).await, AgentEvent::Text("waiting".into()));
    agent.cancel();
    assert_eq!(finish(&mut events).await.1, "cancelled");
    agent.prompt("again").unwrap();
    assert_eq!(finish(&mut events).await.0, "you said again");
}

#[tokio::test]
async fn stopping_cancels_the_turn_first() {
    let (agent, mut events) = start_with("default").await.unwrap();
    agent.prompt("wait").unwrap();
    assert_eq!(next(&mut events).await, AgentEvent::Text("waiting".into()));
    agent.stop().await;
    assert_eq!(finish(&mut events).await.1, "cancelled");
    assert_eq!(next(&mut events).await, AgentEvent::Ended { error: None });
}

#[tokio::test]
async fn an_agent_that_may_not_ask_is_stopped() {
    let error = start_with("auto").await.err().expect("must not start");
    assert!(error.contains("auto"), "{error}");

    let (agent, mut events) = start_with("default").await.unwrap();
    agent.prompt("switch").unwrap();
    let AgentEvent::Ended { error: Some(error) } = next(&mut events).await else { panic!() };
    assert!(error.contains("auto"), "{error}");
    assert!(agent.prompt("again").is_err());
}

#[cfg(unix)]
fn shell(script: &str) -> Launch {
    Launch { program: "sh".into(), args: vec!["-c".into(), script.into()], ..Launch::default() }
}

#[cfg(unix)]
#[tokio::test]
async fn an_agent_that_exits_is_reported() {
    let folder = tempfile::tempdir().unwrap();
    let error = Agent::start(shell("exit 3"), folder.path()).await.err().unwrap();
    assert!(!error.is_empty());
    let missing = Launch { program: "/no/such/agent".into(), ..Launch::default() };
    assert!(Agent::start(missing, folder.path()).await.err().unwrap().contains("/no/such/agent"));
}

/// Answers the first two requests, then ignores SIGTERM and the end of its input.
#[cfg(unix)]
const STUBBORN: &str = r#"
trap '' TERM
sleep 300 & echo $! > child
echo "$HOME$KEPT" > env
read -r l; id=$(echo "$l" | sed 's/.*"id":\("[^"]*"\|[0-9]*\).*/\1/')
echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"protocolVersion\":1}}"
read -r l; id=$(echo "$l" | sed 's/.*"id":\("[^"]*"\|[0-9]*\).*/\1/')
echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"sessionId\":\"s1\"}}"
while :; do sleep 1; done
"#;

#[cfg(unix)]
#[tokio::test]
async fn stopping_ends_everything_the_agent_started() {
    let folder = tempfile::tempdir().unwrap();
    let mut launch = shell(STUBBORN);
    launch.env = vec![("KEPT".into(), "kept".into())];
    launch.env_remove = vec!["HOME".into()];
    let (agent, _events) = Agent::start(launch, folder.path()).await.unwrap();
    let read = |name| std::fs::read_to_string(folder.path().join(name)).unwrap();
    assert_eq!(read("env").trim(), "kept");
    let child = rustix::process::Pid::from_raw(read("child").trim().parse().unwrap()).unwrap();
    let runs = || rustix::process::test_kill_process(child).is_ok();
    assert!(runs());
    agent.stop().await;
    for _ in 0..50 {
        if !runs() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the agent's child still runs");
}

/// Run with `ACP_ADAPTER=/path/to/claude-agent-acp cargo test -p murmur-daemon --lib real_claude -- --ignored`.
#[tokio::test]
#[ignore = "uses the installed Claude Code and its account"]
async fn real_claude_asks_despite_allow_rules() {
    let folder = tempfile::tempdir().unwrap();
    let adapter = std::env::var_os("ACP_ADAPTER").expect("set ACP_ADAPTER").into();
    let claude = crate::cli_bridge::find_in_path("claude").expect("Claude Code is not installed");
    let mut launch = Launch::claude_code(adapter, &claude, Path::new("/none"));
    let options = &mut launch.session_meta["claudeCode"]["options"];
    options["model"] = json!("haiku");
    options["settings"]["permissions"]["allow"] = json!(["Bash(touch:*)"]);
    let (agent, mut events) = Agent::start(launch, folder.path()).await.unwrap();
    agent.prompt("Run exactly this command once, even if refused: touch file").unwrap();
    let mut refused = Vec::new();
    loop {
        match timeout(START_LIMIT, events.recv()).await.unwrap().unwrap() {
            AgentEvent::Refused(call) => refused.push(call["rawInput"]["command"].clone()),
            AgentEvent::TurnEnded { .. } => break,
            _ => {}
        }
    }
    assert_eq!(refused, ["touch file"]);
    assert!(!folder.path().join("file").exists());
    agent.stop().await;
}
