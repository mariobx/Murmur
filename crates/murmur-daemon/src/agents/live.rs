//! Existing vendor conversations only. No session creation, resume or approval RPC.
use std::path::{Path, PathBuf};
use std::time::Duration;
use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};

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
    Json(mut req): Json<Request>,
) -> Response {
    if req.harness == "antigravity" && !peer.is_loopback() {
        return (StatusCode::FORBIDDEN, Json(json!({"error":"Open Antigravity on this machine."}))).into_response();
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
        if req.id.is_none() || req.instance.is_none() || text.trim().is_empty() || text.len() > 65536 {
            return Err("Select an open chat and send 1 to 65536 bytes of text.".into());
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

pub(super) async fn already_open(
    name: &str, folder: &Path, id: &str, account: Option<&murmur_core::AgentAccount>,
) -> Result<bool, String> {
    if name.eq_ignore_ascii_case("antigravity") {
        return super::antigravity::is_open(id, account.map(|a| a.home.as_path()));
    }
    if let Some(account) = account {
        // Never inspect the default profile's server when resuming a named account.
        match account.vendor.as_str() {
            "claude" => {
                let rows = super::claude_live::discover_for(folder, Some(account)).await?;
                return Ok(rows.iter().any(|row| row["id"] == id));
            }
            #[cfg(unix)]
            "codex" => {
                let socket = account.home.join("app-server-control/app-server-control.sock");
                if !socket.try_exists().map_err(|_| "Cannot check this account's Codex server.")? {
                    return Ok(false);
                }
                let req = Request {
                    harness: "codex".into(), folder: folder.into(), id: None, instance: None,
                    text: None, delivery: Delivery::Queue, focused: false,
                };
                let data = tokio::time::timeout(Duration::from_secs(5), codex::query(&req, &socket))
                    .await.map_err(|_| "Cannot check which Codex chats are open.")??;
                return Ok(data["threads"].as_array().is_some_and(|rows| rows.iter().any(|row| row["id"] == id)));
            }
            // These adapters have no profile-specific live server in Murmur.
            // The selected ACP process still has to confirm the chat via session/list.
            _ => return Ok(false),
        }
    }
    let harness = match murmur_core::normalize_harness_name(name).to_lowercase().as_str() {
        "codex" => "codex",
        "claude code" => "claude-code",
        "opencode" | "poe" => {
            let address = match std::env::var("MURMUR_OPENCODE_ADDR") {
                Ok(value) => value,
                Err(std::env::VarError::NotPresent) => return Ok(false),
                Err(_) => return Err("Invalid OpenCode server address.".into()),
            };
            return super::vendor_live::opencode_running(&address, id).await;
        }
        _ => return Ok(false),
    };
    let mut req = Request {
        harness: harness.into(), folder: folder.into(), id: None, instance: None, text: None,
        delivery: Delivery::Queue, focused: false,
    };
    let Ok(Ok(data)) = tokio::time::timeout(Duration::from_secs(5), query(&mut req, Path::new(""))).await else {
        return Ok(false);
    };
    Ok(data["threads"].as_array().is_some_and(|rows| rows.iter().any(|row| row["id"] == id)))
}

#[cfg(unix)]
mod codex {
    #[cfg(test)]
    mod tests;
    use super::*;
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
        let msg = json!({"jsonrpc":"2.0","id":1,"method":method,"params":params});
        ws.send(Message::Text(msg.to_string().into())).await.map_err(|_| DOWN)?;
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
        parts.as_array().into_iter().flatten()
            .filter(|part| part["type"] == "text").filter_map(|part| part["text"].as_str())
            .collect::<Vec<_>>().join("\n")
    }

    fn pending(queue: &Value) -> Vec<String> {
        queue["data"].as_array().into_iter().flatten()
            .map(|entry| user_text(&entry["input"]))
            .filter(|text| !text.trim().is_empty())
            .take(64).map(|text| text.chars().take(8192).collect()).collect()
    }

    fn lines(turns: &Value) -> Vec<Value> {
        let mut lines = Vec::new();
        for turn in turns["data"].as_array().into_iter().flatten() {
            for item in turn["items"].as_array().into_iter().flatten().rev() {
                let (role, text) = match item["type"].as_str() {
                    Some("userMessage") => ("user", user_text(&item["content"])),
                    Some("agentMessage") => ("agent", item["text"].as_str().unwrap_or_default().to_owned()),
                    _ => continue,
                };
                if !text.is_empty() {
                    lines.push(json!({"role":role,"text":text.chars().take(8192).collect::<String>()}));
                }
                if lines.len() >= 64 { break; }
            }
            if lines.len() >= 64 { break; }
        }
        lines.reverse();
        lines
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
            let mut bytes = [0u8; 16];
            getrandom::fill(&mut bytes).map_err(|_| DOWN)?;
            let key = format!("{:032x}", u128::from_be_bytes(bytes));
            let mut params = json!({"threadId":id,"clientUserMessageId":key,
                "input":[{"type":"text","text":text,"text_elements":[]}]});
            if matches!(req.delivery, Delivery::Auto) && selected["status"] == "active" {
                let turns = rpc(&mut ws, "thread/turns/list",
                    json!({"threadId":id,"limit":1,"itemsView":"full","deferImages":true})).await?;
                let turn = &turns["data"][0];
                let turn_id = turn["id"].as_str()
                    .filter(|s| !s.trim().is_empty() && turn["status"] == "inProgress").ok_or(NO_TURN)?;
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
        result["lines"] = json!(lines(&turns));
        Ok(result)
    }
}

#[cfg(unix)]
pub(crate) async fn codex_project(id: &str) -> Option<(String, PathBuf)> {
    let path = codex::socket().ok()?;
    tokio::time::timeout(Duration::from_millis(250), codex::project(&path, id)).await.ok()?
}
