#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use murmur_core::{SubscriptionBridgeKind, SubscriptionBridgeStatus, SwarmTokenKind};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::Command;
use tokio::time::{Duration, Instant, timeout_at};

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

/// Searches PATH (plus common global binary directories) for an executable named `binary`.
pub fn find_in_path(binary: &str) -> Option<PathBuf> {
    let mut search_dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();

    // Add common global binary directories
    if let Some(home) = home_dir() {
        search_dirs.push(home.join(".local").join("bin"));
        search_dirs.push(home.join(".npm-global").join("bin"));
    }
    search_dirs.push(PathBuf::from("/usr/local/bin"));

    for dir in &search_dirs {
        let candidate = dir.join(binary);
        if candidate.is_file() {
            // On Unix, check executable bit; on Windows, existence is sufficient
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if let Ok(metadata) = candidate.metadata()
                    && metadata.permissions().mode() & 0o111 != 0
                {
                    return Some(candidate);
                }
            }
            #[cfg(not(unix))]
            {
                return Some(candidate);
            }
        }
    }
    None
}

fn read_claude_configured_model(home: &Path) -> Option<String> {
    let settings = home.join(".claude").join("settings.json");
    let text = std::fs::read_to_string(settings).ok()?;
    let val: serde_json::Value = serde_json::from_str(&text).ok()?;
    val.get("model")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn read_codex_configured_model(home: &Path) -> Option<String> {
    let cfg = home.join(".codex").join("config.toml");
    let text = std::fs::read_to_string(cfg).ok()?;
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("model") {
            let rest = rest.trim_start();
            if let Some(rhs) = rest.strip_prefix('=') {
                let val = rhs.trim().trim_matches('"').trim_matches('\'').trim();
                if !val.is_empty() {
                    return Some(val.to_string());
                }
            }
        }
    }
    None
}

/// Probes local subscription bridges without starting the clients.
pub fn probe_subscription_bridges() -> Vec<SubscriptionBridgeStatus> {
    let mut results = Vec::new();
    let home = home_dir();

    // Claude CLI — use timeless official CLI aliases (`default`, `sonnet`, `opus`, `haiku`)
    // plus any explicit model from `~/.claude/settings.json` so versions never go stale.
    let claude_path = find_in_path("claude");
    let claude_installed = claude_path.is_some();
    let claude_logged_in = home.as_ref().is_some_and(|h| {
        let creds_path = h.join(".claude").join(".credentials.json");
        let legacy_path = h.join(".claude.json");
        (creds_path.exists() && creds_path.metadata().map(|m| m.len() > 0).unwrap_or(false))
            || (legacy_path.exists()
                && legacy_path.metadata().map(|m| m.len() > 0).unwrap_or(false))
    });
    let mut claude_models: Vec<String> = Vec::new();
    if let Some(m) = home.as_deref().and_then(read_claude_configured_model) {
        claude_models.push(m);
    }
    for alias in ["default", "sonnet", "opus", "haiku"] {
        if !claude_models.iter().any(|m| m.eq_ignore_ascii_case(alias)) {
            claude_models.push(alias.to_string());
        }
    }
    results.push(SubscriptionBridgeStatus {
        kind: SubscriptionBridgeKind::ClaudeCli,
        display_name: SubscriptionBridgeKind::ClaudeCli.display_name().to_string(),
        node_name: SubscriptionBridgeKind::ClaudeCli.node_name().to_string(),
        binary_path: claude_path.map(|p| p.display().to_string()),
        installed: claude_installed,
        logged_in: claude_logged_in,
        account_hint: claude_logged_in.then(|| "Claude Pro/Max CLI".to_string()),
        install_url: SubscriptionBridgeKind::ClaudeCli.install_url().to_string(),
        login_command: "claude auth login".to_string(),
        default_models: claude_models,
    });

    // Codex CLI — read live `~/.codex/config.toml` model if configured, otherwise `default`
    // (lets Codex CLI pick its latest account default instead of hardcoded stale versions).
    let codex_path = find_in_path("codex");
    let codex_installed = codex_path.is_some();
    let codex_logged_in = home.as_ref().is_some_and(|h| {
        let auth_path = h.join(".codex").join("auth.json");
        auth_path.exists() && auth_path.metadata().map(|m| m.len() > 0).unwrap_or(false)
    });
    let mut codex_models: Vec<String> = Vec::new();
    if let Some(m) = home.as_deref().and_then(read_codex_configured_model) {
        codex_models.push(m);
    }
    if !codex_models.iter().any(|m| m.eq_ignore_ascii_case("default")) {
        codex_models.push("default".to_string());
    }
    results.push(SubscriptionBridgeStatus {
        kind: SubscriptionBridgeKind::CodexCli,
        display_name: SubscriptionBridgeKind::CodexCli.display_name().to_string(),
        node_name: SubscriptionBridgeKind::CodexCli.node_name().to_string(),
        binary_path: codex_path.map(|p| p.display().to_string()),
        installed: codex_installed,
        logged_in: codex_logged_in,
        account_hint: codex_logged_in.then(|| "ChatGPT Plus/Pro CLI".to_string()),
        install_url: SubscriptionBridgeKind::CodexCli.install_url().to_string(),
        login_command: "codex login".to_string(),
        default_models: codex_models,
    });

    // The presence of agy says nothing about which account, if any, can use it.
    let kind = SubscriptionBridgeKind::AntigravityCli;
    let agy_path = find_in_path("agy");
    results.push(SubscriptionBridgeStatus {
        kind,
        display_name: kind.display_name().to_string(),
        node_name: kind.node_name().to_string(),
        installed: agy_path.is_some(),
        binary_path: agy_path.map(|p| p.display().to_string()),
        logged_in: false,
        account_hint: None,
        install_url: kind.install_url().to_string(),
        login_command: "agy login".to_string(),
        default_models: vec!["default".to_string()],
    });
    results
}

