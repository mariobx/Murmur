//! Existing vendor conversations only. No session creation, resume or approval RPC.
use std::path::{Path, PathBuf};
use std::time::Duration;
use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};
use super::images::{self, Images};

// Only a bounded public tool name may cross into an attached transcript.
// Arguments, raw commands, results and reasoning stay in the vendor client.
pub(super) fn tool_name(name: &str) -> Option<&str> {
    (!name.is_empty() && name.len() <= 96 && name.bytes().all(|c|
        c.is_ascii_alphanumeric() || b"._:/-".contains(&c))).then_some(name)
}

/// Visit visible transcript entries newest first. Keep independent budgets so a
/// burst of tool calls cannot displace the conversation (or vice versa).
#[derive(Default)]
pub(super) struct RecentLines {
    rows: Vec<Value>,
    messages: usize,
    tools: usize,
}

impl RecentLines {
    pub(super) fn wants_messages(&self) -> bool { self.messages < 64 }
    pub(super) fn wants_tools(&self) -> bool { self.tools < 64 }
    pub(super) fn full(&self) -> bool { !self.wants_messages() && !self.wants_tools() }

    pub(super) fn message(&mut self, role: &str, text: &str) {
        if self.wants_messages() && !text.is_empty() {
            self.rows.push(json!({"role":role,"text":text.chars().take(8192).collect::<String>()}));
            self.messages += 1;
        }
    }

    pub(super) fn tool(&mut self, line: Value) {
        if self.wants_tools() {
            self.rows.push(line);
            self.tools += 1;
        }
    }

