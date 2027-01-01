#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};

use crate::models::BackendKind;
use crate::tasks::ScheduledTaskRecord;

/// Open HTTP headers any orchestrator (Antigravity, Claude Code, DSPy, local boss LLM,
/// custom scripts) can optionally attach to `/v1/chat/completions` or `/v1/completions`
/// requests to enrich the live Swarm topology visualizer.
pub const MURMUR_HDR_ORCHESTRATOR: &str = "x-murmur-orchestrator";
pub const MURMUR_HDR_WORKSPACE: &str = "x-murmur-workspace";
pub const MURMUR_HDR_SESSION: &str = "x-murmur-session";
pub const MURMUR_HDR_AGENT: &str = "x-murmur-agent";
pub const MURMUR_HDR_PARENT: &str = "x-murmur-parent";
pub const MURMUR_HDR_TASK: &str = "x-murmur-task";
pub const MURMUR_HDR_GOAL: &str = "x-murmur-goal";
pub const MURMUR_HDR_REASON: &str = "x-murmur-reason";
pub const MURMUR_HDR_ATTEMPT: &str = "x-murmur-attempt";
pub const MURMUR_HDR_CORRELATION: &str = "x-murmur-correlation-id";

/// Normalizes harness / MCP client identifiers (e.g. `"antigravity-client"` -> `"Antigravity"`,
/// `"claude-code"` -> `"Claude Code"`, `"cursor-vscode"` -> `"Cursor"`) so hooks, MCP calls,
/// and HTTP headers map to the same canonical harness name.
pub fn normalize_harness_name(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "Orchestrator".to_string();
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower == "antigravity"
        || lower.starts_with("antigravity-")
        || lower.starts_with("antigravity_")
        || lower == "agy"
    {
        return "Antigravity".to_string();
    }
    if lower == "claude-code" || lower == "claude_code" || lower == "claude code" {
        return "Claude Code".to_string();
    }
    if lower == "claude-desktop" || lower == "claude_desktop" || lower == "claude desktop" {
        return "Claude Desktop".to_string();
    }
    if lower == "cursor" || lower == "cursor agent" || lower.starts_with("cursor-") || lower.starts_with("cursor_") {
        return "Cursor".to_string();
    }
    if lower == "gemini-cli" || lower == "gemini_cli" || lower == "gemini cli" {
        return "Gemini CLI".to_string();
    }
    if matches!(lower.as_str(), "hermes" | "hermes agent" | "hermes-agent") {
        return "Hermes".to_string();
    }
    if lower == "codex" || lower == "codex cli" || lower == "codex-cli" || lower == "openai-codex"
        || lower == "codex-mcp-client"
    {
        return "Codex".to_string();
    }
    trimmed.to_string()
}

/// Extracts a clean project/workspace folder basename from an absolute path or plain project name.
pub fn workspace_basename(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches(['/', '\\']);
    if trimmed.is_empty() || trimmed == "." || trimmed == "~" {
        return None;
    }
    let base = trimmed
        .rsplit(['/', '\\'])
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "." && *s != "..")?;
    Some(truncate_utf8(base, 48))
}

fn is_known_harness(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    lower == "antigravity"
        || lower.starts_with("antigravity-")
        || lower.starts_with("antigravity_")
        || lower == "agy"
        || lower == "claude"
        || lower == "claude-code"
        || lower == "claude_code"
        || lower == "claude code"
        || lower == "claude-desktop"
        || lower == "claude_desktop"
        || lower == "claude desktop"
        || lower == "cursor"
        || lower.starts_with("cursor-")
        || lower.starts_with("cursor_")
        || lower == "gemini"
        || lower == "gemini-cli"
        || lower == "gemini_cli"
        || lower == "gemini cli"
        || lower == "codex"
        || lower == "codex cli" || lower == "codex-cli"
        || lower == "openai-codex"
        || lower == "codex-mcp-client"
        || lower == "kimi"
}

