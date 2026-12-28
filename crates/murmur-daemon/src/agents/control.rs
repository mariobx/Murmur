#![forbid(unsafe_code)]

//! The API that starts agents, talks to them and stops them.
//!
//! It is off unless `agent_control` is set, and every request needs the token, also the one that
//! turns it on. Until remote control exists, it only answers this machine, whatever address the
//! daemon listens on.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{ConnectInfo, DefaultBodyLimit, Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderName, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use murmur_core::{AgentAccount, AppConfig, compose_orchestrator_id, normalize_harness_name};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::watch;

use super::images::{self, Images};
use super::{AccountLaunch, Agent, AgentEvent, Answers, Launch, harnesses, lock, report, saved_chats, to_json};
use crate::state::DaemonState;
use crate::token::AgentToken;

const MAX_AGENTS: usize = 8;
/// How much of one conversation is kept in memory. The oldest events go first.
const MAX_LOG_BYTES: usize = 8 * 1024 * 1024;
/// How long a request for events waits for a new one.
const WAIT: Duration = Duration::from_secs(25);

const OFF: &str = "agent control is off; turn it on in Settings, or set agent_control = true in config.toml";

type Refusal = (StatusCode, String);

fn refuse((status, error): Refusal) -> Response {
    (status, Json(json!({ "ok": false, "error": error }))).into_response()
}

fn claude_code(config: &AppConfig) -> Result<Launch, String> {
    harnesses::build_launch(None, config.custom_acp_command.as_deref(), &config.secrets_env_path)
}

/// The agents started from here.
pub struct Agents {
    pub(crate) token: AgentToken,
    /// Also accepted from this machine.
    pub(crate) local: AgentToken,
    launch: fn(&AppConfig) -> Result<Launch, String>,
    running: Mutex<Running>,
    /// Held while the setting changes, so that the file and the daemon end up the same.
    switching: tokio::sync::Mutex<()>,
    /// What each node in the swarm view shows, and the request it waits for.
    pub(super) shown: Mutex<HashMap<String, (Status, Option<Value>)>>,
}

#[derive(Default)]
struct Running {
    /// Whether agent control is on. While it is off there are no agents.
    on: bool,
    /// Set when the daemon stops, so that no agent can start after the others were stopped.
    closed: bool,
    agents: BTreeMap<String, Arc<Entry>>,
}

impl Default for Agents {
    fn default() -> Self {
        Self {
            token: AgentToken::default(),
            local: AgentToken::default(),
            launch: claude_code,
            running: Mutex::default(),
            switching: Default::default(),
            shown: Mutex::default(),
        }
    }
}

pub(super) struct Entry {
    pub(super) name: &'static str,
    /// The agent's node in the swarm view. Agents of one kind in one folder share it.
    pub(super) node: String,
    pub(super) session_id: String,
    account: Option<String>,
    folder: PathBuf,
    approve_all: bool,
    /// The agent's own hooks report this session too, so they write its traces.
    pub(super) hooked: AtomicBool,
    /// Taken when the agent is told to stop.
    agent: Mutex<Option<Agent>>,
    log: Mutex<Log>,
    changed: watch::Sender<()>,
}

/// The conversation so far. Events are numbered from 0.
#[derive(Default)]
struct Log {
    events: VecDeque<(Value, usize)>,
    /// The number of the oldest event still kept.
    first: u64,
    bytes: usize,
    ended: bool,
    /// Requests that still need an answer. Kept apart, so that they are never dropped.
    waiting: BTreeMap<u64, Value>,
}

impl Log {
    fn push(&mut self, event: AgentEvent) {
        self.ended |= matches!(event, AgentEvent::Ended { .. });
        let (waits, settled) = match &event {
            AgentEvent::Permission { id, .. } | AgentEvent::Question { id, .. } => (Some(*id), None),
            AgentEvent::Settled { id, .. } => (None, Some(*id)),
            _ => (None, None),
        };
        let event = to_json(event);
        if let Some(id) = waits {
            self.waiting.insert(id, event.clone());
        }
        if let Some(id) = settled {
            self.waiting.remove(&id);
        }
        let size = event.to_string().len();
        self.bytes += size;
        self.events.push_back((event, size));
        while self.bytes > MAX_LOG_BYTES && self.events.len() > 1 {
            self.bytes -= self.events.pop_front().map_or(0, |(_, size)| size);
            self.first += 1;
        }
    }

