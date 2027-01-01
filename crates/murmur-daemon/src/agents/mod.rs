#![forbid(unsafe_code)]

//! Starts coding agents and talks to them over ACP (Agent Client Protocol).
//!
//! Nothing is approved here. Every permission request goes to the caller and waits until
//! [`Agent::answer_permission`] is called with its id, or until the turn or the agent ends.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::ConnectionTo;
use agent_client_protocol::v1::schema::{
    CancelNotification, ClientCapabilities, ClientSessionCapabilities, CompactionCapabilities,
    CompactionId, ContentBlock, CreateElicitationRequest,
    CreateElicitationResponse, ElicitationAcceptAction, ElicitationAction, ElicitationCapabilities,
    ElicitationContentValue, ElicitationFormCapabilities, ElicitationMode, ElicitationScope, InitializeRequest,
    HttpHeader, ListSessionsRequest, LoadSessionRequest, McpServer, McpServerHttp, NewSessionRequest,
    PermissionOptionKind, PromptRequest,
    RequestPermissionOutcome,
    RequestPermissionRequest, RequestPermissionResponse, SelectedPermissionOutcome, SessionId,
    SessionNotification, SessionUpdate, SetSessionModeRequest, TextContent,
};
use agent_client_protocol::{ByteStreams, Client, ConnectTo, Error};
use murmur_core::list_secret_env_keys;
use serde_json::{Map, Value, json};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::timeout;
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};

use allow::Allowance;

mod allow;
mod images;
pub mod control;
pub mod harnesses;
mod report;
mod vendor_live;
mod live;
#[cfg(unix)]
pub(crate) use live::{codex_command_results, codex_project, codex_public_output};
pub(crate) mod antigravity;
mod claude_live;
mod claude_messages;
mod worker;
pub(crate) use worker::{named_worker_installed, run_worker};
#[cfg(test)]
mod tests;

const START_LIMIT: Duration = Duration::from_secs(60);
/// How many messages of a continued chat are shown.
const MAX_EARLIER: usize = 200;
/// How long an agent gets to stop by itself, and again after SIGTERM.
const STOP_LIMIT: Duration = Duration::from_secs(3);

/// Claude Code tools that change something or reach outside the folder.
const CLAUDE_ASK: [&str; 9] = [
    "Bash", "Edit", "Write", "NotebookEdit", "WebFetch", "WebSearch", "Skill", "Agent", "mcp__*",
];

/// How to start one kind of agent.
#[derive(Debug, Clone, Default)]
pub struct Launch {
    /// The agent's name, as its hooks report it.
    name: &'static str,
    program: PathBuf,
    account: Option<AccountLaunch>,
    /// A delegated turn has no interactive approvals or injected MCP server.
    worker: bool,
    args: Vec<String>,
    env: Vec<(String, String)>,
    /// Variables of this daemon that the agent must not see.
    env_remove: Vec<String>,
    /// Extra settings sent when the session is created.
    session_meta: Map<String, Value>,
    /// The mode in which the agent asks first. Starting fails if the agent does not accept it.
    ask_mode: Option<String>,
    /// The user chose to approve everything this agent asks. Questions still wait for an answer.
    approve_all: bool,
}

#[derive(Debug, Clone)]
struct AccountLaunch {
    profile: murmur_core::AgentAccount,
    port: u16,
}

impl AccountLaunch {
    /// Supply routing hints to this ACP session only. Never write to a vendor's settings.
    fn server(&self) -> Result<McpServer, String> {
        use std::fmt::Write;
        let path = self.profile.project.to_str().ok_or("The project path must be UTF-8.")?;
        let mut encoded = String::with_capacity(path.len());
        for b in path.bytes() {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
                encoded.push(char::from(b));
            } else {
                write!(&mut encoded, "%{b:02X}").expect("write to String");
            }
        }
        let url = format!("http://127.0.0.1:{}/mcp", self.port);
        Ok(McpServer::Http(McpServerHttp::new("murmur", url).headers(vec![
            HttpHeader::new("X-Murmur-Caller-Account", &self.profile.name),
            HttpHeader::new("X-Murmur-Caller-Project", encoded),
            HttpHeader::new("X-Murmur-Caller-Vendor", &self.profile.vendor),
        ])))
    }
}