/// Splits a canonical orchestrator label (`"Antigravity · Local-AI-Dash"`,
/// `"Antigravity (FuzzerLLM)"`, `"Antigravity - FuzzerLLM"`, `"Antigravity/FuzzerLLM"`, etc.)
/// into `(harness, Some(workspace))`.
pub fn split_orchestrator_id(name: &str) -> (String, Option<String>) {
    let trimmed = name.trim();
    if let Some((head, tail)) = trimmed.split_once(" · ") {
        let h = normalize_harness_name(head);
        let ws = workspace_basename(tail);
        return (h, ws);
    }
    if let Some((head, tail)) = trimmed.split_once('·') {
        let h = normalize_harness_name(head);
        let ws = workspace_basename(tail);
        return (h, ws);
    }
    // Also normalize parenthesized form: "Antigravity (FuzzerLLM)"
    if let Some(open) = trimmed.find('(')
        && trimmed.ends_with(')')
    {
        let head = trimmed[..open].trim();
        let tail = trimmed[open + 1..trimmed.len() - 1].trim();
        if is_known_harness(head)
            && let Some(ws) = workspace_basename(tail)
        {
            return (normalize_harness_name(head), Some(ws));
        }
    }
    // Also normalize common LLM separators when prefix is a known harness:
    // "Antigravity - FuzzerLLM", "Antigravity — FuzzerLLM", "Antigravity: FuzzerLLM", "Antigravity/FuzzerLLM"
    for sep in [" — ", " - ", ": ", "/"] {
        if let Some((head, tail)) = trimmed.split_once(sep)
            && is_known_harness(head)
            && let Some(ws) = workspace_basename(tail)
        {
            return (normalize_harness_name(head), Some(ws));
        }
    }
    (normalize_harness_name(trimmed), None)
}

/// Builds a canonical orchestrator identifier (`"Harness · Workspace"` when a workspace folder
/// is known, or normalized `"Harness"` otherwise).
pub fn compose_orchestrator_id(
    harness: &str,
    workspace: Option<&str>,
    session_id: Option<&str>,
) -> String {
    let (base_harness, existing_ws) = split_orchestrator_id(harness);
    let clean_ws = workspace
        .and_then(workspace_basename)
        .or(existing_ws);
    if let Some(ws) = clean_ws {
        format!("{base_harness} · {ws}")
    } else if let Some(sid) = session_id.map(str::trim).filter(|s| !s.is_empty())
        && base_harness == "Orchestrator"
    {
        let short: String = sid.chars().take(8).collect();
        format!("{base_harness} · {short}")
    } else {
        base_harness
    }
}

/// Identify the owner-side peer card, including events from older daemons.
/// Only use this on orchestrator names or keys, never on a route's node.
pub fn is_thisbe_peer(name: &str) -> bool {
    let harness = name.split_once('·').map_or(name, |(h, _)| h);
    harness.trim().eq_ignore_ascii_case("Thisbe")
}

/// Local owner view only. Never attach lending details to the shared Swarm stream.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LendingSnapshot {
    pub peers: Vec<LendingPeer>,
    /// Every model that a project here may use on other computers, also of people who get nothing in return.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub offers: Vec<BorrowedModel>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LendingPeer {
    pub person: String,
    /// Start of the current uninterrupted heartbeat window, in Unix seconds.
    pub connected_at: u64,
    /// Last authenticated update, in Unix seconds.
    pub last_seen: u64,
    pub grants: Vec<LendingGrant>,
    /// Project-approved offers in the opposite direction. Only on the owner's local endpoint.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub borrowed: Vec<BorrowedModel>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct BorrowedModel {
    pub machine: String,
    pub model: String,
    pub project: String,
    pub available: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LendingGrant {
    pub project: String,
    pub model: String,
    pub state: LendingState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LendingState {
    Ready,
    Paused,
    Unavailable,
}

/// Resources available to this requesting machine and project at dispatch.
/// Display metadata only. Never used to authorize or route a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerAccess {
    pub nodes: u16,
    pub models: u16,
}

/// Lifecycle phase of an active or completed endpoint/subagent request in the Swarm.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SwarmPhase {
    Prompting,
    Thinking,
    Streaming,
    ToolCalling,
    Done,
    Error,
}

impl SwarmPhase {
    pub fn label(self) -> &'static str {
        match self {
            Self::Prompting => "PROMPTING",
            Self::Thinking => "THINKING",
            Self::Streaming => "STREAMING",
            Self::ToolCalling => "TOOL CALL",
            Self::Done => "DONE",
            Self::Error => "ERROR",
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Done | Self::Error)
    }
}