    pub(super) fn finish(mut self) -> Vec<Value> {
        self.rows.reverse();
        self.rows
    }
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Delivery {
    #[default]
    Queue,
    Auto,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    harness: String,
    folder: PathBuf,
    id: Option<String>,
    instance: Option<String>,
    text: Option<String>,
    #[serde(default)]
    images: Images,
    #[serde(default)]
    delivery: Delivery,
    #[serde(skip)]
    focused: bool,
}

#[derive(Deserialize)]
pub(super) struct View {
    #[serde(default)]
    focused: bool,
}

pub(super) async fn handle(
    axum::extract::State(state): axum::extract::State<std::sync::Arc<crate::state::DaemonState>>,
    peer: crate::api::OptionalPeerAddr,
    axum::extract::Query(view): axum::extract::Query<View>,
    body: Result<Json<Request>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let Json(mut req) = match body {
        Ok(body) => body,
        Err(error) => return images::invalid(error),
    };
    if req.harness == "antigravity" && !peer.is_loopback() {
        return (StatusCode::FORBIDDEN, Json(json!({"error":"Open Antigravity on this machine."}))).into_response();
    }
    if !req.images.urls().is_empty() {
        if !peer.is_loopback() {
            return (StatusCode::FORBIDDEN, Json(json!({"error":images::LOCAL_ONLY}))).into_response();
        }
        if req.harness != "codex" || !cfg!(unix) {
            return (StatusCode::CONFLICT, Json(json!({"error":"This live chat does not support images."}))).into_response();
        }
        // An image without a caption is still a send and must pass the same routing checks.
        req.text.get_or_insert_with(String::new);
    }
    req.focused = view.focused && req.id.is_some() && req.text.is_none();
    // Claude first lists open chats, then reads the selected chat via the SDK.
    let seconds = if req.harness == "claude-code" && req.id.is_some() { 11 } else { 6 };
    let result = tokio::time::timeout(Duration::from_secs(seconds), query(&mut req, &state.config.secrets_env_path)).await;
    match result {
        Ok(Ok(data)) => ([("cache-control", "no-store")], Json(data)).into_response(),
        other => {
            let error = match other {
                Ok(Err(reason)) => reason,
                _ if req.text.is_some() => "Delivery uncertain. Check the vendor chat before retrying.".into(),
                _ => "Live chat discovery timed out.".into(),
            };
            (StatusCode::CONFLICT, Json(json!({"error":error}))).into_response()
        }
    }
}

async fn query(req: &mut Request, secrets_env: &Path) -> Result<Value, String> {
    if !req.folder.is_absolute() || !req.folder.is_dir() {
        return Err("Choose the full project folder.".into());
    }
    req.folder = req.folder.canonicalize().map_err(|_| "Cannot open that folder.")?;
    if let Some(text) = &req.text {
        if req.id.is_none() || req.instance.is_none() || text.len() > 65536
            || (text.trim().is_empty() && req.images.urls().is_empty())
        {
            return Err("Select an open chat and send an image or up to 65536 bytes of text.".into());
        }
        if text.split_whitespace().next().and_then(|s| s.strip_prefix('/')).is_some_and(super::is_command_name) {
            return Err("Run that command in the vendor terminal or IDE.".into());
        }
    }
    #[cfg(unix)]
    if req.harness == "codex" {
        return codex::query(req, &codex::socket()?).await;
    }
    if req.text.is_some() {
        return Err("This conversation is view only. Reply in its original client.".into());
    }
    if req.harness == "antigravity" {
        return super::antigravity::discover(&req.folder, req.id.as_deref(), secrets_env).await;
    }
    let threads = match req.harness.as_str() {
        "claude-code" => super::claude_live::discover(&req.folder).await?,
        #[cfg(not(unix))]
        "codex" => return Err("Live Codex requires its shared Unix socket. Use the original client.".into()),
        _ => super::vendor_live::discover(&req.harness, &req.folder).await?,
    };
    if req.harness == "claude-code" && let Some(id) = &req.id {
        return Ok(match super::claude_messages::read(&req.folder, id, &threads).await {
            Ok(lines) => json!({"threads":threads,"lines":lines,"notice":"View only. Reply in Claude Code."}),
            Err(reason) => json!({"threads":threads,"lines":[],"notice":reason}),
        });
    }
    Ok(json!({"threads":threads,"notice":"View only. Read and reply in the original client."}))
}

/// Whether another program has this saved chat open. An error means that this can't be known, so
/// the chat must not be continued: two programs would write to it without seeing each other.
pub(super) async fn already_open(
    name: &str, folder: &Path, id: &str, account: Option<&murmur_core::AgentAccount>,
) -> Result<bool, String> {
    if name.eq_ignore_ascii_case("antigravity") {
        return super::antigravity::is_open(id, account.map(|a| a.home.as_path()));
    }
    let vendor = account.map_or_else(
        || murmur_core::normalize_harness_name(name).to_lowercase(),
        |account| account.vendor.to_string(),
    );
    match vendor.as_str() {
        "claude" | "claude code" => {
            let claude = crate::cli_bridge::find_in_path("claude");
            super::claude_live::is_open(claude.as_deref(), folder, id, account).await
        }
        #[cfg(unix)]
        "codex" => {
            // A named account has its own server. Never ask the default one about it.
            let socket = match account {
                Some(account) => account.home.join("app-server-control/app-server-control.sock"),
                None => codex::socket()?,
            };
            codex::is_open(&socket, folder, id).await
        }
        "opencode" | "poe" if account.is_none() => {
            let address = match std::env::var("MURMUR_OPENCODE_ADDR") {
                Ok(value) => value,
                Err(std::env::VarError::NotPresent) => return Ok(false),
                Err(_) => return Err("Invalid OpenCode server address.".into()),
            };
            super::vendor_live::opencode_running(&address, id).await
        }
        // The other adapters have no live server that Murmur knows. The ACP
        // process still has to confirm the chat via session/list.
        _ => Ok(false),
    }
}

#[cfg(unix)]
#[derive(Debug, PartialEq)]
pub(crate) struct WorkerUpdate {
    pub prompt: Option<String>,
    pub message: Option<(String, String)>,
}

#[cfg(unix)]
mod codex {
    mod questions;
    #[cfg(test)]
    mod tests;
    use super::*;
    use std::io::ErrorKind;
    use std::os::unix::fs::MetadataExt;
    use futures_util::{SinkExt, StreamExt};
    use tokio::net::UnixStream;
    use tokio_tungstenite::{WebSocketStream, client_async, tungstenite::Message};

