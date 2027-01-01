use super::*;
use tokio::net::UnixListener;
use tokio::time::timeout;
use tokio_tungstenite::accept_async;

struct Fixture {
    root: tempfile::TempDir,
    socket: PathBuf,
    listener: UnixListener,
    project: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let socket = root.path().join("mock.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let project = root.path().join("one/project");
        std::fs::create_dir_all(&project).unwrap();
        Self { root, socket, listener, project: project.canonicalize().unwrap() }
    }

    fn request(&self, text: Option<&str>) -> Request {
        Request {
            harness: "codex".into(),
            folder: self.project.clone(),
            id: Some("open".into()),
            instance: Some(instance(&self.socket).unwrap()),
            text: text.map(str::to_owned),
            images: Images::default(),
            delivery: Delivery::Queue,
            focused: false,
        }
    }

    async fn run(&self, req: &Request, cwd: &Path, action: Action) -> Result<Value, String> {
        timeout(Duration::from_secs(5), async {
            let (result, ()) = tokio::join!(
                query(req, &self.socket),
                serve(&self.listener, cwd, action)
            );
            result
        }).await.expect("mock Codex exchange stalled")
    }
}

#[derive(Clone, Copy)]
enum Action {
    Discover,
    Project,
    Read,
    ReadLegacy,
    Focused,
    WrongProject,
    Confirm,
    QueueActive,
    QueueImage,
    SteerImages,
    WrongReceipt,
    Disconnect,
    Steer,
    TurnEnded,
    MissingTurnId,
    WrongTurnReceipt,
    SteerRejected,
    SteerDisconnect,
    QuestionRead,
    QuestionIdle,
    QuestionQueue,
    QuestionAnswer,
    QuestionStale,
    QuestionRace,
}

fn tagged(rows: Value) -> String {
    format!("<send_user_message_question_reply>\n{rows}\n</send_user_message_question_reply>")
}

fn answer_row(index: usize, title: &str, answer: &str) -> Value {
    json!({"questionItemId":json!(["request_user_input_async","call_one",index]).to_string(),
        "question":title, "answer":answer})
}

fn question_turn() -> Value {
    json!({"id":"current", "status":"inProgress", "items":[
        {"type":"agentMessage", "id":"call_one", "delivery":"async", "questions":[
            {"title":"First?", "options":null},
            {"title":"Private?", "secret":true, "options":null},
            {"title":"Next?", "options":["A","B"]},
            {"title":"Details?", "options":null}
        ]},
        {"type":"userMessage","content":[{"type":"text",
            "text":tagged(json!([answer_row(0, "First?", "Done")]))}]}
    ]})
}

fn custom_answer() -> String {
    tagged(json!([answer_row(2, "Next?", "Another choice")]))
}

async fn receive(ws: &mut Socket, method: &str) -> Value {
    let frame = ws.next().await.expect("missing request").expect("websocket error");
    let message: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
    assert_eq!(message["method"], method, "unexpected client request: {message}");
    message
}

async fn send(ws: &mut Socket, message: Value) {
    ws.send(Message::Text(message.to_string().into())).await.unwrap();
}

async fn reply(ws: &mut Socket, request: &Value, result: Value) {
    send(ws, json!({"jsonrpc":"2.0","id":request["id"],"result":result})).await;
}