/// Semantic channel of a streamed token chunk inside a Swarm request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SwarmTokenKind {
    Thinking,
    #[default]
    Output,
    ToolCall,
}

/// Real-time Swarm event broadcast over `/api/v1/stream` and accepted via
/// `POST /api/v1/swarm/events`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SwarmEvent {
    /// Heartbeat / status / goal update emitted by the central orchestrator.
    OrchestratorPulse {
        ts_ms: i64,
        orchestrator: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        goal: Option<String>,
        #[serde(default = "default_orchestrator_status")]
        status: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        active_task: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
    },
    /// Emitted when the orchestrator (or a parent agent) dispatches a prompt to an endpoint.
    Dispatch {
        ts_ms: i64,
        request_id: String,
        /// Cross-host deduplication ID propagated via `X-Murmur-Correlation-Id`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        correlation_id: Option<String>,
        /// Parent request or span ID when a worker/LLM spawns a nested subagent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_request_id: Option<String>,
        orchestrator: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_name: Option<String>,
        /// Host/node label: `"local"`, `"NYX"`, `"colab"`, etc.
        node: String,
        backend: BackendKind,
        model: String,
        asked_model: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        peer_access: Option<PeerAccess>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        route_reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        attempt: Option<u32>,
        #[serde(default)]
        prompt_preview: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        system_preview: Option<String>,
        #[serde(default)]
        stream: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        trace_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        span_id: Option<String>,
    },
    /// Live token chunk emitted during thinking, streaming output, or tool calls.
    Token {
        ts_ms: i64,
        request_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        correlation_id: Option<String>,
        node: String,
        model: String,
        #[serde(default)]
        token_kind: SwarmTokenKind,
        text: String,
        #[serde(default)]
        decode_tps: f64,
    },
    /// Local inspector only. Match the original dispatch, never start a new run.
    WorkerPrompt {
        request_id: String,
        started_at_ms: i64,
        text: String,
    },
    /// Owner-local observation of response transport. No text or token estimates.
    /// Only the private router produces these, never event ingestion or replay.
    PrivateProgress {
        ts_ms: i64,
        request_id: String,
        chunks: u64,
    },
    /// Terminal event emitted when an endpoint/subagent call finishes or errors.
    Complete {
        ts_ms: i64,
        request_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        correlation_id: Option<String>,
        node: String,
        model: String,
        ok: bool,
        #[serde(default)]
        status_code: u16,
        #[serde(default)]
        latency_ms: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ttft_ms: Option<f64>,
        #[serde(default)]
        decode_tps: f64,
        #[serde(default)]
        prompt_tokens: u64,
        #[serde(default)]
        completion_tokens: u64,
        #[serde(default)]
        reasoning_tokens: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        trace_id: Option<String>,
    },
    /// Lifecycle or heartbeat update for a glassed-out Task Orb (cron, daemon, watchdog, or build)
    /// tethered to its originating Orchestrator Core or Subagent.
    TaskOrb {
        ts_ms: i64,
        task: Box<ScheduledTaskRecord>,
        #[serde(default)]
        heartbeat: bool,
    },
}

fn default_orchestrator_status() -> String {
    "active".to_string()
}

impl SwarmEvent {
    pub fn kind_str(&self) -> &'static str {
        match self {
            Self::OrchestratorPulse { .. } => "orchestrator_pulse",
            Self::Dispatch { .. } => "dispatch",
            Self::Token { .. } => "token",
            Self::WorkerPrompt { .. } => "worker_prompt",
            Self::PrivateProgress { .. } => "private_progress",
            Self::Complete { .. } => "complete",
            Self::TaskOrb { .. } => "task_orb",
        }
    }

    pub fn correlation_id(&self) -> Option<&str> {
        match self {
            Self::OrchestratorPulse { .. } | Self::TaskOrb { .. } | Self::WorkerPrompt { .. } | Self::PrivateProgress { .. } => None,
            Self::Dispatch { correlation_id, .. }
            | Self::Token { correlation_id, .. }
            | Self::Complete { correlation_id, .. } => correlation_id.as_deref(),
        }
    }

    pub fn request_id(&self) -> Option<&str> {
        match self {
            Self::OrchestratorPulse { .. } | Self::TaskOrb { .. } => None,
            Self::WorkerPrompt { request_id, .. }
            | Self::PrivateProgress { request_id, .. }
            | Self::Dispatch { request_id, .. }
            | Self::Token { request_id, .. }
            | Self::Complete { request_id, .. } => Some(request_id.as_str()),
        }
    }

    /// Rewrites `"local"` node tags to `peer_name` when aggregating events from a remote
    /// Murmur peer WebSocket (e.g. direct traffic on NYX).
    pub fn with_peer_node(mut self, peer_name: &str) -> Self {
        match &mut self {
            Self::OrchestratorPulse { .. } | Self::TaskOrb { .. } | Self::WorkerPrompt { .. } | Self::PrivateProgress { .. } => {}
            Self::Dispatch { node, .. }
            | Self::Token { node, .. }
            | Self::Complete { node, .. } => {
                if node.trim().is_empty() || node.eq_ignore_ascii_case("local") {
                    *node = peer_name.to_string();
                }
            }
        }
        self
    }
}

