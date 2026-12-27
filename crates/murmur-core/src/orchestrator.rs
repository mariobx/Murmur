#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Orchestrator execution mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrchestratorMode {
    /// No orchestration.
    #[default]
    #[serde(alias = "Off")]
    Off,
    /// Full orchestration.
    #[serde(alias = "Orchestrate")]
    Orchestrate,
    /// Triage only.
    #[serde(alias = "Triage")]
    Triage,
}

impl OrchestratorMode {
    /// Returns the snake_case representation.
    pub fn as_str(self) -> &'static str {
        match self {
            OrchestratorMode::Off => "off",
            OrchestratorMode::Orchestrate => "orchestrate",
            OrchestratorMode::Triage => "triage",
        }
    }

    /// Parses a mode from a case-insensitive string.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" => Some(OrchestratorMode::Off),
            "orchestrate" => Some(OrchestratorMode::Orchestrate),
            "triage" => Some(OrchestratorMode::Triage),
            _ => None,
        }
    }
}

/// Routing scope for orchestration.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoutingScope {
    /// Local only.
    #[default]
    #[serde(alias = "LocalOnly", alias = "local")]
    LocalOnly,
    /// All nodes.
    #[serde(alias = "All", alias = "hybrid")]
    All,
    /// Cloud only.
    #[serde(alias = "CloudOnly", alias = "cloud")]
    CloudOnly,
}

impl RoutingScope {
    /// Returns the snake_case representation.
    pub fn as_str(self) -> &'static str {
        match self {
            RoutingScope::LocalOnly => "local_only",
            RoutingScope::All => "all",
            RoutingScope::CloudOnly => "cloud_only",
        }
    }

    /// Parses a routing scope from a variety of accepted spellings.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "local" | "local_only" => Some(RoutingScope::LocalOnly),
            "all" | "hybrid" => Some(RoutingScope::All),
            "cloud" | "cloud_only" => Some(RoutingScope::CloudOnly),
            _ => None,
        }
    }
}

/// Kinds of tasks the orchestrator can route.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskKind {
    /// Code generation.
    #[default]
    #[serde(alias = "Code")]
    Code,
    /// Bug fix.
    #[serde(alias = "Fix")]
    Fix,
    /// Testing.
    #[serde(alias = "Test")]
    Test,
    /// Markdown documentation.
    #[serde(alias = "Markdown")]
    Markdown,
    /// Architecture.
    #[serde(alias = "Architecture")]
    Architecture,
    /// Security.
    #[serde(alias = "Security")]
    Security,
}

impl TaskKind {
    /// All task kinds.
    pub const ALL: [TaskKind; 6] = [
        TaskKind::Code,
        TaskKind::Fix,
        TaskKind::Test,
        TaskKind::Markdown,
        TaskKind::Architecture,
        TaskKind::Security,
    ];

    /// Returns the snake_case representation.
    pub fn as_str(self) -> &'static str {
        match self {
            TaskKind::Code => "code",
            TaskKind::Fix => "fix",
            TaskKind::Test => "test",
            TaskKind::Markdown => "markdown",
            TaskKind::Architecture => "architecture",
            TaskKind::Security => "security",
        }
    }

    /// Parses a task kind from a snake_case string.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "code" => Some(TaskKind::Code),
            "fix" => Some(TaskKind::Fix),
            "test" => Some(TaskKind::Test),
            "markdown" => Some(TaskKind::Markdown),
            "architecture" => Some(TaskKind::Architecture),
            "security" => Some(TaskKind::Security),
            _ => None,
        }
    }
}

/// Workspace-level orchestrator policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkspacePolicy {
    /// Canonical repo root path or `"global"`.
    pub scope_key: String,
    /// Orchestrator mode.
    pub mode: OrchestratorMode,
    /// Whether orchestration runs silently.
    pub silent: bool,
    /// Routing scope.
    pub routing_scope: RoutingScope,
    /// Whether to stop on gate failure.
    pub stop_gate: bool,
    /// Gate command.
    pub gate_cmd: String,
    /// Last updated epoch milliseconds.
    pub updated_at_ms: i64,
}

