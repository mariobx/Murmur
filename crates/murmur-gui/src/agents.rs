#![forbid(unsafe_code)]

//! Starts agents through the daemon and follows what they say.
//!
//! The token stays in memory and is only ever sent to this machine.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use murmur_core::SecretString;
use reqwest::{Method, StatusCode};
use rust_glass::Waker;
use serde::Deserialize;
use serde_json::{Value, json};

mod live;
pub use live::{LiveChats, LiveDelivery};

use crate::client::{LiveDataState, wake_ui};
use crate::platform::{self, Task};
use crate::requests::{Allowance, Request, plain};

/// How often the list of agents is fetched.
const REFRESH: Duration = Duration::from_secs(2);
/// Collects what arrives in quick succession, such as the words of a reply.
const GATHER: Duration = Duration::from_millis(50);
const MAX_LINES: usize = 300;
const MAX_TOOLS: usize = 64;
/// A reply longer than this continues in a new line of the chat at the next line break.
const LONG_LINE: usize = 4000;

#[derive(Clone, PartialEq)]
pub enum AgentCommand {
    /// With this key or token, or if it is empty with the key that is already known here.
    SignIn(SecretString),
    SignOut,
    /// Turn agent control on or off. Turning it off ends every agent.
    Switch(bool),
    /// Fetch the saved chats of one harness in a folder.
    ListChats { folder: String, harness: Option<String>, account: Option<String> },
    /// Start an agent, or continue the saved chat with this id.
    /// `approve_all` answers everything it asks with yes.
    Start {
        folder: String, chat: Option<String>, harness: Option<String>, account: Option<String>,
        approve_all: bool,
    },
    /// Follow this agent's conversation. Only one is followed at a time, because browsers allow
    /// few connections.
    Show(String),
    Live {
        folder: String, harness: String, id: Option<String>, instance: Option<String>,
        text: Option<String>, images: Vec<String>, delivery: LiveDelivery,
    },
    Send { id: String, text: String, images: Vec<String> },
    /// Answer a permission request with one of its options, or refuse it. `for_agent` also allows
    /// what the request offered for the rest of the conversation.
    Choose { id: String, request: u64, option: Option<String>, for_agent: bool },
    /// Ask again about something that was allowed.
    TakeBack { id: String, allowed: u64 },
    /// Answer a question, or skip it.
    Answer { id: String, request: u64, answers: Option<Value> },
    /// Stop the current turn.
    Cancel(String),
    /// Stop the agent and forget the conversation.
    End(String),
}

// Commands can carry private prompts, answers and entire screenshots.
impl std::fmt::Debug for AgentCommand {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let name = match self {
            Self::SignIn(_) => "SignIn",
            Self::SignOut => "SignOut",
            Self::Switch(_) => "Switch",
            Self::ListChats { .. } => "ListChats",
            Self::Start { .. } => "Start",
            Self::Show(_) => "Show",
            Self::Live { .. } => "Live",
            Self::Send { .. } => "Send",
            Self::Choose { .. } => "Choose",
            Self::TakeBack { .. } => "TakeBack",
            Self::Answer { .. } => "Answer",
            Self::Cancel(_) => "Cancel",
            Self::End(_) => "End",
        };
        f.write_str(name)
    }
}

/// Keep the original wire format for text-only messages and polling. Move the
/// PNG data URLs into the body without copying the encoded strings.
fn with_images(mut body: Value, images: Vec<String>) -> Value {
    if !images.is_empty() {
        body["images"] = Value::Array(images.into_iter().map(Value::String).collect());
    }
    body
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Access {
    #[default]
    Out,
    Checking,
    In,
}

/// One ACP harness advertised by `GET /api/v1/agents/harnesses`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct HarnessOption {
    pub id: String,
    pub name: String,
    pub vendor: String,
    pub installed: bool,
    pub install_hint: String,
}

/// A project grant as advertised by the local daemon. Contains no login path.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct AccountOption {
    pub name: String,
    pub vendor: String,
    pub project: String,
}

#[derive(Debug, Clone, Default)]
pub struct AgentsState {
    /// Counts sign-ins, so that nothing from an earlier one is shown.
    pub(crate) session: u64,
    /// The periodic poll can overlap an explicit refresh after a command.
    list_started: u64,
    list_applied: u64,
    pub access: Access,
    /// No key is known here, so the user has to enter it.
    pub needs_key: bool,
    /// Whether the user entered the key or token, now or earlier in this browser.
    pub uses_token: bool,
    /// Whether agent control is on.
    pub on: bool,
    /// What it is being switched to.
    pub switching: Option<bool>,
    pub agents: Vec<AgentView>,
    /// Available ACP harnesses reported by the daemon (installed + all known vendors).
    pub harnesses: Vec<HarnessOption>,
    pub accounts: Vec<AccountOption>,
    pub account_error: Option<String>,
    pub starting: bool,
    /// The agent that was started last.
    pub started: Option<String>,
    pub chats: Option<SavedChats>,
    pub live: LiveChats,
    /// The agent whose conversation is followed.
    pub shown: Option<String>,
    pub error: Option<String>,
    /// The daemon does not answer.
    pub lost: bool,
}

/// The saved chats of one harness in one folder. The list is empty until it has arrived.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SavedChats {
    pub folder: String,
    pub harness: Option<String>,
    pub account: Option<String>,
    pub loading: bool,
    pub list: Vec<SavedChat>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct SavedChat {
    pub id: String,
    pub title: String,
    /// Seconds since it last changed, when the list was made.
    pub age: Option<u64>,
}

