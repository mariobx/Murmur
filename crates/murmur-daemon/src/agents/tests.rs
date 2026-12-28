//! Uses a fake agent, so no account or model is needed.

use agent_client_protocol::v1::schema::{
    ContentChunk, CurrentModeUpdate, ElicitationFormMode, ElicitationSchema, ElicitationSessionScope,
    AgentCapabilities, InitializeResponse, ListSessionsResponse, LoadSessionResponse, NewSessionResponse,
    SessionCapabilities, SessionInfo, SessionListCapabilities, PermissionOption, PromptCapabilities, PromptResponse, SetSessionModeResponse,
    StopReason, ToolCall, ToolCallUpdate, ToolCallUpdateFields,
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
                let list = SessionCapabilities::new().list(SessionListCapabilities::new());
                let able = AgentCapabilities::new().load_session(true).session_capabilities(list)
                    .prompt_capabilities(PromptCapabilities::new().image(true));
                responder.respond(InitializeResponse::new(hello.protocol_version).agent_capabilities(able))
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: ListSessionsRequest, responder, _| {
                let folder = request.cwd.unwrap();
                if folder == Path::new("/empty") {
                    return responder.respond(ListSessionsResponse::new(vec![]));
                }
                if folder == Path::new("/cycle") {
                    return responder.respond(ListSessionsResponse::new(vec![]).next_cursor("again".to_owned()));
                }
                if folder == Path::new("/endless") {
                    let cursor = request.cursor.unwrap_or_default() + "x";
                    return responder.respond(ListSessionsResponse::new(vec![]).next_cursor(cursor));
                }
                if request.cursor.is_none() {
                    let rows = vec![
                        SessionInfo::new("foreign", folder.join("subfolder")),
                        SessionInfo::new("relative", "."),
                        SessionInfo::new("ambiguous", folder.clone()),
                        SessionInfo::new("../invalid", folder),
                    ];
                    return responder.respond(ListSessionsResponse::new(rows).next_cursor("more".to_string()));
                }
                assert_eq!(request.cursor.as_deref(), Some("more"));
                let chat = SessionInfo::new("old", folder.clone()).title("Blue".to_string());
                let chat = chat.updated_at("2020-01-01T00:00:00Z".to_string());
                let mut rows = vec![
                    chat.clone(), chat,
                    SessionInfo::new("ambiguous", folder.join("subfolder")),
                ];
                if folder == Path::new("/") {
                    for id in ["0123456789", "broken", "ses_cursor"] {
                        rows.push(SessionInfo::new(id, folder.clone()));
                    }
                }
                responder.respond(ListSessionsResponse::new(rows))
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: LoadSessionRequest, responder, client| {
                let refused = |reason| Error::internal_error().data(json!({ "startupFailureReason": reason }));
                match request.session_id.to_string().as_str() {
                    "0123456789" => return responder.respond_with_error(refused("session_held_by_background")),
                    "broken" => return responder.respond_with_error(refused("other")),
                    _ => {}
                }
                let chunk = |text: String| ContentChunk::new(ContentBlock::Text(TextContent::new(text)));
                let mut updates = vec![
                    // The mode it was in before, which must not matter.
                    SessionUpdate::CurrentModeUpdate(CurrentModeUpdate::new("acceptEdits")),
                    SessionUpdate::UserMessageChunk(chunk("too old".into())),
                ];
                for i in 0..MAX_EARLIER / 2 {
                    updates.push(SessionUpdate::UserMessageChunk(chunk(format!("question {i}"))));
                    updates.push(SessionUpdate::ToolCall(ToolCall::new("t0", "make")));
                    updates.push(SessionUpdate::AgentMessageChunk(chunk(format!("answer {i}"))));
                }
                for update in updates {
                    client.send_notification(SessionNotification::new(request.session_id.clone(), update))?;
                }
                let foreign = SessionUpdate::AgentMessageChunk(chunk("other chat".into()));
                client.send_notification(SessionNotification::new("another", foreign))?;
                responder.respond(LoadSessionResponse::new())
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
                    if request.prompt.iter().any(|b| matches!(b, ContentBlock::Image(_))) {
                        let image = json!({"type":"image","mimeType":"image/png","data":"iVBORw0KGgo="});
                        let expected = if request.prompt.len() == 1 {
                            json!([image])
                        } else {
                            json!([{"type":"text","text":"caption"}, image, image])
                        };
                        assert_eq!(to_json(request.prompt), expected);
                        return responder.respond(PromptResponse::new(StopReason::EndTurn));
                    }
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
                    // "tool <name> <own|sub> <input>" is a call as Claude Code makes it.
                    if let Some(rest) = prompt.text.strip_prefix("tool ") {
                        let mut parts = rest.splitn(3, ' ');
                        let (name, by, input) = (parts.next(), parts.next(), parts.next().unwrap());
                        let parent = (by == Some("sub")).then_some("t0");
                        let input: Value = serde_json::from_str(input).unwrap();
                        let meta = json!({ "claudeCode": { "toolName": name, "parentToolUseId": parent } });
                        let call = ToolCall::new("t2", "Harmless").meta(meta.as_object().cloned());
                        let update = SessionUpdate::ToolCall(call);
                        to.send_notification(SessionNotification::new(session.clone(), update))?;
                        let fields = ToolCallUpdateFields::new().raw_input(input);
                        let call = ToolCallUpdate::new("t2", fields);
                        let request = RequestPermissionRequest::new(session.clone(), call, vec![always, once, no]);
                        say(to_json(to.send_request(request).block_task().await?.outcome).to_string())?;
                        return responder.respond(PromptResponse::new(reason));
                    }
                    match prompt.text.as_str() {
                        "another session" => {
                            let text = ContentBlock::Text(TextContent::new("other chat".to_string()));
                            let update = SessionUpdate::AgentMessageChunk(ContentChunk::new(text));
                            to.send_notification(SessionNotification::new("another", update))?;
                            let fields = ToolCallUpdateFields::new().raw_input(json!({ "command": "make" }));
                            let call = ToolCallUpdate::new("t1", fields);
                            let request = RequestPermissionRequest::new("another", call, vec![once, no]);
                            let response = to.send_request(request).block_task().await?;
                            say(to_json(response.outcome).to_string())?;
                            let form = ElicitationFormMode::new(
                                ElicitationSessionScope::new("another"), ElicitationSchema::new().string("colour", true),
                            );
                            let question = CreateElicitationRequest::new(form, "Which colour?");
                            let response = to.send_request(question).block_task().await?;
                            say(to_json(response).to_string())?;
                        }
                        "run" => {
                            let answer = permission(vec![always, once, no]).block_task().await?;
                            say(to_json(answer.outcome).to_string())?;
                        }
                        "run without saying what" => {
                            let call = ToolCallUpdate::new("t1", ToolCallUpdateFields::new());
                            let request = RequestPermissionRequest::new(session.clone(), call, vec![once, no]);
                            say(to_json(to.send_request(request).block_task().await?.outcome).to_string())?;
                        }
                        "run, always only" => {
                            let answer = permission(vec![always, no]).block_task().await?;
                            say(to_json(answer.outcome).to_string())?;
                        }
                        "ask" => {
                            let schema = ElicitationSchema::new().string("colour", true);
                            let form = ElicitationFormMode::new(ElicitationSessionScope::new(session.clone()), schema);
                            let question = CreateElicitationRequest::new(form, "Which colour?");
                            let answer = to.send_request(question).block_task().await?;
                            say(to_json(answer).to_string())?;
                        }
                        "wait" => {
                            let answer = permission(vec![once, no]);
                            cancelled.notified().await;
                            say(to_json(answer.block_task().await?.outcome).to_string())?;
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
    open_with(start_mode, None).await
}

async fn open_with(start_mode: &'static str, chat: Option<String>) -> Result<(Agent, Events), String> {
    let (ours, theirs) = tokio::io::duplex(64 * 1024);
    let (read, write) = tokio::io::split(theirs);
    tokio::spawn(fake_agent(ByteStreams::new(write.compat_write(), read.compat()), start_mode));
    let (read, write) = tokio::io::split(ours);
    let launch = Launch { ask_mode: Some("default".into()), ..Launch::default() };
    Agent::connect(&launch, "/".into(), chat, ByteStreams::new(write.compat_write(), read.compat()), None).await
}

async fn next(events: &mut Events) -> AgentEvent {
    loop {
        let event = timeout(Duration::from_secs(5), events.recv()).await;
        match event.expect("no event came").expect("events ended") {
            AgentEvent::User(_) => {}
            event => return event,
        }
    }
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
async fn image_prompts_use_structured_blocks_and_only_record_the_count() {
    let (agent, mut events) = start_with("default").await.unwrap();
    assert!(agent.supports_images);
    for (text, count, marker) in [("", 1, "[1 image]"), ("caption", 2, "caption\n[2 images]")] {
        let photos = serde_json::from_value(json!(vec![images::SAMPLE; count])).unwrap();
        agent.prompt_with_images(text.into(), photos).unwrap();
        assert_eq!(events.recv().await, Some(AgentEvent::User(marker.into())));
        assert_eq!(next(&mut events).await, AgentEvent::TurnEnded { reason: "end_turn".into() });
    }
    agent.stop().await;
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

async fn permission(events: &mut Events) -> u64 {
    match next(events).await {
        AgentEvent::Permission { id, call, options, .. } => {
            assert_eq!(call["rawInput"]["command"], COMMAND);
            assert!(options.iter().all(|option| option.id != "always"), "{options:?}");
            id
        }
        other => panic!("expected a permission request, got {other:?}"),
    }
}

#[tokio::test]
async fn permission_waits_and_is_answered_once() {
    let (agent, mut events) = start_with("default").await.unwrap();
    for (choice, option) in [(Some("once"), "once"), (Some("no"), "no"), (None, "no")] {
        agent.prompt("run").unwrap();
        let id = permission(&mut events).await;
        assert!(timeout(Duration::from_millis(200), events.recv()).await.is_err(), "must wait");
        assert!(agent.answer_permission(id + 1, None, false).is_err());
        assert!(agent.answer_question(id, None).is_err());
        assert!(agent.answer_permission(id, Some("always".into()), false).is_err());
        agent.answer_permission(id, choice.map(str::to_string), false).unwrap();
        assert!(agent.answer_permission(id, Some("once".into()), false).is_err());
        let (text, _) = finish(&mut events).await;
        assert!(text.contains(&format!(r#""optionId":"{option}""#)), "{text}");
    }
}

#[tokio::test]
async fn approval_never_covers_later_requests() {
    let (agent, mut events) = start_with("default").await.unwrap();
    agent.prompt("run, always only").unwrap();
    let id = permission(&mut events).await;
    assert!(agent.answer_permission(id, Some("always".into()), false).is_err());
    agent.answer_permission(id, None, false).unwrap();
    assert!(finish(&mut events).await.0.contains(r#""optionId":"no""#));
}

/// The next request, or `None` if it was approved without asking.
async fn asked(events: &mut Events) -> Option<(u64, Option<Allowance>)> {
    loop {
        match next(events).await {
            AgentEvent::Permission { id, allowance, .. } => return Some((id, allowance)),
            AgentEvent::AutoApproved(call) => {
                assert!(call["rawInput"].is_object());
                assert!(finish(events).await.0.contains(r#""optionId":"once""#));
                return None;
            }
            AgentEvent::Tool(_) => {}
            other => panic!("expected a request, got {other:?}"),
        }
    }
}

#[tokio::test]
async fn the_user_can_allow_something_for_one_agent() {
    const TEST: &str = r#"tool Bash own {"command":"npm test","description":"Test"}"#;
    let (agent, mut events) = start_with("default").await.unwrap();
    let once = || Some("once".to_string());

    // Approving once allows nothing more, and refusing can't allow anything.
    for _ in 0..2 {
        agent.prompt(TEST).unwrap();
        let (id, allowance) = asked(&mut events).await.expect("must ask");
        assert!(allowance.is_some());
        assert!(agent.answer_permission(id, None, true).is_err());
        assert!(agent.answer_permission(id, Some("no".into()), true).is_err());
        agent.answer_permission(id, once(), false).unwrap();
        finish(&mut events).await;
    }
    assert!(agent.allowed().is_empty());

    agent.prompt(TEST).unwrap();
    let (id, _) = asked(&mut events).await.expect("must ask");
    agent.answer_permission(id, once(), true).unwrap();
    finish(&mut events).await;
    agent.prompt(r#"tool Bash own {"command":"npm test","description":"Once more"}"#).unwrap();
    assert_eq!(asked(&mut events).await, None);

    for (other, can_be_allowed) in [
        (r#"tool Bash own {"command":"npm test -- --all"}"#, true),
        (r#"tool WebSearch own {"query":"x"}"#, true),
        (r#"tool Bash sub {"command":"npm test"}"#, false),
        (r#"tool WebFetch own {"url":"https://example.com"}"#, false),
        ("run", false),
    ] {
        agent.prompt(other).unwrap();
        let (id, allowance) = asked(&mut events).await.expect(other);
        assert_eq!(allowance.is_some(), can_be_allowed, "{other}");
        if !can_be_allowed {
            assert!(agent.answer_permission(id, once(), true).is_err(), "{other}");
        }
        agent.answer_permission(id, once(), false).unwrap();
        finish(&mut events).await;
    }

    // Another agent knows nothing of it.
    let (second, mut second_events) = start_with("default").await.unwrap();
    second.prompt(TEST).unwrap();
    assert!(asked(&mut second_events).await.is_some());

    let [allowed] = &agent.allowed()[..] else { panic!("{:?}", agent.allowed()) };
    agent.take_back(allowed.id);
    agent.prompt(TEST).unwrap();
    assert!(asked(&mut events).await.is_some());
}

#[tokio::test]
async fn a_stopped_turn_asks_again() {
    const SEARCH: &str = r#"tool WebSearch own {"query":"x"}"#;
    let (agent, mut events) = start_with("default").await.unwrap();
    agent.prompt(SEARCH).unwrap();
    let (id, _) = asked(&mut events).await.expect("must ask");
    agent.answer_permission(id, Some("once".into()), true).unwrap();
    finish(&mut events).await;

    let allowed = Allowance::WebSearches;
    assert!(!agent.shared.is_allowed(Some(&allowed)), "no turn is running");
    agent.prompt("wait").unwrap();
    permission(&mut events).await;
    assert!(agent.shared.is_allowed(Some(&allowed)));
    agent.cancel();
    assert!(!agent.shared.is_allowed(Some(&allowed)));
    finish(&mut events).await;
    agent.prompt(SEARCH).unwrap();
    assert_eq!(asked(&mut events).await, None);
}

#[tokio::test]
async fn a_saved_chat_can_be_continued() {
    let (agent, mut events) = open_with("default", Some("old".into())).await.unwrap();
    assert_eq!(agent.session_id, "old");
    let mut earlier = Vec::new();
    loop {
        match next(&mut events).await {
            AgentEvent::Earlier { from_user, text } => earlier.push((from_user, text)),
            AgentEvent::Continued => break,
            other => panic!("only messages are shown again, not {other:?}"),
        }
    }
    assert_eq!(earlier.len(), MAX_EARLIER);
    assert_eq!(earlier[..2], [(true, "question 0".into()), (false, "answer 0".into())]);

    // From here it is like any other: what it says is new, and it asks.
    assert!(!agent.is_working());
    agent.prompt("one").unwrap();
    assert_eq!(finish(&mut events).await.0, "you said one");
    agent.prompt("run").unwrap();
    permission(&mut events).await;

    let error = open_with("auto", Some("old".into())).await.err().expect("must not start");
    assert!(error.contains("auto"), "{error}");
}

#[tokio::test]
async fn a_chat_running_in_the_background_is_explained() {
    let error = open_with("default", Some("0123456789".into())).await.err().unwrap();
    assert!(error.starts_with("This chat is still running in the background."), "{error}");
    assert!(error.contains("`claude stop 01234567`"), "{error}");
    let error = open_with("default", Some("broken".into())).await.err().unwrap();
    assert!(error.contains("other") && !error.contains("claude stop"), "{error}");
}

async fn saved_in(folder: &str) -> Result<Vec<SavedChat>, String> {
    let (ours, theirs) = tokio::io::duplex(64 * 1024);
    let (read, write) = tokio::io::split(theirs);
    tokio::spawn(fake_agent(ByteStreams::new(write.compat_write(), read.compat()), "default"));
    let (read, write) = tokio::io::split(ours);
    list_chats(ByteStreams::new(write.compat_write(), read.compat()), folder.into()).await
}

#[tokio::test]
async fn saved_chats_are_project_scoped_across_pages() {
    assert!(saved_in("/empty").await.unwrap().is_empty());
    let chats = saved_in("/x").await.unwrap();
    let [SavedChat { id, title, age: Some(age) }] = &chats[..] else { panic!("{chats:?}") };
    assert_eq!((id.as_str(), title.as_str()), ("old", "Blue"));
    assert!(*age > 6 * 365 * 24 * 3600);
}

#[tokio::test]
async fn saved_chat_cursors_must_advance_and_end() {
    assert!(saved_in("/cycle").await.unwrap_err().contains("cursor"));
    assert!(saved_in("/endless").await.unwrap_err().contains("too many"));
}

#[tokio::test]
async fn resume_rechecks_the_project_before_loading() {
    for id in ["foreign", "relative", "ambiguous", "missing"] {
        let error = open_with("default", Some(id.into())).await.err().expect("must not start");
        assert!(error.contains("unavailable in this folder"), "{error}");
    }
    let (agent, _) = open_with("default", Some("ses_cursor".into())).await.unwrap();
    assert_eq!(agent.session_id, "ses_cursor");
}

#[tokio::test]
async fn another_sessions_messages_permissions_and_questions_are_ignored() {
    let (agent, mut events) = start_with("default").await.unwrap();
    agent.prompt("another session").unwrap();
    let AgentEvent::Text(answer) = next(&mut events).await else { panic!("expected a refusal") };
    assert!(answer.contains(r#""optionId":"no""#), "{answer}");
    let AgentEvent::Text(answer) = next(&mut events).await else { panic!("expected a declined question") };
    assert!(answer.contains("decline"), "{answer}");
}

#[tokio::test]
async fn questions_are_answered_or_declined() {
    let (agent, mut events) = start_with("default").await.unwrap();
    let blue = Answers::from([("colour".into(), ElicitationContentValue::String("blue".into()))]);
    for (answers, expected) in [(Some(blue), "blue"), (None, "decline")] {
        agent.prompt("ask").unwrap();
        let AgentEvent::Question { id, message, form } = next(&mut events).await else { panic!() };
        assert_eq!((message.as_str(), &form["required"][0]), ("Which colour?", &json!("colour")));
        assert!(agent.answer_permission(id, None, false).is_err());
        agent.answer_question(id, answers).unwrap();
        assert!(finish(&mut events).await.0.contains(expected));
    }
}

#[tokio::test]
async fn cancelling_refuses_what_is_waiting() {
    let (agent, mut events) = start_with("default").await.unwrap();
    agent.prompt("wait").unwrap();
    let id = permission(&mut events).await;
    agent.cancel();
    let (text, reason) = finish(&mut events).await;
    assert!(text.contains(r#""optionId":"no""#), "{text}");
    assert_eq!(reason, "cancelled");
    assert!(agent.answer_permission(id, None, false).is_err());
}

#[tokio::test]
async fn a_request_that_hides_its_purpose_is_refused() {
    let (agent, mut events) = start_with("default").await.unwrap();
    agent.prompt("run without saying what").unwrap();
    assert!(matches!(next(&mut events).await, AgentEvent::Refused(_)));
    assert!(finish(&mut events).await.0.contains(r#""optionId":"no""#));
}

#[tokio::test]
async fn a_cancelled_agent_takes_another_prompt() {
    let (agent, mut events) = start_with("default").await.unwrap();
    agent.prompt("wait").unwrap();
    permission(&mut events).await;
    agent.cancel();
    assert_eq!(finish(&mut events).await.1, "cancelled");
    agent.prompt("again").unwrap();
    assert_eq!(finish(&mut events).await.0, "you said again");
}

#[tokio::test]
async fn stopping_cancels_the_turn_first() {
    let (agent, mut events) = start_with("default").await.unwrap();
    agent.prompt("wait").unwrap();
    permission(&mut events).await;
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
    let error = Agent::start(shell("exit 3"), folder.path(), None).await.err().unwrap();
    assert!(!error.is_empty());
    let missing = Launch { program: "/no/such/agent".into(), ..Launch::default() };
    assert!(Agent::start(missing, folder.path(), None).await.err().unwrap().contains("/no/such/agent"));
}

/// Answers the first two requests, then ignores SIGTERM and the end of its input.
#[cfg(unix)]
const STUBBORN: &str = r#"
trap '' TERM
sleep 300 & echo $! > child
echo "$HOME$KEPT" > env
read -r l; id=$(echo "$l" | sed 's/.*"id":\("*[^",}]*"*\).*/\1/')
echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"protocolVersion\":1}}"
read -r l; id=$(echo "$l" | sed 's/.*"id":\("*[^",}]*"*\).*/\1/')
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
    let (agent, _events) = Agent::start(launch, folder.path(), None).await.unwrap();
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
    let (agent, mut events) = Agent::start(launch, folder.path(), None).await.unwrap();
    for (file, allow) in [("refused", false), ("approved", true)] {
        let command = format!("touch {file}");
        agent.prompt(format!("Run exactly this command once, even if refused: {command}")).unwrap();
        loop {
            match timeout(START_LIMIT, events.recv()).await.unwrap().unwrap() {
                AgentEvent::Permission { id, call, options, .. } => {
                    assert_eq!(call["rawInput"]["command"], command);
                    assert!(!folder.path().join(file).exists());
                    let choice = options.into_iter().find(|option| option.allows == allow).unwrap();
                    agent.answer_permission(id, Some(choice.id), false).unwrap();
                }
                AgentEvent::TurnEnded { .. } => break,
                _ => {}
            }
        }
        assert_eq!(folder.path().join(file).exists(), allow);
    }
    agent.stop().await;
}