    fn next(&self) -> u64 {
        self.first + self.events.len() as u64
    }

    fn after(&self, after: u64) -> EventsPage {
        let skip = after.saturating_sub(self.first) as usize;
        EventsPage {
            missed: after < self.first,
            events: self.events.iter().skip(skip).map(|(event, _)| event.clone()).collect(),
            next: self.next(),
            ended: self.ended,
        }
    }
}

#[derive(Serialize)]
struct EventsPage {
    /// Older events were asked for but are no longer kept.
    missed: bool,
    events: Vec<Value>,
    /// Pass this as `after` to get what follows.
    next: u64,
    ended: bool,
}

/// What an agent is doing, least urgent first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Status {
    Idle,
    Working,
    Waiting,
}

impl Entry {
    fn status(&self) -> Status {
        if !lock(&self.log).waiting.is_empty() {
            Status::Waiting
        } else if self.is_working() {
            Status::Working
        } else {
            Status::Idle
        }
    }

    fn is_working(&self) -> bool {
        lock(&self.agent).as_ref().is_some_and(Agent::is_working)
    }

    pub(super) fn push(&self, event: AgentEvent) {
        lock(&self.log).push(event);
        self.changed.send_replace(());
    }

    fn describe(&self, id: &str) -> Value {
        let working = self.is_working();
        let (allowed, commands, supports_images) = lock(&self.agent).as_ref()
            .map(|agent| (agent.allowed(), agent.commands(), agent.supports_images)).unwrap_or_default();
        let log = lock(&self.log);
        json!({
            "id": id,
            "node": self.node,
            "session_id": self.session_id,
            "account": self.account,
            "folder": self.folder,
            "approve_all": self.approve_all,
            "working": working,
            "waiting": log.waiting.values().collect::<Vec<_>>(),
            "allowed": allowed,
            "commands": commands,
            "supports_images": supports_images,
            "ended": log.ended,
        })
    }

    async fn stop(&self) {
        let agent = lock(&self.agent).take();
        if let Some(agent) = agent {
            agent.stop().await;
        }
    }
}

impl Agents {
    pub(crate) fn new(on: bool) -> Self {
        Self { running: Mutex::new(Running { on, ..Running::default() }), ..Self::default() }
    }

    pub(crate) fn is_on(&self) -> bool {
        lock(&self.running).on
    }

    /// Turns agent control on or off, now and in `config.toml`. Turning it off stops every agent.
    async fn switch(&self, on: bool, config_path: Option<&std::path::Path>) -> Result<(), String> {
        let _switching = self.switching.lock().await;
        let stopped = if on {
            BTreeMap::new()
        } else {
            let mut running = lock(&self.running);
            running.on = false;
            std::mem::take(&mut running.agents)
        };
        let saved = config_path.map_or(Ok(()), |path| AppConfig::save_agent_control(path, on));
        futures_util::future::join_all(stopped.values().map(|entry| entry.stop())).await;
        match saved {
            Ok(()) => {
                lock(&self.running).on = on;
                Ok(())
            }
            Err(error) if on => Err(format!("agent control stays off; config.toml can't be changed: {error}")),
            Err(error) => {
                Err(format!("agent control is off until murmurd restarts; config.toml can't be changed: {error}"))
            }
        }
    }

    /// Whether another agent may be added. Two agents in one chat would not see each other's
    /// messages.
    fn room(running: &Running, chat: Option<&str>) -> Result<(), Refusal> {
        if running.closed {
            return Err((StatusCode::SERVICE_UNAVAILABLE, "murmurd is stopping".into()));
        }
        if !running.on {
            return Err((StatusCode::FORBIDDEN, OFF.into()));
        }
        if running.agents.len() >= MAX_AGENTS {
            let error = format!("there are already {MAX_AGENTS} agents; remove one first");
            return Err((StatusCode::CONFLICT, error));
        }
        if chat.is_some_and(|chat| running.agents.values().any(|entry| entry.session_id == chat)) {
            return Err((StatusCode::CONFLICT, "this chat is already open in Murmur".into()));
        }
        Ok(())
    }

    fn check_folder(folder: &std::path::Path) -> Result<(), Refusal> {
        if folder.is_absolute() && folder.is_dir() {
            return Ok(());
        }
        Err((StatusCode::BAD_REQUEST, format!("{} is not the full path of a folder", folder.display())))
    }