#[derive(Debug, Clone, Default)]
pub struct AgentView {
    pub account: Option<String>,
    pub session_id: String,
    /// Only a verified, selected live thread can carry a native question.
    pub(crate) live_instance: Option<String>,
    pub commands: Vec<SlashCommand>,
    pub supports_images: bool,
    pub id: String,
    /// The agent's node in the swarm view.
    pub node: String,
    pub folder: String,
    /// Everything it asks is approved.
    pub approve_all: bool,
    pub working: bool,
    /// It waits for the user to answer.
    pub waiting: bool,
    /// Forms awaiting an answer, including in chats whose events we aren't following.
    pub pending_questions: Vec<(u64, Request)>,
    /// Request IDs are unique for one agent's lifetime. Keep outcomes, never the answers.
    pub(crate) closed_questions: VecDeque<(u64, &'static str)>,
    pub(crate) pending_permissions: Vec<u64>,
    /// Ignore waiting snapshots already in flight when a newer event arrived.
    pub(crate) waiting_after: u64,
    /// A permission prompt, distinct from a question that also sets waiting.
    pub permission_pending: bool,
    pub permission_answered: Option<web_time::Instant>,
    pub ended: bool,
    pub sending: bool,
    /// An answer to a request is on its way.
    pub answering: bool,
    pub(crate) answer_attempts: u64,
    /// How many messages the agent has taken from here.
    pub sent: u64,
    /// Includes refused attempts so the composer can unlock without losing a draft.
    pub send_attempts: u64,
    /// What the user allowed for the rest of the conversation, by id.
    pub allowed: Vec<(u64, Allowance)>,
    pub chat: Vec<Arc<ChatLine>>,
    /// Older lines were dropped.
    pub cut: bool,
    /// The number of the next event to fetch.
    pub(crate) next: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ChatLine {
    You(String),
    /// A submission still in the vendor's queue at the last refresh.
    Queued(String),
    Agent(String),
    Thought(String),
    Tool { id: String, title: String, status: String },
    /// The agent asked for permission or asked a question. It waits until there is an outcome.
    Asks { id: u64, what: String, request: Request, outcome: Option<&'static str> },
    Note(String),
}

#[derive(Debug, Clone, Deserialize)]
pub struct SlashCommand {
    pub name: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Deserialize)]
struct WaitingEvent {
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    data: Value,
}

#[derive(Deserialize)]
struct Listed {
    account: Option<String>,
    #[serde(default)]
    session_id: String,
    #[serde(default)]
    commands: Vec<SlashCommand>,
    #[serde(default)]
    supports_images: bool,
    id: String,
    node: String,
    folder: String,
    working: bool,
    waiting: Vec<WaitingEvent>,
    #[serde(default)]
    approve_all: bool,
    #[serde(default)]
    allowed: Vec<Value>,
    ended: bool,
}

#[derive(Deserialize)]
struct Page {
    missed: bool,
    events: Vec<Value>,
    next: u64,
    ended: bool,
}

impl AgentsState {
    fn agent(&mut self, id: &str) -> Option<&mut AgentView> {
        self.agents.iter_mut().find(|agent| agent.id == id)
    }

    fn start_list(&mut self) -> u64 {
        self.list_started += 1;
        self.list_started
    }

    fn update_list(&mut self, serial: u64, listed: Vec<Listed>) {
        self.list_applied = serial;
        let mut old = std::mem::take(&mut self.agents);
        self.agents = listed
            .into_iter()
            .map(|new| {
                let allowed = new.allowed.iter();
                let allowed = allowed.filter_map(|one| Some((one["id"].as_u64()?, Allowance::read(one)?)));
                let known = old.iter().position(|agent| agent.id == new.id && agent.session_id == new.session_id && agent.folder == new.folder);
                let mut agent = AgentView {
                    id: new.id,
                    account: new.account,
                    node: new.node,
                    session_id: new.session_id,
                    commands: new.commands,
                    supports_images: new.supports_images,
                    folder: new.folder,
                    approve_all: new.approve_all,
                    allowed: allowed.collect(),
                    ..known.map(|at| old.swap_remove(at)).unwrap_or_default()
                };
                if new.ended {
                    agent.end();
                } else if !agent.ended && serial > agent.waiting_after {
                    agent.working = new.working;
                    agent.sync_waiting(new.waiting);
                }
                agent
            })
            .collect();
    }

    fn update_page(&mut self, id: &str, after: u64, page: Page) {
        let started = self.list_started;
        let Some(agent) = self.agent(id) else { return };
        if after == agent.next && page.events.iter().any(|event| matches!(
            event["type"].as_str(), Some("question" | "permission" | "settled" | "turn_ended" | "ended")
        )) {
            agent.waiting_after = started;
        }
        agent.add_page(after, page);
    }
}

impl AgentView {
    fn sync_waiting(&mut self, waiting: Vec<WaitingEvent>) {
        let previous = std::mem::take(&mut self.pending_questions);
        self.pending_permissions.clear();
        for event in waiting {
            let Some(id) = event.data["id"].as_u64() else { continue };
            match event.kind.as_str() {
                "question" => { self.question(id, &Request::question(&event.data)); }
                "permission" => self.pending_permissions.push(id),
                _ => {}
            }
        }
        for (id, _) in previous {
            if !self.pending_questions.iter().any(|(key, _)| *key == id) {
                // Another client answered. The event stream will supply the precise outcome.
                self.close_question(id, "Closed");
            }
        }
        self.sync_flags();
    }

    fn sync_flags(&mut self) {
        self.permission_pending = !self.pending_permissions.is_empty();
        self.waiting = self.permission_pending || !self.pending_questions.is_empty();
    }

    fn question(&mut self, id: u64, request: &Request) -> Option<&'static str> {
        if let Some((_, outcome)) = self.closed_questions.iter().find(|(key, _)| *key == id) {
            return Some(*outcome);
        }
        if let Some((_, current)) = self.pending_questions.iter_mut().find(|(key, _)| *key == id) {
            current.clone_from(request);
        } else {
            self.pending_questions.push((id, request.clone()));
        }
        None
    }

    fn close_question(&mut self, id: u64, result: &'static str) {
        self.pending_questions.retain(|(key, _)| *key != id);
        self.closed_questions.retain(|(key, _)| *key != id);
        self.closed_questions.push_back((id, result));
        if self.closed_questions.len() > MAX_LINES {
            self.closed_questions.pop_front();
        }
        for line in &mut self.chat {
            if matches!(&**line, ChatLine::Asks { id: key, request: Request::Question { .. }, .. } if *key == id)
                && let ChatLine::Asks { outcome, .. } = Arc::make_mut(line)
            {
                *outcome = Some(result);
            }
        }
        self.sync_flags();
    }

    fn end(&mut self) {
        self.ended = true;
        self.working = false;
        self.settle(None, &Value::Null);
    }

    fn add_page(&mut self, after: u64, page: Page) {
        // Another request may have fetched the same events.
        if after != self.next {
            return;
        }
        if page.missed {
            self.note("Older messages are no longer kept.".into());
        }
        for event in &page.events {
            self.add(event);
        }
        self.next = page.next;
        if page.ended || self.ended {
            self.end();
        }
        // The tool drawer and transcript have independent retention limits.
        if self.chat.len() > MAX_TOOLS {
            let tools = self.chat.iter().filter(|line| line.is_tool()).count();
            let open = self.chat.iter().filter(|line| line.is_open()).count();
            let mut drop_messages = (self.chat.len() - tools - open).saturating_sub(MAX_LINES);
            let mut drop_tools = tools.saturating_sub(MAX_TOOLS);
            self.cut |= drop_messages > 0;
            self.chat.retain(|line| {
                if line.is_open() { return true; }
                let excess = if line.is_tool() { &mut drop_tools } else { &mut drop_messages };
                if *excess == 0 { return true; }
                *excess -= 1;
                false
            });
        }
    }

    fn push(&mut self, line: ChatLine) {
        self.chat.push(Arc::new(line));
    }

    fn note(&mut self, text: String) {
        self.push(ChatLine::Note(text));
    }

    fn add(&mut self, event: &Value) {
        let data = &event["data"];
        let text = || data.as_str().unwrap_or_default().to_string();
        match event["type"].as_str().unwrap_or_default() {
            "user" => {
                self.working = true;
                self.push(ChatLine::You(text()));
            }
            "text" => self.say(text(), ChatLine::Agent),
            "earlier" => {
                let text = data["text"].as_str().unwrap_or_default().to_string();
                self.push(if data["from_user"] == true { ChatLine::You(text) } else { ChatLine::Agent(text) });
            }
            "continued" => self.note("Continued here. Only the latest messages are shown, without tool calls.".into()),
            "thought" => self.say(text(), ChatLine::Thought),
            "tool" => self.add_tool(data),
            "permission" => {
                self.ask(data, describe(&data["call"]), Request::permission(data));
            }
            "question" => {
                let what = plain(data["message"].as_str().unwrap_or("A question"));
                self.ask(data, what, Request::question(data));
            }
            "settled" => {
                self.settle(data["id"].as_u64(), &data["answer"]);
            }
            "auto_approved" => {
                let why = if self.approve_all { "Approved without asking" } else { "Allowed by you before" };
                self.note(format!("{why}: {}", describe(data)));
            },
            "refused" => self.note(format!("Refused: {}", describe(data))),
            "turn_ended" => {
                self.working = false;
                match data["reason"].as_str().unwrap_or_default() {
                    "end_turn" => {}
                    "cancelled" => {
                        // A replay can span an older cancellation and a newer, listed question.
                        let open: Vec<_> = self.chat.iter().filter_map(|line| match &**line {
                            ChatLine::Asks { id, request: Request::Question { .. }, outcome: None, .. } => Some(*id),
                            _ => None,
                        }).collect();
                        for id in open {
                            self.close_question(id, "Skipped");
                        }
                        self.note("Stopped.".into());
                    }
                    reason => self.note(format!("The turn ended: {reason}")),
                }
            }
            "ended" => {
                self.end();
                self.note(match data["error"].as_str() {
                    Some(error) => format!("The agent stopped: {error}"),
                    None => "The agent stopped.".into(),
                });
            }
            _ => {}
        }
    }

    /// Replies arrive in pieces. A piece continues the last line if that is of the same kind.
    fn say(&mut self, piece: String, kind: fn(String) -> ChatLine) {
        if let Some(last) = self.chat.last_mut()
            && std::mem::discriminant(&**last) == std::mem::discriminant(&kind(String::new()))
            && let ChatLine::Agent(text) | ChatLine::Thought(text) = Arc::make_mut(last)
            && !(text.len() > LONG_LINE && text.ends_with('\n'))
        {
            text.push_str(&piece);
        } else if !piece.is_empty() {
            self.push(kind(piece));
        }
    }

    /// Later events about a tool call only hold what changed.
    fn add_tool(&mut self, call: &Value) {
        let call_id = call["toolCallId"].as_str().unwrap_or_default();
        let known = self.chat.iter_mut().rev().find_map(|line| {
            matches!(&**line, ChatLine::Tool { id, .. } if id == call_id).then(|| Arc::make_mut(line))
        });
        let named = call["title"].is_string() || call["rawInput"]["command"].is_string();
        if let Some(ChatLine::Tool { title, status, .. }) = known {
            if named {
                *title = describe(call);
            }
            if let Some(new) = call["status"].as_str() {
                *status = new.into();
            }
        } else {
            self.push(ChatLine::Tool {
                id: call_id.into(),
                title: describe(call),
                status: call["status"].as_str().unwrap_or("pending").into(),
            });
        }
    }

    fn ask(&mut self, data: &Value, what: String, request: Request) {
        let Some(id) = data["id"].as_u64() else { return };
        let outcome = match &request {
            Request::Question { .. } => self.question(id, &request),
            Request::Permission { .. } => {
                if !self.pending_permissions.contains(&id) {
                    self.pending_permissions.push(id);
                }
                None
            }
        };
        self.sync_flags();
        self.push(ChatLine::Asks { id, what, request, outcome });
    }

    /// Notes how a request ended, or every open one if there is no id.
    fn settle(&mut self, settled: Option<u64>, answer: &Value) {
        let result = if answer.is_null() { "Skipped" } else { "Answered" };
        if let Some(id) = settled {
            if !self.pending_permissions.contains(&id) {
                self.close_question(id, result);
            }
            self.pending_permissions.retain(|key| *key != id);
        } else {
            self.pending_permissions.clear();
            for (id, _) in std::mem::take(&mut self.pending_questions) {
                self.close_question(id, result);
            }
        }
        self.sync_flags();
        for line in self.chat.iter_mut().filter(|line| line.is_open()) {
            if let ChatLine::Asks { id, request, outcome, .. } = Arc::make_mut(line)
                && settled.is_none_or(|settled| settled == *id)
            {
                *outcome = Some(match request {
                    Request::Question { .. } => result,
                    Request::Permission { options, .. } => {
                        let allowed = options.iter().any(|o| o.allows && *answer == *o.id);
                        if allowed { "Approved" } else { "Refused" }
                    }
                });
            }
        }
    }
}

impl ChatLine {
    pub fn is_tool(&self) -> bool {
        matches!(self, Self::Tool { .. })
    }