/// Snapshot of the central orchestrator state returned by `GET /api/v1/swarm/state`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwarmOrchestratorState {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_path: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub active_sessions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_task: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub updated_at_ms: i64,
    /// Explicit status summary emitted via `report_status` (shown on Core when newer than `last_prompt`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_report: Option<String>,
    #[serde(default)]
    pub status_report_ts_ms: i64,
    /// Latest distinct user prompt received via harness hooks (only advances when text changes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_prompt: Option<String>,
    #[serde(default)]
    pub last_prompt_ts_ms: i64,
}

impl Default for SwarmOrchestratorState {
    fn default() -> Self {
        Self {
            name: "Orchestrator".to_string(),
            workspace: None,
            workspace_path: None,
            active_sessions: Vec::new(),
            goal: None,
            status: "idle".to_string(),
            active_task: None,
            detail: None,
            session_id: None,
            updated_at_ms: 0,
            status_report: None,
            status_report_ts_ms: 0,
            last_prompt: None,
            last_prompt_ts_ms: 0,
        }
    }
}

fn is_hook_tool_or_passive_task(task: &str) -> bool {
    let t = task.trim();
    if t.is_empty() {
        return true;
    }
    let lower = t.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "active"
            | "idle"
            | "planning"
            | "thinking"
            | "done"
            | "error"
            | "waiting"
            | "reasoning next step"
            | "turn complete"
            | "session started"
            | "verify pass"
            | "verify fail"
            | "bash"
            | "read"
            | "edit"
            | "write"
            | "grep"
            | "glob"
            | "shell"
            | "task"
            | "agent"
            | "webfetch"
            | "websearch"
            | "todowrite"
            | "schedule"
            | "swarm"
            | "taskcreated"
    ) || lower.starts_with("mcp:")
        || lower.starts_with("mcp__")
        || lower.starts_with("spawned ")
        || lower.starts_with("verify:")
    {
        return true;
    }
    // Single snake_case / tool-like identifier without spaces (e.g. `read_file`, `run_command`).
    !t.contains(' ') && (t.contains('_') || t.contains(':'))
}

fn is_scheduled_cron_prompt(text: &str) -> bool {
    let lower = text.trim().to_ascii_lowercase();
    lower.starts_with("log scanner (")
        || lower.starts_with("issue fixer (")
        || lower.starts_with("[5-min")
        || lower.starts_with("[20-min")
        || lower.starts_with("cron:")
        || lower.contains("(iteration ")
        || lower.contains("finished with result:")
}

fn prompts_match(a: &str, b: &str) -> bool {
    let ta = a.trim();
    let tb = b.trim();
    if ta == tb {
        return true;
    }
    let prefix_len = ta.chars().count().min(tb.chars().count());
    if prefix_len >= 64 {
        ta.chars().take(prefix_len).eq(tb.chars().take(prefix_len))
    } else {
        false
    }
}