// Check the exact RPC sequence. A response to an approval, a resume, or a new session
// would all be extra frames, even if the final HTTP result looked correct.
async fn serve(listener: &UnixListener, cwd: &Path, action: Action) {
    let (socket, _) = listener.accept().await.unwrap();
    let mut ws = accept_async(socket).await.unwrap();
    let init = receive(&mut ws, "initialize").await;
    reply(&mut ws, &init, json!({})).await;
    receive(&mut ws, "initialized").await;
    let list = receive(&mut ws, "thread/loaded/list").await;
    // Server requests can have the same id as an outstanding client request.
    send(&mut ws, json!({
        "jsonrpc":"2.0", "id":list["id"], "method":"item/commandExecution/requestApproval",
        "params":{"threadId":"open"}
    })).await;
    reply(&mut ws, &list, json!({"data":["child","open"],"nextCursor":null})).await;

    if matches!(action, Action::Discover | Action::Read | Action::ReadLegacy) {
        let child = receive(&mut ws, "thread/read").await;
        assert_eq!(child["params"]["threadId"], "child");
        reply(&mut ws, &child, json!({"thread":{
            "id":"child", "parentThreadId":"open", "source":"cli",
            "cwd":cwd, "status":{"type":"active"}
        }})).await;
    }
    let read = receive(&mut ws, "thread/read").await;
    assert_eq!(read["params"], json!({"threadId":"open","includeTurns":false}));
    let status = match action {
        Action::QueueActive | Action::Steer | Action::SteerImages | Action::TurnEnded | Action::MissingTurnId |
        Action::WrongTurnReceipt | Action::SteerRejected | Action::SteerDisconnect |
        Action::QuestionRead | Action::QuestionQueue | Action::QuestionAnswer |
        Action::QuestionStale | Action::QuestionRace => "active",
        _ => "idle",
    };
    reply(&mut ws, &read, json!({"thread":{
        "id":"open", "name":"Current chat", "source":"cli", "cwd":cwd,
        "status":{"type":status}
    }})).await;

    match action {
        Action::Discover | Action::Project | Action::WrongProject | Action::QuestionIdle | Action::QuestionQueue => {}
        Action::QuestionRead => {
            let queue = receive(&mut ws, "thread/queue/list").await;
            reply(&mut ws, &queue, json!({"data":[]})).await;
            let turns = receive(&mut ws, "thread/turns/list").await;
            assert_eq!(turns["params"]["threadId"], "open");
            let older = json!({"id":"older", "status":"completed", "items":[
                {"type":"agentMessage","id":"call_older","delivery":"async",
                 "questions":[{"title":"Old?","options":null}]}
            ]});
            reply(&mut ws, &turns, json!({"data":[question_turn(),older]})).await;
        }
        Action::Read | Action::ReadLegacy | Action::Focused => {
            let queue = receive(&mut ws, "thread/queue/list").await;
            assert_eq!(queue["params"], json!({"threadId":"open","limit":64}));
            if matches!(action, Action::ReadLegacy) {
                send(&mut ws, json!({"jsonrpc":"2.0","id":queue["id"],
                    "error":{"code":-32601,"message":"Method not found"}})).await;
            } else {
                reply(&mut ws, &queue, json!({"data":[
                    {"id":"one","clientUserMessageId":"private","input":[
                        {"type":"text","text":"pending"},
                        {"type":"image","text":"skip"},
                        {"type":"text","text":"first"}
                    ]},
                    {"input":[{"type":"localImage","path":"skip"}]},
                    {"input":[{"type":"text","text":"  "}]},
                    {"input":[{"type":"text","text":"**second**"}]}
                ]})).await;
            }
            let turns = receive(&mut ws, "thread/turns/list").await;
            assert_eq!(turns["params"]["threadId"], "open");
            assert_eq!(turns["params"]["deferImages"], true);
            reply(&mut ws, &turns, json!({"data":[
                {"items":[
                    {"type":"userMessage","content":[
                        {"type":"text","text":"second"},
                        {"type":"image","text":"ignore this"},
                        {"type":"text","text":"question"}
                    ]},
                    {"type":"reasoning","text":"ignore this"},
                    {"type":"commandExecution","hidden":true,"text":"ignore this"},
                    {"type":"mcpToolCall","text":"ignore this"},
                    {"type":"agentMessage","text":"answer"}
                ]},
                {"items":[{"type":"agentMessage","text":"first"}]}
            ]})).await;
        }
        Action::Steer | Action::SteerImages | Action::TurnEnded | Action::MissingTurnId | Action::WrongTurnReceipt |
        Action::SteerRejected | Action::SteerDisconnect | Action::QuestionAnswer |
        Action::QuestionStale | Action::QuestionRace => {
            let turns = receive(&mut ws, "thread/turns/list").await;
            assert_eq!(turns["params"], json!({
                "threadId":"open","limit":1,"itemsView":"full","deferImages":true
            }));
            let turn = match action {
                Action::QuestionAnswer | Action::QuestionStale | Action::QuestionRace => question_turn(),
                Action::TurnEnded => json!({"id":"current","status":"completed"}),
                Action::MissingTurnId => json!({"status":"inProgress"}),
                _ => json!({"id":"current","status":"inProgress"}),
            };
            reply(&mut ws, &turns, json!({"data":[turn]})).await;
            if !matches!(action, Action::TurnEnded | Action::MissingTurnId | Action::QuestionStale) {
                let text = if matches!(action, Action::QuestionAnswer | Action::QuestionRace) {
                    custom_answer()
                } else { "send this once".to_owned() };
                let steer = receive(&mut ws, "turn/steer").await;
                let key = steer["params"]["clientUserMessageId"].as_str().unwrap();
                assert!(!key.is_empty());
                let mut input = vec![json!({"type":"text","text":text,"text_elements":[]})];
                if matches!(action, Action::SteerImages) {
                    input.extend(vec![json!({"type":"image","url":images::SAMPLE}); 2]);
                }
                assert_eq!(steer["params"], json!({
                    "threadId":"open","expectedTurnId":"current","clientUserMessageId":key,
                    "input":input
                }));
                match action {
                    Action::SteerDisconnect => return,
                    Action::SteerRejected | Action::QuestionRace => send(&mut ws, json!({"jsonrpc":"2.0","id":steer["id"],
                        "error":{"code":-32602,"message":"Turn changed"}})).await,
                    Action::WrongTurnReceipt => reply(&mut ws, &steer, json!({"turnId":"other"})).await,
                    _ => reply(&mut ws, &steer, json!({"turnId":"current"})).await,
                }
            }
        }
        Action::Confirm | Action::QueueActive | Action::QueueImage | Action::WrongReceipt | Action::Disconnect => {
            let queue = receive(&mut ws, "thread/queue/add").await;
            let params = &queue["params"];
            assert_eq!(params["threadId"], "open");
            if matches!(action, Action::QueueImage) {
                assert_eq!(params["input"], json!([{"type":"image","url":images::SAMPLE}]));
            } else {
                assert_eq!(params["input"], json!([{
                    "type":"text","text":"send this once","text_elements":[]
                }]));
            }
            let key = params["clientUserMessageId"].as_str().unwrap();
            assert!(!key.is_empty());
            if matches!(action, Action::Disconnect) {
                // The server may have accepted the text before losing the connection.
                return;
            }
            let receipt = if matches!(action, Action::WrongReceipt) { "another-message" } else { key };
            reply(&mut ws, &queue, json!({"queuedSubmission":{
                "clientUserMessageId":receipt
            }})).await;
        }
    }
    if let Some(Ok(frame)) = ws.next().await {
        assert!(frame.is_close(), "unexpected extra client frame: {frame:?}");
    }
}