impl Default for WorkspacePolicy {
    fn default() -> Self {
        WorkspacePolicy {
            scope_key: "global".to_string(),
            mode: OrchestratorMode::Off,
            silent: false,
            routing_scope: RoutingScope::LocalOnly,
            stop_gate: false,
            gate_cmd: String::new(),
            updated_at_ms: 0,
        }
    }
}

/// Model capability prior used for routing.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelCapabilityPrior {
    /// Canonical model key.
    pub model_key: String,
    /// Aliases for the model.
    pub aliases: Vec<String>,
    /// Capability scores keyed by task kind.
    pub scores: BTreeMap<String, f64>,
    /// Whether to prefer no-thinking mode.
    pub prefer_no_think: bool,
    /// Free-form notes.
    pub notes: String,
    /// Source of the prior.
    pub source: String,
    /// Last updated epoch milliseconds.
    pub updated_at_ms: i64,
}

impl ModelCapabilityPrior {
    /// Returns the capability score for a task kind, clamped to `[0.0, 1.0]`.
    pub fn score_for(&self, task: TaskKind) -> f64 {
        self.scores
            .get(task.as_str())
            .copied()
            .unwrap_or(0.55)
            .clamp(0.0, 1.0)
    }
}

/// A single route candidate considered during routing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RouteCandidate {
    /// Route node identifier.
    pub node: String,
    /// Model identifier.
    pub model: String,
    /// The model that was actually asked.
    pub asked_model: String,
    /// Whether the node is a cloud node.
    pub is_cloud: bool,
    /// Whether the node is ephemeral.
    pub ephemeral: bool,
    /// Whether the model is currently loaded.
    pub loaded: bool,
    /// Prior capability score.
    pub prior_score: f64,
    /// Empirical score, if available.
    pub empirical_score: Option<f64>,
    /// Blended score.
    pub blended_score: f64,
    /// First-attempt pass rate, if available.
    pub first_try_pass_rate: Option<f64>,
    /// Final pass rate, if available.
    pub final_pass_rate: Option<f64>,
    /// Number of runs observed.
    pub runs: usize,
    /// Whether to prefer no-thinking mode.
    pub prefer_no_think: bool,
    /// Average tokens per second, if available.
    pub avg_tok_s: Option<f64>,
    /// Human-readable route reason.
    pub route_reason: String,
}

/// The full routing recommendation response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RouteRecommendationResponse {
    /// The task type being routed.
    pub task_type: TaskKind,
    /// The routing scope applied.
    pub routing_scope: RoutingScope,
    /// The recommended candidate, if any.
    pub recommended: Option<RouteCandidate>,
    /// All candidates considered.
    pub candidates: Vec<RouteCandidate>,
    /// Models that have no profile.
    pub unprofiled_models: Vec<String>,
}

/// File editing strategy for `orchestrate_file`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrchestrateEditMode {
    /// Rewrite the complete target file (default).
    #[default]
    #[serde(alias = "Full")]
    Full,
    /// Emit compact `<<<<<<< SEARCH ... ======= ... >>>>>>> REPLACE` patch blocks applied to an existing file.
    #[serde(alias = "Patch", alias = "search_replace", alias = "diff")]
    Patch,
}

fn default_true() -> bool {
    true
}