impl SwarmOrchestratorState {
    /// Chronologically tracks explicit `report_status` updates vs distinct real user prompts
    /// (`lastUserInput`), ignoring same-turn tool hooks, truncation mismatches, and background
    /// cron wakeups so `report_status` never snaps back to an old prompt until a genuinely new
    /// user prompt arrives.
    pub fn record_pulse_subtitle(
        &mut self,
        ts_ms: i64,
        goal: Option<&str>,
        active_task: Option<&str>,
        detail: Option<&str>,
    ) {
        let clean_goal = goal.map(str::trim).filter(|s| !s.is_empty());
        let clean_task = active_task.map(str::trim).filter(|s| !s.is_empty());
        let clean_detail = detail.map(str::trim).filter(|s| !s.is_empty());

        let is_report_task = clean_task.is_some_and(|t| !is_hook_tool_or_passive_task(t));
        let is_hook_passive_detail = clean_detail.is_some_and(|d| {
            matches!(
                d.to_ascii_lowercase().as_str(),
                "session started" | "turn complete" | "prompt submitted" | "mcp client connected"
            )
        });
        let is_explicit_report = is_report_task
            || (clean_task.is_none()
                && clean_goal.is_some()
                && !is_hook_passive_detail
                && !self
                    .last_prompt
                    .as_deref()
                    .is_some_and(|p| clean_goal.is_some_and(|g| prompts_match(p, g))));

        if is_report_task {
            if let Some(t) = clean_task {
                self.status_report = Some(truncate_utf8(t, 256));
                self.status_report_ts_ms = self.status_report_ts_ms.max(ts_ms);
            }
            if let Some(g) = clean_goal
                && !is_scheduled_cron_prompt(g)
                && self.last_prompt.is_none()
            {
                self.last_prompt = Some(truncate_utf8(g, 512));
                self.last_prompt_ts_ms = ts_ms.saturating_sub(1);
            }
            return;
        }

        if let Some(g) = clean_goal {
            if is_scheduled_cron_prompt(g) {
                return;
            }
            let truncated = truncate_utf8(g, 512);
            let prompt_changed = self
                .last_prompt
                .as_deref()
                .is_none_or(|prev| !prompts_match(prev, &truncated));
            if is_explicit_report && clean_detail.is_some() {
                if let Some(d) = clean_detail {
                    self.status_report = Some(truncate_utf8(d, 256));
                    self.status_report_ts_ms = self.status_report_ts_ms.max(ts_ms);
                }
            } else if prompt_changed {
                self.last_prompt = Some(truncated);
                self.last_prompt_ts_ms = self.last_prompt_ts_ms.max(ts_ms);
            }
        }
    }

    /// Returns whichever happened most recently: the last explicit `report_status` (staying on
    /// it across hooks, tool calls, worker dispatches, and crons) or a genuinely new user prompt.
    pub fn hero_subtitle(&self) -> Option<&str> {
        let rep = self
            .status_report
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let prm = self
            .last_prompt
            .as_deref()
            .or(self.goal.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        match (rep, prm) {
            (Some(r), Some(p)) => {
                if self.status_report_ts_ms >= self.last_prompt_ts_ms {
                    Some(r)
                } else {
                    Some(p)
                }
            }
            (Some(r), None) => Some(r),
            (None, Some(p)) => Some(p),
            (None, None) => None,
        }
    }
}

/// Snapshot of an active or recently finished Swarm request for immediate GUI hydration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SwarmRunSummary {
    pub request_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correlation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_request_id: Option<String>,
    pub orchestrator: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_name: Option<String>,
    pub node: String,
    pub backend: BackendKind,
    pub model: String,
    pub asked_model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_access: Option<PeerAccess>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt: Option<u32>,
    pub phase: SwarmPhase,
    pub started_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at_ms: Option<i64>,
    #[serde(default)]
    pub prompt_preview: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_preview: Option<String>,
    #[serde(default)]
    pub thinking_preview: String,
    #[serde(default)]
    pub output_preview: String,
    #[serde(default)]
    pub tool_preview: String,
    #[serde(default)]
    pub decode_tps: f64,
    #[serde(default)]
    pub latency_ms: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttft_ms: Option<f64>,
    #[serde(default)]
    pub prompt_tokens: u64,
    #[serde(default)]
    pub completion_tokens: u64,
    #[serde(default)]
    pub reasoning_tokens: u64,
    #[serde(default)]
    pub status_code: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<String>,
}

/// Response returned by `GET /api/v1/swarm/state`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct SwarmSnapshotResponse {
    pub orchestrator: SwarmOrchestratorState,
    /// All active or recently-seen distinct orchestrators for elastic Multi-Core hydration.
    #[serde(default)]
    pub orchestrators: Vec<SwarmOrchestratorState>,
    pub runs: Vec<SwarmRunSummary>,
    /// Active/armed Task Orbs (crons, watchdogs, background daemons, and pending timers).
    #[serde(default)]
    pub tasks: Vec<ScheduledTaskRecord>,
}