#[tokio::test]
async fn discovery_and_read_show_only_the_selected_top_level_conversation() {
    let fixture = Fixture::new();
    let mut req = fixture.request(None);
    req.id = None;
    req.instance = None;
    let list = fixture.run(&req, &fixture.project, Action::Discover).await.unwrap();
    assert_eq!(list["threads"], json!([{
        "id":"open","title":"Current chat","folder":fixture.project,"status":"idle"
    }]));
    assert!(list.get("lines").is_none());
    assert!(list.get("pending").is_none());
    assert!(list.get("questions").is_none());
    req.id = Some("open".into());
    req.instance = Some(list["instance"].as_str().unwrap().into());
    let view = fixture.run(&req, &fixture.project, Action::Read).await.unwrap();
    assert_eq!(view["pending"], json!(["pending\nfirst\n[1 image]","[1 image]","**second**"]));
    assert_eq!(view["lines"], json!([
        {"role":"agent","text":"first"},
        {"role":"user","text":"second\nquestion\n[1 image]"},
        {"role":"agent","text":"answer"}
    ]));
    let legacy = fixture.run(&req, &fixture.project, Action::ReadLegacy).await.unwrap();
    assert_eq!(legacy["pending"], json!([]));
    assert_eq!(legacy["lines"], view["lines"]);
    assert!(view.get("focused").is_none());
    assert!(view.get("questions").is_none());
    req.focused = true;
    let mut focused = fixture.run(&req, &fixture.project, Action::Focused).await.unwrap();
    assert_eq!(focused.as_object_mut().unwrap().remove("focused"), Some(json!(true)));
    assert_eq!(focused, view);
    let wrong = fixture.run(&req, fixture.root.path(), Action::WrongProject).await;
    assert_eq!(wrong.unwrap_err(), STALE);
}