/// Request to orchestrate a single file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OrchestrateFileRequest {
    /// Workspace path.
    pub workspace: String,
    /// Use `workspace` as given instead of the top of its git repository (default false).
    pub exact_workspace: bool,
    /// Target path.
    pub target: String,
    /// Specification.
    pub spec: String,
    /// Task type.
    pub task_type: TaskKind,
    /// Routing scope override.
    pub routing_scope: Option<RoutingScope>,
    /// Node override.
    pub node: Option<String>,
    /// Model override.
    pub model: Option<String>,
    /// API sources to use.
    pub api_from: Vec<String>,
    /// Context files.
    pub context_files: Vec<String>,
    /// Optional non-fatal formatter/auto-fixer command run after write and before `verify_cmd`.
    #[serde(alias = "auto_format_cmd", alias = "pre_verify_cmd")]
    pub post_write_cmd: Option<String>,
    /// Auto-detect and run safe formatter (`ruff check --fix` for `.py`, `rustfmt` for `.rs`) before `verify_cmd`.
    pub auto_format: bool,
    /// Verification command override.
    pub verify_cmd: Option<String>,
    /// Time limit for `verify_cmd` in seconds (clamped 1..=1800, default 120).
    pub verify_timeout_secs: Option<u64>,
    /// Fail verification if `cargo test`/`pytest` exits 0 with 0 matched tests (default false).
    pub require_nonzero_tests: bool,
    /// Retry count.
    pub retries: Option<u32>,
    /// Whether to disable thinking.
    pub no_think: Option<bool>,
    /// Whether this is a markdown task.
    pub markdown: bool,
    /// Maximum tokens.
    pub max_tokens: Option<u64>,
    /// Orchestrator override.
    pub orchestrator: Option<String>,
    /// Session identifier.
    pub session_id: Option<String>,
    /// Agent name.
    pub agent_name: Option<String>,
    /// Parent request identifier.
    pub parent_request_id: Option<String>,
    /// When true, spawn asynchronously and return a `job_id` immediately for `orchestrate_jobs`.
    pub background: bool,
    /// Optional per-attempt timeout in seconds (clamped 15..=600, default 150).
    pub timeout_secs: Option<u64>,
    /// File editing mode (`"full"` default or `"patch"` for surgical SEARCH/REPLACE blocks).
    #[serde(alias = "mode")]
    pub edit_mode: OrchestrateEditMode,
    /// Allow shrinking an existing >100-line file by >60% (disables destructive stub-overwrite guard).
    pub allow_shrink: bool,
    /// If all attempts fail, restore the target file, or remove it if this job created it (default true).
    #[serde(default = "default_true", alias = "rollback_on_verify_fail")]
    pub rollback_on_fail: bool,
    /// Optional 1-indexed inclusive `[start_line, end_line]` slice edit window on an existing file.
    pub target_lines: Option<[usize; 2]>,
}

impl Default for OrchestrateFileRequest {
    fn default() -> Self {
        Self {
            workspace: String::new(),
            exact_workspace: false,
            target: String::new(),
            spec: String::new(),
            task_type: TaskKind::default(),
            routing_scope: None,
            node: None,
            model: None,
            api_from: Vec::new(),
            context_files: Vec::new(),
            post_write_cmd: None,
            auto_format: false,
            verify_cmd: None,
            verify_timeout_secs: None,
            require_nonzero_tests: false,
            retries: None,
            no_think: None,
            markdown: false,
            max_tokens: None,
            orchestrator: None,
            session_id: None,
            agent_name: None,
            parent_request_id: None,
            background: false,
            timeout_secs: None,
            edit_mode: OrchestrateEditMode::Full,
            allow_shrink: false,
            rollback_on_fail: true,
            target_lines: None,
        }
    }
}

/// Summary of a single orchestration attempt.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OrchestrateAttemptSummary {
    /// Attempt number.
    pub attempt: u32,
    /// Node used.
    pub node: String,
    /// Model used.
    pub model: String,
    /// Whether the attempt succeeded.
    pub ok: bool,
    /// Whether verification passed.
    pub verify_passed: bool,
    /// Elapsed milliseconds.
    pub elapsed_ms: u64,
    /// Prompt tokens.
    pub prompt_tokens: u64,
    /// Completion tokens.
    pub completion_tokens: u64,
    /// Effective tokens per second.
    pub effective_tok_s: f64,
    /// Error message, if any.
    pub error: Option<String>,
}