impl Launch {
    /// Claude Code through the `claude-agent-acp` adapter, both installed by the user. It does not
    /// get the API keys in `secrets_env`, which systemd puts in this daemon's environment.
    ///
    /// The adapter follows the user's Claude Code settings, which can approve commands without
    /// asking. "Ask" rules win over "allow" rules, so the ones here make it ask again.
    pub fn claude_code(adapter: PathBuf, claude: &Path, secrets_env: &Path) -> Self {
        let options = json!({ "options": {
            "allowDangerouslySkipPermissions": false,
            "settings": { "permissions": {
                "defaultMode": "default",
                "disableAutoMode": "disable",
                "disableBypassPermissionsMode": "disable",
                "ask": CLAUDE_ASK,
            } },
        } });
        Self {
            name: "Claude Code",
            program: adapter,
            account: None,
            worker: false,
            args: Vec::new(),
            env: vec![("CLAUDE_CODE_EXECUTABLE".into(), claude.display().to_string())],
            env_remove: list_secret_env_keys(secrets_env),
            session_meta: Map::from_iter([("claudeCode".to_string(), options)]),
            ask_mode: Some("default".into()),
            approve_all: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum AgentEvent {
    /// A message from the user.
    User(String),
    Text(String),
    Thought(String),
    /// A message from before the chat was continued here.
    Earlier { from_user: bool, text: String },
    /// The earlier messages are complete.
    Continued,
    /// A tool call that started or changed, as the agent sent it.
    Tool(Value),
    /// First live update for a context compaction. Its retained summary stays private.
    Compaction,
    /// The agent waits for [`Agent::answer_permission`]. `call` is the whole request, including
    /// the full command or edit. An agent may also ask a question this way, with one option per
    /// answer, so the user must see the options. `allowance` is what the user can allow for the
    /// rest of the conversation instead of only once.
    Permission { id: u64, call: Value, options: Vec<Choice>, allowance: Option<Allowance> },
    /// A request that was approved without asking, because the user had allowed it before.
    AutoApproved(Value),
    /// The agent waits for [`Agent::answer_question`]. `form` is a JSON Schema.
    Question { id: u64, message: String, form: Value },
    /// A request was answered, or no longer needs an answer. `answer` is the id of the chosen
    /// option or the answers to the question, and null if it was refused.
    Settled { id: u64, answer: Value },
    /// A request that did not say what it was for, and was refused.
    Refused(Value),
    TurnEnded { reason: String },
    /// The agent stopped. Always the last event.
    Ended { error: Option<String> },
}

/// A slash command advertised by the connected agent, without the leading slash.
#[derive(Debug, Clone, serde::Serialize)]
struct SlashCommand {
    name: String,
    description: String,
}

fn is_command_name(name: &str) -> bool {
    !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | ':' | '.'))
}

/// Some adapters use this ID as a filename. Both listing and opening must
/// agree on the IDs that can be continued, including OpenCode's ses_ prefix.
fn saved_id(id: &str) -> bool {
    (1..=256).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// A chat the agent has saved.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct SavedChat {
    pub id: String,
    pub title: String,
    /// Seconds since it last changed.
    pub age: Option<u64>,
}

/// Something the user allowed for the rest of the conversation.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Allowed {
    pub id: u64,
    #[serde(flatten)]
    pub what: Allowance,
}

/// One way to answer a permission request. It covers that request only: options that would also
/// cover later requests are left out.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Choice {
    pub id: String,
    pub name: String,
    pub allows: bool,
}

pub type Answers = BTreeMap<String, ElicitationContentValue>;

enum Pending {
    /// Takes the id of the chosen option, or `None` to refuse.
    Permission {
        choices: Vec<Choice>,
        allowance: Option<Allowance>,
        answer: Box<dyn FnOnce(Option<String>) + Send>,
    },
    Question(Box<dyn FnOnce(Option<Answers>) + Send>),
}

type Events = mpsc::UnboundedReceiver<AgentEvent>;

enum Order {
    Prompt(Vec<ContentBlock>),
    Cancel,
    Abort(String),
}

struct Shared {
    /// Set before loading a saved chat, or when session/new returns its ID.
    session: OnceLock<SessionId>,
    events: mpsc::UnboundedSender<AgentEvent>,
    /// Weak, so that dropping the [`Agent`] stops the agent.
    orders: mpsc::WeakUnboundedSender<Order>,
    in_turn: AtomicBool,
    /// The user stopped the turn, so everything asks again until the next message.
    stopped: AtomicBool,
    folder: PathBuf,
    account_server: Option<McpServer>,
    worker: bool,
    /// Messages of the chat that is being loaded, or `None` when none is.
    earlier: Mutex<Option<VecDeque<(bool, String)>>>,
    /// The tool of each call. Requests do not name it. `None` if a subagent made the call.
    tools: Mutex<HashMap<String, Option<String>>>,
    /// Commands can arrive before session/new replies or during session/load.
    commands: Mutex<HashMap<String, Vec<SlashCommand>>>,
    compactions: Mutex<HashSet<CompactionId>>,
    allowed: Mutex<Vec<Allowed>>,
    pending: Mutex<HashMap<u64, Pending>>,
    next_id: AtomicU64,
    ask_mode: Option<String>,
    approve_all: bool,
    /// The mode the agent last reported.
    mode: Mutex<Option<String>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn to_json(value: impl serde::Serialize) -> Value {
    serde_json::to_value(value).unwrap_or_default()
}

fn failure(reason: String) -> Error {
    Error::internal_error().data(reason)
}

impl Shared {
    fn emit(&self, event: AgentEvent) {
        // Nobody may be listening while the agent stops.
        let _ = self.events.send(event);
    }