#[test]
fn delivery_defaults_to_queue_and_rejects_unknown_modes() {
    let mut data = json!({"harness":"codex","folder":"/test","text":"hello"});
    let parse = |data: &Value| serde_json::from_value::<Request>(data.clone());
    assert!(matches!(parse(&data).unwrap().delivery, Delivery::Queue));
    data["delivery"] = json!("queue");
    assert!(matches!(parse(&data).unwrap().delivery, Delivery::Queue));
    data["delivery"] = json!("auto");
    assert!(matches!(parse(&data).unwrap().delivery, Delivery::Auto));
    data["delivery"] = json!("unknown");
    assert!(parse(&data).is_err());
}

#[tokio::test]
async fn images_keep_the_exact_thread_and_turn_and_never_fall_back() {
    let f = Fixture::new();
    let mut req = f.request(Some(""));
    req.images = serde_json::from_value(json!([images::SAMPLE])).unwrap();
    assert_eq!(f.run(&req, &f.project, Action::QueueImage).await.unwrap(), json!({"queued":true}));
    req.text = Some("send this once".into());
    req.images = serde_json::from_value(json!([images::SAMPLE, images::SAMPLE])).unwrap();
    req.delivery = Delivery::Auto;
    assert_eq!(f.run(&req, &f.project, Action::SteerImages).await.unwrap(), json!({"steered":true}));
    assert_eq!(f.run(&req, &f.project, Action::TurnEnded).await.unwrap_err(), NO_TURN);
    assert_eq!(f.run(&req, f.root.path(), Action::WrongProject).await.unwrap_err(), STALE);
}

#[tokio::test]
async fn auto_steers_only_an_active_turn_and_queue_still_queues() {
    let fixture = Fixture::new();
    let mut req = fixture.request(Some("send this once"));
    let queued = fixture.run(&req, &fixture.project, Action::QueueActive).await.unwrap();
    assert_eq!(queued, json!({"queued":true}));
    req.delivery = Delivery::Auto;
    let idle = fixture.run(&req, &fixture.project, Action::Confirm).await.unwrap();
    assert_eq!(idle, json!({"queued":true}));
    let active = fixture.run(&req, &fixture.project, Action::Steer).await.unwrap();
    assert_eq!(active, json!({"steered":true}));
}

#[tokio::test]
async fn steering_never_retries_or_queues_after_a_failed_precondition_or_receipt() {
    let fixture = Fixture::new();
    let mut req = fixture.request(Some("send this once"));
    req.delivery = Delivery::Auto;
    for (action, error) in [
        (Action::TurnEnded, NO_TURN),
        (Action::MissingTurnId, NO_TURN),
        (Action::WrongTurnReceipt, STEER_UNCERTAIN),
        (Action::SteerRejected, STEER_UNCERTAIN),
        (Action::SteerDisconnect, STEER_UNCERTAIN),
    ] {
        assert_eq!(fixture.run(&req, &fixture.project, action).await.unwrap_err(), error);
        assert!(timeout(Duration::from_millis(50), fixture.listener.accept()).await.is_err());
    }
}