    /// Whether it still needs an answer.
    pub fn is_open(&self) -> bool {
        matches!(self, Self::Asks { outcome: None, .. })
    }
}

/// What a tool call does. The title is the agent's own wording, so a command goes first.
fn describe(call: &Value) -> String {
    let command = call["rawInput"]["command"].as_str();
    plain(command.or(call["title"].as_str()).unwrap_or("a tool"))
}

/// How to get the key, where the app doesn't have it.
pub(crate) const KEY_HELP: &str = if cfg!(target_arch = "wasm32") {
    "Run murmurd --agent-key on the machine murmurd runs on and paste the key here. This browser remembers it."
} else {
    "Run murmurd --agent-key on the machine murmurd runs on and paste the key here. Murmur forgets it when it closes."
};

/// Whether requests to this address stay on this machine.
fn is_local(url: &str) -> bool {
    reqwest::Url::parse(url).is_ok_and(|url| {
        matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
    })
}

struct Failure {
    status: Option<StatusCode>,
    error: String,
}

/// One sign-in to one daemon.
#[derive(Clone)]
struct Session {
    number: u64,
    url: String,
    token: SecretString,
    /// The user entered the token. Otherwise it is this machine's own key.
    entered: bool,
    http: reqwest::Client,
    state: Arc<Mutex<LiveDataState>>,
    waker: Arc<Mutex<Option<Waker>>>,
}

impl Session {
    /// Changes the shown state. Returns `None` if this sign-in is over.
    fn update<R>(&self, change: impl FnOnce(&mut AgentsState) -> R) -> Option<R> {
        let changed = {
            let mut live = self.state.lock().ok()?;
            (live.agents.session == self.number).then(|| change(&mut live.agents))
        };
        wake_ui(&self.waker);
        changed
    }