/// Response from orchestrating a single file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OrchestrateFileResponse {
    /// Whether the overall operation succeeded.
    pub ok: bool,
    /// Target path.
    pub target: String,
    /// Node used.
    pub node: String,
    /// Model used.
    pub model: String,
    /// Number of attempts.
    pub attempts: u32,
    /// Whether the first attempt passed.
    pub attempt_1_pass: bool,
    /// Whether the final attempt passed.
    pub final_pass: bool,
    /// Lines written.
    pub lines_written: usize,
    /// Elapsed milliseconds.
    pub elapsed_ms: u64,
    /// Effective tokens per second.
    pub effective_tok_s: f64,
    /// Verification output.
    pub verify_output: String,
    /// Error message, if any.
    pub error: Option<String>,
    /// True when all attempts failed and the target file was restored, or removed if it was new.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub rolled_back: bool,
    /// Attempt history.
    pub history: Vec<OrchestrateAttemptSummary>,
}

/// Request to orchestrate a batch of files.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OrchestrateBatchRequest {
    /// Workspace path.
    pub workspace: String,
    /// Use `workspace` as given, for `batch_verify_cmd` and for tasks that inherit it.
    pub exact_workspace: bool,
    /// Tasks to orchestrate.
    pub tasks: Vec<OrchestrateFileRequest>,
    /// Maximum parallelism.
    pub max_parallel: Option<usize>,
    /// When true, spawn all tasks asynchronously and return `job_ids` immediately.
    pub background: bool,
    /// Optional verification command executed ONCE after all parallel tasks finish.
    pub batch_verify_cmd: Option<String>,
    /// Time limit for `batch_verify_cmd` in seconds (clamped 1..=1800, default 120).
    pub batch_verify_timeout_secs: Option<u64>,
    /// Optional compact response flag (omits verbose per-task history & verify logs).
    pub compact: Option<bool>,
}

/// Lifecycle status of an asynchronous orchestration job.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrchestrateJobStatus {
    /// Job is actively executing (routing, generating, or verifying).
    #[default]
    Running,
    /// Job finished and verification passed.
    Completed,
    /// Job finished with an error or failed verification.
    Failed,
    /// Job was cancelled before finishing.
    Cancelled,
}

impl OrchestrateJobStatus {
    /// Returns true once the job is no longer running.
    pub fn is_terminal(self) -> bool {
        !matches!(self, OrchestrateJobStatus::Running)
    }
}

/// Compact live snapshot or terminal result of one background orchestration job.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OrchestrateJobProgress {
    /// Unique job identifier (e.g. `"job-1"`).
    pub job_id: String,
    /// Current lifecycle status.
    pub status: OrchestrateJobStatus,
    /// Target workspace file path.
    pub target: String,
    /// Optional agent label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_name: Option<String>,
    /// Current or final node name.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub node: String,
    /// Current or final model ID.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub model: String,
    /// Current attempt number (1-indexed once started).
    pub attempt: u32,
    /// Current phase (`"queued"`, `"routing"`, `"streaming"`, `"verifying"`, `"done"`, `"failed"`, `"cancelled"`).
    pub phase: String,
    /// Elapsed wall-clock milliseconds since spawn.
    pub elapsed_ms: u64,
    /// Effective completion throughput in tokens/sec once terminal.
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub effective_tok_s: f64,
    /// Lines written when completed.
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub lines_written: usize,
    /// Non-thinking output characters streamed in the active attempt.
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub content_chars: usize,
    /// Reasoning characters streamed in the active attempt.
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub reasoning_chars: usize,
    /// Full orchestration response once terminal (omitted when `compact=true` or while running).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<OrchestrateFileResponse>,
    /// Concise error message if failed or cancelled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

fn is_zero_usize(v: &usize) -> bool {
    *v == 0
}

fn is_zero_f64(v: &f64) -> bool {
    *v == 0.0
}