    /// How to start the harness with this id, or the first installed one.
    fn launch_for(
        &self, harness: Option<&str>, config: &AppConfig, folder: &std::path::Path, account: Option<&str>,
    ) -> Result<Launch, String> {
        let profile = account.map(|name| {
            let (vendor, _) = harnesses::account_harnesses(config.custom_acp_command.as_deref())
                .find(|(_, id)| Some(*id) == harness)
                .ok_or("Choose an agent that supports separate accounts.")?;
            AgentAccount::resolve(folder, vendor, name)
        }).transpose()?;
        let mut launch = match harness {
            Some(_) => {
                harnesses::build_launch(harness, config.custom_acp_command.as_deref(), &config.secrets_env_path)
            }
            None => (self.launch)(config),
        }?;
        launch.account = profile.map(|profile| AccountLaunch { profile, port: config.port });
        Ok(launch)
    }

    async fn start(
        &self,
        state: &Arc<DaemonState>,
        StartRequest { folder, chat, harness, account, approve_all }: StartRequest,
    ) -> Result<Value, Refusal> {
        Self::check_folder(&folder)?;
        if chat.as_deref().is_some_and(|chat| !super::saved_id(chat)) {
            return Err((StatusCode::BAD_REQUEST, "this is not the id of a chat".into()));
        }
        Self::room(&lock(&self.running), chat.as_deref())?;
        let failed = |error| (StatusCode::BAD_GATEWAY, error);
        let mut id = [0; 8];
        getrandom::fill(&mut id).map_err(|e| failed(e.to_string()))?;
        let id = format!("{:016x}", u64::from_be_bytes(id));

        let folder = folder.canonicalize().map_err(|e| failed(e.to_string()))?;
        let mut launch = self.launch_for(harness.as_deref(), &state.config, &folder, account.as_deref()).map_err(failed)?;
        launch.approve_all = approve_all;
        let name = launch.name;
        let profile = launch.account.as_ref().map(|a| &a.profile);
        let account = profile.map(|a| a.name.clone());
        if let Some(id) = chat.as_deref()
            && super::live::already_open(name, &folder, id, profile).await.map_err(failed)?
        {
            return Err((StatusCode::CONFLICT, "That chat is already open. Use Live or the original client.".into()));
        }
        let (agent, events) = Agent::start(launch, &folder, chat.clone()).await.map_err(failed)?;
        let entry = Arc::new(Entry {
            name,
            node: compose_orchestrator_id(name, folder.to_str(), None),
            session_id: agent.session_id.clone(),
            account,
            folder,
            approve_all,
            hooked: AtomicBool::new(false),
            agent: Mutex::new(Some(agent)),
            log: Mutex::default(),
            changed: watch::Sender::new(()),
        });
        let added = {
            let mut running = lock(&self.running);
            // Things may have changed while the agent was starting.
            Self::room(&running, chat.as_deref())
                .map(|()| running.agents.insert(id.clone(), Arc::clone(&entry)))
        };
        if let Err(refusal) = added {
            entry.stop().await;
            return Err(refusal);
        }
        tokio::spawn(report::follow(Arc::downgrade(state), Arc::clone(&entry), events));
        Ok(entry.describe(&id))
    }

    fn get(&self, id: &str) -> Result<Arc<Entry>, Refusal> {
        let entry = lock(&self.running).agents.get(id).cloned();
        entry.ok_or_else(|| (StatusCode::NOT_FOUND, "no such agent".into()))
    }

    /// What the most urgent agent on this node is doing, and a request that waits for an answer.
    pub(super) fn node_status(&self, node: &str) -> (Status, Option<Value>) {
        let running = lock(&self.running);
        let agents = || running.agents.values().filter(|entry| entry.node == node);
        let status = agents().map(|entry| entry.status()).max().unwrap_or(Status::Idle);
        let request = agents().find_map(|entry| lock(&entry.log).waiting.values().next().cloned());
        (status, request)
    }

    /// Remembers that the agent with this session reports its own work through hooks.
    pub(crate) fn note_hook(&self, harness: &str, session_id: &str) {
        let harness = normalize_harness_name(harness);
        for entry in lock(&self.running).agents.values() {
            if entry.session_id == session_id && normalize_harness_name(entry.name) == harness {
                entry.hooked.store(true, Ordering::Relaxed);
            }
        }
    }