/// Events emitted during CLI stream parsing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliStreamEvent {
    Thinking(String),
    Output(String),
    ToolCall(String),
    Usage {
        prompt_tokens: u64,
        completion_tokens: u64,
    },
    Error(String),
}

/// Parses NDJSON output from `claude -p --output-format stream-json --verbose`.
pub fn parse_claude_stream_json_line(line: &str) -> Vec<CliStreamEvent> {
    parse_claude_line(line, true)
}

fn parse_claude_line(line: &str, include_result_text: bool) -> Vec<CliStreamEvent> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }

    let value: serde_json::Value = match serde_json::from_str(trimmed) {
        Ok(v) => v,
        Err(_) => return Vec::new(),
    };

    let mut events = Vec::new();

    // Handle type-based dispatch
    match value.get("type").and_then(|t| t.as_str()) {
        Some("assistant") => {
            if let Some(blocks) = value
                .get("message")
                .and_then(|m| m.get("content"))
                .and_then(|c| c.as_array())
            {
                for block in blocks {
                    match block.get("type").and_then(|t| t.as_str()) {
                        Some("thinking") => {
                            if let Some(text) = block.get("thinking").and_then(|t| t.as_str()) {
                                events.push(CliStreamEvent::Thinking(text.to_string()));
                            }
                        }
                        Some("text") => {
                            if let Some(text) = block.get("text").and_then(|t| t.as_str()) {
                                events.push(CliStreamEvent::Output(text.to_string()));
                            }
                        }
                        Some("tool_use") => {
                            let name = block
                                .get("name")
                                .and_then(|n| n.as_str())
                                .unwrap_or("unknown");
                            let input = block
                                .get("input")
                                .map(|i| {
                                    i.as_str()
                                        .map(str::to_string)
                                        .unwrap_or_else(|| i.to_string())
                                })
                                .unwrap_or_default();
                            events.push(CliStreamEvent::ToolCall(format!("{}({})", name, input)));
                        }
                        _ => {}
                    }
                }
            }
        }
        Some("content_block_delta") => {
            if let Some(delta) = value.get("delta") {
                match delta.get("type").and_then(|t| t.as_str()) {
                    Some("text_delta") => {
                        if let Some(text) = delta.get("text").and_then(|t| t.as_str()) {
                            events.push(CliStreamEvent::Output(text.to_string()));
                        }
                    }
                    Some("thinking_delta") => {
                        if let Some(thinking) = delta.get("thinking").and_then(|t| t.as_str()) {
                            events.push(CliStreamEvent::Thinking(thinking.to_string()));
                        }
                    }
                    _ => {}
                }
            }
        }
        Some("result") => {
            let is_error = value.get("is_error").and_then(|e| e.as_bool()).unwrap_or(false);
            if is_error {
                let error_msg = value
                    .get("error")
                    .and_then(|e| e.as_str())
                    .or_else(|| value.get("result").and_then(|r| r.as_str()))
                    .unwrap_or("Unknown error")
                    .to_string();
                events.push(CliStreamEvent::Error(error_msg));
            }

            // Extract usage
            if let Some(usage) = value.get("usage") {
                let prompt_tokens = usage
                    .get("input_tokens")
                    .and_then(|t| t.as_u64())
                    .unwrap_or(0);
                let completion_tokens = usage
                    .get("output_tokens")
                    .and_then(|t| t.as_u64())
                    .unwrap_or(0);
                events.push(CliStreamEvent::Usage {
                    prompt_tokens,
                    completion_tokens,
                });
            }

            // Claude usually repeats the assistant's answer in the final result.
            if include_result_text && !is_error
                && let Some(result_str) = value.get("result").and_then(|r| r.as_str())
                && !result_str.is_empty()
            {
                events.push(CliStreamEvent::Output(result_str.to_string()));
            }
        }
        _ => {}
    }

    events
}

