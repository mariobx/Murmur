//! Existing vendor conversations only. No session creation, resume or approval RPC.
use std::path::{Path, PathBuf};
use std::time::Duration;
use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    harness: String,
    folder: PathBuf,
    id: Option<String>,
    instance: Option<String>,
    text: Option<String>,
}

pub(super) async fn handle(Json(mut req): Json<Request>) -> Response {
    let result = tokio::time::timeout(Duration::from_secs(6), query(&mut req)).await;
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

async fn query(req: &mut Request) -> Result<Value, String> {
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
    let threads = match req.harness.as_str() {
        "claude-code" => super::claude_live::discover(&req.folder).await?,
        #[cfg(not(unix))]
        "codex" => return Err("Live Codex requires its shared Unix socket. Use the original client.".into()),
        _ => super::vendor_live::discover(&req.harness, &req.folder).await?,
    };
    Ok(json!({"threads":threads,"notice":"View only. Read and reply in the original client."}))
}

pub(super) async fn already_open(name: &str, folder: &Path, id: &str) -> bool {
    let harness = match murmur_core::normalize_harness_name(name).to_lowercase().as_str() {
        "codex" => "codex",
        "claude code" => "claude-code",
        "opencode" => "opencode",
        _ => return false,
    };
    let mut req = Request { harness: harness.into(), folder: folder.into(), id: None, instance: None, text: None };
    let Ok(Ok(data)) = tokio::time::timeout(Duration::from_secs(5), query(&mut req)).await else {
        return false;
    };
    data["threads"].as_array().is_some_and(|rows| rows.iter().any(|row| row["id"] == id))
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

    fn lines(turns: &Value) -> Vec<Value> {
        let mut lines = Vec::new();
        for turn in turns["data"].as_array().into_iter().flatten() {
            for item in turn["items"].as_array().into_iter().flatten().rev() {
                let (role, text) = match item["type"].as_str() {
                    Some("userMessage") => ("user", item["content"].as_array().into_iter().flatten()
                        .filter(|part| part["type"] == "text").filter_map(|part| part["text"].as_str())
                        .collect::<Vec<_>>().join("\n")),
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

    pub(super) async fn query(req: &Request, path: &Path) -> Result<Value, String> {
        let server = instance(path)?;
        if req.id.is_some() && req.instance.as_ref() != Some(&server) { return Err(STALE.into()); }
        let socket = UnixStream::connect(path).await.map_err(|_| DOWN)?;
        if instance(path)? != server { return Err(STALE.into()); }
        let (mut ws, _) = client_async("ws://localhost/", socket).await.map_err(|_| DOWN)?;
        rpc(&mut ws, "initialize", json!({"clientInfo":{"name":"murmur","version":env!("CARGO_PKG_VERSION")},
            "capabilities":{"experimentalApi":true}})).await?;
        ws.send(Message::Text(json!({"method":"initialized"}).to_string().into())).await.map_err(|_| DOWN)?;
        let list = rpc(&mut ws, "thread/loaded/list", json!({"limit":128})).await?;
        if list["nextCursor"].is_string() { return Err("Too many open chats. Choose in Codex.".into()); }
        let ids = list["data"].as_array().ok_or(DOWN)?;
        let mut threads = Vec::new();
        for id in ids.iter().filter_map(Value::as_str) {
            if req.text.is_some() && req.id.as_deref() != Some(id) { continue; }
            let data = rpc(&mut ws, "thread/read", json!({"threadId":id,"includeTurns":false})).await?;
            let thread = &data["thread"];
            if !matches(thread, id, &req.folder) { continue; }
            let title = thread["name"].as_str().filter(|s| !s.is_empty()).unwrap_or("Codex");
            threads.push(json!({"id":id, "title":title, "folder":req.folder, "status":thread["status"]["type"]}));
        }
        let mut result = json!({"threads":threads, "instance":server});
        let Some(id) = req.id.as_deref() else { return Ok(result) };
        if !threads.iter().any(|t| t["id"] == id) || instance(path)? != server { return Err(STALE.into()); }
        if let Some(text) = &req.text {
            let mut bytes = [0u8; 16];
            getrandom::fill(&mut bytes).map_err(|_| DOWN)?;
            let key = format!("{:032x}", u128::from_be_bytes(bytes));
            let queued = rpc(&mut ws, "thread/queue/add", json!({"threadId":id,"clientUserMessageId":key,
                "input":[{"type":"text","text":text,"text_elements":[]}]})).await.map_err(|_| UNCERTAIN)?;
            if queued["queuedSubmission"]["clientUserMessageId"] != key { return Err(UNCERTAIN.into()); }
            return Ok(json!({"queued":true}));
        }
        let turns = rpc(&mut ws, "thread/turns/list",
            json!({"threadId":id,"limit":8,"itemsView":"full","deferImages":true})).await?;
        result["lines"] = json!(lines(&turns));
        Ok(result)
    }
}
