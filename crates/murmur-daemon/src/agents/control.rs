#![forbid(unsafe_code)]

//! The API that starts agents, talks to them and stops them.
//!
//! It is off unless `agent_control` is set, and every request needs the token. Until remote
//! control exists, it only answers this machine, whatever address the daemon listens on.

use std::collections::{BTreeMap, VecDeque};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{ConnectInfo, Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderName, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use murmur_core::AppConfig;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::watch;

use super::{Agent, AgentEvent, Answers, Launch, lock, to_json};
use crate::cli_bridge::find_in_path;
use crate::state::DaemonState;
use crate::token::AgentToken;

const MAX_AGENTS: usize = 8;
/// How much of one conversation is kept in memory. The oldest events go first.
const MAX_LOG_BYTES: usize = 8 * 1024 * 1024;
/// How long a request for events waits for a new one.
const WAIT: Duration = Duration::from_secs(25);

type Refusal = (StatusCode, String);

fn refuse((status, error): Refusal) -> Response {
    (status, Json(json!({ "ok": false, "error": error }))).into_response()
}

fn claude_code(config: &AppConfig) -> Result<Launch, String> {
    let adapter = find_in_path("claude-agent-acp").ok_or(
        "claude-agent-acp is not installed; run npm install -g @agentclientprotocol/claude-agent-acp",
    )?;
    let claude = find_in_path("claude").ok_or("Claude Code is not installed")?;
    Ok(Launch::claude_code(adapter, &claude, &config.secrets_env_path))
}

/// The agents started from here.
pub struct Agents {
    pub(crate) token: AgentToken,
    launch: fn(&AppConfig) -> Result<Launch, String>,
    running: Mutex<Running>,
}

#[derive(Default)]
struct Running {
    /// Set when the daemon stops, so that no agent can start after the others were stopped.
    closed: bool,
    agents: BTreeMap<String, Arc<Entry>>,
}

impl Default for Agents {
    fn default() -> Self {
        Self { token: AgentToken::default(), launch: claude_code, running: Mutex::default() }
    }
}

struct Entry {
    session_id: String,
    folder: PathBuf,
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

impl Entry {
    fn push(&self, event: AgentEvent) {
        lock(&self.log).push(event);
        self.changed.send_replace(());
    }

    fn describe(&self, id: &str) -> Value {
        let working = lock(&self.agent).as_ref().is_some_and(Agent::is_working);
        let log = lock(&self.log);
        json!({
            "id": id,
            "session_id": self.session_id,
            "folder": self.folder,
            "working": working,
            "waiting": log.waiting.values().collect::<Vec<_>>(),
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
    /// Whether another agent may be added.
    fn room(running: &Running) -> Result<(), Refusal> {
        if running.closed {
            return Err((StatusCode::SERVICE_UNAVAILABLE, "murmurd is stopping".into()));
        }
        if running.agents.len() >= MAX_AGENTS {
            let error = format!("there are already {MAX_AGENTS} agents; remove one first");
            return Err((StatusCode::CONFLICT, error));
        }
        Ok(())
    }

    async fn start(&self, config: &AppConfig, folder: PathBuf) -> Result<Value, Refusal> {
        if !folder.is_absolute() || !folder.is_dir() {
            let error = format!("{} is not the full path of a folder", folder.display());
            return Err((StatusCode::BAD_REQUEST, error));
        }
        Self::room(&lock(&self.running))?;
        let failed = |error| (StatusCode::BAD_GATEWAY, error);
        let mut id = [0; 8];
        getrandom::fill(&mut id).map_err(|e| failed(e.to_string()))?;
        let id = format!("{:016x}", u64::from_be_bytes(id));

        let launch = (self.launch)(config).map_err(failed)?;
        let (agent, mut events) = Agent::start(launch, &folder).await.map_err(failed)?;
        let entry = Arc::new(Entry {
            session_id: agent.session_id.clone(),
            folder,
            agent: Mutex::new(Some(agent)),
            log: Mutex::default(),
            changed: watch::Sender::new(()),
        });
        let added = {
            let mut running = lock(&self.running);
            // Things may have changed while the agent was starting.
            Self::room(&running).map(|()| running.agents.insert(id.clone(), Arc::clone(&entry)))
        };
        if let Err(refusal) = added {
            entry.stop().await;
            return Err(refusal);
        }
        let log = Arc::clone(&entry);
        tokio::spawn(async move {
            while let Some(event) = events.recv().await {
                log.push(event);
            }
        });
        Ok(entry.describe(&id))
    }

    fn get(&self, id: &str) -> Result<Arc<Entry>, Refusal> {
        let entry = lock(&self.running).agents.get(id).cloned();
        entry.ok_or_else(|| (StatusCode::NOT_FOUND, "no such agent".into()))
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
        .route("/api/v1/agents", get(list).post(start))
        .route("/api/v1/agents/{id}", delete(remove))
        .route("/api/v1/agents/{id}/events", get(events))
        .route("/api/v1/agents/{id}/messages", post(message))
        .route("/api/v1/agents/{id}/cancel", post(cancel))
        .route("/api/v1/agents/{id}/permissions/{request}", post(answer_permission))
        .route("/api/v1/agents/{id}/questions/{request}", post(answer_question))
        .route_layer(axum::middleware::from_fn_with_state(Arc::clone(state), guard))
}

async fn guard(State(state): State<Arc<DaemonState>>, request: Request, next: Next) -> Response {
    let forbidden = |error: &str| refuse((StatusCode::FORBIDDEN, error.into()));
    if !state.config.agent_control {
        return forbidden("agent control is off; set agent_control = true in config.toml");
    }
    let peer = request.extensions().get::<ConnectInfo<SocketAddr>>();
    if !peer.is_some_and(|ConnectInfo(peer)| peer.ip().is_loopback()) {
        return forbidden("agents can only be controlled from this machine");
    }
    if let Err(error) = check_page(request.method(), request.headers()) {
        return forbidden(error);
    }
    if let Err(refusal) = state.agents.token.check(request.headers()) {
        return refusal;
    }
    next.run(request).await
}

/// Accepts Murmur's own page and programs that are not browsers. The guard in front of every
/// route is looser: it allows pages from other local servers and from `allowed_origins`.
fn check_page(method: &Method, headers: &HeaderMap) -> Result<(), &'static str> {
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

async fn list(State(state): State<Arc<DaemonState>>) -> Json<Value> {
    let running = lock(&state.agents.running);
    let agents: Vec<_> = running.agents.iter().map(|(id, entry)| entry.describe(id)).collect();
    Json(json!({ "agents": agents }))
}

#[derive(Deserialize)]
struct StartRequest {
    folder: PathBuf,
}

async fn start(State(state): State<Arc<DaemonState>>, Json(request): Json<StartRequest>) -> Response {
    match state.agents.start(&state.config, request.folder).await {
        Ok(agent) => Json(agent).into_response(),
        Err(refusal) => refuse(refusal),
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
    text: String,
}

async fn message(
    State(state): State<Arc<DaemonState>>,
    Path(id): Path<String>,
    Json(MessageRequest { text }): Json<MessageRequest>,
) -> Response {
    let entry = match state.agents.get(&id) {
        Ok(entry) => entry,
        Err(refusal) => return refuse(refusal),
    };
    let sent = {
        let agent = lock(&entry.agent);
        // Held until the message is in the log, so that the answer comes after it.
        let mut log = lock(&entry.log);
        let sent = match agent.as_ref() {
            Some(agent) => agent.prompt(text.clone()),
            None => Err("the agent has stopped".into()),
        };
        if sent.is_ok() {
            log.push(AgentEvent::User(text));
        }
        sent
    };
    match sent {
        Ok(()) => {
            entry.changed.send_replace(());
            Json(json!({ "ok": true })).into_response()
        }
        Err(error) => refuse((StatusCode::CONFLICT, error)),
    }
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
}

async fn answer_permission(
    State(state): State<Arc<DaemonState>>,
    Path((id, request)): Path<(String, u64)>,
    Json(PermissionAnswer { option }): Json<PermissionAnswer>,
) -> Response {
    answer(&state, &id, |agent| agent.answer_permission(request, option))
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
    answer(&state, &id, |agent| agent.answer_question(request, answers))
}

fn answer(state: &DaemonState, id: &str, give: impl FnOnce(&Agent) -> Result<(), String>) -> Response {
    let entry = match state.agents.get(id) {
        Ok(entry) => entry,
        Err(refusal) => return refuse(refusal),
    };
    let given = match lock(&entry.agent).as_ref() {
        Some(agent) => give(agent),
        None => Err("the agent has stopped".into()),
    };
    match given {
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