    fn wait_for(&self, request: Pending, event: impl FnOnce(u64) -> AgentEvent) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut pending = lock(&self.pending);
        pending.insert(id, request);
        self.emit(event(id));
    }

    fn note_tool(&self, call: &Value) {
        let claude = &call["_meta"]["claudeCode"];
        if let (Some(id), Some(tool)) = (call["toolCallId"].as_str(), claude["toolName"].as_str()) {
            let own = claude["parentToolUseId"].is_null().then(|| tool.to_string());
            lock(&self.tools).insert(id.to_string(), own);
        }
    }

    /// What the user could allow so that calls like this one need no answer.
    fn allowance(&self, call: &Value) -> Option<Allowance> {
        if !call["_meta"]["claudeCode"]["parentToolUseId"].is_null() {
            return None;
        }
        let tool = lock(&self.tools).get(call["toolCallId"].as_str()?).cloned()??;
        Allowance::covering(&tool, call, &self.folder)
    }

    /// Whether the user has already approved a call that needs this.
    fn is_allowed(&self, allowance: Option<&Allowance>) -> bool {
        self.in_turn.load(Ordering::SeqCst)
            && !self.stopped.load(Ordering::SeqCst)
            && (self.approve_all || lock(&self.allowed).iter().any(|allowed| Some(&allowed.what) == allowance))
    }

    fn refuse_all(&self) {
        let pending = std::mem::take(&mut *lock(&self.pending));
        for (id, request) in pending {
            match request {
                Pending::Permission { answer, .. } => answer(None),
                Pending::Question(answer) => answer(None),
            }
            self.emit(AgentEvent::Settled { id, answer: Value::Null });
        }
    }

    fn set_mode(&self, mode: Option<String>) -> Option<String> {
        std::mem::replace(&mut *lock(&self.mode), mode)
    }

    /// Collects the messages while a saved chat is loaded. Its tool calls are left out: they were
    /// answered long ago. So is the mode the chat was in, because `open_session` sets it afterwards.
    /// Returns whether a chat is being loaded.
    fn collect_earlier(&self, update: &SessionUpdate) -> bool {
        let mut earlier = lock(&self.earlier);
        let Some(messages) = &mut *earlier else { return false };
        let (from_user, chunk) = match update {
            SessionUpdate::UserMessageChunk(chunk) => (true, chunk),
            SessionUpdate::AgentMessageChunk(chunk) => (false, chunk),
            _ => return true,
        };
        let text = match &chunk.content {
            ContentBlock::Text(text) => Some(text.text.clone()),
            ContentBlock::Image(_) if from_user => Some(images::history(String::new(), 1)),
            _ => None,
        };
        if let Some(text) = text {
            messages.push_back((from_user, text));
            if messages.len() > MAX_EARLIER {
                messages.pop_front();
            }
        }
        true
    }

    fn update(&self, notification: SessionNotification) {
        if self.session.get().is_some_and(|id| id != &notification.session_id) {
            return;
        }
        let update = notification.update;
        if let SessionUpdate::AvailableCommandsUpdate(list) = update {
            let mut seen = HashSet::new();
            let commands = list.available_commands.into_iter().filter_map(|command| {
                let name = command.name.strip_prefix('/').unwrap_or(&command.name);
                if !is_command_name(name) || !seen.insert(name.to_string()) {
                    return None;
                }
                Some(SlashCommand { name: name.to_string(), description: command.description })
            }).collect();
            lock(&self.commands).insert(notification.session_id.to_string(), commands);
            return;
        }
        if self.collect_earlier(&update) {
            return;
        }
        match update {
            SessionUpdate::AgentMessageChunk(chunk) => {
                if let ContentBlock::Text(text) = chunk.content {
                    self.emit(AgentEvent::Text(text.text));
                }
            }
            SessionUpdate::AgentThoughtChunk(chunk) => {
                if let ContentBlock::Text(text) = chunk.content {
                    self.emit(AgentEvent::Thought(text.text));
                }
            }
            SessionUpdate::ToolCall(call) => {
                let call = to_json(call);
                self.note_tool(&call);
                self.emit(AgentEvent::Tool(call));
            }
            SessionUpdate::ToolCallUpdate(call) => self.emit(AgentEvent::Tool(to_json(call))),
            SessionUpdate::CompactionUpdate(update) => {
                if lock(&self.compactions).insert(update.compaction_id) {
                    self.emit(AgentEvent::Compaction);
                }
            }
            SessionUpdate::CurrentModeUpdate(update) => {
                let mode = update.current_mode_id.to_string();
                // Planning changes nothing, and leaving it needs permission.
                if self.ask_mode.as_ref().is_some_and(|ask| mode != *ask && mode != "plan")
                    && let Some(orders) = self.orders.upgrade()
                {
                    let reason = format!("the agent switched to mode {mode:?}, which may not ask first");
                    let _ = orders.send(Order::Abort(reason));
                }
                self.set_mode(Some(mode));
            }
            _ => {}
        }
    }
}