/// Parses JSONL output from `codex exec --json`.
pub fn parse_codex_jsonl_line(line: &str) -> Vec<CliStreamEvent> {
    parse_codex_line(line, &mut CodexMessages::default())
}

/// Track public text per item so a cumulative update or completion does not
/// repeat already streamed text. A new item can legitimately say the same thing.
#[derive(Default)]
struct CodexMessages {
    by_id: HashMap<String, usize>,
    text: Vec<String>,
}

impl CodexMessages {
    fn message(&mut self, id: &str) -> &mut String {
        let index = *self.by_id.entry(id.into()).or_insert_with(|| {
            self.text.push(String::new());
            self.text.len() - 1
        });
        &mut self.text[index]
    }
}

fn parse_codex_line(line: &str, messages: &mut CodexMessages) -> Vec<CliStreamEvent> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }

    let value: serde_json::Value = match serde_json::from_str(trimmed) {
        Ok(v) => v,
        Err(_) => return Vec::new(),
    };

    let mut events = Vec::new();

    let kind = value["type"].as_str();
    // Only the public text delta events carry assistant output. Other delta
    // payloads may contain reasoning, tool arguments, or command output.
    let public_delta = match kind {
        Some("response.output_text.delta") => Some((&value["item_id"], &value["delta"])),
        None if value["method"] == "item/agentMessage/delta" => {
            Some((&value["params"]["itemId"], &value["params"]["delta"]))
        }
        _ => None,
    };
    if let Some((id, delta)) = public_delta
        && let Some(text) = delta.as_str().filter(|s| !s.is_empty())
    {
        messages.message(id.as_str().unwrap_or_default()).push_str(text);
        events.push(CliStreamEvent::Output(text.into()));
    }

    match kind {
        Some("item.completed") | Some("item.updated") => {
            if let Some(item) = value.get("item") {
                match item.get("type").and_then(|t| t.as_str()) {
                    Some("reasoning") => {
                        if let Some(text) = item.get("text").and_then(|t| t.as_str()) {
                            events.push(CliStreamEvent::Thinking(text.to_string()));
                        }
                    }
                    Some("agent_message") => {
                        if let Some(text) = item["text"].as_str() {
                            let id = item["id"].as_str().unwrap_or_default();
                            let previous = messages.message(id);
                            if let Some(suffix) = text.strip_prefix(previous.as_str()) {
                                if !suffix.is_empty() {
                                    events.push(CliStreamEvent::Output(suffix.into()));
                                    previous.push_str(suffix);
                                }
                            } else {
                                // An edit is not a delta. Keep the authoritative answer
                                // without appending the replacement to the live stream.
                                text.clone_into(previous);
                            }
                            // Legacy bridges may omit IDs. Scope those updates to one message.
                            if id.is_empty() && kind == Some("item.completed") {
                                messages.by_id.remove(id);
                            }
                        }
                    }
                    Some("command_execution") => {
                        if let Some(command) = item.get("command").and_then(|c| c.as_str()) {
                            events.push(CliStreamEvent::ToolCall(format!("bash({})", command)));
                        }
                    }
                    Some("mcp_tool_call") => {
                        let tool = item
                            .get("tool")
                            .and_then(|t| t.as_str())
                            .unwrap_or("unknown");
                        let args = item
                            .get("args")
                            .map(|a| a.to_string())
                            .unwrap_or_default();
                        events.push(CliStreamEvent::ToolCall(format!("{}({})", tool, args)));
                    }
                    _ => {}
                }
            }
        }
        Some("turn.completed") => {
            messages.by_id.clear();
            if let Some(usage) = value.get("usage") {
                let prompt_tokens = usage
                    .get("input_tokens")
                    .and_then(|t| t.as_u64())
                    .unwrap_or(0);
                let completion_tokens = usage
                    .get("output_tokens")
                    .and_then(|t| t.as_u64())
                    .unwrap_or(0);
                events.push(CliStreamEvent::Usage {
                    prompt_tokens,
                    completion_tokens,
                });
            }
        }
        Some("error") | Some("turn.failed") => {
            let error_msg = value
                .get("error")
                .and_then(|e| e.as_str().or_else(|| e.get("message")?.as_str()))
                .or_else(|| value.get("message").and_then(|m| m.as_str()))
                .unwrap_or("Unknown error")
                .to_string();
            events.push(CliStreamEvent::Error(error_msg));
        }
        _ => {}
    }

    events
}