#[tokio::test]
async fn same_basename_in_another_workspace_never_receives_the_message() {
    let fixture = Fixture::new();
    let other = fixture.root.path().join("two/project");
    std::fs::create_dir_all(&other).unwrap();
    let req = fixture.request(Some("send this once"));
    assert_eq!(fixture.run(&req, &other, Action::WrongProject).await.unwrap_err(), STALE);
}

#[tokio::test]
async fn replacing_the_socket_invalidates_the_selected_instance_before_connect() {
    let fixture = Fixture::new();
    let req = fixture.request(Some("send this once"));
    let path = fixture.root.path().join("replacement.sock");
    let replacement = UnixListener::bind(&path).unwrap();
    std::fs::rename(path, &fixture.socket).unwrap();
    let result = timeout(Duration::from_secs(1), query(&req, &fixture.socket)).await.unwrap();
    assert_eq!(result.unwrap_err(), STALE);
    assert!(timeout(Duration::from_millis(50), replacement.accept()).await.is_err());
}

#[tokio::test]
async fn queue_requires_matching_receipt_and_never_retries_uncertain_delivery() {
    let fixture = Fixture::new();
    let req = fixture.request(Some("send this once"));
    for action in [Action::WrongReceipt, Action::Disconnect] {
        let result = fixture.run(&req, &fixture.project, action).await;
        assert_eq!(result.unwrap_err(), UNCERTAIN);
        assert!(timeout(Duration::from_millis(50), fixture.listener.accept()).await.is_err());
    }
    // Only an explicit subsequent request may reconnect.
    let confirmed = fixture.run(&req, &fixture.project, Action::Confirm).await.unwrap();
    assert_eq!(confirmed, json!({"queued":true}));
}

#[test]
fn transcript_bounds_keep_recent_messages_and_whole_unicode_characters() {
    let mut items: Vec<Value> = (0..70)
        .map(|n| json!({"type":"agentMessage","text":n.to_string()}))
        .collect();
    items.push(json!({"type":"agentMessage","text":"é".repeat(8193)}));
    let result = lines(&json!({"data":[{"items":items}]}));
    assert_eq!(result.len(), 64);
    assert_eq!(result[0]["text"], "7");
    assert_eq!(result[63]["text"], "é".repeat(8192));

    let queue: Vec<Value> = (0..70)
        .map(|n| json!({"input":[{"type":"text","text":format!("{n}{}", "é".repeat(8193))}]}))
        .collect();
    let queued = pending(&json!({"data":queue}));
    assert_eq!(queued.len(), 64);
    assert_eq!(queued[0], format!("0{}", "é".repeat(8191)));
    assert!(queued[63].starts_with("63"));
}

#[tokio::test]
async fn a_tool_after_restart_uses_the_loaded_project_without_fetching_turns() {
    let fixture = Fixture::new();
    let (result, ()) = tokio::join!(
        project(&fixture.socket, "open"),
        serve(&fixture.listener, &fixture.project, Action::Project),
    );
    assert_eq!(result, Some(("open".into(), fixture.project.clone())));
}

