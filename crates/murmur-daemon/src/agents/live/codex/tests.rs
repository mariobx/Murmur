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
    Read,
    WrongProject,
    Confirm,
    WrongReceipt,
    Disconnect,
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

    if matches!(action, Action::Discover | Action::Read) {
        let child = receive(&mut ws, "thread/read").await;
        assert_eq!(child["params"]["threadId"], "child");
        reply(&mut ws, &child, json!({"thread":{
            "id":"child", "parentThreadId":"open", "source":"cli",
            "cwd":cwd, "status":{"type":"active"}
        }})).await;
    }
    let read = receive(&mut ws, "thread/read").await;
    assert_eq!(read["params"], json!({"threadId":"open","includeTurns":false}));
    reply(&mut ws, &read, json!({"thread":{
        "id":"open", "name":"Current chat", "source":"cli", "cwd":cwd,
        "status":{"type":"idle"}
    }})).await;

    match action {
        Action::Discover | Action::WrongProject => {}
        Action::Read => {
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
                    {"type":"commandExecution","text":"ignore this"},
                    {"type":"mcpToolCall","text":"ignore this"},
                    {"type":"agentMessage","text":"answer"}
                ]},
                {"items":[{"type":"agentMessage","text":"first"}]}
            ]})).await;
        }
        Action::Confirm | Action::WrongReceipt | Action::Disconnect => {
            let queue = receive(&mut ws, "thread/queue/add").await;
            let params = &queue["params"];
            assert_eq!(params["threadId"], "open");
            assert_eq!(params["input"], json!([{
                "type":"text","text":"send this once","text_elements":[]
            }]));
            let key = params["clientUserMessageId"].as_str().unwrap();
            assert!(!key.is_empty());
            if matches!(action, Action::Disconnect) {
                // The server may have accepted the text before losing the connection.
                return;
            }
            let receipt = if matches!(action, Action::Confirm) { key } else { "another-message" };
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
    req.id = Some("open".into());
    req.instance = Some(list["instance"].as_str().unwrap().into());
    let view = fixture.run(&req, &fixture.project, Action::Read).await.unwrap();
    assert_eq!(view["lines"], json!([
        {"role":"agent","text":"first"},
        {"role":"user","text":"second\nquestion"},
        {"role":"agent","text":"answer"}
    ]));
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
}