/// A running agent with one session. Dropping it stops the agent.
pub struct Agent {
    pub session_id: String,
    supports_images: bool,
    orders: mpsc::UnboundedSender<Order>,
    shared: Arc<Shared>,
    task: JoinHandle<()>,
}

impl Agent {
    /// Starts an agent in `folder` and waits until it is ready for a prompt. `chat` is the id of a
    /// saved chat to continue.
    pub async fn start(
        launch: Launch,
        folder: &Path,
        chat: Option<String>,
    ) -> Result<(Self, Events), String> {
        let folder = folder.canonicalize().map_err(|e| format!("{}: {e}", folder.display()))?;
        let (transport, process) = Process::start(&launch, &folder)?;
        Self::connect(&launch, folder, chat, transport, Some(process)).await
    }

    async fn connect(
        launch: &Launch,
        folder: PathBuf,
        chat: Option<String>,
        transport: impl ConnectTo<Client> + 'static,
        process: Option<Process>,
    ) -> Result<(Self, Events), String> {
        let (events, mut receiver) = mpsc::unbounded_channel();
        let (orders, order_queue) = mpsc::unbounded_channel();
        let (ready, is_ready) = oneshot::channel();
        let shared = Arc::new(Shared {
            session: OnceLock::new(),
            events,
            orders: orders.downgrade(),
            in_turn: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
            folder: folder.clone(),
            account_server: launch.account.as_ref().filter(|_| !launch.worker)
                .map(AccountLaunch::server).transpose()?,
            worker: launch.worker,
            earlier: Mutex::default(),
            tools: Mutex::default(),
            commands: Mutex::default(),
            compactions: Mutex::default(),
            allowed: Mutex::default(),
            pending: Mutex::default(),
            next_id: AtomicU64::new(1),
            ask_mode: launch.ask_mode.clone(),
            approve_all: launch.approve_all,
            mode: Mutex::default(),
        });
        let meta = launch.session_meta.clone();
        let session = match chat {
            Some(chat) => Opening::Saved(LoadSessionRequest::new(chat, folder).meta(meta)),
            None => Opening::New(NewSessionRequest::new(folder).meta(meta)),
        };
        let talk = converse(Arc::clone(&shared), session, transport, order_queue, ready);
        let task = tokio::spawn(run(Arc::clone(&shared), talk, process));

        match timeout(START_LIMIT, is_ready).await {
            Ok(Ok((session_id, supports_images))) => {
                Ok((Self { session_id, supports_images, orders, shared, task }, receiver))
            }
            Ok(Err(_)) => {
                while let Some(event) = receiver.recv().await {
                    if let AgentEvent::Ended { error: Some(error) } = event {
                        return Err(error);
                    }
                }
                Err("the agent stopped while starting".into())
            }
            Err(_) => {
                task.abort();
                Err("the agent took too long to start".into())
            }
        }
    }

    fn commands(&self) -> Vec<SlashCommand> {
        lock(&self.shared.commands).get(&self.session_id).cloned().unwrap_or_default()
    }

    /// Sends a message. The answer arrives as events, up to [`AgentEvent::TurnEnded`].
    pub fn prompt(&self, text: impl Into<String>) -> Result<(), String> {
        self.prompt_with_images(text.into(), images::Images::default())
    }

    fn prompt_with_images(&self, text: String, images: images::Images) -> Result<(), String> {
        let count = images.urls().len();
        if count > 0 && !self.supports_images {
            return Err("This agent does not support image prompts.".into());
        }
        if count == 0 && text.trim().is_empty() {
            return Err("Enter a message or add an image.".into());
        }
        // Leave a lone slash, a slash in prose and slash-separated paths alone.
        if let Some(name) = text.split_whitespace().next().and_then(|token| token.strip_prefix('/'))
            && is_command_name(name)
            && !self.commands().iter().any(|cmd| cmd.name == name)
        {
            return Err("This agent hasn't advertised that command. Run it in its terminal or IDE.".into());
        }
        if self.shared.in_turn.swap(true, Ordering::SeqCst) {
            return Err("the agent is still working".into());
        }
        self.shared.stopped.store(false, Ordering::SeqCst);
        // Before the order, so that the answer comes after it.
        let mut blocks = Vec::with_capacity(count + 1);
        if !text.trim().is_empty() {
            blocks.push(ContentBlock::Text(TextContent::new(text.clone())));
        }
        blocks.extend(images.into_blocks());
        self.shared.emit(AgentEvent::User(images::history(text, count)));
        self.orders.send(Order::Prompt(blocks)).map_err(|_| "the agent has stopped".into())
    }