/// Flexible JSON ingest request accepted by `POST /api/v1/swarm/events`.
/// Designed so external tools (Claude Code hooks, Antigravity hooks, Python scripts, curl)
/// can publish Swarm events with minimal required fields.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SwarmEventIngestRequest {
    /// `"orchestrator_pulse"` (default), `"dispatch"`, `"token"`, or `"complete"`.
    #[serde(default = "default_ingest_kind")]
    pub kind: String,
    #[serde(default)]
    pub ts_ms: Option<i64>,
    #[serde(default)]
    pub orchestrator: Option<String>,
    #[serde(default)]
    pub goal: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub active_task: Option<String>,
    #[serde(default)]
    pub detail: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub request_id: Option<String>,
    #[serde(default)]
    pub correlation_id: Option<String>,
    #[serde(default)]
    pub parent_request_id: Option<String>,
    #[serde(default)]
    pub agent_name: Option<String>,
    #[serde(default)]
    pub node: Option<String>,
    #[serde(default)]
    pub backend: Option<BackendKind>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub asked_model: Option<String>,
    #[serde(default)]
    pub task_type: Option<String>,
    #[serde(default)]
    pub route_reason: Option<String>,
    #[serde(default)]
    pub attempt: Option<u32>,
    #[serde(default)]
    pub prompt_preview: Option<String>,
    #[serde(default)]
    pub system_preview: Option<String>,
    #[serde(default)]
    pub stream: Option<bool>,
    #[serde(default)]
    pub token_kind: Option<SwarmTokenKind>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub decode_tps: Option<f64>,
    #[serde(default)]
    pub ok: Option<bool>,
    #[serde(default)]
    pub status_code: Option<u16>,
    #[serde(default)]
    pub latency_ms: Option<f64>,
    #[serde(default)]
    pub ttft_ms: Option<f64>,
    #[serde(default)]
    pub prompt_tokens: Option<u64>,
    #[serde(default)]
    pub completion_tokens: Option<u64>,
    #[serde(default)]
    pub reasoning_tokens: Option<u64>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub trace_id: Option<String>,
    #[serde(default)]
    pub span_id: Option<String>,
}

fn default_ingest_kind() -> String {
    "orchestrator_pulse".to_string()
}