#[tokio::test]
async fn only_the_verified_childs_public_output_is_read() {
    for (correct, nested) in [(true, false), (true, true), (false, false)] {
        let f = Fixture::new();
        let serve = async {
            let (socket, _) = f.listener.accept().await.unwrap();
            let mut ws = accept_async(socket).await.unwrap();
            let init = receive(&mut ws, "initialize").await;
            reply(&mut ws, &init, json!({})).await;
            receive(&mut ws, "initialized").await;
            let list = receive(&mut ws, "thread/loaded/list").await;
            reply(&mut ws, &list, json!({"data":["child","middle","open"]})).await;
            let meta = receive(&mut ws, "thread/read").await;
            assert_eq!(meta["params"]["threadId"], "child");
            let parent = if nested { "middle" } else if correct { "open" } else { "other" };
            reply(&mut ws, &meta, json!({"thread":{"id":"child","parentThreadId":parent,"status":{"type":"active"}}})).await;
            if nested {
                let meta = receive(&mut ws, "thread/read").await;
                assert_eq!(meta["params"]["threadId"], "middle");
                reply(&mut ws, &meta, json!({"thread":{"id":"middle","parentThreadId":"open"}})).await;
            }
            if correct {
                let read = receive(&mut ws, "thread/turns/list").await;
                assert_eq!(read["params"]["threadId"], "child");
                reply(&mut ws, &read, json!({"data":[{"status":"inProgress","items":[
                    {"type":"userMessage","content":[{"type":"text","text":"assignment"}]},
                    {"type":"agentMessage","id":"part","text":"public"},
                    {"type":"reasoning","text":"private"}
                ]}]})).await;
            }
        };
        let (result, ()) = tokio::join!(public_output(&f.socket, "open", "child"), serve);
        assert_eq!(result, correct.then(|| WorkerUpdate {
            prompt: Some("assignment".into()), message: Some(("part".into(), "public".into())),
        }));
    }
    for message in [json!({"type":"agentMessage","hidden":true}), json!({"type":"reasoning"}),
        json!({"type":"agentMessage","phase":"analysis"})] {
        let mut msg = message;
        msg["id"] = json!("x"); msg["text"] = json!("no");
        assert!(public_message(&json!({"status":"inProgress","items":[msg]})).is_none());
    }
    assert!(public_message(&json!({"status":"completed","items":[{"id":"1","type":"agentMessage","text":"old"}]})).is_none());
}