    const DOWN: &str = "Codex shared server unavailable. Open Codex or use Saved for a closed chat.";
    const STALE: &str = "The original chat or server changed. Select an open chat again.";
    const UNCERTAIN: &str = "Queue receipt unavailable. Check Codex before retrying.";
    const STEER_UNCERTAIN: &str = "Steering receipt unavailable. Check Codex before retrying.";
    const NO_TURN: &str = "Cannot confirm the active Codex turn. Refresh the chat before sending.";
    type Socket = WebSocketStream<UnixStream>;

    pub(super) fn socket() -> Result<PathBuf, String> {
        let home = std::env::var_os("CODEX_HOME").map(PathBuf::from)
            .or_else(|| dirs::home_dir().map(|p| p.join(".codex"))).ok_or(DOWN)?;
        Ok(home.join("app-server-control/app-server-control.sock"))
    }

    fn instance(path: &Path) -> Result<String, String> {
        let m = path.metadata().map_err(|_| DOWN)?;
        Ok(format!("{}-{}-{}-{}", m.dev(), m.ino(), m.ctime(), m.ctime_nsec()))
    }

    async fn rpc(ws: &mut Socket, method: &str, params: Value) -> Result<Value, String> {
        // Move the input into the envelope to keep one copy of each encoded image.
        let mut msg = json!({"jsonrpc":"2.0","id":1,"method":method});
        msg["params"] = params;
        let frame = Message::Text(msg.to_string().into());
        drop(msg);
        ws.send(frame).await.map_err(|_| DOWN)?;
        while let Some(Ok(message)) = ws.next().await {
            let Message::Text(text) = message else { continue };
            let mut reply: Value = serde_json::from_str(&text).map_err(|_| DOWN)?;
            if reply["id"] != 1 || reply.get("method").is_some() { continue; }
            // Older servers can still show a transcript without queue inspection.
            if method == "thread/queue/list" && reply["error"]["code"] == -32601 {
                return Ok(json!({"data":[]}));
            }
            if !reply["error"].is_null() || reply["result"].is_null() {
                return Err("Codex does not support this operation here. Use its original client.".into());
            }
            return Ok(reply["result"].take());
        }
        Err(DOWN.into())
    }

    fn matches(thread: &Value, id: &str, folder: &Path) -> bool {
        thread["id"] == id && thread["parentThreadId"].is_null()
            && matches!(thread["status"]["type"].as_str(), Some("active" | "idle"))
            && matches!(thread["source"].as_str(), Some("cli" | "vscode" | "appServer" | "desktop"))
            && thread["cwd"].as_str().and_then(|s| {
                let cwd = Path::new(s);
                cwd.is_absolute().then(|| cwd.canonicalize().ok()).flatten()
            }).as_deref() == Some(folder)
    }

    fn user_text(parts: &Value) -> String {
        let parts = parts.as_array().into_iter().flatten();
        let count = parts.clone().filter(|part| matches!(part["type"].as_str(), Some("image" | "localImage"))).count();
        let text = parts.filter(|part| part["type"] == "text").filter_map(|part| part["text"].as_str())
            .collect::<Vec<_>>().join("\n");
        images::history(text, count)
    }

    fn visible(item: &Value) -> bool {
        let moderation = &item["moderation"];
        !["hidden", "isHidden", "private", "blocked", "isBlocked", "moderated", "secret", "isSecret", "is_secret"]
            .iter().any(|key| item[*key] == true)
            && moderation["blocked"] != true && moderation["moderated"] != true
            && (item["type"] != "userMessage" || item["content"].as_array().is_none_or(|parts| parts.iter().all(visible)))
            && (moderation["display"]["mode"].is_null() || moderation["display"]["mode"] == "show")
            && (item["phase"].is_null() || matches!(item["phase"].as_str(),
                Some("commentary" | "partial_answer" | "final_answer" | "finalAnswer")))
    }

    fn pending(queue: &Value) -> Vec<String> {
        queue["data"].as_array().into_iter().flatten()
            .map(|entry| user_text(&entry["input"]))
            .filter(|text| !text.trim().is_empty() && !questions::tagged(text))
            .take(64).map(|text| text.chars().take(8192).collect()).collect()
    }