impl SwarmEventIngestRequest {
    /// Normalizes a flexible external ingest JSON payload into a strongly-typed `SwarmEvent`.
    pub fn into_event(self, now_ms: i64, fallback_req_id: &str) -> Result<SwarmEvent, String> {
        let ts_ms = self.ts_ms.unwrap_or(now_ms);
        let kind_norm = self.kind.trim().to_ascii_lowercase();
        match kind_norm.as_str() {
            "orchestrator_pulse" | "pulse" | "orchestrator" => Ok(SwarmEvent::OrchestratorPulse {
                ts_ms,
                orchestrator: clean_opt(self.orchestrator)
                    .unwrap_or_else(|| "Orchestrator".to_string()),
                goal: clean_opt(self.goal),
                status: clean_opt(self.status).unwrap_or_else(|| "active".to_string()),
                active_task: clean_opt(self.active_task),
                detail: clean_opt(self.detail),
                session_id: clean_opt(self.session_id),
            }),
            "dispatch" | "start" => {
                let model = clean_opt(self.model).unwrap_or_else(|| "unknown".to_string());
                let asked_model = clean_opt(self.asked_model).unwrap_or_else(|| model.clone());
                let request_id =
                    clean_opt(self.request_id).unwrap_or_else(|| fallback_req_id.to_string());
                let node = clean_opt(self.node).unwrap_or_else(|| "local".to_string());
                Ok(SwarmEvent::Dispatch {
                    ts_ms,
                    request_id,
                    correlation_id: clean_opt(self.correlation_id),
                    parent_request_id: clean_opt(self.parent_request_id),
                    orchestrator: clean_opt(self.orchestrator)
                        .unwrap_or_else(|| "Orchestrator".to_string()),
                    agent_name: clean_opt(self.agent_name),
                    node,
                    backend: self.backend.unwrap_or(BackendKind::Remote),
                    model,
                    asked_model,
                    task_type: clean_opt(self.task_type),
                    peer_access: None,
                    route_reason: clean_opt(self.route_reason),
                    attempt: self.attempt,
                    prompt_preview: truncate_utf8(
                        &self.prompt_preview.unwrap_or_default(),
                        8192,
                    ),
                    system_preview: clean_opt(self.system_preview)
                        .map(|s| truncate_utf8(&s, 2048)),
                    stream: self.stream.unwrap_or(true),
                    trace_id: clean_opt(self.trace_id),
                    span_id: clean_opt(self.span_id),
                })
            }
            "token" | "chunk" => {
                let request_id = clean_opt(self.request_id)
                    .ok_or_else(|| "token event requires request_id".to_string())?;
                Ok(SwarmEvent::Token {
                    ts_ms,
                    request_id,
                    correlation_id: clean_opt(self.correlation_id),
                    node: clean_opt(self.node).unwrap_or_else(|| "local".to_string()),
                    model: clean_opt(self.model).unwrap_or_else(|| "unknown".to_string()),
                    token_kind: self.token_kind.unwrap_or(SwarmTokenKind::Output),
                    text: truncate_utf8(&self.text.unwrap_or_default(), 4096),
                    decode_tps: self.decode_tps.unwrap_or(0.0).max(0.0),
                })
            }
            "complete" | "finish" | "done" | "error" => {
                let request_id = clean_opt(self.request_id)
                    .ok_or_else(|| "complete event requires request_id".to_string())?;
                let is_err_kind = kind_norm == "error";
                let ok = self.ok.unwrap_or(!is_err_kind && self.error.is_none());
                Ok(SwarmEvent::Complete {
                    ts_ms,
                    request_id,
                    correlation_id: clean_opt(self.correlation_id),
                    node: clean_opt(self.node).unwrap_or_else(|| "local".to_string()),
                    model: clean_opt(self.model).unwrap_or_else(|| "unknown".to_string()),
                    ok,
                    status_code: self.status_code.unwrap_or(if ok { 200 } else { 500 }),
                    latency_ms: self.latency_ms.unwrap_or(0.0).max(0.0),
                    ttft_ms: self.ttft_ms,
                    decode_tps: self.decode_tps.unwrap_or(0.0).max(0.0),
                    prompt_tokens: self.prompt_tokens.unwrap_or(0),
                    completion_tokens: self.completion_tokens.unwrap_or(0),
                    reasoning_tokens: self.reasoning_tokens.unwrap_or(0),
                    error: clean_opt(self.error).map(|s| truncate_utf8(&s, 1024)),
                    trace_id: clean_opt(self.trace_id),
                })
            }
            other => Err(format!("unsupported swarm event kind '{other}'")),
        }
    }
}

/// Response returned by `POST /api/v1/swarm/events`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwarmEventIngestResponse {
    pub ok: bool,
    pub kind: String,
}

