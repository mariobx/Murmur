use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use murmur_core::orchestrator::{
    HarnessConnectRequest, HarnessConnectResponse, HarnessKind, HarnessStatus,
    ModelCapabilityPrior, OrchestrateBatchRequest, OrchestrateBatchResponse,
    OrchestrateFileRequest, OrchestrateFileResponse, OrchestratorMode, OrchestratorModeResponse,
    OrchestratorModeUpdateRequest, ProfileSetRequest, RouteCandidate,
    RouteRecommendationResponse, RoutingScope, TaskKind,
};
use reqwest::Client;

/// Default daemon base URL when neither `--url` nor `MURMUR_URL` is set.
pub const DEFAULT_DAEMON_URL: &str = "http://127.0.0.1:11435";

/// Top-level parsed CLI invocation.
#[derive(Debug, Clone, PartialEq)]
pub struct CliArgs {
    /// Optional `--url` override for the daemon base URL.
    pub base_url: Option<String>,
    /// Subcommand to execute.
    pub command: CliCommand,
}

/// Supported native `murmur` CLI subcommands.
#[derive(Debug, Clone, PartialEq)]
pub enum CliCommand {
    Discover(DiscoverArgs),
    Route(RouteArgs),
    Mode(ModeArgs),
    Run(RunArgs),
    Batch(BatchArgs),
    Profile(ProfileCommand),
    Connect(ConnectArgs),
    Task(TaskCommand),
}

