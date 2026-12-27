//! Read-only discovery on an existing vendor server. Saved ACP sessions are
//! handled separately. No probing ports, starting processes or attaching chats.

use std::collections::HashSet;
use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;

use reqwest::{Client, Url};
use serde_json::{Value, json};

const UNSUPPORTED: &str = "This agent does not expose project-scoped live discovery to Murmur.";
const INVALID: &str = "OpenCode returned an unsupported session response.";
const UNAVAILABLE: &str = "Could not read the configured OpenCode server.";

pub(crate) async fn discover(harness: &str, folder: &Path) -> Result<Vec<Value>, String> {
    match harness {
        "hermes" => Err(
            "Hermes lists live sessions only in its connected gateway and omits their folders. Use /sessions there."
                .into(),
        ),
        "antigravity" => Err(
            "Use Antigravity Agent View on its shared server to see live conversations.".into(),
        ),
        "opencode" => {
            let address = std::env::var("MURMUR_OPENCODE_ADDR").map_err(|_| {
                "Set MURMUR_OPENCODE_ADDR to the loopback IP and port of an existing OpenCode server."
            })?;
            tokio::time::timeout(Duration::from_secs(2), opencode(&address, folder))
                .await
                .map_err(|_| "OpenCode session discovery timed out.")?
        }
        _ => Err(UNSUPPORTED.into()),
    }
}

fn local_server(address: &str) -> Result<Url, String> {
    let addr = address
        .parse::<SocketAddr>()
        .ok()
        .filter(|addr| addr.ip().is_loopback() && addr.port() != 0)
        .ok_or("OpenCode discovery requires a loopback IP and port.")?;
    Url::parse(&format!("http://{addr}/api/session")).map_err(|_| UNAVAILABLE.into())
}

async fn get(client: &Client, url: Url) -> Result<Value, String> {
    // Never bubble up vendor errors, URLs, or response bodies to diagnostics.
    let mut response = client
        .get(url)
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|_| UNAVAILABLE)?;
    match response.status().as_u16() {
        200 => {}
        401 | 403 => return Err("OpenCode requires authentication. Use its own client.".into()),
        404 => return Err("This OpenCode server lacks the live session API.".into()),
        _ => return Err(UNAVAILABLE.into()),
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| UNAVAILABLE)? {
        if body.len() + chunk.len() > 1024 * 1024 {
            return Err("OpenCode session metadata exceeds the size limit.".into());
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| INVALID.into())
}

// https://opencode.ai/docs/openapi.json — session.active lists running IDs
// only. session.list is directory-filtered and supplies location.directory.
async fn opencode(address: &str, folder: &Path) -> Result<Vec<Value>, String> {
    let url = local_server(address)?;
    if !folder.is_absolute() {
        return Err("Choose an absolute project folder.".into());
    }
    let folder = tokio::fs::canonicalize(folder)
        .await
        .map_err(|_| "Project folder is unavailable.")?;
    if !tokio::fs::metadata(&folder).await.is_ok_and(|m| m.is_dir()) {
        return Err("Choose an existing project folder.".into());
    }
    let directory = folder.to_str().ok_or("Project path must be UTF-8.")?;
    let client = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| UNAVAILABLE)?;
    let active = get(&client, url.join("session/active").map_err(|_| INVALID)?).await?;
    let mut running = HashSet::new();
    for (id, status) in active["data"].as_object().ok_or(INVALID)? {
        if !id.starts_with("ses") || status["type"] != "running" {
            return Err(INVALID.into());
        }
        running.insert(id.as_str());
    }
    let mut result = Vec::new();
    let mut page = url.clone();
    page.query_pairs_mut()
        .append_pair("directory", directory)
        .append_pair("archived", "false");
    for _ in 0..8 {
        if running.is_empty() {
            return Ok(result);
        }
        let response = get(&client, page).await?;
        for row in response["data"].as_array().ok_or(INVALID)? {
            let id = row["id"].as_str().ok_or(INVALID)?;
            if !running.contains(id) || !row["time"]["archived"].is_null() {
                continue;
            }
            // A cursor carries its own filter. Recheck every returned location
            // locally before exposing an ID or title to the project.
            let path = Path::new(row["location"]["directory"].as_str().ok_or(INVALID)?);
            if path != folder {
                continue;
            }
            running.remove(id);
            result.push(json!({
                "id": id,
                "title": row["title"].as_str().unwrap_or("OpenCode"),
                "folder": directory,
                "status": "running",
            }));
        }
        if running.is_empty() {
            return Ok(result);
        }
        match &response["cursor"]["next"] {
            Value::Null => return Ok(result),
            Value::String(cursor) if !cursor.is_empty() => {
                page = url.clone();
                page.query_pairs_mut().append_pair("cursor", cursor);
            }
            _ => return Err(INVALID.into()),
        }
    }
    Err("OpenCode session list exceeded the discovery limit.".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, Router, extract::Query, routing::get};
    use std::collections::HashMap;

    #[test]
    fn server_must_be_explicit_local_address() {
        for address in [
            "", "127.0.0.1:0", "0.0.0.0:8888", "192.0.2.1:8080", "example.org:80",
            "http://127.0.0.1:3333", "user@127.0.0.1:4444", "127.0.0.1:1234/path",
        ] {
            assert!(local_server(address).is_err());
        }
        assert!(local_server("[::1]:4444").is_ok());
    }

    #[tokio::test]
    async fn no_fallback_to_a_different_vendor_or_profile() {
        for harness in ["hermes", "antigravity", "poe", "unknown"] {
            assert!(discover(harness, Path::new("/")).await.is_err());
        }
    }

    #[tokio::test]
    async fn active_metadata_is_scoped_filtered_and_paginated() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("project & tools");
        let other = folder.join("subfolder");
        std::fs::create_dir_all(&other).unwrap();
        let canonical = folder.canonicalize().unwrap();
        let expected = canonical.clone();
        let server = Router::new()
            .route("/api/session/active", get(|| async {
                Json(json!({"data":{
                    "ses_here":{"type":"running"}, "ses_other":{"type":"running"},
                    "ses_archived":{"type":"running"}, "ses_relative":{"type":"running"}
                }}))
            }))
            .route("/api/session", get(move |Query(q): Query<HashMap<String, String>>| {
                let dir = expected.clone();
                let child = other.clone();
                async move {
                    if q.contains_key("cursor") {
                        assert_eq!(q["cursor"], "second/?&");
                        return Json(json!({"data":[
                            {"id":"ses_here","title":"Work","location":{"directory":dir},
                             "metadata":{"preview":"discard"}}
                        ],"cursor":{"next":null}}));
                    }
                    assert_eq!(q["directory"], dir.to_str().unwrap());
                    assert_eq!(q["archived"], "false");
                    Json(json!({"data":[
                        {"id":"ses_other","location":{"directory":child}},
                        {"id":"ses_idle","location":{"directory":dir}},
                        {"id":"ses_archived","time":{"archived":1},"location":{"directory":dir}},
                        {"id":"ses_relative","location":{"directory":"."}}
                    ],"cursor":{"next":"second/?&"}}))
                }
            }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let handle = tokio::spawn(async move { axum::serve(listener, server).await.unwrap() });
        let rows = opencode(&address, &folder).await.unwrap();
        handle.abort();
        assert_eq!(rows, vec![json!({
            "id":"ses_here", "title":"Work", "folder":canonical, "status":"running"
        })]);
    }
}