/// Result from a CLI bridge prompt execution.
#[derive(Debug, Clone)]
pub struct CliBridgeResult {
    pub ok: bool,
    pub content: String,
    pub reasoning: String,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub error: Option<String>,
}

/// Runs a prompt through a subscription CLI bridge.
pub async fn run_cli_bridge_prompt<F>(
    kind: SubscriptionBridgeKind,
    model: Option<&str>,
    system: Option<&str>,
    prompt: &str,
    workspace: Option<&Path>,
    timeout_secs: u64,
    on_event: F,
) -> Result<CliBridgeResult, String>
where
    F: FnMut(SwarmTokenKind, &str),
{
    CliBridge {
        workspace,
        timeout_secs,
        secrets_env: None,
        account: None,
        delegate_id: None,
    }
    .run_cli_bridge_prompt(kind, model, system, prompt, on_event)
    .await
}

/// Daemon calls use the same prompt runner but strip the daemon's provider keys
/// from the child environment, just like Swarm Chat.
pub(crate) struct CliBridge<'a> {
    pub workspace: Option<&'a Path>,
    pub timeout_secs: u64,
    pub secrets_env: Option<&'a Path>,
    pub account: Option<&'a murmur_core::AgentAccount>,
    pub delegate_id: Option<&'a str>,
}

impl CliBridge<'_> {
    pub(crate) async fn run_cli_bridge_prompt(
        self,
        kind: SubscriptionBridgeKind,
        model: Option<&str>,
        system: Option<&str>,
        prompt: &str,
        on_event: impl FnMut(SwarmTokenKind, &str),
    ) -> Result<CliBridgeResult, String> {
        let Self { workspace, timeout_secs, secrets_env, account, delegate_id } = self;
        // Build the full prompt with system if provided
        let full_prompt = match system {
            Some(sys) => format!("{}\n\n{}", sys, prompt),
            None => prompt.to_string(),
        };

        // Keep this directory alive for the whole command, including the final wait.
        let temporary;
        let cwd = match workspace {
            Some(path) => path,
            None => {
                temporary = tempfile::tempdir().map_err(|e| format!("Cannot create CLI workspace: {e}"))?;
                temporary.path()
            }
        };
        let mut cmd = match kind {
            SubscriptionBridgeKind::ClaudeCli => {
                let mut cmd = Command::new("claude");
                cmd.args(["-p", "--output-format", "stream-json", "--verbose", "--permission-mode", "default"]);
                cmd
            }
            SubscriptionBridgeKind::CodexCli => {
                let mut cmd = Command::new("codex");
                cmd.args(["exec", "--json"]);
                if workspace.is_none() {
                    cmd.arg("--skip-git-repo-check");
                }
                cmd
            }
            SubscriptionBridgeKind::AntigravityCli => {
                let path = find_in_path("agy").ok_or("Antigravity CLI (agy) is not installed")?;
                let path = std::path::absolute(path).map_err(|e| format!("Cannot resolve agy: {e}"))?;
                Command::new(path)
            }
        };
        prompt_args(&mut cmd, kind, model, &full_prompt)?;
        if let Some(path) = secrets_env {
            for key in murmur_core::list_secret_env_keys(path) {
                cmd.env_remove(key);
            }
        }
        cmd.env_remove("MURMUR_DELEGATE_ID").env_remove("MURMUR_ACCOUNT");
        if let Some(id) = delegate_id {
            cmd.env("MURMUR_DELEGATE_ID", id);
        }
        if let Some(account) = account {
            account.apply(cmd.as_std_mut());
        }
        cmd.current_dir(cwd);
        run_bridge_command(cmd, kind, timeout_secs, on_event).await
    }
}