/// Subcommands under `murmur task`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskCommand {
    List { json: bool },
    Add(Box<TaskAddArgs>),
    Action { id: String, action: String, json: bool },
    Remove { id: String, json: bool },
    PauseAll { paused: bool, json: bool },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TaskAddArgs {
    pub name: String,
    pub cron_expr: Option<String>,
    pub check_cmd: Option<String>,
    pub command: Option<String>,
    pub prompt: Option<String>,
    pub model: Option<String>,
    pub workspace: Option<String>,
    pub trigger_kind: Option<String>,
    pub action_kind: Option<String>,
    pub target_file: Option<String>,
    pub timeout_secs: Option<u64>,
    pub json: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiscoverArgs {
    pub task_type: Option<TaskKind>,
    pub scope: Option<RoutingScope>,
    pub json: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RouteArgs {
    pub task_type: Option<TaskKind>,
    pub scope: Option<RoutingScope>,
    pub node: Option<String>,
    pub model: Option<String>,
    pub json: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModeArgs {
    pub action: ModeAction,
    pub workspace: Option<String>,
    pub silent: Option<bool>,
    pub routing_scope: Option<RoutingScope>,
    pub stop_gate: Option<bool>,
    pub gate_cmd: Option<String>,
    pub json: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModeAction {
    Status,
    Orchestrate,
    Triage,
    Off,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunArgs {
    pub target: String,
    pub spec: String,
    pub workspace: Option<PathBuf>,
    pub task_type: TaskKind,
    pub routing_scope: Option<RoutingScope>,
    pub node: Option<String>,
    pub model: Option<String>,
    pub api_from: Vec<String>,
    pub context_files: Vec<String>,
    pub verify_cmd: Option<String>,
    pub retries: Option<u32>,
    pub no_think: Option<bool>,
    pub markdown: bool,
    pub max_tokens: Option<u64>,
    pub json: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchArgs {
    pub manifest: PathBuf,
    pub workspace: Option<PathBuf>,
    pub max_parallel: Option<usize>,
    pub json: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ProfileCommand {
    List { json: bool },
    Set(ProfileSetArgs),
    Remove { model_key: String, json: bool },
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProfileSetArgs {
    pub model_key: String,
    pub aliases: Vec<String>,
    pub scores: BTreeMap<String, f64>,
    pub prefer_no_think: Option<bool>,
    pub notes: Option<String>,
    pub source: Option<String>,
    pub json: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectArgs {
    pub action: ConnectAction,
    pub enable_hooks: bool,
    pub retire_legacy: bool,
    pub json: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectAction {
    List,
    Harness(HarnessKind),
}

fn is_subcommand(s: &str) -> bool {
    matches!(
        s,
        "discover" | "route" | "mode" | "run" | "batch" | "profile" | "connect" | "task"
    )
}

fn take_value<'a>(args: &'a [String], i: &mut usize, flag: &str) -> Result<&'a str, String> {
    if let Some(rest) = args[*i].strip_prefix(&format!("{flag}=")) {
        return Ok(rest);
    }
    *i += 1;
    args.get(*i)
        .map(String::as_str)
        .ok_or_else(|| format!("missing value for {flag}"))
}

fn parse_task_kind(raw: &str) -> Result<TaskKind, String> {
    TaskKind::parse(raw).ok_or_else(|| {
        format!(
            "invalid --task-type '{raw}' (expected code|fix|test|markdown|architecture|security)"
        )
    })
}

fn parse_scope(raw: &str) -> Result<RoutingScope, String> {
    RoutingScope::parse(raw)
        .ok_or_else(|| format!("invalid --scope '{raw}' (expected local|all|cloud)"))
}

fn parse_score(flag: &str, raw: &str) -> Result<f64, String> {
    let val: f64 = raw
        .parse()
        .map_err(|_| format!("invalid score for {flag}: '{raw}'"))?;
    if !(0.0..=1.0).contains(&val) {
        return Err(format!("score for {flag} must be between 0.0 and 1.0"));
    }
    Ok(val)
}

/// Parses CLI arguments starting from `argv[1..]`.
///
/// Returns `None` when the invocation does not target a CLI subcommand so the
/// caller falls through to opening the GUI window unchanged.
pub fn parse_cli(raw_args: &[String]) -> Option<Result<CliArgs, String>> {
    let mut base_url: Option<String> = None;
    let mut cmd_idx: Option<usize> = None;
    let mut i = 0;

    while i < raw_args.len() {
        let arg = raw_args[i].as_str();
        if arg == "--url" {
            if i + 1 < raw_args.len() {
                base_url = Some(raw_args[i + 1].clone());
                i += 2;
                continue;
            }
            return Some(Err("missing value for --url".to_string()));
        } else if let Some(rest) = arg.strip_prefix("--url=") {
            base_url = Some(rest.to_string());
            i += 1;
            continue;
        } else if !arg.starts_with('-') {
            if is_subcommand(arg) {
                cmd_idx = Some(i);
            }
            break;
        }
        i += 1;
    }

    let start = cmd_idx?;
    let sub = raw_args[start].as_str();
    let rest = &raw_args[start + 1..];

    let parsed = match sub {
        "discover" => parse_discover(rest, &mut base_url).map(CliCommand::Discover),
        "route" => parse_route(rest, &mut base_url).map(CliCommand::Route),
        "mode" => parse_mode(rest, &mut base_url).map(CliCommand::Mode),
        "run" => parse_run(rest, &mut base_url).map(CliCommand::Run),
        "batch" => parse_batch(rest, &mut base_url).map(CliCommand::Batch),
        "profile" => parse_profile(rest, &mut base_url).map(CliCommand::Profile),
        "connect" => parse_connect(rest, &mut base_url).map(CliCommand::Connect),
        "task" => parse_task(rest, &mut base_url).map(CliCommand::Task),
        _ => return None,
    };

    Some(parsed.map(|command| CliArgs { base_url, command }))
}

fn parse_task(args: &[String], base_url: &mut Option<String>) -> Result<TaskCommand, String> {
    if args.is_empty() {
        return Ok(TaskCommand::List { json: false });
    }
    let sub = args[0].as_str();
    let rest = &args[1..];
    match sub {
        "list" | "ls" => {
            let mut json = false;
            let mut i = 0;
            while i < rest.len() {
                if try_parse_url(rest, &mut i, base_url)? {
                    continue;
                }
                match rest[i].as_str() {
                    "--json" => json = true,
                    other => return Err(format!("unknown flag for 'task list': {other}")),
                }
                i += 1;
            }
            Ok(TaskCommand::List { json })
        }
        "add" | "schedule" => {
            let mut out = TaskAddArgs::default();
            let mut i = 0;
            while i < rest.len() {
                if try_parse_url(rest, &mut i, base_url)? {
                    continue;
                }
                match rest[i].as_str() {
                    "--name" => out.name = take_value(rest, &mut i, "--name")?.to_string(),
                    "--cron" => out.cron_expr = Some(take_value(rest, &mut i, "--cron")?.to_string()),
                    "--check" => out.check_cmd = Some(take_value(rest, &mut i, "--check")?.to_string()),
                    "--cmd" => out.command = Some(take_value(rest, &mut i, "--cmd")?.to_string()),
                    "--prompt" => out.prompt = Some(take_value(rest, &mut i, "--prompt")?.to_string()),
                    "--model" => out.model = Some(take_value(rest, &mut i, "--model")?.to_string()),
                    "--workspace" => out.workspace = Some(take_value(rest, &mut i, "--workspace")?.to_string()),
                    "--trigger" => out.trigger_kind = Some(take_value(rest, &mut i, "--trigger")?.to_string()),
                    "--action" => out.action_kind = Some(take_value(rest, &mut i, "--action")?.to_string()),
                    "--target" => out.target_file = Some(take_value(rest, &mut i, "--target")?.to_string()),
                    "--timeout" => {
                        let raw = take_value(rest, &mut i, "--timeout")?;
                        out.timeout_secs = Some(
                            raw.parse::<u64>()
                                .map_err(|_| format!("invalid --timeout value: {raw}"))?,
                        );
                    }
                    "--json" => out.json = true,
                    other => return Err(format!("unknown flag for 'task add': {other}")),
                }
                i += 1;
            }
            if out.name.trim().is_empty() {
                return Err("'task add' requires --name <name>".to_string());
            }
            Ok(TaskCommand::Add(Box::new(out)))
        }
        "run" | "pause" | "resume" | "kill" => {
            let mut id: Option<String> = None;
            let mut json = false;
            let mut i = 0;
            while i < rest.len() {
                if try_parse_url(rest, &mut i, base_url)? {
                    continue;
                }
                match rest[i].as_str() {
                    "--json" => json = true,
                    other if !other.starts_with('-') && id.is_none() => id = Some(other.to_string()),
                    other => return Err(format!("unknown argument for 'task {sub}': {other}")),
                }
                i += 1;
            }
            let id = id.ok_or_else(|| format!("'task {sub}' requires a task id"))?;
            let action = if sub == "run" { "run_now" } else { sub }.to_string();
            Ok(TaskCommand::Action { id, action, json })
        }
        "rm" | "remove" | "delete" => {
            let mut id: Option<String> = None;
            let mut json = false;
            let mut i = 0;
            while i < rest.len() {
                if try_parse_url(rest, &mut i, base_url)? {
                    continue;
                }
                match rest[i].as_str() {
                    "--json" => json = true,
                    other if !other.starts_with('-') && id.is_none() => id = Some(other.to_string()),
                    other => return Err(format!("unknown argument for 'task rm': {other}")),
                }
                i += 1;
            }
            let id = id.ok_or_else(|| "'task rm' requires a task id".to_string())?;
            Ok(TaskCommand::Remove { id, json })
        }
        "pause-all" | "resume-all" => {
            let mut json = false;
            let mut i = 0;
            while i < rest.len() {
                if try_parse_url(rest, &mut i, base_url)? {
                    continue;
                }
                match rest[i].as_str() {
                    "--json" => json = true,
                    other => return Err(format!("unknown flag for 'task {sub}': {other}")),
                }
                i += 1;
            }
            Ok(TaskCommand::PauseAll {
                paused: sub == "pause-all",
                json,
            })
        }
        other => Err(format!("unknown 'task' subcommand: {other}")),
    }
}

fn try_parse_url(args: &[String], i: &mut usize, base_url: &mut Option<String>) -> Result<bool, String> {
    let arg = args[*i].as_str();
    if arg == "--url" || arg.starts_with("--url=") {
        *base_url = Some(take_value(args, i, "--url")?.to_string());
        Ok(true)
    } else {
        Ok(false)
    }
}

fn parse_discover(args: &[String], base_url: &mut Option<String>) -> Result<DiscoverArgs, String> {
    let mut out = DiscoverArgs::default();
    let mut i = 0;
    while i < args.len() {
        if try_parse_url(args, &mut i, base_url)? {
            i += 1;
            continue;
        }
        let arg = args[i].as_str();
        if arg == "--task-type" || arg.starts_with("--task-type=") {
            out.task_type = Some(parse_task_kind(take_value(args, &mut i, "--task-type")?)?);
        } else if arg == "--scope" || arg.starts_with("--scope=") {
            out.scope = Some(parse_scope(take_value(args, &mut i, "--scope")?)?);
        } else if arg == "--json" {
            out.json = true;
        } else {
            return Err(format!("unknown discover argument: {arg}"));
        }
        i += 1;
    }
    Ok(out)
}

fn parse_route(args: &[String], base_url: &mut Option<String>) -> Result<RouteArgs, String> {
    let mut out = RouteArgs::default();
    let mut i = 0;
    while i < args.len() {
        if try_parse_url(args, &mut i, base_url)? {
            i += 1;
            continue;
        }
        let arg = args[i].as_str();
        if arg == "--task-type" || arg.starts_with("--task-type=") {
            out.task_type = Some(parse_task_kind(take_value(args, &mut i, "--task-type")?)?);
        } else if arg == "--scope" || arg.starts_with("--scope=") {
            out.scope = Some(parse_scope(take_value(args, &mut i, "--scope")?)?);
        } else if arg == "--node" || arg.starts_with("--node=") {
            out.node = Some(take_value(args, &mut i, "--node")?.to_string());
        } else if arg == "--model" || arg.starts_with("--model=") {
            out.model = Some(take_value(args, &mut i, "--model")?.to_string());
        } else if arg == "--json" {
            out.json = true;
        } else {
            return Err(format!("unknown route argument: {arg}"));
        }
        i += 1;
    }
    Ok(out)
}

fn parse_mode(args: &[String], base_url: &mut Option<String>) -> Result<ModeArgs, String> {
    let mut action = ModeAction::Status;
    let mut action_set = false;
    let mut workspace = None;
    let mut silent = None;
    let mut routing_scope = None;
    let mut stop_gate = None;
    let mut gate_cmd = None;
    let mut json = false;

    let mut i = 0;
    while i < args.len() {
        if try_parse_url(args, &mut i, base_url)? {
            i += 1;
            continue;
        }
        let arg = args[i].as_str();
        if !action_set && !arg.starts_with('-') {
            action = match arg.to_ascii_lowercase().as_str() {
                "status" => ModeAction::Status,
                "on" | "orchestrate" => ModeAction::Orchestrate,
                "triage" => ModeAction::Triage,
                "off" => ModeAction::Off,
                _ => {
                    return Err(format!(
                        "invalid mode action '{arg}' (expected status|on|orchestrate|triage|off)"
                    ));
                }
            };
            action_set = true;
        } else if arg == "--workspace" || arg.starts_with("--workspace=") {
            workspace = Some(take_value(args, &mut i, "--workspace")?.to_string());
        } else if arg == "--silent" {
            silent = Some(true);
        } else if arg == "--cloud" {
            routing_scope = Some(RoutingScope::All);
        } else if arg == "--local" {
            routing_scope = Some(RoutingScope::LocalOnly);
        } else if arg == "--gate" {
            stop_gate = Some(true);
        } else if arg == "--gate-cmd" || arg.starts_with("--gate-cmd=") {
            gate_cmd = Some(take_value(args, &mut i, "--gate-cmd")?.to_string());
        } else if arg == "--json" {
            json = true;
        } else {
            return Err(format!("unknown mode argument: {arg}"));
        }
        i += 1;
    }

    Ok(ModeArgs {
        action,
        workspace,
        silent,
        routing_scope,
        stop_gate,
        gate_cmd,
        json,
    })
}

fn parse_run(args: &[String], base_url: &mut Option<String>) -> Result<RunArgs, String> {
    let mut target: Option<String> = None;
    let mut spec: Option<String> = None;
    let mut workspace: Option<PathBuf> = None;
    let mut task_type = TaskKind::Code;
    let mut routing_scope: Option<RoutingScope> = None;
    let mut node: Option<String> = None;
    let mut model: Option<String> = None;
    let mut api_from = Vec::new();
    let mut context_files = Vec::new();
    let mut verify_cmd: Option<String> = None;
    let mut retries: Option<u32> = None;
    let mut no_think: Option<bool> = None;
    let mut markdown = false;
    let mut max_tokens: Option<u64> = None;
    let mut json = false;

    let mut i = 0;
    while i < args.len() {
        if try_parse_url(args, &mut i, base_url)? {
            i += 1;
            continue;
        }
        let arg = args[i].as_str();
        if arg == "--target" || arg.starts_with("--target=") {
            target = Some(take_value(args, &mut i, "--target")?.to_string());
        } else if arg == "--spec" || arg.starts_with("--spec=") {
            spec = Some(take_value(args, &mut i, "--spec")?.to_string());
        } else if arg == "--prompt" || arg.starts_with("--prompt=") {
            spec = Some(take_value(args, &mut i, "--prompt")?.to_string());
        } else if arg == "--workspace" || arg.starts_with("--workspace=") {
            workspace = Some(PathBuf::from(take_value(args, &mut i, "--workspace")?));
        } else if arg == "--task-type" || arg.starts_with("--task-type=") {
            task_type = parse_task_kind(take_value(args, &mut i, "--task-type")?)?;
        } else if arg == "--scope" || arg.starts_with("--scope=") {
            routing_scope = Some(parse_scope(take_value(args, &mut i, "--scope")?)?);
        } else if arg == "--node" || arg.starts_with("--node=") {
            node = Some(take_value(args, &mut i, "--node")?.to_string());
        } else if arg == "--model" || arg.starts_with("--model=") {
            model = Some(take_value(args, &mut i, "--model")?.to_string());
        } else if arg == "--api-from" || arg.starts_with("--api-from=") {
            api_from.push(take_value(args, &mut i, "--api-from")?.to_string());
        } else if arg == "--context" || arg.starts_with("--context=") {
            context_files.push(take_value(args, &mut i, "--context")?.to_string());
        } else if arg == "--verify" || arg.starts_with("--verify=") {
            verify_cmd = Some(take_value(args, &mut i, "--verify")?.to_string());
        } else if arg == "--retries" || arg.starts_with("--retries=") {
            let raw = take_value(args, &mut i, "--retries")?;
            retries = Some(
                raw.parse::<u32>()
                    .map_err(|_| format!("invalid --retries value: '{raw}'"))?,
            );
        } else if arg == "--no-think" {
            no_think = Some(true);
        } else if arg == "--markdown" {
            markdown = true;
        } else if arg == "--max-tokens" || arg.starts_with("--max-tokens=") {
            let raw = take_value(args, &mut i, "--max-tokens")?;
            max_tokens = Some(
                raw.parse::<u64>()
                    .map_err(|_| format!("invalid --max-tokens value: '{raw}'"))?,
            );
        } else if arg == "--json" {
            json = true;
        } else {
            return Err(format!("unknown run argument: {arg}"));
        }
        i += 1;
    }

    let target = target.ok_or_else(|| "murmur run requires --target <file>".to_string())?;
    let spec = spec.ok_or_else(|| {
        "murmur run requires --spec <file_or_text> or --prompt <text>".to_string()
    })?;

    Ok(RunArgs {
        target,
        spec,
        workspace,
        task_type,
        routing_scope,
        node,
        model,
        api_from,
        context_files,
        verify_cmd,
        retries,
        no_think,
        markdown,
        max_tokens,
        json,
    })
}

fn parse_batch(args: &[String], base_url: &mut Option<String>) -> Result<BatchArgs, String> {
    let mut manifest: Option<PathBuf> = None;
    let mut workspace: Option<PathBuf> = None;
    let mut max_parallel: Option<usize> = None;
    let mut json = false;

    let mut i = 0;
    while i < args.len() {
        if try_parse_url(args, &mut i, base_url)? {
            i += 1;
            continue;
        }
        let arg = args[i].as_str();
        if manifest.is_none() && !arg.starts_with('-') {
            manifest = Some(PathBuf::from(arg));
        } else if arg == "--workspace" || arg.starts_with("--workspace=") {
            workspace = Some(PathBuf::from(take_value(args, &mut i, "--workspace")?));
        } else if arg == "--max-parallel" || arg.starts_with("--max-parallel=") {
            let raw = take_value(args, &mut i, "--max-parallel")?;
            max_parallel = Some(
                raw.parse::<usize>()
                    .map_err(|_| format!("invalid --max-parallel value: '{raw}'"))?,
            );
        } else if arg == "--json" {
            json = true;
        } else {
            return Err(format!("unknown batch argument: {arg}"));
        }
        i += 1;
    }

    let manifest =
        manifest.ok_or_else(|| "murmur batch requires <manifest.json>".to_string())?;

    Ok(BatchArgs {
        manifest,
        workspace,
        max_parallel,
        json,
    })
}

fn parse_profile(args: &[String], base_url: &mut Option<String>) -> Result<ProfileCommand, String> {
    let mut i = 0;
    let mut action: Option<&str> = None;
    while i < args.len() {
        if try_parse_url(args, &mut i, base_url)? {
            i += 1;
            continue;
        }
        if !args[i].starts_with('-') {
            action = Some(args[i].as_str());
            i += 1;
            break;
        }
        if args[i] == "--json" {
            return Ok(ProfileCommand::List { json: true });
        }
        return Err(format!("unknown profile argument: {}", args[i]));
    }

    match action.unwrap_or("list").to_ascii_lowercase().as_str() {
        "list" => {
            let mut json = false;
            while i < args.len() {
                if try_parse_url(args, &mut i, base_url)? {
                    i += 1;
                    continue;
                }
                if args[i] == "--json" {
                    json = true;
                } else {
                    return Err(format!("unknown profile list argument: {}", args[i]));
                }
                i += 1;
            }
            Ok(ProfileCommand::List { json })
        }
        "set" => {
            let mut model_key: Option<String> = None;
            let mut aliases = Vec::new();
            let mut scores = BTreeMap::new();
            let mut prefer_no_think = None;
            let mut notes = None;
            let mut source = None;
            let mut json = false;

            while i < args.len() {
                if try_parse_url(args, &mut i, base_url)? {
                    i += 1;
                    continue;
                }
                let arg = args[i].as_str();
                if model_key.is_none() && !arg.starts_with('-') {
                    model_key = Some(arg.to_string());
                } else if arg == "--code" || arg.starts_with("--code=") {
                    scores.insert("code".into(), parse_score("--code", take_value(args, &mut i, "--code")?)?);
                } else if arg == "--fix" || arg.starts_with("--fix=") {
                    scores.insert("fix".into(), parse_score("--fix", take_value(args, &mut i, "--fix")?)?);
                } else if arg == "--test" || arg.starts_with("--test=") {
                    scores.insert("test".into(), parse_score("--test", take_value(args, &mut i, "--test")?)?);
                } else if arg == "--markdown" || arg.starts_with("--markdown=") {
                    scores.insert(
                        "markdown".into(),
                        parse_score("--markdown", take_value(args, &mut i, "--markdown")?)?,
                    );
                } else if arg == "--architecture" || arg.starts_with("--architecture=") {
                    scores.insert(
                        "architecture".into(),
                        parse_score("--architecture", take_value(args, &mut i, "--architecture")?)?,
                    );
                } else if arg == "--security" || arg.starts_with("--security=") {
                    scores.insert(
                        "security".into(),
                        parse_score("--security", take_value(args, &mut i, "--security")?)?,
                    );
                } else if arg == "--no-think" {
                    prefer_no_think = Some(true);
                } else if arg == "--notes" || arg.starts_with("--notes=") {
                    notes = Some(take_value(args, &mut i, "--notes")?.to_string());
                } else if arg == "--source" || arg.starts_with("--source=") {
                    source = Some(take_value(args, &mut i, "--source")?.to_string());
                } else if arg == "--alias" || arg.starts_with("--alias=") {
                    aliases.push(take_value(args, &mut i, "--alias")?.to_string());
                } else if arg == "--json" {
                    json = true;
                } else {
                    return Err(format!("unknown profile set argument: {arg}"));
                }
                i += 1;
            }

            let model_key = model_key
                .ok_or_else(|| "murmur profile set requires <model_key>".to_string())?;

            Ok(ProfileCommand::Set(ProfileSetArgs {
                model_key,
                aliases,
                scores,
                prefer_no_think,
                notes,
                source,
                json,
            }))
        }
        "rm" | "remove" | "delete" => {
            let mut model_key: Option<String> = None;
            let mut json = false;
            while i < args.len() {
                if try_parse_url(args, &mut i, base_url)? {
                    i += 1;
                    continue;
                }
                if model_key.is_none() && !args[i].starts_with('-') {
                    model_key = Some(args[i].clone());
                } else if args[i] == "--json" {
                    json = true;
                } else {
                    return Err(format!("unknown profile rm argument: {}", args[i]));
                }
                i += 1;
            }
            let model_key =
                model_key.ok_or_else(|| "murmur profile rm requires <model_key>".to_string())?;
            Ok(ProfileCommand::Remove { model_key, json })
        }
        other => Err(format!(
            "invalid profile subcommand '{other}' (expected list|set|rm)"
        )),
    }
}

fn parse_connect(args: &[String], base_url: &mut Option<String>) -> Result<ConnectArgs, String> {
    let mut action = ConnectAction::List;
    let mut action_set = false;
    let mut enable_hooks = true;
    let mut retire_legacy = false;
    let mut json = false;

    let mut i = 0;
    while i < args.len() {
        if try_parse_url(args, &mut i, base_url)? {
            i += 1;
            continue;
        }
        let arg = args[i].as_str();
        if !action_set && !arg.starts_with('-') {
            if arg.eq_ignore_ascii_case("list") {
                action = ConnectAction::List;
            } else {
                let kind = HarnessKind::parse(arg).ok_or_else(|| {
                    format!(
                        "invalid connect target '{arg}' (expected list|antigravity|claude-code|kimi-cli|codex|cursor|hermes)"
                    )
                })?;
                action = ConnectAction::Harness(kind);
            }
            action_set = true;
        } else if arg == "--no-hooks" {
            enable_hooks = false;
        } else if arg == "--retire-legacy" {
            retire_legacy = true;
        } else if arg == "--json" {
            json = true;
        } else {
            return Err(format!("unknown connect argument: {arg}"));
        }
        i += 1;
    }

    Ok(ConnectArgs {
        action,
        enable_hooks,
        retire_legacy,
        json,
    })
}

fn resolve_base_url(cli_override: Option<&str>, fallback_url: &str) -> String {
    let raw = cli_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            std::env::var("MURMUR_URL")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| {
            let trimmed = fallback_url.trim();
            if trimmed.is_empty() {
                DEFAULT_DAEMON_URL.to_string()
            } else {
                trimmed.to_string()
            }
        });
    raw.trim_end_matches('/').to_string()
}

fn format_pct(val: Option<f64>) -> String {
    match val {
        Some(v) => format!("{:.0}%", v * 100.0),
        None => "-".to_string(),
    }
}

fn format_tok_s(val: Option<f64>) -> String {
    match val {
        Some(v) if v > 0.0 => format!("{v:.1}"),
        _ => "-".to_string(),
    }
}

fn print_candidates_table(candidates: &[RouteCandidate]) {
    if candidates.is_empty() {
        println!("No online route candidates found.");
        return;
    }
    println!(
        "{:<18} {:<32} {:>7} {:>7} {:>6} {:>7}",
        "NODE", "MODEL", "SCORE", "PASS1", "RUNS", "TOK/S"
    );
    for c in candidates {
        println!(
            "{:<18} {:<32} {:>7.3} {:>7} {:>6} {:>7}",
            c.node,
            c.model,
            c.blended_score,
            format_pct(c.first_try_pass_rate),
            c.runs,
            format_tok_s(c.avg_tok_s),
        );
    }
}

fn print_json<T: serde::Serialize>(val: &T) -> Result<(), String> {
    let text = serde_json::to_string_pretty(val)
        .map_err(|err| format!("failed to serialize json output: {err}"))?;
    println!("{text}");
    Ok(())
}

/// Executes a parsed CLI command synchronously and returns `Ok(())` for exit code 0.
pub fn run_cli(cli: CliArgs, default_url: &str) -> Result<(), String> {
    let base = resolve_base_url(cli.base_url.as_deref(), default_url);
    let rt = tokio::runtime::Runtime::new()
        .map_err(|err| format!("failed to initialize tokio runtime: {err}"))?;
    rt.block_on(run_cli_async(base, cli.command))
}

async fn run_cli_async(base: String, cmd: CliCommand) -> Result<(), String> {
    let client = Client::builder()
        .timeout(Duration::from_secs(60))
        .build()
        .map_err(|err| format!("failed to build http client: {err}"))?;

    match cmd {
        CliCommand::Task(task_cmd) => {
            match task_cmd {
                TaskCommand::List { json } => {
                    let url = format!("{base}/api/v1/tasks");
                    let resp = client
                        .get(&url)
                        .send()
                        .await
                        .map_err(|err| format!("request to {url} failed: {err}"))?;
                    if !resp.status().is_success() {
                        return Err(format!("GET {url} returned HTTP {}", resp.status()));
                    }
                    let body: murmur_core::TasksListResponse = resp
                        .json()
                        .await
                        .map_err(|err| format!("invalid response from {url}: {err}"))?;
                    if json {
                        print_json(&body)?;
                    } else if body.tasks.is_empty() {
                        println!("No scheduled tasks.");
                    } else {
                        if body.global_paused {
                            println!("Global pause: ON");
                        }
                        for t in &body.tasks {
                            println!(
                                "{}\t{}\t{}\t{}\t{}",
                                t.id,
                                t.state.as_str(),
                                t.cadence_label(),
                                t.orchestrator,
                                t.name
                            );
                        }
                    }
                }
                TaskCommand::Add(args) => {
                    let trigger_kind = args
                        .trigger_kind
                        .as_deref()
                        .and_then(murmur_core::TaskTriggerKind::parse)
                        .unwrap_or_else(|| {
                            if args.check_cmd.is_some() {
                                murmur_core::TaskTriggerKind::ConditionCheck
                            } else if args.cron_expr.is_some() {
                                murmur_core::TaskTriggerKind::Cron
                            } else {
                                murmur_core::TaskTriggerKind::OneShot
                            }
                        });
                    let action_kind = args
                        .action_kind
                        .as_deref()
                        .and_then(murmur_core::TaskActionKind::parse)
                        .unwrap_or_else(|| {
                            if args.target_file.is_some() {
                                murmur_core::TaskActionKind::OrchestrateFile
                            } else if args.prompt.is_some() {
                                murmur_core::TaskActionKind::ModelPrompt
                            } else {
                                murmur_core::TaskActionKind::Shell
                            }
                        });
                    let req = murmur_core::ScheduleTaskRequest {
                        name: args.name,
                        workspace: args.workspace,
                        trigger_kind,
                        action_kind,
                        cron_expr: args.cron_expr,
                        check_cmd: args.check_cmd,
                        command: args.command,
                        prompt: args.prompt,
                        model: args.model,
                        target_file: args.target_file,
                        timeout_secs: args.timeout_secs,
                        ..Default::default()
                    };
                    let url = format!("{base}/api/v1/tasks");
                    let resp = client
                        .post(&url)
                        .json(&req)
                        .send()
                        .await
                        .map_err(|err| format!("request to {url} failed: {err}"))?;
                    if !resp.status().is_success() {
                        return Err(format!("POST {url} returned HTTP {}", resp.status()));
                    }
                    let body: murmur_core::TaskActionResponse = resp
                        .json()
                        .await
                        .map_err(|err| format!("invalid response from {url}: {err}"))?;
                    if args.json {
                        print_json(&body)?;
                    } else {
                        println!("{}", body.message);
                    }
                }
                TaskCommand::Action { id, action, json } => {
                    let url = format!("{base}/api/v1/tasks/{id}/action");
                    let resp = client
                        .post(&url)
                        .json(&murmur_core::TaskActionRequest { action })
                        .send()
                        .await
                        .map_err(|err| format!("request to {url} failed: {err}"))?;
                    if !resp.status().is_success() {
                        return Err(format!("POST {url} returned HTTP {}", resp.status()));
                    }
                    let body: murmur_core::TaskActionResponse = resp
                        .json()
                        .await
                        .map_err(|err| format!("invalid response from {url}: {err}"))?;
                    if json {
                        print_json(&body)?;
                    } else {
                        println!("{}", body.message);
                    }
                }
                TaskCommand::Remove { id, json } => {
                    let url = format!("{base}/api/v1/tasks/{id}");
                    let resp = client
                        .delete(&url)
                        .send()
                        .await
                        .map_err(|err| format!("request to {url} failed: {err}"))?;
                    if !resp.status().is_success() {
                        return Err(format!("DELETE {url} returned HTTP {}", resp.status()));
                    }
                    let body: murmur_core::TaskActionResponse = resp
                        .json()
                        .await
                        .map_err(|err| format!("invalid response from {url}: {err}"))?;
                    if json {
                        print_json(&body)?;
                    } else {
                        println!("{}", body.message);
                    }
                }
                TaskCommand::PauseAll { paused, json } => {
                    let url = format!("{base}/api/v1/tasks/pause-all");
                    let resp = client
                        .post(&url)
                        .json(&serde_json::json!({ "paused": paused }))
                        .send()
                        .await
                        .map_err(|err| format!("request to {url} failed: {err}"))?;
                    if !resp.status().is_success() {
                        return Err(format!("POST {url} returned HTTP {}", resp.status()));
                    }
                    let body: murmur_core::TaskActionResponse = resp
                        .json()
                        .await
                        .map_err(|err| format!("invalid response from {url}: {err}"))?;
                    if json {
                        print_json(&body)?;
                    } else {
                        println!("{}", body.message);
                    }
                }
            }
            Ok(())
        }
        CliCommand::Discover(args) => {
            let mut url = format!("{base}/api/v1/orchestrator/route");
            let mut params = Vec::new();
            if let Some(t) = args.task_type {
                params.push(format!("task_type={}", t.as_str()));
            }
            if let Some(s) = args.scope {
                params.push(format!("scope={}", s.as_str()));
            }
            if !params.is_empty() {
                url.push('?');
                url.push_str(&params.join("&"));
            }
            let resp = client
                .get(&url)
                .send()
                .await
                .map_err(|err| format!("request to {url} failed: {err}"))?;
            if !resp.status().is_success() {
                return Err(format!("GET {url} returned HTTP {}", resp.status()));
            }
            let body: RouteRecommendationResponse = resp
                .json()
                .await
                .map_err(|err| format!("invalid response from {url}: {err}"))?;
            if args.json {
                print_json(&body)?;
            } else {
                print_candidates_table(&body.candidates);
            }
            Ok(())
        }
        CliCommand::Route(args) => {
            let mut url = format!("{base}/api/v1/orchestrator/route");
            let mut params = Vec::new();
            if let Some(t) = args.task_type {
                params.push(format!("task_type={}", t.as_str()));
            }
            if let Some(s) = args.scope {
                params.push(format!("scope={}", s.as_str()));
            }
            if !params.is_empty() {
                url.push('?');
                url.push_str(&params.join("&"));
            }
            let resp = client
                .get(&url)
                .send()
                .await
                .map_err(|err| format!("request to {url} failed: {err}"))?;
            if !resp.status().is_success() {
                return Err(format!("GET {url} returned HTTP {}", resp.status()));
            }
            let mut body: RouteRecommendationResponse = resp
                .json()
                .await
                .map_err(|err| format!("invalid response from {url}: {err}"))?;
            if let Some(ref node) = args.node {
                body.candidates.retain(|c| c.node == *node);
            }
            if let Some(ref model) = args.model {
                body.candidates
                    .retain(|c| c.model == *model || c.asked_model == *model);
            }
            if args.node.is_some() || args.model.is_some() {
                body.recommended = body.candidates.first().cloned();
            }
            if args.json {
                print_json(&body)?;
            } else {
                if let Some(ref rec) = body.recommended {
                    println!(
                        "Recommended: {} / {} (score {:.3}, reason: {})",
                        rec.node, rec.model, rec.blended_score, rec.route_reason
                    );
                } else {
                    println!("Recommended: none");
                }
                print_candidates_table(&body.candidates);
            }
            Ok(())
        }
        CliCommand::Mode(args) => {
            if args.action == ModeAction::Status {
                let mut url = format!("{base}/api/v1/orchestrator/mode");
                if let Some(ref ws) = args.workspace {
                    url.push_str(&format!("?workspace={ws}"));
                }
                let resp = client
                    .get(&url)
                    .send()
                    .await
                    .map_err(|err| format!("request to {url} failed: {err}"))?;
                if !resp.status().is_success() {
                    return Err(format!("GET {url} returned HTTP {}", resp.status()));
                }
                let body: OrchestratorModeResponse = resp
                    .json()
                    .await
                    .map_err(|err| format!("invalid response from {url}: {err}"))?;
                if args.json {
                    print_json(&body)?;
                } else {
                    let p = &body.policy;
                    println!(
                        "workspace={} mode={} scope={} silent={} stop_gate={}",
                        p.scope_key,
                        p.mode.as_str(),
                        p.routing_scope.as_str(),
                        p.silent,
                        p.stop_gate
                    );
                }
                Ok(())
            } else {
                let mode = match args.action {
                    ModeAction::Orchestrate => OrchestratorMode::Orchestrate,
                    ModeAction::Triage => OrchestratorMode::Triage,
                    ModeAction::Off => OrchestratorMode::Off,
                    ModeAction::Status => unreachable!(),
                };
                let req = OrchestratorModeUpdateRequest {
                    workspace: args.workspace,
                    mode: Some(mode),
                    silent: args.silent,
                    routing_scope: args.routing_scope,
                    stop_gate: args.stop_gate,
                    gate_cmd: args.gate_cmd,
                };
                let url = format!("{base}/api/v1/orchestrator/mode");
                let resp = client
                    .post(&url)
                    .json(&req)
                    .send()
                    .await
                    .map_err(|err| format!("request to {url} failed: {err}"))?;
                if !resp.status().is_success() {
                    return Err(format!("POST {url} returned HTTP {}", resp.status()));
                }
                let body: OrchestratorModeResponse = resp
                    .json()
                    .await
                    .map_err(|err| format!("invalid response from {url}: {err}"))?;
                if args.json {
                    print_json(&body)?;
                } else {
                    let p = &body.policy;
                    println!(
                        "Updated: workspace={} mode={} scope={} silent={} stop_gate={}",
                        p.scope_key,
                        p.mode.as_str(),
                        p.routing_scope.as_str(),
                        p.silent,
                        p.stop_gate
                    );
                }
                Ok(())
            }
        }
        CliCommand::Run(args) => {
            let spec_path = Path::new(&args.spec);
            let spec_text = if spec_path.is_file() {
                std::fs::read_to_string(spec_path)
                    .map_err(|err| format!("failed to read spec file '{}': {err}", args.spec))?
            } else {
                args.spec.clone()
            };
            let workspace = match args.workspace {
                Some(p) => p,
                None => std::env::current_dir()
                    .map_err(|err| format!("failed to determine current directory: {err}"))?,
            };
            let req = OrchestrateFileRequest {
                workspace: workspace.to_string_lossy().into_owned(),
                target: args.target,
                spec: spec_text,
                task_type: args.task_type,
                routing_scope: args.routing_scope,
                node: args.node,
                model: args.model,
                api_from: args.api_from,
                context_files: args.context_files,
                verify_cmd: args.verify_cmd,
                retries: args.retries,
                no_think: args.no_think,
                markdown: args.markdown,
                max_tokens: args.max_tokens,
                ..Default::default()
            };
            let run_client = Client::builder()
                .timeout(Duration::from_secs(600))
                .build()
                .map_err(|err| format!("failed to build http client: {err}"))?;
            let url = format!("{base}/api/v1/orchestrator/run");
            let resp = run_client
                .post(&url)
                .json(&req)
                .send()
                .await
                .map_err(|err| format!("request to {url} failed: {err}"))?;
            if !resp.status().is_success() {
                return Err(format!("POST {url} returned HTTP {}", resp.status()));
            }
            let body: OrchestrateFileResponse = resp
                .json()
                .await
                .map_err(|err| format!("invalid response from {url}: {err}"))?;
            if args.json {
                print_json(&body)?;
            } else {
                let status = if body.ok { "PASS" } else { "FAIL" };
                println!(
                    "[{status}] {} ({} / {}, {} attempt(s), {} lines, {:.1} tok/s, {} ms)",
                    body.target,
                    body.node,
                    body.model,
                    body.attempts,
                    body.lines_written,
                    body.effective_tok_s,
                    body.elapsed_ms
                );
                if let Some(ref err) = body.error {
                    println!("Error: {err}");
                }
            }
            if body.ok {
                Ok(())
            } else {
                Err(format!("orchestrator run failed for {}", body.target))
            }
        }
        CliCommand::Batch(args) => {
            let raw = std::fs::read_to_string(&args.manifest).map_err(|err| {
                format!(
                    "failed to read batch manifest '{}': {err}",
                    args.manifest.display()
                )
            })?;
            let workspace = match args.workspace {
                Some(p) => p,
                None => std::env::current_dir()
                    .map_err(|err| format!("failed to determine current directory: {err}"))?,
            };
            let req: OrchestrateBatchRequest = if let Ok(tasks) =
                serde_json::from_str::<Vec<OrchestrateFileRequest>>(&raw)
            {
                OrchestrateBatchRequest {
                    workspace: workspace.to_string_lossy().into_owned(),
                    exact_workspace: false,
                    tasks,
                    max_parallel: args.max_parallel,
                    background: false,
                    batch_verify_cmd: None,
                    batch_verify_timeout_secs: None,
                    compact: None,
                }
            } else {
                let mut batch: OrchestrateBatchRequest = serde_json::from_str(&raw)
                    .map_err(|err| format!("invalid batch manifest JSON: {err}"))?;
                if batch.workspace.is_empty() {
                    batch.workspace = workspace.to_string_lossy().into_owned();
                }
                if args.max_parallel.is_some() {
                    batch.max_parallel = args.max_parallel;
                }
                batch
            };
            let batch_client = Client::builder()
                .timeout(Duration::from_secs(600))
                .build()
                .map_err(|err| format!("failed to build http client: {err}"))?;
            let url = format!("{base}/api/v1/orchestrator/batch");
            let resp = batch_client
                .post(&url)
                .json(&req)
                .send()
                .await
                .map_err(|err| format!("request to {url} failed: {err}"))?;
            if !resp.status().is_success() {
                return Err(format!("POST {url} returned HTTP {}", resp.status()));
            }
            let body: OrchestrateBatchResponse = resp
                .json()
                .await
                .map_err(|err| format!("invalid response from {url}: {err}"))?;
            if args.json {
                print_json(&body)?;
            } else {
                for r in &body.results {
                    let st = if r.ok { "PASS" } else { "FAIL" };
                    println!(
                        "[{st}] {} ({} / {}, {} attempt(s))",
                        r.target, r.node, r.model, r.attempts
                    );
                }
                println!("Summary: {} passed, {} failed", body.passed, body.failed);
            }
            if body.ok {
                Ok(())
            } else {
                Err(format!("batch finished with {} failure(s)", body.failed))
            }
        }
        CliCommand::Profile(cmd) => match cmd {
            ProfileCommand::List { json } => {
                let url = format!("{base}/api/v1/orchestrator/profiles");
                let resp = client
                    .get(&url)
                    .send()
                    .await
                    .map_err(|err| format!("request to {url} failed: {err}"))?;
                if !resp.status().is_success() {
                    return Err(format!("GET {url} returned HTTP {}", resp.status()));
                }
                let raw_val: serde_json::Value = resp
                    .json()
                    .await
                    .map_err(|err| format!("invalid response from {url}: {err}"))?;
                let profiles: Vec<ModelCapabilityPrior> = if let Some(arr) = raw_val.get("profiles") {
                    serde_json::from_value(arr.clone())
                        .map_err(|err| format!("invalid profiles list from {url}: {err}"))?
                } else {
                    serde_json::from_value(raw_val)
                        .map_err(|err| format!("invalid profiles list from {url}: {err}"))?
                };
                if json {
                    print_json(&profiles)?;
                } else if profiles.is_empty() {
                    println!("No model profiles configured.");
                } else {
                    for p in &profiles {
                        println!(
                            "{} (code={:.2} fix={:.2} test={:.2} md={:.2} arch={:.2} sec={:.2})",
                            p.model_key,
                            p.score_for(TaskKind::Code),
                            p.score_for(TaskKind::Fix),
                            p.score_for(TaskKind::Test),
                            p.score_for(TaskKind::Markdown),
                            p.score_for(TaskKind::Architecture),
                            p.score_for(TaskKind::Security),
                        );
                    }
                }
                Ok(())
            }
            ProfileCommand::Set(args) => {
                let req = ProfileSetRequest {
                    model_key: args.model_key.clone(),
                    aliases: args.aliases,
                    scores: args.scores,
                    prefer_no_think: args.prefer_no_think,
                    notes: args.notes,
                    source: args.source,
                };
                let url = format!("{base}/api/v1/orchestrator/profiles");
                let resp = client
                    .post(&url)
                    .json(&req)
                    .send()
                    .await
                    .map_err(|err| format!("request to {url} failed: {err}"))?;
                if !resp.status().is_success() {
                    return Err(format!("POST {url} returned HTTP {}", resp.status()));
                }
                let body: serde_json::Value = resp
                    .json()
                    .await
                    .map_err(|err| format!("invalid response from {url}: {err}"))?;
                if args.json {
                    print_json(&body)?;
                } else {
                    println!("Saved profile for {}", args.model_key);
                }
                Ok(())
            }
            ProfileCommand::Remove { model_key, json } => {
                let url = format!("{base}/api/v1/orchestrator/profiles/{model_key}");
                let resp = client
                    .delete(&url)
                    .send()
                    .await
                    .map_err(|err| format!("request to {url} failed: {err}"))?;
                if !resp.status().is_success() {
                    return Err(format!("DELETE {url} returned HTTP {}", resp.status()));
                }
                if json {
                    println!("{{\"ok\":true,\"model_key\":\"{model_key}\"}}");
                } else {
                    println!("Removed profile {model_key}");
                }
                Ok(())
            }
        },
        CliCommand::Connect(args) => match args.action {
            ConnectAction::List => {
                let url = format!("{base}/api/v1/harnesses");
                let resp = client
                    .get(&url)
                    .send()
                    .await
                    .map_err(|err| format!("request to {url} failed: {err}"))?;
                if !resp.status().is_success() {
                    return Err(format!("GET {url} returned HTTP {}", resp.status()));
                }
                let raw_val: serde_json::Value = resp
                    .json()
                    .await
                    .map_err(|err| format!("invalid response from {url}: {err}"))?;
                let statuses: Vec<HarnessStatus> = if let Some(arr) = raw_val.get("harnesses") {
                    serde_json::from_value(arr.clone())
                        .map_err(|err| format!("invalid harnesses list from {url}: {err}"))?
                } else {
                    serde_json::from_value(raw_val)
                        .map_err(|err| format!("invalid harnesses list from {url}: {err}"))?
                };
                if args.json {
                    print_json(&statuses)?;
                } else {
                    println!(
                        "{:<14} {:<10} {:<10} {:<10}",
                        "HARNESS", "DETECTED", "MCP", "HOOKS"
                    );
                    for s in &statuses {
                        println!(
                            "{:<14} {:<10} {:<10} {:<10}",
                            s.display_name,
                            if s.detected { "yes" } else { "no" },
                            if s.mcp_configured { "yes" } else { "no" },
                            if s.hooks_configured { "yes" } else { "no" },
                        );
                    }
                }
                Ok(())
            }
            ConnectAction::Harness(harness) => {
                let req = HarnessConnectRequest {
                    harness,
                    enable_hooks: args.enable_hooks,
                    retire_legacy_local_orch: args.retire_legacy,
                };
                let url = format!("{base}/api/v1/harnesses/connect");
                let resp = client
                    .post(&url)
                    .json(&req)
                    .send()
                    .await
                    .map_err(|err| format!("request to {url} failed: {err}"))?;
                if !resp.status().is_success() {
                    return Err(format!("POST {url} returned HTTP {}", resp.status()));
                }
                let body: HarnessConnectResponse = resp
                    .json()
                    .await
                    .map_err(|err| format!("invalid response from {url}: {err}"))?;
                if args.json {
                    print_json(&body)?;
                } else {
                    println!("{}", body.message);
                }
                if body.ok {
                    Ok(())
                } else {
                    Err(body.message)
                }
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|x| (*x).to_string()).collect()
    }

    #[test]
    fn gui_flags_fall_through() {
        assert!(parse_cli(&[]).is_none());
        assert!(parse_cli(&s(&["--tab", "swarm"])).is_none());
        assert!(parse_cli(&s(&["--no-autostart", "--tab=slots"])).is_none());
    }

    #[test]
    fn parse_discover_and_route() {
        let d = parse_cli(&s(&[
            "--url",
            "http://127.0.0.1:9999",
            "discover",
            "--task-type",
            "fix",
            "--scope",
            "cloud",
            "--json",
        ]))
        .expect("should parse discover")
        .expect("valid discover");
        assert_eq!(d.base_url.as_deref(), Some("http://127.0.0.1:9999"));
        assert_eq!(
            d.command,
            CliCommand::Discover(DiscoverArgs {
                task_type: Some(TaskKind::Fix),
                scope: Some(RoutingScope::CloudOnly),
                json: true,
            })
        );

        let r = parse_cli(&s(&[
            "route",
            "--task-type=code",
            "--node",
            "ananke",
            "--model",
            "qwen3",
        ]))
        .expect("should parse route")
        .expect("valid route");
        assert_eq!(
            r.command,
            CliCommand::Route(RouteArgs {
                task_type: Some(TaskKind::Code),
                scope: None,
                node: Some("ananke".into()),
                model: Some("qwen3".into()),
                json: false,
            })
        );
    }

    #[test]
    fn parse_mode_subcommand() {
        let m = parse_cli(&s(&[
            "mode",
            "orchestrate",
            "--workspace",
            "/tmp/repo",
            "--silent",
            "--cloud",
            "--gate",
            "--gate-cmd",
            "cargo test",
        ]))
        .expect("should parse mode")
        .expect("valid mode");
        assert_eq!(
            m.command,
            CliCommand::Mode(ModeArgs {
                action: ModeAction::Orchestrate,
                workspace: Some("/tmp/repo".into()),
                silent: Some(true),
                routing_scope: Some(RoutingScope::All),
                stop_gate: Some(true),
                gate_cmd: Some("cargo test".into()),
                json: false,
            })
        );
    }

    #[test]
    fn parse_run_and_batch() {
        let r = parse_cli(&s(&[
            "run",
            "--target",
            "src/foo.rs",
            "--spec",
            "write foo",
            "--task-type",
            "test",
            "--api-from",
            "src/lib.rs",
            "--context",
            "README.md",
            "--verify",
            "cargo test",
            "--retries",
            "2",
            "--no-think",
            "--max-tokens",
            "4096",
        ]))
        .expect("should parse run")
        .expect("valid run");
        match r.command {
            CliCommand::Run(args) => {
                assert_eq!(args.target, "src/foo.rs");
                assert_eq!(args.spec, "write foo");
                assert_eq!(args.task_type, TaskKind::Test);
                assert_eq!(args.api_from, vec!["src/lib.rs"]);
                assert_eq!(args.context_files, vec!["README.md"]);
                assert_eq!(args.verify_cmd.as_deref(), Some("cargo test"));
                assert_eq!(args.retries, Some(2));
                assert_eq!(args.no_think, Some(true));
                assert_eq!(args.max_tokens, Some(4096));
            }
            other => panic!("unexpected command: {other:?}"),
        }

        let b = parse_cli(&s(&["batch", "manifest.json", "--max-parallel", "3", "--json"]))
            .expect("should parse batch")
            .expect("valid batch");
        assert_eq!(
            b.command,
            CliCommand::Batch(BatchArgs {
                manifest: PathBuf::from("manifest.json"),
                workspace: None,
                max_parallel: Some(3),
                json: true,
            })
        );
    }

    #[test]
    fn parse_profile_and_connect() {
        let p = parse_cli(&s(&[
            "profile",
            "set",
            "qwen3-coder",
            "--code",
            "0.92",
            "--fix",
            "0.9",
            "--no-think",
            "--alias",
            "q3c",
        ]))
        .expect("should parse profile")
        .expect("valid profile");
        match p.command {
            CliCommand::Profile(ProfileCommand::Set(args)) => {
                assert_eq!(args.model_key, "qwen3-coder");
                assert_eq!(args.scores.get("code"), Some(&0.92));
                assert_eq!(args.scores.get("fix"), Some(&0.9));
                assert_eq!(args.prefer_no_think, Some(true));
                assert_eq!(args.aliases, vec!["q3c"]);
            }
            other => panic!("unexpected command: {other:?}"),
        }

        let c = parse_cli(&s(&[
            "connect",
            "claude-code",
            "--no-hooks",
            "--retire-legacy",
            "--json",
        ]))
        .expect("should parse connect")
        .expect("valid connect");
        assert_eq!(
            c.command,
            CliCommand::Connect(ConnectArgs {
                action: ConnectAction::Harness(HarnessKind::ClaudeCode),
                enable_hooks: false,
                retire_legacy: true,
                json: true,
            })
        );

        let k = parse_cli(&s(&["connect", "kimi-cli"]))
            .expect("should parse connect kimi-cli")
            .expect("valid connect kimi-cli");
        assert_eq!(
            k.command,
            CliCommand::Connect(ConnectArgs {
                action: ConnectAction::Harness(HarnessKind::KimiCli),
                enable_hooks: true,
                retire_legacy: false,
                json: false,
            })
        );
    }

    #[test]
    fn parses_task_subcommands() {
        let s = |xs: &[&str]| xs.iter().map(|v| v.to_string()).collect::<Vec<_>>();

        let list = parse_cli(&s(&["task", "list", "--json"]))
            .expect("should parse task list")
            .expect("valid task list");
        assert_eq!(list.command, CliCommand::Task(TaskCommand::List { json: true }));

        let add = parse_cli(&s(&[
            "task",
            "add",
            "--name",
            "Nightly tests",
            "--cron",
            "0 3 * * *",
            "--cmd",
            "cargo test",
        ]))
        .expect("should parse task add")
        .expect("valid task add");
        match add.command {
            CliCommand::Task(TaskCommand::Add(a)) => {
                assert_eq!(a.name, "Nightly tests");
                assert_eq!(a.cron_expr.as_deref(), Some("0 3 * * *"));
                assert_eq!(a.command.as_deref(), Some("cargo test"));
            }
            other => panic!("unexpected command: {other:?}"),
        }

        let kill = parse_cli(&s(&["task", "kill", "task-123"]))
            .expect("should parse task kill")
            .expect("valid task kill");
        assert_eq!(
            kill.command,
            CliCommand::Task(TaskCommand::Action {
                id: "task-123".to_string(),
                action: "kill".to_string(),
                json: false,
            })
        );
    }
}