    async fn call(&self, method: Method, path: &str, body: Option<Value>) -> Result<Value, Failure> {
        let url = format!("{}/api/v1/agents{path}", self.url);
        let mut request = self.http.request(method, url);
        if !self.token.expose().is_empty() {
            request = request.bearer_auth(self.token.expose());
        }
        if let Some(body) = body {
            request = request.json(&body);
        }
        let lost = |_| Failure { status: None, error: "murmurd does not answer".into() };
        let response = request.send().await.map_err(lost)?;
        let status = response.status();
        let reply: Value = response.json().await.unwrap_or_default();
        if status.is_success() {
            return Ok(reply);
        }
        let error = match reply["error"].as_str() {
            Some(error) => error.to_string(),
            None => format!("murmurd answered {status}"),
        };
        Err(Failure { status: Some(status), error })
    }

    async fn refresh(&self) -> Result<(), Failure> {
        let Some((serial, need_harnesses)) = self.update(|agents| {
            (agents.start_list(), agents.harnesses.is_empty())
        }) else { return Ok(()) };
        let mut reply = self.call(Method::GET, "", None).await?;
        let listed = serde_json::from_value(reply["agents"].take())
            .map_err(|_| Failure { status: None, error: "this murmurd has no agent control".into() })?;
        let fetched_harnesses = if need_harnesses {
            self.call(Method::GET, "/harnesses", None)
                .await
                .ok()
                .and_then(|mut v| serde_json::from_value::<Vec<HarnessOption>>(v["harnesses"].take()).ok())
        } else {
            None
        };
        self.update(|agents| {
            if serial <= agents.list_applied {
                return;
            }
            if self.entered && agents.access != Access::In {
                platform::remember_agent_key(Some(self.token.expose()));
            }
            agents.access = Access::In;
            agents.uses_token = self.entered;
            agents.on = reply["on"] != false;
            if !agents.on { agents.live = LiveChats::default(); }
            agents.lost = false;
            if let Some(harnesses) = fetched_harnesses {
                agents.harnesses = harnesses;
            }
            agents.accounts = serde_json::from_value(reply["accounts"].take()).unwrap_or_default();
            agents.account_error = reply["account_error"].as_str().map(String::from);
            agents.update_list(serial, listed);
        });
        Ok(())
    }

    /// Signs in, then keeps the list of agents up to date.
    async fn watch_list(self) {
        loop {
            if let Err(failure) = self.refresh().await {
                let refused = matches!(
                    failure.status,
                    Some(StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)
                );
                let out = self.update(|agents| {
                    let out = refused || agents.access == Access::Checking;
                    if out {
                        agents.sign_out();
                        agents.needs_key = refused && self.token.expose().is_empty();
                        agents.error = (!agents.needs_key).then_some(failure.error);
                    }
                    agents.lost = !out;
                    out
                });
                if out != Some(false) {
                    return;
                }
            }
            platform::time::sleep(REFRESH).await;
        }
    }

    async fn follow(self, id: String) {
        while let Some(after) = self.update(|agents| agents.agent(&id).map(|agent| agent.next)) {
            let mut pause = GATHER;
            match after {
                Some(after) => {
                    let page = self.call(Method::GET, &format!("/{id}/events?after={after}"), None).await;
                    if let Some(page) = page.ok().and_then(|page| serde_json::from_value::<Page>(page).ok()) {
                        let ended = page.ended;
                        self.update(|agents| agents.update_page(&id, after, page));
                        if ended {
                            return;
                        }
                    } else {
                        pause = REFRESH;
                    }
                }
                None => pause = REFRESH,
            }
            platform::time::sleep(pause).await;
        }
    }

    async fn answer(&self, id: &str, kind: &str, request: u64, answer: Value) -> Result<Value, Failure> {
        let result = answer.get("answers").map(|value| if value.is_null() { "Skipped" } else { "Answered" });
        let started = self.update(|agents| {
            let Some(agent) = agents.agent(id) else { return false };
            if agent.answering || agent.ended || (result.is_some()
                && !agent.pending_questions.iter().any(|(key, _)| *key == request))
            {
                return false;
            }
            agent.answering = true;
            true
        });
        if started != Some(true) {
            return Err(Failure { status: None, error: "This request is no longer available.".into() });
        }
        let path = format!("/{id}/{kind}/{request}");
        let answered = self.call(Method::POST, &path, Some(answer)).await.and_then(|reply| {
            if reply["ok"] == true {
                Ok(reply)
            } else {
                Err(Failure { status: None, error: "murmurd did not confirm the answer.".into() })
            }
        });
        self.update(|agents| {
            if let Some(agent) = agents.agent(id) {
                agent.answering = false;
                agent.answer_attempts = agent.answer_attempts.wrapping_add(1);
                if let Some(result) = result.filter(|_| answered.is_ok()) {
                    agent.close_question(request, result);
                }
            }
        });
        answered
    }