    fn tool_line(item: &Value, running: bool) -> Option<Value> {
        let kind = item["type"].as_str()?;
        let title = match kind {
            "commandExecution" => "Run command".to_owned(),
            "fileChange" => "Edit files".to_owned(),
            "webSearch" => "Web search".to_owned(),
            "imageView" => "View image".to_owned(),
            "mcpToolCall" | "dynamicToolCall" | "collabAgentToolCall" => {
                let name = super::tool_name(item["tool"].as_str()?)?;
                if kind == "mcpToolCall" { format!("MCP · {name}") } else { name.to_owned() }
            }
            _ => return None,
        };
        let status = match item["status"].as_str() {
            Some("inProgress" | "running") if running => "in_progress",
            Some("completed") if item["exitCode"].as_i64().is_some_and(|n| n != 0) => "failed",
            Some("completed" | "success") => "completed",
            Some("failed" | "error" | "declined") => "failed",
            Some("cancelled" | "canceled" | "interrupted") => "cancelled",
            _ => "called",
        };
        Some(json!({"role":"tool","text":title,"status":status}))
    }

    fn lines(turns: &Value) -> Vec<Value> {
        let mut lines = RecentLines::default();
        for turn in turns["data"].as_array().into_iter().flatten() {
            let Some(items) = turn["items"].as_array() else { continue };
            let questions = lines.wants_messages().then(|| questions::collect(turn));
            for (i, item) in items.iter().enumerate().rev() {
                if !visible(item) || questions::is_question(item) { continue; }
                match item["type"].as_str() {
                    Some("userMessage") if lines.wants_messages() => {
                        let text = user_text(&item["content"]);
                        if !questions::tagged(&text) {
                            lines.message("user", &text);
                        } else if let Some(replies) = questions.as_ref().and_then(|q| q.answered.get(&i)) {
                            for reply in replies.iter().rev() {
                                lines.message("user", &reply.answer);
                                lines.message("agent", &reply.question);
                            }
                        }
                    }
                    Some("agentMessage") => lines.message("agent", item["text"].as_str().unwrap_or_default()),
                    _ if lines.wants_tools() => {
                        if let Some(line) = tool_line(item, turn["status"] == "inProgress") {
                            lines.tool(line);
                        }
                    }
                    _ => {}
                }
                if lines.full() { break; }
            }
            if lines.full() { break; }
        }
        lines.finish()
    }

    #[test]
    fn tool_bursts_preserve_recent_chat_across_turns() {
        let old: Vec<_> = (0..70).map(|n| json!({"type":"agentMessage","text":n.to_string()})).collect();
        let mut current: Vec<_> = (0..70).map(|n|
            json!({"type":"dynamicToolCall","tool":format!("tool{n}"),"arguments":"secret"})
        ).collect();
        current.push(json!({"type":"userMessage","content":[{"type":"text","text":"continue"}]}));
        let rows = lines(&json!({"data":[{"items":current},{"items":old}]}));
        assert_eq!(rows.len(), 128);
        assert_eq!(rows[0]["text"], "7");
        assert_eq!(rows[62]["text"], "69");
        assert_eq!(rows[63]["text"], "tool6");
        assert_eq!(rows[126]["text"], "tool69");
        assert_eq!(rows[127]["text"], "continue");
        assert!(!json!(rows).to_string().contains("secret"));
    }

    #[test]
    fn visible_calls_have_names_and_status_but_no_arguments_or_results() {
        let out = lines(&json!({"data":[{"status":"inProgress","items":[
            {"type":"commandExecution","command":"SECRET","status":"completed","exitCode":1},
            {"type":"mcpToolCall","tool":"list_fleet","status":"inProgress","arguments":"SECRET","result":"SECRET"},
            {"type":"fileChange","hidden":true,"status":"completed"},
            {"type":"dynamicToolCall","tool":"SECRET input"},
            {"type":"reasoning","text":"SECRET"}
        ]}]}));
        assert_eq!(out, vec![
            json!({"role":"tool","text":"Run command","status":"failed"}),
            json!({"role":"tool","text":"MCP · list_fleet","status":"in_progress"})
        ]);
    }