    /// Stops every agent and lets no new one start.
    pub async fn stop_all(&self) {
        let agents = {
            let mut running = lock(&self.running);
            running.closed = true;
            std::mem::take(&mut running.agents)
        };
        futures_util::future::join_all(agents.values().map(|entry| entry.stop())).await;
    }
}

pub fn router(state: &Arc<DaemonState>) -> Router<Arc<DaemonState>> {
    Router::new()
        .route("/api/v1/agents/{id}", delete(remove))
        .route("/api/v1/agents/{id}/events", get(events))
        .route("/api/v1/agents/{id}/messages", post(message).layer(DefaultBodyLimit::max(images::BODY_LIMIT)))
        .route("/api/v1/agents/{id}/cancel", post(cancel))
        .route("/api/v1/agents/{id}/permissions/{request}", post(answer_permission))
        .route("/api/v1/agents/{id}/allowed/{allowed}", delete(take_back))
        .route("/api/v1/agents/{id}/questions/{request}", post(answer_question))
        .route_layer(axum::middleware::from_fn_with_state(Arc::clone(state), check_account))
        .route("/api/v1/agents", post(start))
        .route("/api/v1/agents/chats", get(chats))
        .route("/api/v1/agents/live", post(super::live::handle).layer(DefaultBodyLimit::max(images::BODY_LIMIT)))
        .route_layer(axum::middleware::from_fn_with_state(Arc::clone(state), check_on))
        // These also answer while agent control is off.
        .route("/api/v1/agents", get(list))
        .route("/api/v1/agents/harnesses", get(list_harnesses))
        .route("/api/v1/agents/control", put(switch))
        .route_layer(axum::middleware::from_fn_with_state(Arc::clone(state), guard))
}

fn local(request: &Request) -> bool {
    request.extensions().get::<ConnectInfo<SocketAddr>>().is_some_and(|p| p.0.ip().is_loopback())
}

const LOCAL_ACCOUNT: &str = "Named accounts are available only on this machine.";

/// A remote controller cannot take over a local account session, even by ID.
async fn check_account(
    State(state): State<Arc<DaemonState>>, Path(params): Path<HashMap<String, String>>,
    request: Request, next: Next,
) -> Response {
    if !local(&request)
        && params.get("id").and_then(|id| state.agents.get(id).ok()).is_some_and(|e| e.account.is_some())
    {
        return refuse((StatusCode::NOT_FOUND, "No such agent.".into()));
    }
    next.run(request).await
}

async fn check_on(State(state): State<Arc<DaemonState>>, request: Request, next: Next) -> Response {
    if state.agents.is_on() { next.run(request).await } else { refuse((StatusCode::FORBIDDEN, OFF.into())) }
}

async fn guard(State(state): State<Arc<DaemonState>>, request: Request, next: Next) -> Response {
    let forbidden = |error: &str| refuse((StatusCode::FORBIDDEN, error.into()));
    let is_loopback = local(&request);
    if is_loopback {
        if let Err(error) = check_page(request.method(), request.headers()) {
            return forbidden(error);
        }
        if state.agents.local.check(request.headers()).is_ok() {
            return next.run(request).await;
        }
    }
    if let Err(refusal) = state.agents.token.check_hot(request.headers()) {
        if is_loopback {
            let error = "this needs the key that murmurd --agent-key prints";
            return refuse((StatusCode::UNAUTHORIZED, error.into()));
        }
        return refusal;
    }
    next.run(request).await
}

/// Accepts Murmur's own page and programs that are not browsers. The guard in front of every
/// route is looser: it allows pages from other local servers and from `allowed_origins`.
pub(crate) fn check_page(method: &Method, headers: &HeaderMap) -> Result<(), &'static str> {
    let single = |name: HeaderName| {
        let mut values = headers.get_all(name).iter();
        match (values.next(), values.next()) {
            (None, _) => Ok(None),
            (Some(value), None) => value.to_str().map(Some).map_err(|_| "unreadable header"),
            _ => Err("repeated header"),
        }
    };
    // Another site's own name can point at this machine (DNS rebinding).
    let host = single(header::HOST)?.ok_or("no Host header")?;
    let name = match host.rsplit_once(':') {
        Some((name, port)) if port.parse::<u16>().is_ok() => name,
        _ => host,
    };
    if !matches!(name, "localhost" | "127.0.0.1" | "[::1]") {
        return Err("this host name is not permitted");
    }
    if let Some(origin) = single(header::ORIGIN)?
        && origin.strip_prefix("http://") != Some(host)
    {
        return Err("this web origin is not permitted");
    }
    // Browsers leave Origin out of plain GETs, but say where they come from.
    let site = single(HeaderName::from_static("sec-fetch-site"))?;
    if !matches!(site, None | Some("same-origin")) {
        return Err("requests from other sites are not permitted");
    }
    if site.is_some() && *method != Method::GET && !headers.contains_key(header::ORIGIN) {
        return Err("no Origin header");
    }
    Ok(())
}