/// Response returned by `orchestrate_jobs` (`wait`, `status`, `cancel`, `list`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OrchestrateJobsResponse {
    /// True when the query/action itself succeeded (for `wait`, false only if no jobs matched).
    pub ok: bool,
    /// Count of jobs in `completed` status.
    pub completed_count: usize,
    /// Count of jobs still `running`.
    pub running_count: usize,
    /// Count of jobs in `failed` status.
    pub failed_count: usize,
    /// Count of jobs in `cancelled` status.
    pub cancelled_count: usize,
    /// True when `wait` returned because `timeout_secs` elapsed before completion condition was met.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub timed_out: bool,
    /// Watched or listed jobs with live progress or final results.
    pub jobs: Vec<OrchestrateJobProgress>,
}

/// Immediate handle returned when `orchestrate_file` or `orchestrate_batch` is invoked with `background: true`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OrchestrateSpawnResponse {
    /// Always true when spawned.
    pub ok: bool,
    /// Always true for async spawn replies.
    pub background: bool,
    /// Single spawned job ID (set for `orchestrate_file`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
    /// All spawned job IDs.
    pub job_ids: Vec<String>,
    /// Target path (set for single-file spawn).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// Number of spawned jobs.
    pub count: usize,
    /// Short agent instruction for awaiting completion without polling.
    pub hint: String,
}

/// Response from orchestrating a batch of files.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OrchestrateBatchResponse {
    /// Whether the overall operation succeeded.
    pub ok: bool,
    /// Number of passed tasks.
    pub passed: usize,
    /// Number of failed tasks.
    pub failed: usize,
    /// Per-task results.
    pub results: Vec<OrchestrateFileResponse>,
    /// Result of optional `batch_verify_cmd` run once after all tasks finished.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_verify_passed: Option<bool>,
    /// Output from optional `batch_verify_cmd`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub batch_verify_output: String,
}

/// Request to update orchestrator mode.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OrchestratorModeUpdateRequest {
    /// Workspace override.
    pub workspace: Option<String>,
    /// Mode override.
    pub mode: Option<OrchestratorMode>,
    /// Silent override.
    pub silent: Option<bool>,
    /// Routing scope override.
    pub routing_scope: Option<RoutingScope>,
    /// Stop gate override.
    pub stop_gate: Option<bool>,
    /// Gate command override.
    pub gate_cmd: Option<String>,
}

/// Response after updating orchestrator mode.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OrchestratorModeResponse {
    /// The resulting policy.
    pub policy: WorkspacePolicy,
    /// All policies.
    pub all_policies: Vec<WorkspacePolicy>,
}

/// Request to set a model capability profile.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProfileSetRequest {
    /// Canonical model key.
    pub model_key: String,
    /// Aliases for the model.
    pub aliases: Vec<String>,
    /// Capability scores.
    pub scores: BTreeMap<String, f64>,
    /// Whether to prefer no-thinking mode.
    pub prefer_no_think: Option<bool>,
    /// Free-form notes.
    pub notes: Option<String>,
    /// Source of the profile.
    pub source: Option<String>,
}

/// Supported harness kinds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum HarnessKind {
    /// Antigravity harness.
    #[default]
    Antigravity,
    /// Claude Code harness.
    ClaudeCode,
    /// Moonshot Kimi Code CLI harness.
    KimiCli,
    /// Codex harness.
    Codex,
    /// Cursor harness.
    Cursor,
    /// Hermes harness.
    Hermes,
}

impl HarnessKind {
    /// All harness kinds.
    pub const ALL: [HarnessKind; 6] = [
        HarnessKind::Antigravity,
        HarnessKind::ClaudeCode,
        HarnessKind::KimiCli,
        HarnessKind::Codex,
        HarnessKind::Cursor,
        HarnessKind::Hermes,
    ];