    async fn connect(path: &Path, server: &str) -> Result<(Socket, Vec<String>), String> {
        let socket = UnixStream::connect(path).await.map_err(|_| DOWN)?;
        if instance(path)? != server { return Err(STALE.into()); }
        let (mut ws, _) = client_async("ws://localhost/", socket).await.map_err(|_| DOWN)?;
        rpc(&mut ws, "initialize", json!({"clientInfo":{"name":"murmur","version":env!("CARGO_PKG_VERSION")},
            "capabilities":{"experimentalApi":true}})).await?;
        ws.send(Message::Text(json!({"method":"initialized"}).to_string().into())).await.map_err(|_| DOWN)?;
        let list = rpc(&mut ws, "thread/loaded/list", json!({"limit":128})).await?;
        if list["nextCursor"].is_string() { return Err("Too many open chats. Choose in Codex.".into()); }
        let ids = list["data"].as_array().ok_or(DOWN)?;
        Ok((ws, ids.iter().filter_map(Value::as_str).map(str::to_owned).collect()))
    }

    // Read only explicitly tracked executions. Never resume a thread, page through
    // conversation history, or return command text/output to the caller.
    pub(super) async fn command_results(
        path: &Path, thread: &str, turn: Option<&str>, ids: &[String],
    ) -> Option<Vec<(String, bool)>> {
        let server = instance(path).ok()?;
        let (mut ws, loaded) = connect(path, &server).await.ok()?;
        if !loaded.iter().any(|id| id == thread) { return None; }
        // Some hook bridges forward session_id and tool_use_id only. Ask the same
        // loaded thread for one turn ID without loading any messages or outputs.
        // Even if the turn advances, only exact requested execution IDs can finish.
        let latest;
        let turn = match turn {
            Some(id) => id,
            None => {
                latest = rpc(&mut ws, "thread/turns/list", json!({
                    "threadId":thread, "limit":1, "itemsView":"notLoaded", "deferImages":true
                })).await.ok()?;
                latest["data"][0]["id"].as_str().filter(|s| !s.is_empty())?
            }
        };
        let response = rpc(&mut ws, "thread/items/read", json!({
            "threadId":thread, "turnId":turn, "itemIds":ids, "deferImages":true,
            "deferOutput":{"commandExecution":true}
        })).await.ok()?;
        if instance(path).ok()? != server { return None; }
        let mut results = Vec::new();
        for entry in response["data"].as_array()? {
            let item = &entry["item"];
            if entry["turnId"] != turn || item["type"] != "commandExecution" || !visible(item) { continue; }
            let Some(id) = item["id"].as_str() else { continue };
            if !ids.iter().any(|asked| asked == id) { continue; }
            let ok = match item["status"].as_str() {
                Some("completed") => item["exitCode"].is_null() || item["exitCode"] == 0,
                Some("failed" | "declined") => false,
                _ => continue,
            };
            results.push((id.to_owned(), ok));
        }
        Some(results)
    }

    /// Recover an already-open session after a daemon restart, when the first
    /// hook may be from a tool running in another checkout. No turn data.
    pub(super) async fn project(path: &Path, session: &str) -> Option<(String, PathBuf)> {
        let server = instance(path).ok()?;
        let (mut ws, ids) = connect(path, &server).await.ok()?;
        let mut id = session.to_string();
        for _ in 0..8 {
            if !ids.contains(&id) { return None; }
            let result = rpc(&mut ws, "thread/read", json!({"threadId":id,"includeTurns":false})).await.ok()?;
            let thread = &result["thread"];
            if thread["id"] != id { return None; }
            if let Some(parent) = thread["parentThreadId"].as_str() {
                id = parent.to_string();
                continue;
            }
            let path_cwd = Path::new(thread["cwd"].as_str()?);
            if !path_cwd.is_absolute() { return None; }
            let folder = path_cwd.canonicalize().ok()?;
            if instance(path).ok()? != server || !matches(thread, &id, &folder) { return None; }
            return Some((id, folder));
        }
        None
    }