/// Pass untrusted prompts as data. Antigravity consumes a flag value, unlike
/// Claude and Codex which take a positional argument after the option terminator.
fn prompt_args(
    cmd: &mut Command,
    kind: SubscriptionBridgeKind,
    model: Option<&str>,
    prompt: &str,
) -> Result<(), String> {
    let explicit_model = model
        .map(str::trim)
        .filter(|m| !m.is_empty() && !m.eq_ignore_ascii_case("default"));
    if let Some(model) = explicit_model {
        if model.starts_with('-') {
            return Err("CLI model names cannot start with '-'".to_string());
        }
        cmd.arg("--model").arg(model);
    }
    if kind == SubscriptionBridgeKind::AntigravityCli {
        // A delegated prompt stays in the supervised process group. Interactive
        // slash commands and skills belong to the separately managed ACP session.
        cmd.args(["--sandbox", "--no-server", "--disable-slash-commands"]);
        if prompt.starts_with('-') {
            cmd.arg(format!("--print={prompt}"));
        } else {
            cmd.arg("--print").arg(prompt);
        }
    } else {
        cmd.arg("--").arg(prompt);
    }
    Ok(())
}

const MAX_AGY_OUTPUT: usize = 1024 * 1024;

/// Print mode is plain text, including JSON-looking answers. Emit complete
/// UTF-8 prefixes as they arrive without waiting for a newline or EOF.
async fn read_agy_output(
    stdout: impl tokio::io::AsyncRead + Unpin,
    content: &mut String,
    mut on_event: impl FnMut(SwarmTokenKind, &str),
) -> io::Result<()> {
    let mut stdout = stdout.take(MAX_AGY_OUTPUT as u64 + 1);
    let mut buf = [0u8; 4096];
    let mut pending = 0;
    loop {
        let read = stdout.read(&mut buf[pending..]).await?;
        if read == 0 && pending == 0 {
            return Ok(());
        }
        let len = pending + read;
        if content.len() + len > MAX_AGY_OUTPUT {
            return Err(io::Error::other("output exceeds 1 MiB"));
        }
        let text = match std::str::from_utf8(&buf[..len]) {
            Ok(text) => text,
            Err(error) if read != 0 && error.error_len().is_none() => {
                std::str::from_utf8(&buf[..error.valid_up_to()]).expect("valid UTF-8 prefix")
            }
            Err(error) => return Err(io::Error::new(io::ErrorKind::InvalidData, error)),
        };
        if !text.is_empty() {
            content.push_str(text);
            on_event(SwarmTokenKind::Output, text);
        }
        let consumed = text.len();
        pending = len - consumed;
        buf.copy_within(consumed..len, 0);
    }
}