    pub fn is_working(&self) -> bool {
        self.shared.in_turn.load(Ordering::SeqCst)
    }

    /// Stops the current turn and refuses what it is waiting for. The agent stays ready for another prompt.
    pub fn cancel(&self) {
        self.shared.stopped.store(true, Ordering::SeqCst);
        let _ = self.orders.send(Order::Cancel);
    }

    /// Answers one permission request, once, with the id of one of its options. `None` refuses.
    /// `for_agent` also allows what the request offered for the rest of the conversation.
    pub fn answer_permission(&self, id: u64, choice: Option<String>, for_agent: bool) -> Result<(), String> {
        let mut pending = lock(&self.shared.pending);
        match pending.get(&id) {
            Some(Pending::Permission { choices, allowance, .. }) => {
                let chosen = choices.iter().find(|known| Some(&known.id) == choice.as_ref());
                if choice.is_some() && chosen.is_none() {
                    return Err("this permission request has no such option".into());
                }
                if for_agent && !(allowance.is_some() && chosen.is_some_and(|chosen| chosen.allows)) {
                    return Err("this can only be approved once".into());
                }
            }
            _ => return Err("this permission request is no longer waiting".into()),
        }
        if let Some(Pending::Permission { answer, allowance, .. }) = pending.remove(&id) {
            let mut allowed = lock(&self.shared.allowed);
            if let Some(what) = allowance.filter(|_| for_agent)
                && !allowed.iter().any(|known| known.what == what)
            {
                allowed.push(Allowed { id, what });
            }
            drop(allowed);
            self.shared.emit(AgentEvent::Settled { id, answer: to_json(&choice) });
            answer(choice);
        }
        Ok(())
    }

    pub fn allowed(&self) -> Vec<Allowed> {
        lock(&self.shared.allowed).clone()
    }

    /// Asks again about something the user had allowed.
    pub fn take_back(&self, id: u64) {
        lock(&self.shared.allowed).retain(|allowed| allowed.id != id);
    }

    /// Answers one question, once. `None` declines it.
    pub fn answer_question(&self, id: u64, answers: Option<Answers>) -> Result<(), String> {
        let mut pending = lock(&self.shared.pending);
        if !matches!(pending.get(&id), Some(Pending::Question(_))) {
            return Err("this question is no longer waiting".into());
        }
        if let Some(Pending::Question(answer)) = pending.remove(&id) {
            self.shared.emit(AgentEvent::Settled { id, answer: to_json(&answers) });
            answer(answers);
        }
        Ok(())
    }

    /// Stops the agent and everything it started, and waits until that is done.
    pub async fn stop(self) {
        drop(self.orders);
        let _ = self.task.await;
    }
}

/// Runs the conversation until either side ends it, then cleans up.
async fn run(
    shared: Arc<Shared>,
    talk: impl Future<Output = Result<(), String>>,
    mut process: Option<Process>,
) {
    let result = match &mut process {
        Some(process) => tokio::select! {
            result = talk => result,
            status = process.child.wait() => Err(match status {
                Ok(status) => format!("the agent stopped by itself ({status})"),
                Err(e) => format!("lost the agent: {e}"),
            }),
        },
        None => talk.await,
    };
    shared.refuse_all();
    if let Some(process) = process {
        process.stop().await;
    }
    shared.emit(AgentEvent::Ended { error: result.err() });
}