    // Read only a currently loaded child of this exact parent. Never resume a
    // conversation or fall back to the parent's messages or an earlier turn.
    pub(super) async fn public_output(path: &Path, parent: &str, child: &str) -> Option<WorkerUpdate> {
        if parent == child || parent.is_empty() || child.is_empty() { return None; }
        let server = instance(path).ok()?;
        let (mut ws, ids) = connect(path, &server).await.ok()?;
        if ![parent, child].iter().all(|id| ids.iter().any(|loaded| loaded == id)) { return None; }
        // The hook cache groups nested workers under the root conversation.
        // Check every intermediate relationship before reading any turn.
        let mut id = child.to_owned();
        for depth in 0..8 {
            if id == parent { break; }
            if !ids.contains(&id) { return None; }
            let info = rpc(&mut ws, "thread/read", json!({"threadId":id,"includeTurns":false})).await.ok()?;
            let thread = &info["thread"];
            if thread["id"] != id || (depth == 0 && thread["status"]["type"] != "active") { return None; }
            id = thread["parentThreadId"].as_str()?.to_owned();
        }
        if id != parent { return None; }
        let turns = rpc(&mut ws, "thread/turns/list",
            json!({"threadId":child,"limit":1,"itemsView":"full","deferImages":true})).await.ok()?;
        if instance(path).ok()? != server { return None; }
        let turn = &turns["data"][0];
        if turn["status"] != "inProgress" { return None; }
        Some(WorkerUpdate { prompt: worker_prompt(turn), message: public_message(turn) })
    }

    // Use only the first user item of this verified child's current turn.
    // An invisible prompt must never fall through to a later steer or tool output.
    fn worker_prompt(turn: &Value) -> Option<String> {
        let item = turn["items"].as_array()?.iter().find(|v| v["type"] == "userMessage")?;
        let allowed = |v: &Value| visible(v) && crate::hooks::public_hook_content(v);
        if !allowed(item) || item["isSteer"] == true || !allowed(turn) { return None; }
        let parts = item["content"].as_array()?;
        let mut text = String::new();
        for part in parts {
            if part["type"] != "text" || !allowed(part) { return None; }
            let chunk = part["text"].as_str()?;
            if text.len() + chunk.len() > 128 * 1024 { return None; }
            text.push_str(chunk);
        }
        (!text.trim().is_empty() && !questions::tagged(&text)).then_some(text)
    }

    fn public_message(turn: &Value) -> Option<(String, String)> {
        if turn["status"] != "inProgress" { return None; }
        let message = turn["items"].as_array()?.iter().rev()
            .find(|item| item["type"] == "agentMessage")?;
        if !visible(message) || questions::is_question(message) { return None; }
        let id = message["id"].as_str().filter(|s| !s.is_empty() && s.len() <= 256)?;
        let text = message["text"].as_str().filter(|s| !s.is_empty() && s.len() <= 128 * 1024)?;
        Some((id.into(), text.into()))
    }

    /// Whether this server has the chat open. Without a running server there is none to ask.
    pub(super) async fn is_open(path: &Path, folder: &Path, id: &str) -> Result<bool, String> {
        const UNKNOWN: &str = "Murmur can't check whether this chat is open in Codex, so it was not continued. \
            Try again, or continue it in Codex.";
        let search = async {
            match UnixStream::connect(path).await {
                Ok(_) => {}
                // A socket file can outlive the server that made it.
                Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => {
                    return Ok(false);
                }
                Err(_) => return Err(UNKNOWN.to_string()),
            }
            let req = Request {
                harness: "codex".into(), folder: folder.into(), id: None, instance: None,
                text: None, images: Images::default(), delivery: Delivery::Queue, focused: false,
            };
            let data = query(&req, path).await.map_err(|_| UNKNOWN)?;
            let threads = data["threads"].as_array().ok_or(UNKNOWN)?;
            Ok(threads.iter().any(|thread| thread["id"] == id))
        };
        tokio::time::timeout(Duration::from_secs(5), search).await.map_err(|_| UNKNOWN)?
    }