async fn list(State(state): State<Arc<DaemonState>>, request: Request) -> Json<Value> {
    let local = local(&request);
    let (on, agents) = {
        let running = lock(&state.agents.running);
        let agents: Vec<_> = running.agents.iter().filter(|(_, e)| local || e.account.is_none())
            .map(|(id, entry)| entry.describe(id)).collect();
        (running.on, agents)
    };
    let mut reply = json!({ "on": on, "agents": agents });
    if local && on {
        // Keep login directories private. The server resolves aliases again at launch.
        match AgentAccount::load() {
            Ok(accounts) => reply["accounts"] = Value::Array(accounts.into_iter().map(|a|
                json!({ "name": a.name, "vendor": a.vendor, "project": a.project })
            ).collect()),
            Err(_) => reply["account_error"] = json!("Could not read accounts. Check Providers."),
        }
    }
    Json(reply)
}

#[derive(Deserialize)]
struct SwitchRequest {
    on: bool,
}

async fn switch(State(state): State<Arc<DaemonState>>, Json(SwitchRequest { on }): Json<SwitchRequest>) -> Response {
    // Goes on when the page that asked is closed.
    let switched = tokio::spawn(async move { state.agents.switch(on, state.config_path.as_deref()).await });
    match switched.await.unwrap_or_else(|error| Err(error.to_string())) {
        Ok(()) => Json(json!({ "ok": true, "on": on })).into_response(),
        Err(error) => refuse((StatusCode::INTERNAL_SERVER_ERROR, error)),
    }
}

async fn list_harnesses(State(state): State<Arc<DaemonState>>) -> Json<Value> {
    let harnesses = harnesses::list_harnesses(state.config.custom_acp_command.as_deref());
    Json(json!({ "harnesses": harnesses }))
}

#[derive(Deserialize)]
struct StartRequest {
    folder: PathBuf,
    /// The id of a saved chat to continue.
    chat: Option<String>,
    /// Optional harness ID from `/api/v1/agents/harnesses`.
    harness: Option<String>,
    account: Option<String>,
    /// Approve everything the agent asks. Only possible on this machine.
    #[serde(default)]
    approve_all: bool,
}

async fn start(
    State(state): State<Arc<DaemonState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(request): Json<StartRequest>,
) -> Response {
    if request.account.is_some() && !peer.ip().is_loopback() {
        return refuse((StatusCode::FORBIDDEN, LOCAL_ACCOUNT.into()));
    }
    if request.approve_all && !peer.ip().is_loopback() {
        let error = "an agent that never asks can only be started on the machine murmurd runs on";
        return refuse((StatusCode::FORBIDDEN, error.into()));
    }
    match state.agents.start(&state, request).await {
        Ok(agent) => Json(agent).into_response(),
        Err(refusal) => refuse(refusal),
    }
}

#[derive(Deserialize)]
struct ChatsQuery {
    folder: PathBuf,
    /// Whose chats, as in [`StartRequest`].
    harness: Option<String>,
    account: Option<String>,
}

/// Lists the saved chats of a folder.
async fn chats(
    State(state): State<Arc<DaemonState>>,
    Query(ChatsQuery { folder, harness, account }): Query<ChatsQuery>,
    request: Request,
) -> Response {
    if account.is_some() && !local(&request) {
        return refuse((StatusCode::FORBIDDEN, LOCAL_ACCOUNT.into()));
    }
    if let Err(refusal) = Agents::check_folder(&folder) {
        return refuse(refusal);
    }
    let listed = match state.agents.launch_for(harness.as_deref(), &state.config, &folder, account.as_deref()) {
        Ok(launch) => saved_chats(launch, &folder).await,
        Err(error) => Err(error),
    };
    match listed {
        Ok(chats) => Json(json!({ "chats": chats })).into_response(),
        Err(error) => refuse((StatusCode::BAD_GATEWAY, error)),
    }
}