    /// Returns the snake_case representation.
    pub fn as_str(self) -> &'static str {
        match self {
            HarnessKind::Antigravity => "antigravity",
            HarnessKind::ClaudeCode => "claude_code",
            HarnessKind::KimiCli => "kimi_cli",
            HarnessKind::Codex => "codex",
            HarnessKind::Cursor => "cursor",
            HarnessKind::Hermes => "hermes",
        }
    }

    /// Returns a human-readable display name.
    pub fn display_name(self) -> &'static str {
        match self {
            HarnessKind::Antigravity => "Antigravity",
            HarnessKind::ClaudeCode => "Claude Code",
            HarnessKind::KimiCli => "Kimi Code CLI",
            HarnessKind::Codex => "Codex",
            HarnessKind::Cursor => "Cursor",
            HarnessKind::Hermes => "Hermes",
        }
    }

    /// Parses a harness kind from a snake_case string.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "antigravity" => Some(HarnessKind::Antigravity),
            "claude_code" | "claudecode" | "claude-code" => Some(HarnessKind::ClaudeCode),
            "kimi" | "kimi_cli" | "kimi_code" => Some(HarnessKind::KimiCli),
            "codex" => Some(HarnessKind::Codex),
            "cursor" => Some(HarnessKind::Cursor),
            "hermes" => Some(HarnessKind::Hermes),
            _ => None,
        }
    }
}

/// Status of a harness.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HarnessStatus {
    /// Harness kind.
    pub kind: HarnessKind,
    /// Human-readable display name.
    pub display_name: String,
    /// Whether the harness binary/app is actually installed on this machine.
    #[serde(default)]
    pub installed: bool,
    /// Whether the harness or its config folder was detected.
    pub detected: bool,
    /// Whether MCP is configured.
    pub mcp_configured: bool,
    /// Whether hooks are configured.
    pub hooks_configured: bool,
    /// Configuration path.
    pub config_path: String,
    /// Additional detail.
    pub detail: String,
}

/// Request to connect a harness.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HarnessConnectRequest {
    /// Harness to connect.
    pub harness: HarnessKind,
    /// Whether to enable hooks.
    pub enable_hooks: bool,
    /// Whether to retire the legacy local orchestrator.
    pub retire_legacy_local_orch: bool,
}

/// Response after connecting a harness.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HarnessConnectResponse {
    /// Whether the operation succeeded.
    pub ok: bool,
    /// Connected harness.
    pub harness: HarnessKind,
    /// Human-readable message.
    pub message: String,
    /// Files updated.
    pub files_updated: Vec<String>,
}

/// Supported subscription bridge kinds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SubscriptionBridgeKind {
    /// Claude CLI bridge.
    #[default]
    ClaudeCli,
    /// Codex CLI bridge.
    CodexCli,
    /// One-shot local Antigravity CLI worker.
    AntigravityCli,
}

impl SubscriptionBridgeKind {
    /// Returns the snake_case representation.
    pub fn as_str(self) -> &'static str {
        match self {
            SubscriptionBridgeKind::ClaudeCli => "claude_cli",
            SubscriptionBridgeKind::CodexCli => "codex_cli",
            SubscriptionBridgeKind::AntigravityCli => "antigravity_cli",
        }
    }

    /// Returns a human-readable display name.
    pub fn display_name(self) -> &'static str {
        match self {
            SubscriptionBridgeKind::ClaudeCli => "Claude CLI",
            SubscriptionBridgeKind::CodexCli => "Codex CLI",
            SubscriptionBridgeKind::AntigravityCli => "Antigravity CLI",
        }
    }

    /// Returns the node name for the bridge.
    pub fn node_name(self) -> &'static str {
        match self {
            SubscriptionBridgeKind::ClaudeCli => "claude-cli",
            SubscriptionBridgeKind::CodexCli => "codex-cli",
            SubscriptionBridgeKind::AntigravityCli => "antigravity-cli",
        }
    }

    /// Returns the install URL for the bridge.
    pub fn install_url(self) -> &'static str {
        match self {
            SubscriptionBridgeKind::ClaudeCli => {
                "https://docs.anthropic.com/en/docs/claude-code/overview"
            }
            SubscriptionBridgeKind::CodexCli => "https://github.com/openai/codex",
            SubscriptionBridgeKind::AntigravityCli => "https://antigravity.google/download",
        }
    }
}