#[tokio::test]
async fn only_current_unanswered_public_questions_are_offered() {
    let f = Fixture::new();
    let mut req = f.request(None);
    req.focused = true;
    let data = f.run(&req, &f.project, Action::QuestionRead).await.unwrap();
    assert_eq!(data["questions"], json!([
        {"questionItemId":r#"["request_user_input_async","call_one",2]"#,"title":"Next?","options":["A","B"]},
        {"questionItemId":r#"["request_user_input_async","call_one",3]"#,"title":"Details?","options":null}
    ]));
    assert_eq!(data["lines"], json!([
        {"role":"agent", "text":"First?"}, {"role":"user", "text":"Done"}
    ]));
    let mut finished = question_turn();
    finished["status"] = json!("completed");
    assert!(questions::pending(&finished).is_empty());
    assert_eq!(json!(lines(&json!({"data":[finished]}))), data["lines"]);
}

#[tokio::test]
async fn tagged_answers_require_a_fresh_matching_question_and_never_queue() {
    let f = Fixture::new();
    let mut req = f.request(Some(&custom_answer()));
    assert_eq!(f.run(&req, &f.project, Action::QuestionQueue).await.unwrap_err(), questions::STALE);
    req.delivery = Delivery::Auto;
    assert_eq!(f.run(&req, &f.project, Action::QuestionIdle).await.unwrap_err(), questions::STALE);
    assert_eq!(f.run(&req, &f.project, Action::TurnEnded).await.unwrap_err(), NO_TURN);
    for rows in [
        json!([]),
        json!([answer_row(0, "First?", "again")]),
        json!([answer_row(1, "Private?", "hidden")]),
        json!([answer_row(2, "Changed?", "yes")]),
        json!([answer_row(2, "Next?", "  ")]),
        json!([answer_row(2, "Next?", "A"), answer_row(2, "Next?", "B")]),
        json!([answer_row(2, "Next?", "A"), answer_row(4, "Wrong?", "B")]),
        json!([{"question":"Next?","questionItemId":"call_one","answer":"A"}]),
    ] {
        req.text = Some(tagged(rows));
        assert_eq!(f.run(&req, &f.project, Action::QuestionStale).await.unwrap_err(), questions::STALE);
    }
    req.text = Some("<send_user_message_question_reply>malformed".into());
    assert_eq!(f.run(&req, &f.project, Action::QuestionStale).await.unwrap_err(), questions::STALE);
    req.text = Some(custom_answer());
    assert_eq!(f.run(&req, &f.project, Action::QuestionRace).await.unwrap_err(), STEER_UNCERTAIN);
    assert!(timeout(Duration::from_millis(50), f.listener.accept()).await.is_err());
    assert_eq!(f.run(&req, &f.project, Action::QuestionAnswer).await.unwrap(), json!({"steered":true}));
}

#[test]
fn suppressed_or_invalid_questions_never_expose_titles_or_replies() {
    for flags in [
        json!({"moderation":{"moderated":true}}), json!({"moderation":{"display":{"mode":"hide"}}}),
        json!({"blocked":true}), json!({"moderation":{"blocked":true}}), json!({"private":true}),
        json!({"hidden":true}), json!({"isSecret":true}), json!({"phase":"analysis"}),
        json!({"id":"other"}), json!({"id":"call_"}), json!({"id":"call_bad id"}),
    ] {
        let mut turn = question_turn();
        turn["items"][0].as_object_mut().unwrap().extend(flags.as_object().unwrap().clone());
        assert!(questions::pending(&turn).is_empty());
        assert!(lines(&json!({"data":[turn]})).is_empty());
    }
    let mut turn = question_turn();
    turn["items"][0]["questions"][2]["options"] = json!(["A", {"secret":true}]);
    turn["items"][0]["questions"][3]["title"] = json!(" ");
    turn["items"][1]["hidden"] = json!(true);
    assert!(questions::pending(&turn).is_empty());
    assert!(lines(&json!({"data":[turn]})).is_empty());
}

#[tokio::test]
async fn a_chat_that_cannot_be_checked_does_not_count_as_closed() {
    // The first connection only shows that a server is running.
    async fn check(fixture: &Fixture, cwd: &Path, id: &str, action: Action) -> Result<bool, String> {
        let server = async {
            drop(fixture.listener.accept().await.unwrap());
            serve(&fixture.listener, cwd, action).await;
        };
        tokio::join!(is_open(&fixture.socket, &fixture.project, id), server).0
    }
    let fixture = Fixture::new();
    let project = fixture.project.clone();
    assert_eq!(check(&fixture, &project, "open", Action::Discover).await, Ok(true));
    assert_eq!(check(&fixture, &project, "closed", Action::Discover).await, Ok(false));
    let elsewhere = fixture.root.path().join("two/project");
    std::fs::create_dir_all(&elsewhere).unwrap();
    assert_eq!(check(&fixture, &elsewhere, "open", Action::Discover).await, Ok(false));

    // It answers the connection, but not the question.
    let hang_up = async {
        for _ in 0..2 {
            drop(fixture.listener.accept().await.unwrap());
        }
    };
    let (open, ()) = tokio::join!(is_open(&fixture.socket, &project, "open"), hang_up);
    assert!(open.unwrap_err().contains("was not continued"));
    // It accepts nothing at all, so this ends with the time limit.
    assert!(is_open(&fixture.socket, &project, "open").await.unwrap_err().contains("was not continued"));

    // A server that has stopped leaves its file behind.
    let Fixture { root: _root, socket, listener, .. } = fixture;
    drop(listener);
    assert!(socket.exists());
    assert_eq!(is_open(&socket, &project, "open").await, Ok(false));
    std::fs::remove_file(&socket).unwrap();
    assert_eq!(is_open(&socket, &project, "open").await, Ok(false));
}

#[tokio::test]
async fn only_requested_terminal_commands_in_the_right_turn_are_returned() {
    let f = Fixture::new();
    let ids = ["ok", "failed", "nonzero", "declined", "busy", "other-turn", "hidden", "tool"]
        .map(String::from);
    let mock = async {
        let (socket, _) = f.listener.accept().await.unwrap();
        let mut ws = accept_async(socket).await.unwrap();
        let request = receive(&mut ws, "initialize").await;
        reply(&mut ws, &request, json!({})).await;
        receive(&mut ws, "initialized").await;
        let list = receive(&mut ws, "thread/loaded/list").await;
        reply(&mut ws, &list, json!({"data":["open"]})).await;
        let read = receive(&mut ws, "thread/items/read").await;
        assert_eq!(read["params"], json!({
            "threadId":"open", "turnId":"turn", "itemIds":ids, "deferImages":true,
            "deferOutput":{"commandExecution":true}
        }));
        let entry = |id: &str, status: &str, code: Option<i32>| json!({
            "turnId":"turn","item":{"type":"commandExecution","id":id,"status":status,
                "exitCode":code,"aggregatedOutput":"must not be copied"}
        });
        let mut other = entry("other-turn", "completed", Some(0));
        other["turnId"] = json!("different");
        let mut hidden = entry("hidden", "completed", Some(0));
        hidden["item"]["hidden"] = json!(true);
        let mut tool = entry("tool", "completed", Some(0));
        tool["item"]["type"] = json!("mcpToolCall");
        reply(&mut ws, &read, json!({"data":[
            entry("ok","completed",Some(0)), entry("failed","failed",None),
            entry("nonzero","completed",Some(1)), entry("declined","declined",None),
            entry("busy","inProgress",None), entry("not-requested","completed",Some(0)),
            other, hidden, tool
        ]})).await;
    };
    let (results, ()) = tokio::join!(command_results(&f.socket, "open", Some("turn"), &ids), mock);
    assert_eq!(results.unwrap(), vec![
        ("ok".into(), true), ("failed".into(), false),
        ("nonzero".into(), false), ("declined".into(), false),
    ]);
}

#[test]
fn initial_prompt_never_uses_hidden_content_or_a_later_steer() {
    let original = json!({"type":"userMessage","content":[{"type":"text","text":"Review UI"}]});
    let mut turn = json!({"items":[original, {"type":"userMessage",
        "content":[{"type":"text","text":"Later input"}]}]});
    assert_eq!(worker_prompt(&turn).as_deref(), Some("Review UI"));
    for field in ["isSteer", "hidden", "redacted", "private"] {
        turn["items"][0] = original.clone();
        turn["items"][0][field] = json!(true);
        assert_eq!(worker_prompt(&turn), None);
    }
    turn["items"][0] = original;
    turn["items"][0]["content"][0]["internal"] = json!(true);
    assert_eq!(worker_prompt(&turn), None);
    turn["items"][0]["content"][0] = json!({"type":"image","text":"image data"});
    assert_eq!(worker_prompt(&turn), None);
}

#[tokio::test]
async fn missing_turn_fetches_one_id_without_loading_messages() {
    let f = Fixture::new();
    let mock = async {
        let (socket, _) = f.listener.accept().await.unwrap();
        let mut ws = accept_async(socket).await.unwrap();
        let init = receive(&mut ws, "initialize").await;
        reply(&mut ws, &init, json!({})).await;
        receive(&mut ws, "initialized").await;
        let list = receive(&mut ws, "thread/loaded/list").await;
        reply(&mut ws, &list, json!({"data":["open"]})).await;
        let latest = receive(&mut ws, "thread/turns/list").await;
        assert_eq!(latest["params"], json!({
            "threadId":"open", "limit":1, "itemsView":"notLoaded", "deferImages":true
        }));
        reply(&mut ws, &latest, json!({"data":[{"id":"current"}]})).await;
        let read = receive(&mut ws, "thread/items/read").await;
        assert_eq!(read["params"]["turnId"], "current");
        assert_eq!(read["params"]["itemIds"], json!(["wanted"]));
        reply(&mut ws, &read, json!({"data":[
            {"turnId":"current","item":{"type":"commandExecution","id":"other","status":"completed"}},
            {"turnId":"current","item":{"type":"commandExecution","id":"wanted","status":"completed"}}
        ]})).await;
    };
    let ids = ["wanted".to_owned()];
    let (result, ()) = tokio::join!(command_results(&f.socket, "open", None, &ids), mock);
    assert_eq!(result, Some(vec![("wanted".to_owned(), true)]));
}