    async fn run(self, command: AgentCommand) {
        let done = match command {
            AgentCommand::Live { folder, harness, id, instance, text, images, delivery } => {
                self.live(folder, harness, id, instance, (text, images), delivery).await;
                return;
            }
            AgentCommand::Switch(on) => {
                self.update(|agents| agents.switching = Some(on));
                let switched = self.call(Method::PUT, "/control", Some(json!({ "on": on }))).await;
                let _ = self.refresh().await;
                self.update(|agents| agents.switching = None);
                switched
            }
            AgentCommand::ListChats { folder, harness, account } => {
                let loading = SavedChats {
                    folder: folder.clone(), harness: harness.clone(), account: account.clone(),
                    loading: true, list: Vec::new(),
                };
                self.update(|agents| agents.chats = Some(loading));
                let query = [("folder", Some(&folder)), ("harness", harness.as_ref()), ("account", account.as_ref())];
                let query = query.into_iter().filter_map(|(name, value)| Some((name, value?)));
                let query = reqwest::Url::parse_with_params("http://x", query);
                let query = query.map(|url| url.query().unwrap_or_default().to_string()).unwrap_or_default();
                let mut listed = self.call(Method::GET, &format!("/chats?{query}"), None).await;
                self.update(|agents| {
                    // Something else may have been asked for since.
                    let asked = |chats: &&mut SavedChats| {
                        chats.folder == folder && chats.harness == harness && chats.account == account
                    };
                    if let Some(chats) = agents.chats.as_mut().filter(asked) {
                        chats.loading = false;
                        match &mut listed {
                            Ok(reply) => {
                                chats.list = serde_json::from_value(reply["chats"].take()).unwrap_or_default();
                            }
                            Err(_) => agents.chats = None,
                        }
                    }
                });
                listed
            }
            AgentCommand::Start { folder, chat, harness, account, approve_all } => {
                self.update(|agents| agents.starting = true);
                let started = self
                    .call(
                        Method::POST,
                        "",
                        Some(json!({
                            "folder": folder, "chat": chat, "harness": harness,
                            "account": account, "approve_all": approve_all,
                        })),
                    )
                    .await;
                // The new agent has to be in the list before it can be shown.
                if started.is_ok() {
                    let _ = self.refresh().await;
                }
                self.update(|agents| {
                    agents.starting = false;
                    if let Ok(agent) = &started {
                        agents.started = agent["id"].as_str().map(str::to_string);
                        agents.chats = None;
                    }
                });
                started
            }
            AgentCommand::Send { id, text, images } => {
                self.update(|agents| agents.agent(&id).map(|agent| agent.sending = true));
                let path = format!("/{id}/messages");
                let body = with_images(json!({ "text": text }), images);
                let sent = self.call(Method::POST, &path, Some(body)).await;
                self.update(|agents| {
                    if let Some(agent) = agents.agent(&id) {
                        agent.sending = false;
                        agent.sent += sent.is_ok() as u64;
                        agent.send_attempts += 1;
                    }
                });
                sent
            }
            AgentCommand::Choose { id, request, option, for_agent } => {
                let answer = json!({ "option": option, "for_agent": for_agent });
                let answered = self.answer(&id, "permissions", request, answer).await;
                // Only a successful user action here can flash the card. Replayed
                // history, cancellation and automated decisions cannot trigger it.
                if answered.is_ok() {
                    self.update(|agents| {
                        if let Some(agent) = agents.agent(&id) {
                            agent.permission_answered = Some(web_time::Instant::now());
                        }
                    });
                }
                if for_agent {
                    let _ = self.refresh().await;
                }
                answered
            }
            AgentCommand::TakeBack { id, allowed } => {
                let taken = self.call(Method::DELETE, &format!("/{id}/allowed/{allowed}"), None).await;
                let _ = self.refresh().await;
                taken
            }
            AgentCommand::Answer { id, request, answers } => {
                self.answer(&id, "questions", request, json!({ "answers": answers })).await
            }
            AgentCommand::Cancel(id) => {
                let open = self.update(|agents| agents.agent(&id).map(|agent| {
                    agent.pending_questions.iter().map(|(key, _)| *key).collect::<Vec<_>>()
                })).flatten().unwrap_or_default();
                let cancelled = self.call(Method::POST, &format!("/{id}/cancel"), Some(json!({}))).await;
                if cancelled.is_ok() {
                    self.update(|agents| {
                        if let Some(agent) = agents.agent(&id) {
                            for key in open {
                                if agent.pending_questions.iter().any(|(id, _)| *id == key) {
                                    agent.close_question(key, "Skipped");
                                }
                            }
                        }
                    });
                }
                cancelled
            }
            AgentCommand::End(id) => {
                let ended = self.call(Method::DELETE, &format!("/{id}"), None).await;
                if ended.is_ok() {
                    self.update(|agents| agents.agent(&id).map(AgentView::end));
                }
                let _ = self.refresh().await;
                ended
            }
            AgentCommand::SignIn(_) | AgentCommand::SignOut | AgentCommand::Show(_) => return,
        };
        self.update(|agents| agents.error = done.err().map(|failure| failure.error));
    }
}

impl AgentsState {
    /// Whether to sign in with the key that is known here.
    pub fn can_sign_in(&self) -> bool {
        self.access == Access::Out && self.error.is_none() && !self.needs_key
    }

    /// Forgets everything, and drops what is still on its way.
    fn sign_out(&mut self) {
        *self = Self { session: self.session + 1, ..Self::default() };
    }
}

/// The client's side of agent control.
pub(crate) struct AgentLink {
    http: reqwest::Client,
    state: Arc<Mutex<LiveDataState>>,
    waker: Arc<Mutex<Option<Waker>>>,
    session: Option<Session>,
    list: Option<Task>,
    follower: Option<Task>,
}

impl AgentLink {
    pub(crate) fn new(state: &Arc<Mutex<LiveDataState>>, waker: &Arc<Mutex<Option<Waker>>>) -> Self {
        Self {
            http: platform::local_http_client(),
            state: Arc::clone(state),
            waker: Arc::clone(waker),
            session: None,
            list: None,
            follower: None,
        }
    }

    pub(crate) fn handle(&mut self, url: &str, command: AgentCommand) {
        match command {
            AgentCommand::SignIn(token) => self.sign_in(url, token),
            AgentCommand::SignOut => {
                platform::remember_agent_key(None);
                self.sign_out();
            }
            AgentCommand::Show(id) => self.show(id),
            command => {
                if let Some(session) = self.session.clone() {
                    platform::spawn(session.run(command));
                }
            }
        }
    }

    fn sign_in(&mut self, url: &str, token: SecretString) {
        self.sign_out();
        let Ok(mut live) = self.state.lock() else { return };
        if !is_local(url) {
            live.agents.error = Some("Agents can only be controlled on the machine murmurd runs on.".into());
            return;
        }
        let entered = !token.expose().is_empty() || cfg!(target_arch = "wasm32");
        let token = if token.expose().is_empty() {
            SecretString::new(platform::agent_key().unwrap_or_default())
        } else {
            token
        };
        live.agents.access = Access::Checking;
        let session = Session {
            number: live.agents.session,
            url: url.to_string(),
            token,
            entered,
            http: self.http.clone(),
            state: Arc::clone(&self.state),
            waker: Arc::clone(&self.waker),
        };
        drop(live);
        self.list = Some(platform::spawn(session.clone().watch_list()));
        self.session = Some(session);
    }

    /// Also needed when another daemon is chosen: the token belongs to this one.
    pub(crate) fn sign_out(&mut self) {
        self.session = None;
        for task in [self.list.take(), self.follower.take()].into_iter().flatten() {
            task.abort();
        }
        if let Ok(mut live) = self.state.lock() {
            live.agents.sign_out();
        }
        wake_ui(&self.waker);
    }