    pub(super) async fn query(req: &Request, path: &Path) -> Result<Value, String> {
        let server = instance(path)?;
        if req.id.is_some() && req.instance.as_ref() != Some(&server) { return Err(STALE.into()); }
        let (mut ws, ids) = connect(path, &server).await?;
        let mut threads = Vec::new();
        for id in ids.iter().map(String::as_str) {
            if (req.focused || req.text.is_some()) && req.id.as_deref() != Some(id) { continue; }
            let data = rpc(&mut ws, "thread/read", json!({"threadId":id,"includeTurns":false})).await?;
            let thread = &data["thread"];
            if !matches(thread, id, &req.folder) { continue; }
            let title = thread["name"].as_str().filter(|s| !s.is_empty()).unwrap_or("Codex");
            threads.push(json!({"id":id, "title":title, "folder":req.folder, "status":thread["status"]["type"]}));
        }
        let mut result = json!({"threads":threads, "instance":server});
        let Some(id) = req.id.as_deref() else { return Ok(result) };
        let selected = threads.iter().find(|t| t["id"] == id).ok_or(STALE)?;
        if instance(path)? != server { return Err(STALE.into()); }
        if let Some(text) = &req.text {
            let answer = questions::tagged(text);
            let steer = matches!(req.delivery, Delivery::Auto) && selected["status"] == "active";
            if answer && !steer { return Err(questions::STALE.into()); }
            let mut bytes = [0u8; 16];
            getrandom::fill(&mut bytes).map_err(|_| DOWN)?;
            let key = format!("{:032x}", u128::from_be_bytes(bytes));
            let mut input = Vec::new();
            if !text.trim().is_empty() {
                input.push(json!({"type":"text","text":text,"text_elements":[]}));
            }
            input.extend(req.images.urls().iter().map(|url| json!({"type":"image","url":url})));
            let mut params = json!({"threadId":id,"clientUserMessageId":key});
            params["input"] = Value::Array(input);
            if steer {
                let turns = rpc(&mut ws, "thread/turns/list",
                    json!({"threadId":id,"limit":1,"itemsView":"full","deferImages":true})).await?;
                let turn = &turns["data"][0];
                let turn_id = turn["id"].as_str()
                    .filter(|s| !s.trim().is_empty() && turn["status"] == "inProgress").ok_or(NO_TURN)?;
                if answer { questions::validate(turn, text)?; }
                if instance(path)? != server { return Err(STALE.into()); }
                // Codex enforces this precondition if the active turn changes mid-request.
                params["expectedTurnId"] = json!(turn_id);
                let receipt = rpc(&mut ws, "turn/steer", params).await.map_err(|_| STEER_UNCERTAIN)?;
                if receipt["turnId"] != turn_id { return Err(STEER_UNCERTAIN.into()); }
                return Ok(json!({"steered":true}));
            }
            let queued = rpc(&mut ws, "thread/queue/add", params).await.map_err(|_| UNCERTAIN)?;
            if queued["queuedSubmission"]["clientUserMessageId"] != key { return Err(UNCERTAIN.into()); }
            return Ok(json!({"queued":true}));
        }
        let queue = rpc(&mut ws, "thread/queue/list", json!({"threadId":id,"limit":64})).await?;
        // Keep socket identity, loaded membership and project checks on fast reads.
        // The GUI periodically requests a full list to reconcile other threads.
        if req.focused { result["focused"] = json!(true); }
        result["pending"] = json!(pending(&queue));
        let turns = rpc(&mut ws, "thread/turns/list",
            json!({"threadId":id,"limit":8,"itemsView":"full","deferImages":true})).await?;
        if instance(path)? != server { return Err(STALE.into()); }
        if selected["status"] == "active" {
            result["questions"] = json!(questions::pending(&turns["data"][0]));
        }
        result["lines"] = json!(lines(&turns));
        Ok(result)
    }
}

#[cfg(unix)]
pub(crate) async fn codex_command_results(
    thread: &str, turn: Option<&str>, ids: &[String],
) -> Option<Vec<(String, bool)>> {
    let path = codex::socket().ok()?;
    tokio::time::timeout(Duration::from_secs(2), codex::command_results(&path, thread, turn, ids)).await.ok()?
}

#[cfg(unix)]
pub(crate) async fn codex_project(id: &str) -> Option<(String, PathBuf)> {
    let path = codex::socket().ok()?;
    tokio::time::timeout(Duration::from_millis(250), codex::project(&path, id)).await.ok()?
}

#[cfg(unix)]
pub(crate) async fn codex_public_output(parent: &str, child: &str) -> Option<WorkerUpdate> {
    let path = codex::socket().ok()?;
    tokio::time::timeout(Duration::from_millis(750), codex::public_output(&path, parent, child)).await.ok()?
}