async fn run_bridge_command(
    mut cmd: Command,
    kind: SubscriptionBridgeKind,
    timeout_secs: u64,
    mut on_event: impl FnMut(SwarmTokenKind, &str),
) -> Result<CliBridgeResult, String> {
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    let binary_name = kind.display_name();
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);

    let mut child = cmd.spawn().map_err(|e| format!("Failed to spawn {binary_name}: {e}"))?;
    #[cfg(unix)]
    let mut group = crate::orchestrator::worker::KillGroup(
        child.id().and_then(|id| rustix::process::Pid::from_raw(id as i32)),
    );
    let stdout = child.stdout.take().ok_or("Failed to capture stdout")?;
    let mut stderr = child.stderr.take().ok_or("Failed to capture stderr")?;
    let mut result = CliBridgeResult {
        ok: false,
        content: String::new(),
        reasoning: String::new(),
        prompt_tokens: 0,
        completion_tokens: 0,
        error: None,
    };

    let read_stdout = async {
        if kind == SubscriptionBridgeKind::AntigravityCli {
            return read_agy_output(stdout, &mut result.content, &mut on_event).await;
        }
        let mut lines = BufReader::new(stdout);
        let mut line = String::new();
        let mut messages = CodexMessages::default();
        while lines.read_line(&mut line).await? != 0 {
            let events = if kind == SubscriptionBridgeKind::CodexCli {
                parse_codex_line(&line, &mut messages)
            } else {
                parse_claude_line(&line, result.content.is_empty())
            };
            line.clear();
            for event in events {
                match event {
                    CliStreamEvent::Thinking(text) => {
                        result.reasoning.push_str(&text);
                        on_event(SwarmTokenKind::Thinking, &text);
                    }
                    CliStreamEvent::Output(text) => {
                        if kind == SubscriptionBridgeKind::ClaudeCli {
                            result.content.push_str(&text);
                        }
                        on_event(SwarmTokenKind::Output, &text);
                    }
                    CliStreamEvent::ToolCall(text) => on_event(SwarmTokenKind::ToolCall, &text),
                    CliStreamEvent::Usage { prompt_tokens, completion_tokens } => {
                        result.prompt_tokens = prompt_tokens;
                        result.completion_tokens = completion_tokens;
                    }
                    CliStreamEvent::Error(err) => result.error = Some(err),
                }
            }
        }
        if kind == SubscriptionBridgeKind::CodexCli {
            result.content = messages.text.concat();
        }
        Ok::<_, std::io::Error>(())
    };
    // Drain diagnostics concurrently so a full stderr pipe cannot stall the CLI.
    let mut diagnostics = Vec::new();
    let read_stderr = async {
        (&mut stderr).take(16 * 1024).read_to_end(&mut diagnostics).await?;
        tokio::io::copy(&mut stderr, &mut tokio::io::sink()).await
    };
    let run = async { tokio::try_join!(read_stdout, read_stderr, child.wait()) };
    let (_, _, status) = timeout_at(deadline, run)
        .await
        .map_err(|_| format!("{binary_name} timed out after {timeout_secs} seconds"))?
        .map_err(|e| format!("Error running {binary_name}: {e}"))?;
    #[cfg(unix)]
    {
        group.0 = None;
    }

    if kind == SubscriptionBridgeKind::AntigravityCli && status.success() && result.content.trim().is_empty() {
        result.error = Some("Antigravity CLI returned no text".into());
    }
    result.ok = status.success() && result.error.is_none();
    if !status.success() && result.error.is_none() {
        let stderr = String::from_utf8_lossy(&diagnostics);
        result.error = Some(if stderr.trim().is_empty() {
            format!("{binary_name} exited with {status}")
        } else {
            stderr.trim().to_owned()
        });
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn fake_agy(dir: &Path, body: &str) -> Command {
        // Pass the synthetic program as an argument. An executable rewritten between
        // calls races parallel test processes that still have its inode open.
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-ec", body, "agy"]);
        cmd.current_dir(dir);
        cmd
    }

    #[tokio::test]
    async fn agy_streams_before_newline_and_keeps_split_utf8_intact() {
        use tokio::io::AsyncWriteExt;
        let (reader, mut writer) = tokio::io::duplex(32);
        let (sent, mut received) = tokio::sync::mpsc::unbounded_channel();
        let mut content = String::new();
        let read = read_agy_output(reader, &mut content, |kind, chunk| {
            assert_eq!(kind, SwarmTokenKind::Output);
            sent.send(chunk.to_owned()).unwrap();
        });
        let write = async {
            writer.write_all(b"Caf\xc3").await.unwrap();
            assert_eq!(received.recv().await.as_deref(), Some("Caf"));
            writer.write_all(b"\xa9\n").await.unwrap();
            writer.shutdown().await.unwrap();
        };
        tokio::time::timeout(Duration::from_secs(2), async {
            let (result, ()) = tokio::join!(read, write);
            result.unwrap();
        }).await.unwrap();
        assert_eq!(received.try_recv().unwrap(), "é\n");
        assert!(received.try_recv().is_err());
        assert_eq!(content, "Café\n");
    }

    #[tokio::test]
    async fn agy_rejects_invalid_or_incomplete_utf8_without_replacement_text() {
        for bytes in [b"\xff", b"\xc3"] {
            let error = read_agy_output(&bytes[..], &mut String::new(), |_, _| panic!("invalid text"))
                .await.unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn codex_sends_only_new_public_output_from_deltas_and_snapshots() {
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg(r#"
            echo '{"type":"response.reasoning_summary_text.delta","delta":"private"}'
            echo '{"method":"item/reasoning/textDelta","params":{"itemId":"m","delta":"private"}}'
            echo '{"type":"response.output_text.delta","item_id":"m","delta":"Hi"}'
            echo '{"method":"item/agentMessage/delta","params":{"itemId":"m","delta":"!"}}'
            echo '{"type":"item.updated","item":{"type":"agent_message","id":"m","text":"Hi! More"}}'
            echo '{"type":"item.completed","item":{"type":"agent_message","id":"m","text":"Hi! More"}}'
            echo '{"type":"item.completed","item":{"type":"agent_message","id":"n","text":" More"}}'
            echo '{"type":"turn.completed","usage":{"output_tokens":7}}'
        "#);
        let mut streamed = Vec::new();
        let result = run_bridge_command(cmd, SubscriptionBridgeKind::CodexCli, 5, |event, chunk| {
            assert_eq!(event, SwarmTokenKind::Output);
            streamed.push(chunk.to_owned());
        }).await.unwrap();
        assert!(result.ok);
        assert_eq!(streamed, ["Hi", "!", " More", " More"]);
        assert_eq!(result.content, streamed.concat());
        assert_eq!(result.completion_tokens, 7);
    }

    #[test]
    fn codex_revisions_keep_the_final_answer_without_replaying_the_item() {
        let mut messages = CodexMessages::default();
        let update = r#"{"type":"item.updated","item":{"type":"agent_message","text":"Draft"}}"#;
        let final_line = r#"{"type":"item.completed","item":{"type":"agent_message","text":"Final"}}"#;
        assert_eq!(parse_codex_line(update, &mut messages), [CliStreamEvent::Output("Draft".into())]);
        assert!(parse_codex_line(final_line, &mut messages).is_empty());
        assert_eq!(messages.text, ["Final"]);
        assert_eq!(parse_codex_line(final_line, &mut messages), [CliStreamEvent::Output("Final".into())]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn agy_print_sandboxes_literal_prompts_and_preserves_text() {
        let kind = SubscriptionBridgeKind::AntigravityCli;
        let dir = tempfile::tempdir().unwrap();
        let fake = r#"
            printf '%s\0' "$@" > args
            printf '%s\n\n%s' 'First line' '{"type":"turn.failed"}'
        "#;
        for (model, prompt) in [
            (None, "First line\n$(touch unexpected)"),
            (Some(" DEFAULT "), "--mode=auto"),
            (Some("custom model"), "Text; touch unexpected"),
        ] {
            let mut cmd = fake_agy(dir.path(), fake);
            prompt_args(&mut cmd, kind, model, prompt).unwrap();
            let mut output = String::new();
            let result = run_bridge_command(cmd, kind, 5, |event, text| {
                assert_eq!(event, SwarmTokenKind::Output);
                output.push_str(text);
            }).await.unwrap();
            assert!(result.ok);
            assert_eq!(output, "First line\n\n{\"type\":\"turn.failed\"}");
            assert_eq!(result.content, output);
            assert!(!dir.path().join("unexpected").exists());
            let args = std::fs::read_to_string(dir.path().join("args")).unwrap();
            let mut expected = Vec::new();
            if model == Some("custom model") {
                expected.extend(["--model", "custom model"]);
            }
            expected.extend(["--sandbox", "--no-server", "--disable-slash-commands"]);
            if prompt == "--mode=auto" {
                expected.push("--print=--mode=auto");
            } else {
                expected.extend(["--print", prompt]);
            }
            assert_eq!(args.split_terminator('\0').collect::<Vec<_>>(), expected);
        }
        let mut cmd = fake_agy(dir.path(), fake);
        assert!(prompt_args(&mut cmd, kind, Some(" --mode=auto"), "hello").is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn agy_bounds_unterminated_output_and_handles_errors_and_deadlines() {
        let kind = SubscriptionBridgeKind::AntigravityCli;
        let dir = tempfile::tempdir().unwrap();
        let run = |body: &str| run_bridge_command(fake_agy(dir.path(), body), kind, 1, |_, _| {});
        let mut huge = Command::new("head");
        huge.arg("-c").arg((MAX_AGY_OUTPUT + 1).to_string()).arg("/dev/zero");
        let error = run_bridge_command(huge, kind, 10, |_, _| {}).await.unwrap_err();
        assert!(error.contains("exceeds"), "{error}");
        assert!(!run("exit 0").await.unwrap().ok);
        let failed = run("echo 'sign in' >&2; exit 2").await.unwrap();
        assert!(!failed.ok);
        assert_eq!(failed.error.as_deref(), Some("sign in"));
        let err = tokio::time::timeout(Duration::from_secs(4), run("exec sleep 10"))
            .await.expect("agy outlived its deadline").unwrap_err();
        assert!(err.contains("timed out"), "{err}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn one_deadline_includes_streaming_and_exit_after_eof() {
        for script in [
            "while :; do echo '{}'; sleep 0.05; done",
            "exec 1>&- 2>&-; sleep 10",
        ] {
            let mut cmd = Command::new("sh");
            cmd.arg("-c").arg(script);
            let run = run_bridge_command(cmd, SubscriptionBridgeKind::CodexCli, 1, |_, _| {});
            let err = tokio::time::timeout(Duration::from_secs(4), run)
                .await
                .expect("CLI outlived its timeout")
                .unwrap_err();
            assert!(err.contains("timed out"), "{err}");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn claude_stream_uses_the_final_result_only_as_a_fallback() {
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg(r#"
            echo '{"type":"assistant","message":{"content":[{"type":"text","text":"hello"}]}}'
            echo '{"type":"result","result":"hello","usage":{"output_tokens":3}}'
        "#);
        let result = run_bridge_command(cmd, SubscriptionBridgeKind::ClaudeCli, 5, |_, _| {})
            .await.unwrap();
        assert!(result.ok);
        assert_eq!(result.content, "hello");
        assert_eq!(result.completion_tokens, 3);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_failed_turn_is_an_error_even_if_the_cli_exits_successfully() {
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg(r#"echo '{"type":"turn.failed","error":{"message":"failed"}}'"#);
        let result = run_bridge_command(cmd, SubscriptionBridgeKind::CodexCli, 5, |_, _| {})
            .await.unwrap();
        assert!(!result.ok);
        assert_eq!(result.error.as_deref(), Some("failed"));
    }

    #[test]
    fn test_parse_claude_stream_json_line_thinking() {
        let line = r#"{"type":"assistant","message":{"content":[{"type":"thinking","thinking":"Let me think about this..."}]}}"#;
        let events = parse_claude_stream_json_line(line);
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0],
            CliStreamEvent::Thinking("Let me think about this...".to_string())
        );
    }

    #[test]
    fn test_parse_claude_stream_json_line_text() {
        let line = r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Hello world"}]}}"#;
        let events = parse_claude_stream_json_line(line);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0], CliStreamEvent::Output("Hello world".to_string()));
    }

    #[test]
    fn test_parse_claude_stream_json_line_tool_use() {
        let line = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"bash","input":"ls -la"}]}}"#;
        let events = parse_claude_stream_json_line(line);
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0],
            CliStreamEvent::ToolCall("bash(ls -la)".to_string())
        );
    }

    #[test]
    fn test_parse_claude_stream_json_line_result_usage() {
        let line = r#"{"type":"result","usage":{"input_tokens":10,"output_tokens":20}}"#;
        let events = parse_claude_stream_json_line(line);
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0],
            CliStreamEvent::Usage {
                prompt_tokens: 10,
                completion_tokens: 20
            }
        );
    }

    #[test]
    fn test_parse_claude_stream_json_line_error() {
        let line = r#"{"type":"result","is_error":true,"error":"Something went wrong"}"#;
        let events = parse_claude_stream_json_line(line);
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0],
            CliStreamEvent::Error("Something went wrong".to_string())
        );
    }

    #[test]
    fn test_parse_claude_stream_json_line_invalid() {
        let events = parse_claude_stream_json_line("not json");
        assert!(events.is_empty());
    }

    #[test]
    fn test_parse_codex_jsonl_line_reasoning() {
        let line = r#"{"type":"item.completed","item":{"type":"reasoning","text":"Thinking step by step"}}"#;
        let events = parse_codex_jsonl_line(line);
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0],
            CliStreamEvent::Thinking("Thinking step by step".to_string())
        );
    }

    #[test]
    fn test_parse_codex_jsonl_line_agent_message() {
        let line = r#"{"type":"item.completed","item":{"type":"agent_message","text":"Hello from agent"}}"#;
        let events = parse_codex_jsonl_line(line);
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0],
            CliStreamEvent::Output("Hello from agent".to_string())
        );
    }

    #[test]
    fn test_parse_codex_jsonl_line_command_execution() {
        let line = r#"{"type":"item.completed","item":{"type":"command_execution","command":"ls -la"}}"#;
        let events = parse_codex_jsonl_line(line);
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0],
            CliStreamEvent::ToolCall("bash(ls -la)".to_string())
        );
    }

    #[test]
    fn test_parse_codex_jsonl_line_turn_completed_usage() {
        let line = r#"{"type":"turn.completed","usage":{"input_tokens":5,"output_tokens":15}}"#;
        let events = parse_codex_jsonl_line(line);
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0],
            CliStreamEvent::Usage {
                prompt_tokens: 5,
                completion_tokens: 15
            }
        );
    }

    #[test]
    fn test_parse_codex_jsonl_line_turn_failed() {
        let line = r#"{"type":"turn.failed","error":"Execution failed"}"#;
        let events = parse_codex_jsonl_line(line);
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0],
            CliStreamEvent::Error("Execution failed".to_string())
        );
    }

    #[test]
    fn test_parse_codex_jsonl_line_invalid() {
        let events = parse_codex_jsonl_line("not json");
        assert!(events.is_empty());
    }

    #[test]
    fn test_probe_subscription_bridges_does_not_panic() {
        let results = probe_subscription_bridges();
        assert_eq!(results.len(), 3);
        let agy = results.iter().find(|r| r.kind == SubscriptionBridgeKind::AntigravityCli).unwrap();
        assert_eq!(agy.installed, agy.binary_path.is_some());
        assert!(!agy.logged_in && agy.account_hint.is_none());
        assert_eq!(agy.default_models, ["default"]);
        assert_eq!(agy.login_command, "agy login");
        assert!(results.iter().any(|r| r.kind == SubscriptionBridgeKind::ClaudeCli));
        assert!(results.iter().any(|r| r.kind == SubscriptionBridgeKind::CodexCli));
    }
}