    fn show(&mut self, id: String) {
        let Some(session) = self.session.clone() else { return };
        let changed = session.update(|agents| agents.shown.replace(id.clone()).as_ref() != Some(&id));
        if changed == Some(true) {
            if let Some(task) = self.follower.take() {
                task.abort();
            }
            self.follower = Some(platform::spawn(session.follow(id)));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;

    fn after(events: Value) -> AgentView {
        let mut agent = AgentView::default();
        let events: Vec<Value> = serde_json::from_value(events).unwrap();
        let next = events.len() as u64;
        agent.add_page(0, Page { missed: false, events, next, ended: false });
        agent
    }

    fn lines(agent: &AgentView) -> Vec<ChatLine> {
        agent.chat.iter().map(|line| (**line).clone()).collect()
    }

    fn question(id: u64) -> Value {
        json!({"type":"question", "data":{"id":id, "message":"Choose a file", "form":{
            "properties":{"file":{"type":"string"}}, "required":["file"]
        }}})
    }

    fn listed(waiting: Value) -> Vec<Listed> {
        serde_json::from_value(json!([{
            "id":"a", "node":"n", "folder":"/x", "working":true, "waiting":waiting, "ended":false
        }])).unwrap()
    }

    fn refresh(agents: &mut AgentsState, waiting: Value) {
        let serial = agents.start_list();
        agents.update_list(serial, listed(waiting));
    }

    #[test]
    fn image_capability_refreshes_for_the_same_session_and_defaults_off() {
        let mut agents = AgentsState::default();
        refresh(&mut agents, json!([]));
        assert!(!agents.agents[0].supports_images);
        let next = serde_json::from_value(json!([{
            "id":"a", "node":"n", "folder":"/x", "working":true, "waiting":[],
            "ended":false, "supports_images":true
        }])).unwrap();
        let serial = agents.start_list();
        agents.update_list(serial, next);
        assert!(agents.agents[0].supports_images);
        refresh(&mut agents, json!([]));
        assert!(!agents.agents[0].supports_images);
    }

    #[test]
    fn unseen_questions_keep_the_form_without_inventing_chat_history() {
        let mut agents = AgentsState::default();
        let permission = json!({"type":"permission", "data":{"id":3,"options":[],"call":{}}});
        let form = question(7);
        refresh(&mut agents, json!([permission, form, form, question(8)]));
        let agent = &mut agents.agents[0];
        assert!(agent.waiting && agent.permission_pending && agent.chat.is_empty());
        assert_eq!(agent.pending_questions.len(), 2);
        assert_eq!(agent.pending_questions[0], (7, Request::question(&form["data"])));
        // Following the chat adds the history once without duplicating the popup.
        agent.add(&form);
        assert_eq!((agent.chat.len(), agent.pending_questions.len()), (1, 2));
        agent.add(&json!({"type":"settled", "data":{"id":7, "answer":{"file":"x"}}}));
        assert!(agent.permission_pending && agent.waiting);
        assert_eq!(agent.pending_questions[0].0, 8);
        refresh(&mut agents, json!([permission, form]));
        let agent = &agents.agents[0];
        assert!(agent.permission_pending && agent.waiting && agent.pending_questions.is_empty());
        assert!(matches!(&*agent.chat[0], ChatLine::Asks { outcome: Some("Answered"), .. }));
    }

    #[test]
    fn older_lists_cannot_close_new_forms_or_reopen_settled_ones() {
        let mut agents = AgentsState::default();
        refresh(&mut agents, json!([]));
        let late = agents.start_list();
        agents.update_page("a", 0, Page {
            missed:false, events:vec![question(7)], next:1, ended:false,
        });
        agents.update_list(late, listed(json!([])));
        assert_eq!(agents.agents[0].pending_questions.len(), 1);
        let late = agents.start_list();
        agents.update_page("a", 1, Page {
            missed:false, next:2, ended:false,
            events:vec![json!({"type":"settled", "data":{"id":7, "answer":null}})],
        });
        agents.update_list(late, listed(json!([question(7)])));
        assert!(!agents.agents[0].waiting);
        refresh(&mut agents, json!([question(7), question(9)]));
        assert_eq!(agents.agents[0].pending_questions.len(), 1);
        assert_eq!(agents.agents[0].pending_questions[0].0, 9);
        // Another client settled the question before the event stream caught up.
        refresh(&mut agents, json!([]));
        let agent = &mut agents.agents[0];
        agent.add(&question(9));
        assert!(!agent.waiting && !agent.chat[1].is_open());
        agent.add(&json!({"type":"settled","data":{"id":9,"answer":{"file":"y"}}}));
        assert!(matches!(&*agent.chat[1], ChatLine::Asks { outcome: Some("Answered"), .. }));
    }

    #[test]
    fn cancellation_and_ending_close_questions_without_losing_later_turns() {
        let mut agents = AgentsState::default();
        refresh(&mut agents, json!([question(9)]));
        let agent = &mut agents.agents[0];
        agent.add(&question(7));
        agent.add(&json!({"type":"turn_ended","data":{"reason":"cancelled"}}));
        assert_eq!(agent.pending_questions.len(), 1);
        assert_eq!(agent.pending_questions[0].0, 9);
        assert!(matches!(&*agent.chat[0], ChatLine::Asks { outcome: Some("Skipped"), .. }));
        let mut ended = listed(json!([question(9)]));
        ended[0].ended = true;
        let serial = agents.start_list();
        agents.update_list(serial, ended);
        refresh(&mut agents, json!([question(9)]));
        let agent = &agents.agents[0];
        assert!(agent.ended && !agent.waiting && agent.pending_questions.is_empty());
    }

    #[test]
    fn pieces_become_lines() {
        let mut agent = after(json!([
            { "type": "user", "data": "hi" },
            { "type": "text", "data": "Hel" },
            { "type": "text", "data": "lo" },
            { "type": "tool", "data": { "toolCallId": "a", "title": "Terminal", "status": "pending" } },
            { "type": "tool", "data": { "toolCallId": "a", "title": "List files",
                                        "rawInput": { "command": "ls" } } },
            { "type": "tool", "data": { "toolCallId": "a", "status": "completed" } },
            { "type": "text", "data": "Done" },
        ]));
        let tool = ChatLine::Tool { id: "a".into(), title: "ls".into(), status: "completed".into() };
        let chat = [
            ChatLine::You("hi".into()),
            ChatLine::Agent("Hello".into()),
            tool,
            ChatLine::Agent("Done".into()),
        ];
        assert_eq!(lines(&agent), chat);
        assert!(agent.working);

        // The same page again, as when two requests overlap.
        let again = vec![json!({ "type": "text", "data": "Done" })];
        agent.add_page(0, Page { missed: false, events: again, next: 1, ended: false });
        assert_eq!(lines(&agent), chat);

        let end = vec![json!({ "type": "turn_ended", "data": { "reason": "cancelled" } })];
        agent.add_page(7, Page { missed: false, events: end, next: 8, ended: false });
        assert_eq!(lines(&agent)[4..], [ChatLine::Note("Stopped.".into())]);
        assert!(!agent.working);
    }

    #[test]
    fn a_request_is_open_until_it_is_settled() {
        let ask = json!({ "type": "permission", "data": {
            "id": 3, "options": [], "call": { "title": "Harmless", "rawInput": { "command": "rm x" } } } });
        let other = json!({ "type": "settled", "data": { "id": 2, "answer": null } });
        let settled = json!({ "type": "settled", "data": { "id": 3, "answer": null } });
        let outcome = |agent: &AgentView| match &*agent.chat[0] {
            ChatLine::Asks { id: 3, what, outcome, .. } if what == "rm x" => *outcome,
            line => panic!("{line:?}"),
        };
        let agent = after(json!([ask, other]));
        assert!(agent.permission_pending);
        let question = after(json!([{"type":"question","data":{"id":4,"message":"Pick a file"}}]));
        assert!(question.waiting && !question.permission_pending);
        assert_eq!((outcome(&agent), agent.waiting), (None, true));
        let agent = after(json!([ask, settled]));
        assert!(!agent.permission_pending && agent.permission_answered.is_none());
        assert_eq!((outcome(&agent), agent.waiting), (Some("Refused"), false));

        let approved = json!({ "type": "settled", "data": { "id": 3, "answer": "yes" } });
        let mut yes = ask.clone();
        yes["data"]["options"] = json!([{ "id": "yes", "name": "Yes", "allows": true }]);
        assert_eq!(outcome(&after(json!([yes, approved]))), Some("Approved"));
        assert_eq!(outcome(&after(json!([yes, settled]))), Some("Refused"));
    }

    #[test]
    fn a_continued_chat_shows_its_earlier_messages() {
        let earlier = |from_user, text| json!({ "type": "earlier", "data": { "from_user": from_user, "text": text } });
        let agent = after(json!([earlier(true, "hi"), earlier(false, "Hello"), earlier(false, "More"),
            { "type": "continued" }]));
        let [ChatLine::You(_), ChatLine::Agent(first), ChatLine::Agent(_), ChatLine::Note(_)] = &lines(&agent)[..]
        else { panic!("{:?}", lines(&agent)) };
        assert_eq!(first, "Hello");
        assert!(!agent.working && !agent.waiting);
    }

    #[test]
    fn the_chat_shows_what_was_allowed() {
        let agent = after(json!([{ "type": "auto_approved", "data": { "rawInput": { "command": "make" } } }]));
        assert_eq!(lines(&agent), [ChatLine::Note("Allowed by you before: make".into())]);

        let listed = json!([{ "id": "a", "node": "n", "folder": "/x", "working": false, "waiting": [],
            "allowed": [{ "id": 4, "kind": "edits" }], "ended": false }]);
        let mut agents = AgentsState::default();
        agents.update_list(1, serde_json::from_value(listed).unwrap());
        assert_eq!(agents.agents[0].allowed, [(4, Allowance::Edits)]);
    }

    #[test]
    fn tool_bursts_do_not_expire_messages_or_duplicate_status_updates() {
        let mut events = vec![json!({"type":"user","data":"original"})];
        events.extend((0..MAX_LINES).map(|i| json!({"type":"tool","data":{
            "toolCallId":i.to_string(),"title":"read","status":"in_progress"
        }})));
        events.push(json!({"type":"tool","data":{
            "toolCallId":(MAX_LINES - 2).to_string(),"status":"failed"
        }}));
        let agent = after(json!(events));
        assert!(!agent.cut);
        assert_eq!(*agent.chat[0], ChatLine::You("original".into()));
        assert_eq!(agent.chat.len(), MAX_TOOLS + 1);
        assert!(matches!(&*agent.chat[MAX_TOOLS-1], ChatLine::Tool { status, .. } if status == "failed"));
    }

    #[test]
    fn a_long_chat_keeps_its_end() {
        let events: Vec<_> = (0..MAX_LINES + 5)
            .map(|i| json!({ "type": "user", "data": i.to_string() }))
            .collect();
        let agent = after(json!(events));
        assert_eq!(agent.chat.len(), MAX_LINES);
        assert_eq!(*agent.chat[0], ChatLine::You("5".into()));
        assert!(agent.cut);

        // A request is kept until it is answered.
        let ask = json!({ "type": "permission", "data": { "id": 1, "options": [], "call": {} } });
        let mut events = vec![ask];
        events.extend((0..MAX_LINES + 5).map(|i| json!({ "type": "user", "data": i.to_string() })));
        let agent = after(json!(events));
        assert!(agent.chat[0].is_open() && agent.chat.len() == MAX_LINES + 1);
    }

    #[test]
    fn only_this_machine_is_local() {
        for url in ["http://127.0.0.1:11435", "http://localhost:1", "http://[::1]:11435"] {
            assert!(is_local(url), "{url}");
        }
        for url in [
            "http://192.168.1.5:11435",
            "http://localhost.example.com",
            "http://127.0.0.1.example.com",
            "http://127.0.0.1@example.com",
            "nonsense",
        ] {
            assert!(!is_local(url), "{url}");
        }
    }

    /// A daemon with one agent that has said one word. Returns its address and the requests it got.
    fn fake_daemon() -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        let off = Arc::new(AtomicBool::new(false));
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let (mut stream, log, off) = (stream.unwrap(), Arc::clone(&log), Arc::clone(&off));
                std::thread::spawn(move || {
                    let mut buffer = [0; 4096];
                    let n = stream.read(&mut buffer).unwrap_or(0);
                    let request = String::from_utf8_lossy(&buffer[..n]).to_string();
                    let line = request.lines().next().unwrap_or_default().to_string();
                    let known = request.to_lowercase().contains("authorization: bearer right");
                    let retried = {
                        let mut seen = log.lock().unwrap();
                        let retried = seen.contains(&line);
                        seen.push(line.clone());
                        retried
                    };
                    let (status, body) = if !known {
                        ("401 Unauthorized", json!({ "ok": false, "error": "wrong token" }))
                    } else if line.contains("events?after=0") {
                        let events = json!([{ "type": "text", "data": "hello" }]);
                        ("200 OK", json!({ "missed": false, "events": events, "next": 1, "ended": false }))
                    } else if line.contains("events?after=") {
                        std::thread::sleep(Duration::from_secs(5));
                        ("200 OK", json!({ "missed": false, "events": [], "next": 1, "ended": false }))
                    } else if line.starts_with("PUT /api/v1/agents/control ") {
                        off.store(request.ends_with(r#"{"on":false}"#), Ordering::Relaxed);
                        ("200 OK", json!({ "ok": true }))
                    } else if off.load(Ordering::Relaxed) {
                        ("200 OK", json!({ "on": false, "agents": [] }))
                    } else if retried && line.starts_with("POST /api/v1/agents/a/questions/7 ") {
                        ("200 OK", json!({ "ok": true }))
                    } else if line.starts_with("POST") {
                        ("409 Conflict", json!({ "ok": false, "error": "the agent is still working" }))
                    } else {
                        let agent = json!({ "id": "a", "node": "Claude Code · x", "session_id": "s",
                            "folder": "/x", "working": false, "waiting": [], "ended": false });
                        ("200 OK", json!({ "on": true, "agents": [agent] }))
                    };
                    let body = body.to_string();
                    let _ = write!(
                        stream,
                        "HTTP/1.1 {status}\r\ncontent-type: application/json\r\n\
                         content-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                });
            }
        });
        (url, seen)
    }

    fn link() -> (AgentLink, Arc<Mutex<LiveDataState>>) {
        let state = Arc::new(Mutex::new(LiveDataState::default()));
        (AgentLink::new(&state, &Arc::new(Mutex::new(None))), state)
    }

    #[tokio::test]
    async fn image_messages_preserve_text_only_and_live_poll_wire_formats() {
        use std::io::{BufRead, BufReader};

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for stream in listener.incoming().take(6) {
                let mut stream = BufReader::new(stream.unwrap());
                let mut lines = stream.by_ref().lines();
                let path = lines.next().unwrap().unwrap().split_whitespace().nth(1).unwrap().to_owned();
                let mut len = 0;
                for line in lines {
                    let line = line.unwrap();
                    if line.is_empty() { break; }
                    if let Some((name, value)) = line.split_once(':')
                        && name.eq_ignore_ascii_case("content-length")
                    {
                        len = value.trim().parse().unwrap();
                    }
                }
                let mut bytes = vec![0; len];
                stream.read_exact(&mut bytes).unwrap();
                let body: Value = serde_json::from_slice(&bytes).unwrap();
                tx.send((path, body)).unwrap();
                let reply = r#"{"queued":true,"threads":[]}"#;
                write!(stream.get_mut(), "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}", reply.len()).unwrap();
            }
        });
        let (link, state) = link();
        let session = Session {
            number: 0, url, token: SecretString::new("mock"), entered: false,
            http: link.http.clone(), state: Arc::clone(&state), waker: Arc::clone(&link.waker),
        };
        {
            let mut data = state.lock().unwrap();
            data.agents.on = true;
            data.agents.live.folder = "/x".into();
            data.agents.live.harness = "codex".into();
            refresh(&mut data.agents, json!([]));
        }

        let images = vec!["data:image/png;base64,YQ==".to_owned(), "data:image/png;base64,Yg==".to_owned()];
        for attached in [vec![], images.clone()] {
            let command = AgentCommand::Send {
                id: "a".into(), text: "private".into(), images: attached.clone(),
            };
            assert_eq!(format!("{command:?}"), "Send");
            session.clone().run(command).await;
            let (path, body) = rx.try_recv().unwrap();
            assert_eq!(path, "/api/v1/agents/a/messages");
            let mut expected = json!({"text":"private"});
            if !attached.is_empty() { expected["images"] = json!(images); }
            assert!(body == expected);
        }
        for (text, attached) in [
            (None, vec![]), (Some("private"), vec![]),
            (Some("private"), images.clone()), (None, images.clone()),
        ] {
            let command = AgentCommand::Live {
                folder: "/x".into(), harness: "codex".into(), id: Some("t".into()),
                instance: Some("i".into()), text: text.map(String::from),
                images: attached.clone(), delivery: LiveDelivery::Queue,
            };
            assert_eq!(format!("{command:?}"), "Live");
            session.clone().run(command).await;
            let (path, body) = rx.try_recv().unwrap();
            assert_eq!(path, "/api/v1/agents/live");
            let mut expected = json!({"folder":"/x","harness":"codex","id":"t","instance":"i","text":text});
            if !attached.is_empty() {
                expected["images"] = json!(images);
                expected["text"] = json!(text.unwrap_or_default());
            }
            if text.is_some() || !attached.is_empty() { expected["delivery"] = json!("queue"); }
            assert!(body == expected);
        }
        assert_eq!(state.lock().unwrap().agents.live.attempts, 3);
    }

    #[tokio::test]
    async fn unfollowed_question_can_retry_then_stays_closed_on_replay() {
        let (url, _) = fake_daemon();
        let (link, state) = link();
        let session = Session {
            number: 0, url, token: SecretString::new("right"), entered: true,
            http: link.http.clone(), state: Arc::clone(&state), waker: Arc::clone(&link.waker),
        };
        refresh(&mut state.lock().unwrap().agents, json!([question(7)]));
        let reply = AgentCommand::Answer {
            id: "a".into(), request: 7, answers: Some(json!({"file":"x"})),
        };
        session.clone().run(reply.clone()).await;
        {
            let live = state.lock().unwrap();
            let agent = &live.agents.agents[0];
            assert!(live.agents.error.is_some());
            assert!(agent.waiting && !agent.answering && agent.pending_questions.len() == 1);
        }
        session.run(reply).await;
        let mut live = state.lock().unwrap();
        assert!(live.agents.error.is_none());
        refresh(&mut live.agents, json!([question(7)]));
        let agent = &mut live.agents.agents[0];
        agent.add(&question(7));
        assert!(!agent.waiting && !agent.answering && agent.pending_questions.is_empty());
        assert!(matches!(&*agent.chat[0], ChatLine::Asks { outcome: Some("Answered"), .. }));
    }

    async fn until(state: &Mutex<LiveDataState>, done: impl Fn(&AgentsState) -> bool) -> AgentsState {
        for _ in 0..200 {
            let agents = state.lock().unwrap().agents.clone();
            if done(&agents) {
                return agents;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("timed out: {:?}", state.lock().unwrap().agents);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn signs_in_follows_and_forgets() {
        let (url, seen) = fake_daemon();
        let (mut link, state) = link();

        assert!(state.lock().unwrap().agents.can_sign_in());
        link.handle(&url, AgentCommand::SignIn(SecretString::new("wrong")));
        let agents = until(&state, |agents| agents.error.is_some()).await;
        assert_eq!(agents.error.as_deref(), Some("wrong token"));
        assert_eq!(agents.access, Access::Out);

        link.handle(&url, AgentCommand::SignIn(SecretString::new("right")));
        until(&state, |agents| agents.access == Access::In && agents.agents.len() == 1).await;
        link.handle(&url, AgentCommand::Show("a".into()));
        let agents = until(&state, |agents| !agents.agents[0].chat.is_empty()).await;
        assert_eq!(lines(&agents.agents[0]), [ChatLine::Agent("hello".into())]);

        // A refused message is not counted as sent, so it stays in the message field.
        link.handle(&url, AgentCommand::Send { id: "a".into(), text: "more".into(), images: vec![] });
        let agents = until(&state, |agents| agents.error.is_some()).await;
        assert_eq!(agents.error.as_deref(), Some("the agent is still working"));
        assert_eq!((agents.agents[0].sent, agents.agents[0].sending), (0, false));

        // Whoever has the token stays signed in while agent control is off, to turn it on again.
        link.handle(&url, AgentCommand::Switch(false));
        let agents = until(&state, |agents| !agents.on && agents.switching.is_none()).await;
        assert_eq!((agents.access, agents.agents.len(), agents.error), (Access::In, 0, None));
        link.handle(&url, AgentCommand::Switch(true));
        until(&state, |agents| agents.on && agents.agents.len() == 1).await;

        link.sign_out();
        let agents = state.lock().unwrap().agents.clone();
        assert_eq!((agents.access, agents.agents.len()), (Access::Out, 0));
        let before = seen.lock().unwrap().len();
        tokio::time::sleep(REFRESH + Duration::from_millis(300)).await;
        assert_eq!(seen.lock().unwrap().len(), before, "still talking after signing out");
    }

    #[tokio::test]
    async fn the_token_stays_on_this_machine() {
        let (mut link, state) = link();
        link.handle("http://192.0.2.1:11435", AgentCommand::SignIn(SecretString::new("right")));
        assert!(link.session.is_none() && link.list.is_none());
        let agents = state.lock().unwrap().agents.clone();
        assert_eq!(agents.access, Access::Out);
        assert!(agents.error.is_some());
    }
}