/// Stops the agent and forgets the conversation.
async fn remove(State(state): State<Arc<DaemonState>>, Path(id): Path<String>) -> Response {
    let entry = match state.agents.get(&id) {
        Ok(entry) => entry,
        Err(refusal) => return refuse(refusal),
    };
    entry.stop().await;
    lock(&state.agents.running).agents.remove(&id);
    Json(json!({ "ok": true })).into_response()
}

#[derive(Deserialize)]
struct MessageRequest {
    #[serde(default)]
    text: String,
    #[serde(default)]
    images: Images,
}

async fn message(
    State(state): State<Arc<DaemonState>>,
    Path(id): Path<String>,
    peer: crate::api::OptionalPeerAddr,
    body: Result<Json<MessageRequest>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let Json(MessageRequest { text, images }) = match body {
        Ok(body) => body,
        Err(error) => return images::invalid(error),
    };
    if !images.urls().is_empty() && !peer.is_loopback() {
        return refuse((StatusCode::FORBIDDEN, images::LOCAL_ONLY.into()));
    }
    if text.len() > 2 * 1024 * 1024 {
        return refuse((StatusCode::PAYLOAD_TOO_LARGE, "Message text exceeds 2 MiB.".into()));
    }
    tell(&state, &id, |agent| agent.prompt_with_images(text, images))
}

async fn cancel(State(state): State<Arc<DaemonState>>, Path(id): Path<String>) -> Response {
    match state.agents.get(&id) {
        Ok(entry) => {
            if let Some(agent) = lock(&entry.agent).as_ref() {
                agent.cancel();
            }
            Json(json!({ "ok": true })).into_response()
        }
        Err(refusal) => refuse(refusal),
    }
}

#[derive(Deserialize)]
struct PermissionAnswer {
    /// The id of one of the request's options, or null to refuse.
    option: Option<String>,
    /// Also allow what the request offered for the rest of the conversation.
    #[serde(default)]
    for_agent: bool,
}

async fn answer_permission(
    State(state): State<Arc<DaemonState>>,
    Path((id, request)): Path<(String, u64)>,
    Json(PermissionAnswer { option, for_agent }): Json<PermissionAnswer>,
) -> Response {
    tell(&state, &id, |agent| agent.answer_permission(request, option, for_agent))
}

async fn take_back(
    State(state): State<Arc<DaemonState>>,
    Path((id, allowed)): Path<(String, u64)>,
) -> Response {
    tell(&state, &id, |agent| {
        agent.take_back(allowed);
        Ok(())
    })
}

#[derive(Deserialize)]
struct QuestionAnswer {
    /// What was filled in, by field, or null to decline.
    answers: Option<Answers>,
}

async fn answer_question(
    State(state): State<Arc<DaemonState>>,
    Path((id, request)): Path<(String, u64)>,
    Json(QuestionAnswer { answers }): Json<QuestionAnswer>,
) -> Response {
    tell(&state, &id, |agent| agent.answer_question(request, answers))
}

fn tell(state: &DaemonState, id: &str, give: impl FnOnce(&Agent) -> Result<(), String>) -> Response {
    let entry = match state.agents.get(id) {
        Ok(entry) => entry,
        Err(refusal) => return refuse(refusal),
    };
    let told = match lock(&entry.agent).as_ref() {
        Some(agent) => give(agent),
        None => Err("the agent has stopped".into()),
    };
    match told {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(error) => refuse((StatusCode::CONFLICT, error)),
    }
}

#[derive(Deserialize)]
struct EventsQuery {
    #[serde(default)]
    after: u64,
}

/// Returns the events from number `after` on. If there are none yet, waits a while for one.
/// A WebSocket would be simpler, but browsers cannot send the token with it in a header.
async fn events(
    State(state): State<Arc<DaemonState>>,
    Path(id): Path<String>,
    Query(EventsQuery { after }): Query<EventsQuery>,
) -> Response {
    let entry = match state.agents.get(&id) {
        Ok(entry) => entry,
        Err(refusal) => return refuse(refusal),
    };
    let mut changed = entry.changed.subscribe();
    let _ = tokio::time::timeout(WAIT, async {
        loop {
            {
                let log = lock(&entry.log);
                if log.ended || log.next() > after {
                    return;
                }
            }
            if changed.changed().await.is_err() {
                return;
            }
        }
    })
    .await;
    let page = lock(&entry.log).after(after);
    Json(page).into_response()
}

#[cfg(all(test, unix))]
mod tests;