/// Status of a subscription bridge.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubscriptionBridgeStatus {
    /// Bridge kind.
    pub kind: SubscriptionBridgeKind,
    /// Human-readable display name.
    pub display_name: String,
    /// Node name.
    pub node_name: String,
    /// Binary path, if known.
    pub binary_path: Option<String>,
    /// Whether installed.
    pub installed: bool,
    /// Whether logged in.
    pub logged_in: bool,
    /// Account hint, if available.
    pub account_hint: Option<String>,
    /// Default models.
    pub default_models: Vec<String>,
    /// Install URL.
    pub install_url: String,
    /// Login command.
    pub login_command: String,
}

/// Strips leading provider/node prefixes and quant tags from a raw model key,
/// returning the lowercased core model name.
pub fn canonical_model_key(raw: &str) -> String {
    let mut s = raw.trim().to_ascii_lowercase();
    for tag in [":batch", ":tee", ":free"] {
        if let Some(idx) = s.find(tag) {
            s.truncate(idx);
        }
    }
    if let Some((_, tail)) = s.rsplit_once('/')
        && !tail.trim().is_empty()
    {
        return tail.trim().to_string();
    }
    s.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_orchestrator_mode_as_str_and_parse() {
        assert_eq!(OrchestratorMode::Off.as_str(), "off");
        assert_eq!(OrchestratorMode::Orchestrate.as_str(), "orchestrate");
        assert_eq!(OrchestratorMode::Triage.as_str(), "triage");

        assert_eq!(OrchestratorMode::parse("off"), Some(OrchestratorMode::Off));
        assert_eq!(
            OrchestratorMode::parse("ORCHESTRATE"),
            Some(OrchestratorMode::Orchestrate)
        );
        assert_eq!(OrchestratorMode::parse(" Triage "), Some(OrchestratorMode::Triage));
        assert_eq!(OrchestratorMode::parse("bogus"), None);
    }

    #[test]
    fn test_routing_scope_as_str_and_parse() {
        assert_eq!(RoutingScope::LocalOnly.as_str(), "local_only");
        assert_eq!(RoutingScope::All.as_str(), "all");
        assert_eq!(RoutingScope::CloudOnly.as_str(), "cloud_only");

        assert_eq!(RoutingScope::parse("local"), Some(RoutingScope::LocalOnly));
        assert_eq!(
            RoutingScope::parse("local_only"),
            Some(RoutingScope::LocalOnly)
        );
        assert_eq!(
            RoutingScope::parse("local-only"),
            Some(RoutingScope::LocalOnly)
        );
        assert_eq!(RoutingScope::parse("all"), Some(RoutingScope::All));
        assert_eq!(RoutingScope::parse("hybrid"), Some(RoutingScope::All));
        assert_eq!(RoutingScope::parse("cloud"), Some(RoutingScope::CloudOnly));
        assert_eq!(
            RoutingScope::parse("cloud_only"),
            Some(RoutingScope::CloudOnly)
        );
        assert_eq!(
            RoutingScope::parse("cloud-only"),
            Some(RoutingScope::CloudOnly)
        );
        assert_eq!(RoutingScope::parse("bogus"), None);
    }

    #[test]
    fn test_task_kind_as_str_and_parse() {
        assert_eq!(TaskKind::Code.as_str(), "code");
        assert_eq!(TaskKind::Fix.as_str(), "fix");
        assert_eq!(TaskKind::Test.as_str(), "test");
        assert_eq!(TaskKind::Markdown.as_str(), "markdown");
        assert_eq!(TaskKind::Architecture.as_str(), "architecture");
        assert_eq!(TaskKind::Security.as_str(), "security");

        assert_eq!(TaskKind::ALL.len(), 6);

        assert_eq!(TaskKind::parse("code"), Some(TaskKind::Code));
        assert_eq!(TaskKind::parse("FIX"), Some(TaskKind::Fix));
        assert_eq!(TaskKind::parse("test"), Some(TaskKind::Test));
        assert_eq!(TaskKind::parse("markdown"), Some(TaskKind::Markdown));
        assert_eq!(
            TaskKind::parse("architecture"),
            Some(TaskKind::Architecture)
        );
        assert_eq!(TaskKind::parse("security"), Some(TaskKind::Security));
        assert_eq!(TaskKind::parse("bogus"), None);
    }

    #[test]
    fn test_workspace_policy_defaults() {
        let policy = WorkspacePolicy::default();
        assert_eq!(policy.scope_key, "global");
        assert_eq!(policy.mode, OrchestratorMode::Off);
        assert!(!policy.silent);
        assert_eq!(policy.routing_scope, RoutingScope::LocalOnly);
        assert!(!policy.stop_gate);
        assert_eq!(policy.gate_cmd, "");
        assert_eq!(policy.updated_at_ms, 0);
    }

    #[test]
    fn test_workspace_policy_serde_roundtrip() {
        let policy = WorkspacePolicy {
            scope_key: "/repo".to_string(),
            mode: OrchestratorMode::Orchestrate,
            silent: true,
            routing_scope: RoutingScope::CloudOnly,
            stop_gate: true,
            gate_cmd: "make test".to_string(),
            updated_at_ms: 1234,
        };
        let json = serde_json::to_string(&policy).unwrap();
        let back: WorkspacePolicy = serde_json::from_str(&json).unwrap();
        assert_eq!(policy, back);
    }

    #[test]
    fn test_workspace_policy_serde_partial() {
        let back: WorkspacePolicy = serde_json::from_str("{}").unwrap();
        assert_eq!(back, WorkspacePolicy::default());
    }

    #[test]
    fn test_model_capability_prior_defaults() {
        let prior = ModelCapabilityPrior::default();
        assert_eq!(prior.model_key, "");
        assert!(prior.aliases.is_empty());
        assert!(prior.scores.is_empty());
        assert!(!prior.prefer_no_think);
        assert_eq!(prior.notes, "");
        assert_eq!(prior.source, "");
        assert_eq!(prior.updated_at_ms, 0);
    }

    #[test]
    fn test_model_capability_prior_score_for() {
        let mut scores = BTreeMap::new();
        scores.insert("code".to_string(), 0.9);
        scores.insert("fix".to_string(), 0.4);
        let prior = ModelCapabilityPrior {
            model_key: "m".to_string(),
            aliases: vec!["a".to_string()],
            scores,
            prefer_no_think: true,
            notes: "n".to_string(),
            source: "test".to_string(),
            updated_at_ms: 42,
        };
        assert!((prior.score_for(TaskKind::Code) - 0.9).abs() < 1e-6);
        assert!((prior.score_for(TaskKind::Fix) - 0.4).abs() < 1e-6);
        assert!((prior.score_for(TaskKind::Security) - 0.55).abs() < 1e-6);
    }

    #[test]
    fn test_canonical_model_key_strips_prefixes_and_tags() {
        assert_eq!(
            canonical_model_key("nous/qwen/qwen4-35b-a3b:tee"),
            "qwen4-35b-a3b"
        );
        assert_eq!(
            canonical_model_key("colab/Qwen3.8-27B-Coder390"),
            "qwen3.8-27b-coder390"
        );
        assert_eq!(
            canonical_model_key("NYX/gemma-4-12B-agentic-v2"),
            "gemma-4-12b-agentic-v2"
        );
    }

    #[test]
    fn test_harness_kind_kimi_cli() {
        assert_eq!(HarnessKind::ALL.len(), 6);
        assert_eq!(HarnessKind::KimiCli.as_str(), "kimi_cli");
        assert_eq!(HarnessKind::KimiCli.display_name(), "Kimi Code CLI");
        assert_eq!(HarnessKind::parse("kimi-cli"), Some(HarnessKind::KimiCli));
        assert_eq!(HarnessKind::parse("kimi"), Some(HarnessKind::KimiCli));
        assert_eq!(HarnessKind::parse("kimi_code"), Some(HarnessKind::KimiCli));
    }
}