async fn converse(
    shared: Arc<Shared>,
    session: Opening,
    transport: impl ConnectTo<Client> + 'static,
    mut orders: mpsc::UnboundedReceiver<Order>,
    ready: oneshot::Sender<(String, bool)>,
) -> Result<(), String> {
    let (on_update, on_permission, on_question) =
        (Arc::clone(&shared), Arc::clone(&shared), Arc::clone(&shared));
    Client
        .v1()
        .name("murmur")
        .on_receive_notification(
            async move |notification: SessionNotification, _connection| {
                on_update.update(notification);
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .on_receive_request(
            async move |request: RequestPermissionRequest, responder, _connection| {
                if on_permission.worker {
                    on_permission.emit(AgentEvent::Refused(Value::Null));
                    return responder.respond(permission_answer(&request, None));
                }
                if on_permission.session.get() != Some(&request.session_id) {
                    return responder.respond(permission_answer(&request, None));
                }
                let call = to_json(&request.tool_call);
                if is_empty(&call["rawInput"]) && is_empty(&call["content"]) {
                    // Nobody could tell what they would be approving.
                    on_permission.emit(AgentEvent::Refused(call));
                    return responder.respond(permission_answer(&request, None));
                }
                let options = choices(&request);
                let mut approvals = options.iter().filter(|option| option.allows);
                let approval = approvals.next().filter(|_| approvals.next().is_none());
                let allowance = approval.and_then(|_| on_permission.allowance(&call));
                if let Some(approval) = approval
                    && on_permission.is_allowed(allowance.as_ref())
                {
                    on_permission.emit(AgentEvent::AutoApproved(call));
                    return responder.respond(permission_answer(&request, Some(approval.id.clone())));
                }
                let (choices, offered) = (options.clone(), allowance.clone());
                let answer = Box::new(move |choice: Option<String>| {
                    let _ = responder.respond(permission_answer(&request, choice));
                });
                on_permission.wait_for(Pending::Permission { choices, allowance: offered, answer }, |id| {
                    AgentEvent::Permission { id, call, options, allowance }
                });
                Ok(())
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: CreateElicitationRequest, responder, _connection| {
                if on_question.worker {
                    on_question.emit(AgentEvent::Refused(Value::Null));
                    return responder.respond(CreateElicitationResponse::new(ElicitationAction::Decline));
                }
                let ElicitationMode::Form(form) = request.mode else {
                    return responder.respond(CreateElicitationResponse::new(ElicitationAction::Decline));
                };
                if let ElicitationScope::Session(scope) = &form.scope
                    && on_question.session.get() != Some(&scope.session_id)
                {
                    return responder.respond(CreateElicitationResponse::new(ElicitationAction::Decline));
                }
                let answer = Box::new(move |answers: Option<Answers>| {
                    let action = match answers {
                        Some(answers) => ElicitationAcceptAction::new().content(answers).into(),
                        None => ElicitationAction::Decline,
                    };
                    let _ = responder.respond(CreateElicitationResponse::new(action));
                });
                let (message, form) = (request.message, to_json(form.requested_schema));
                on_question.wait_for(Pending::Question(answer), |id| AgentEvent::Question { id, message, form });
                Ok(())
            },
            agent_client_protocol::on_receive_request!(),
        )
        .connect_with(transport, async move |agent| {
            // If the caller times out during startup, stop the adapter even if
            // it never answers initialize or session/new.
            let mut ready = ready;
            let (session, supports_images) = tokio::select! {
                _ = ready.closed() => return Ok(()),
                result = open_session(&shared, &agent, session) => result?,
            };
            if ready.send((session.to_string(), supports_images)).is_err() {
                return Ok(());
            }
            while let Some(order) = orders.recv().await {
                match order {
                    Order::Prompt(blocks) => {
                        let has_images = blocks.iter().any(|b| matches!(b, ContentBlock::Image(_)));
                        let answer = agent.send_request(PromptRequest::new(session.clone(), blocks));
                        let shared = Arc::clone(&shared);
                        agent.spawn(async move {
                            let reason = match answer.block_task().await {
                                Ok(end) => to_json(end.stop_reason).as_str().unwrap_or_default().into(),
                                // Adapter errors can echo the original request, including image data.
                                Err(_) if has_images => "error: the agent could not process the image prompt".into(),
                                Err(e) => format!("error: {e}"),
                            };
                            shared.refuse_all();
                            shared.in_turn.store(false, Ordering::SeqCst);
                            lock(&shared.tools).clear();
                            shared.emit(AgentEvent::TurnEnded { reason });
                            Ok(())
                        })?;
                    }
                    Order::Cancel => {
                        agent.send_notification(CancelNotification::new(session.clone()))?;
                        shared.refuse_all();
                    }
                    Order::Abort(reason) => {
                        end_turn(&shared, &agent, &session).await;
                        return Err(failure(reason));
                    }
                }
            }
            end_turn(&shared, &agent, &session).await;
            Ok(())
        })
        .await
        .map_err(|e| e.to_string())
}

enum Opening {
    New(NewSessionRequest),
    Saved(LoadSessionRequest),
}

/// The chats the agent has saved for this folder, newest first.
pub async fn saved_chats(launch: Launch, folder: &Path) -> Result<Vec<SavedChat>, String> {
    let folder = folder.canonicalize().map_err(|e| format!("{}: {e}", folder.display()))?;
    let (transport, process) = Process::start(&launch, &folder)?;
    let listed = timeout(START_LIMIT, list_chats(transport, folder)).await;
    process.stop().await;
    listed.map_err(|_| "the agent took too long to answer".to_string())?
}

async fn list_chats(
    transport: impl ConnectTo<Client> + 'static,
    folder: PathBuf,
) -> Result<Vec<SavedChat>, String> {
    Client
        .v1()
        .name("murmur")
        .connect_with(transport, async move |agent| {
            let able = agent.send_request(InitializeRequest::new(ProtocolVersion::V1)).block_task().await?;
            let able = able.agent_capabilities;
            if !able.load_session {
                return Err(failure("this agent can't continue saved chats".into()));
            }
            if able.session_capabilities.list.is_none() {
                return Err(failure("this agent can't list saved chats".into()));
            }
            scoped_chats(&agent, &folder).await
        })
        .await
        .map_err(|e| e.to_string())
}

/// Some adapters return every project despite the cwd filter. Follow only
/// bounded, distinct cursors and check each row locally, including on resume.
async fn scoped_chats(
    agent: &ConnectionTo<agent_client_protocol::Agent>,
    folder: &Path,
) -> Result<Vec<SavedChat>, Error> {
    const MAX_PAGES: usize = 32;
    const MAX_ROWS: usize = 4096;
    let now = chrono::Utc::now();
    let mut chats = Vec::new();
    let mut seen = HashSet::new();
    let mut foreign = HashSet::new();
    let mut cursors = HashSet::new();
    let mut cursor: Option<String> = None;
    let mut remaining = MAX_ROWS;
    let limit = || failure("The agent returned too many saved chats to check this folder.".into());
    for _ in 0..MAX_PAGES {
        let request = ListSessionsRequest::new().cwd(folder.to_owned()).cursor(cursor);
        let page = agent.send_request(request).block_task().await?;
        remaining = remaining.checked_sub(page.sessions.len()).ok_or_else(limit)?;
        for chat in page.sessions {
            let id = chat.session_id.to_string();
            if !saved_id(&id) {
                continue;
            }
            // Accept aliases of this exact folder, never a subdirectory or a relative path.
            if chat.cwd != folder && !(chat.cwd.is_absolute()
                && tokio::fs::canonicalize(&chat.cwd).await.is_ok_and(|path| path == folder))
            {
                foreign.insert(id);
                continue;
            }
            if !seen.insert(id.clone()) {
                continue;
            }
            chats.push(SavedChat {
                id,
                title: chat.title.unwrap_or_default().chars().filter(|c| !c.is_control()).take(256).collect(),
                age: chat.updated_at.and_then(|at| {
                    let at = chrono::DateTime::parse_from_rfc3339(&at).ok()?;
                    Some((now - at.to_utc()).num_seconds().max(0) as u64)
                }),
            });
        }
        let Some(next) = page.next_cursor else {
            // A duplicated ID with conflicting locations cannot be routed unambiguously.
            chats.retain(|chat| !foreign.contains(&chat.id));
            return Ok(chats);
        };
        if next.is_empty() || next.len() > 8192 || !cursors.insert(next.clone()) {
            return Err(failure("The agent returned an invalid saved chat cursor.".into()));
        }
        cursor = Some(next);
    }
    Err(limit())
}

/// Says in plain words that Claude Code still runs this chat in the background.
fn explain(error: Error, chat: &SessionId) -> Error {
    let reason = error.data.as_ref().map(|data| &data["startupFailureReason"]);
    if reason.is_none_or(|reason| reason != "session_held_by_background") {
        return error;
    }
    let id: String = chat.to_string().chars().take(8).collect();
    let message = format!(
        "This chat is still running in the background. To continue it here, first run \
         `claude stop {id}` in a terminal on the machine murmurd runs on. That cuts off what it is \
         doing and keeps the conversation."
    );
    Error::new(error.code, message)
}

async fn open_session(
    shared: &Shared,
    agent: &ConnectionTo<agent_client_protocol::Agent>,
    session: Opening,
) -> Result<(SessionId, bool), Error> {
    let capabilities = ClientCapabilities::new()
        .session(ClientSessionCapabilities::new().compaction(CompactionCapabilities::new()))
        .elicitation(ElicitationCapabilities::new().form(ElicitationFormCapabilities::new()));
    let hello = InitializeRequest::new(ProtocolVersion::V1).client_capabilities(capabilities);
    let able = agent.send_request(hello).block_task().await?.agent_capabilities;
    let servers: Vec<_> = shared.account_server.iter()
        .filter(|_| able.mcp_capabilities.http).cloned().collect();
    let continued = matches!(session, Opening::Saved(_));
    let session = match session {
        Opening::New(session) => {
            let id = agent.send_request(session.mcp_servers(servers)).block_task().await?.session_id;
            let _ = shared.session.set(id.clone());
            id
        }
        Opening::Saved(_) if !able.load_session => {
            return Err(failure("this agent can't continue saved chats".into()));
        }
        Opening::Saved(chat) => {
            let id = chat.session_id.clone();
            let _ = shared.session.set(id.clone());
            if shared.account_server.is_some() && able.session_capabilities.list.is_none() {
                return Err(failure("This agent cannot confirm the saved chat belongs to this account.".into()));
            }
            if able.session_capabilities.list.is_some()
                && !scoped_chats(agent, &chat.cwd).await?.iter().any(|row| row.id == id.0.as_ref())
            {
                return Err(failure("This saved chat is unavailable in this folder. Refresh the list.".into()));
            }
            *lock(&shared.earlier) = Some(VecDeque::new());
            agent.send_request(chat.mcp_servers(servers)).block_task().await.map_err(|e| explain(e, &id))?;
            id
        }
    };
    let earlier = lock(&shared.earlier).take();
    if let Some(ask) = &shared.ask_mode {
        shared.set_mode(None);
        agent.send_request(SetSessionModeRequest::new(session.clone(), ask.clone())).block_task().await?;
        // An agent may accept the request but choose another mode, which it then reports.
        if let Some(mode) = shared.set_mode(None).filter(|mode| mode != ask) {
            return Err(failure(format!("the agent chose mode {mode:?} instead of {ask:?}")));
        }
    }
    for (from_user, text) in earlier.into_iter().flatten() {
        shared.emit(AgentEvent::Earlier { from_user, text });
    }
    if continued {
        shared.emit(AgentEvent::Continued);
    }
    Ok((session, able.prompt_capabilities.image))
}

/// Lets a running turn end cleanly before the agent is stopped.
async fn end_turn(
    shared: &Shared,
    agent: &ConnectionTo<agent_client_protocol::Agent>,
    session: &SessionId,
) {
    shared.stopped.store(true, Ordering::SeqCst);
    if !shared.in_turn.load(Ordering::SeqCst)
        || agent.send_notification(CancelNotification::new(session.clone())).is_err()
    {
        return;
    }
    shared.refuse_all();
    let _ = timeout(STOP_LIMIT, async {
        while shared.in_turn.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
}

fn is_empty(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::Array(items) => items.is_empty(),
        Value::Object(fields) => fields.is_empty(),
        Value::String(text) => text.is_empty(),
        _ => false,
    }
}

fn choices(request: &RequestPermissionRequest) -> Vec<Choice> {
    let once = |kind| matches!(kind, PermissionOptionKind::AllowOnce | PermissionOptionKind::RejectOnce);
    request
        .options
        .iter()
        .filter(|option| once(option.kind))
        .map(|option| Choice {
            id: option.option_id.to_string(),
            name: option.name.clone(),
            allows: option.kind == PermissionOptionKind::AllowOnce,
        })
        .collect()
}

fn permission_answer(request: &RequestPermissionRequest, choice: Option<String>) -> RequestPermissionResponse {
    let refusal = || {
        let refuse = request.options.iter().find(|option| option.kind == PermissionOptionKind::RejectOnce);
        refuse.map(|option| option.option_id.to_string())
    };
    RequestPermissionResponse::new(match choice.or_else(refusal) {
        Some(id) => RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(id)),
        None => RequestPermissionOutcome::Cancelled,
    })
}

/// The agent's process and whatever it started in the same process group.
struct Process {
    child: Child,
    #[cfg(unix)]
    group: Option<rustix::process::Pid>,
}

impl Process {
    /// Starts the agent's program in `folder`.
    fn start(
        launch: &Launch,
        folder: &Path,
    ) -> Result<(impl ConnectTo<Client> + 'static, Self), String> {
        let mut command = Command::new(&launch.program);
        command.args(&launch.args).current_dir(folder);
        for name in &launch.env_remove {
            command.env_remove(name);
        }
        if let Some(account) = &launch.account {
            if folder != account.profile.project {
                return Err("This account is unavailable in the selected project.".into());
            }
            account.profile.apply(command.as_std_mut());
        }
        // Account isolation removes ambient overrides. Restore the adapter’s own permission policy.
        command
            .envs(launch.env.iter().cloned())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        #[cfg(unix)]
        command.process_group(0);
        let mut child =
            command.spawn().map_err(|e| format!("cannot start {}: {e}", launch.program.display()))?;
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            return Err("the agent has no input or output".into());
        };
        Ok((ByteStreams::new(stdin.compat_write(), stdout.compat()), Self::new(child)))
    }

    fn new(child: Child) -> Self {
        Self {
            #[cfg(unix)]
            group: child.id().and_then(|id| rustix::process::Pid::from_raw(id as i32)),
            child,
        }
    }

    #[cfg(unix)]
    fn signal(&self, signal: rustix::process::Signal) {
        if let Some(group) = self.group {
            let _ = rustix::process::kill_process_group(group, signal);
        }
    }

    /// Expects the agent's input to be closed, which asks it to finish by itself.
    async fn stop(mut self) {
        if timeout(STOP_LIMIT, self.child.wait()).await.is_err() {
            #[cfg(unix)]
            self.signal(rustix::process::Signal::TERM);
            let _ = timeout(STOP_LIMIT, self.child.wait()).await;
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        #[cfg(unix)]
        self.signal(rustix::process::Signal::KILL);
    }
}