fn clean_opt(value: Option<String>) -> Option<String> {
    value
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// UTF-8-safe byte truncation helper shared across daemon and GUI.
pub fn truncate_utf8(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::StreamEvent;

    #[test]
    fn swarm_events_round_trip_through_stream_event_json() {
        let ev = SwarmEvent::Dispatch {
            ts_ms: 1_700_000_000_000,
            request_id: "req-42".to_string(),
            correlation_id: Some("corr-abc".to_string()),
            parent_request_id: Some("req-root".to_string()),
            orchestrator: "Antigravity".to_string(),
            agent_name: Some("coder-1".to_string()),
            node: "colab".to_string(),
            backend: BackendKind::Remote,
            model: "Qwen3.8-27B-Coder390".to_string(),
            asked_model: "colab/Qwen3.8-27B-Coder390".to_string(),
            task_type: Some("fix".to_string()),
            peer_access: None,
            route_reason: Some("highest pass@1 on fix".to_string()),
            attempt: Some(1),
            prompt_preview: "Fix off-by-one in parser.rs".to_string(),
            system_preview: Some("You are a Rust expert.".to_string()),
            stream: true,
            trace_id: Some("trace-1".to_string()),
            span_id: Some("span-1".to_string()),
        };
        let wrapped = StreamEvent::Swarm { event: ev.clone() };
        let json = serde_json::to_string(&wrapped).expect("serialize");
        let parsed: StreamEvent = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(parsed, wrapped);
        assert_eq!(ev.correlation_id(), Some("corr-abc"));
    }

    #[test]
    fn ingest_request_normalizes_minimal_pulse_and_rewrites_peer_node() {
        let req: SwarmEventIngestRequest = serde_json::from_str(
            r#"{"orchestrator":"Claude Code","goal":"Refactor auth","active_task":"auth.rs"}"#,
        )
        .expect("parse pulse");
        let ev = req.into_event(12345, "fallback").expect("normalize");
        match ev {
            SwarmEvent::OrchestratorPulse {
                ts_ms,
                orchestrator,
                goal,
                status,
                active_task,
                ..
            } => {
                assert_eq!(ts_ms, 12345);
                assert_eq!(orchestrator, "Claude Code");
                assert_eq!(goal.as_deref(), Some("Refactor auth"));
                assert_eq!(status, "active");
                assert_eq!(active_task.as_deref(), Some("auth.rs"));
            }
            other => panic!("unexpected variant: {other:?}"),
        }

        let d_req: SwarmEventIngestRequest = serde_json::from_str(
            r#"{"kind":"dispatch","model":"gemma-4","prompt_preview":"hello"}"#,
        )
        .expect("parse dispatch");
        let d_ev = d_req
            .into_event(999, "auto-1")
            .expect("normalize")
            .with_peer_node("NYX");
        match d_ev {
            SwarmEvent::Dispatch {
                request_id, node, ..
            } => {
                assert_eq!(request_id, "auto-1");
                assert_eq!(node, "NYX");
            }
            other => panic!("unexpected variant: {other:?}"),
        }
    }

    #[test]
    fn truncate_utf8_respects_multibyte_boundaries() {
        let s = "hello ✨ world";
        let t = truncate_utf8(s, 7);
        assert!(t.is_ascii() || t.len() <= 7);
        assert_eq!(t, "hello ");
    }

    #[test]
    fn hero_subtitle_stays_on_report_status_across_hooks_and_crons_until_new_user_prompt() {
        let mut st = SwarmOrchestratorState::default();
        // 1. User sends initial prompt -> shown on Core.
        st.record_pulse_subtitle(100, Some("Build Task Orbs"), Some("Reasoning next step"), None);
        assert_eq!(st.hero_subtitle(), Some("Build Task Orbs"));

        // 2. Explicit report_status takes over on the Core.
        st.record_pulse_subtitle(
            200,
            Some("Build Task Orbs"),
            Some("Wiring curved Bezier Task Cards"),
            Some("Adding drag support"),
        );
        assert_eq!(st.hero_subtitle(), Some("Wiring curved Bezier Task Cards"));

        // 3. Same-turn tool hook + background cron wakeup + replayed old user prompt MUST NOT
        //    clobber report_status or snap back to the old prompt!
        st.record_pulse_subtitle(300, Some("Build Task Orbs"), Some("read_file"), Some("render.rs"));
        assert_eq!(st.hero_subtitle(), Some("Wiring curved Bezier Task Cards"));

        st.record_pulse_subtitle(
            350,
            Some("Log Scanner (5m)\nInspect Murmur logs (iteration 2)"),
            Some("Reasoning next step"),
            None,
        );
        assert_eq!(st.hero_subtitle(), Some("Wiring curved Bezier Task Cards"));

        st.record_pulse_subtitle(380, Some("Build Task Orbs"), Some("edit_file"), Some("graph.rs"));
        assert_eq!(st.hero_subtitle(), Some("Wiring curved Bezier Task Cards"));

        // 4. A genuinely NEW user prompt from the user replaces the old turn's report_status!
        st.record_pulse_subtitle(
            450,
            Some("Now add vendor subagents to Traces"),
            Some("Reasoning next step"),
            None,
        );
        assert_eq!(st.hero_subtitle(), Some("Now add vendor subagents to Traces"));

        // 5. Next report_status for the new turn takes over cleanly.
        st.record_pulse_subtitle(
            500,
            Some("Now add vendor subagents to Traces"),
            Some("Persisting hook subagent spans"),
            None,
        );
        assert_eq!(st.hero_subtitle(), Some("Persisting hook subagent spans"));
    }
}
