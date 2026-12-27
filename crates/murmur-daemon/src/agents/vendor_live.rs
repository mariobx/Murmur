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
        404 => return Err("OpenCode live discovery needs the /api/session API. Use the original client on v1.".into()),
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

fn opencode_client() -> Result<Client, String> {
    Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| UNAVAILABLE.into())
}

async fn running_ids(client: &Client, url: &Url) -> Result<HashSet<String>, String> {
    let active = get(client, url.join("session/active").map_err(|_| INVALID)?).await?;
    let mut running = HashSet::new();
    for (id, status) in active["data"].as_object().ok_or(INVALID)? {
        if !id.starts_with("ses") || status["type"] != "running" {
            return Err(INVALID.into());
        }
        running.insert(id.clone());
    }
    Ok(running)
}

// A failed lookup cannot establish that a second writer is safe. Check
// active IDs directly, including workers hidden from the live chat picker.
pub(super) async fn opencode_running(address: &str, id: &str) -> Result<bool, String> {
    let url = local_server(address)?;
    let client = opencode_client()?;
    let ids = tokio::time::timeout(Duration::from_secs(2), running_ids(&client, &url))
        .await.map_err(|_| "OpenCode did not confirm session status in time.")??;
    Ok(ids.contains(id))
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
    let client = opencode_client()?;
    let mut running = running_ids(&client, &url).await?;
    let mut result = Vec::new();
    let mut cursors = HashSet::new();
    let mut page = url.clone();
    page.query_pairs_mut()
        .append_pair("directory", directory)
        .append_pair("parentID", "null")
        .append_pair("archived", "false");
    for _ in 0..8 {
        if running.is_empty() {
            return Ok(result);
        }
        let response = get(&client, page).await?;
        for row in response["data"].as_array().ok_or(INVALID)? {
            let id = row["id"].as_str().ok_or(INVALID)?;
            // A working subagent shares its parent's directory. Check every
            // page even if the server ignores the root-only filter.
            if !running.contains(id) || !row["parentID"].is_null() || !row["time"]["archived"].is_null() {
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
            Value::String(cursor) if !cursor.is_empty() && cursors.insert(cursor.clone()) => {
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

    async fn query(server: Router, folder: &Path) -> Result<Vec<Value>, String> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let handle = tokio::spawn(async move { axum::serve(listener, server).await.unwrap() });
        let result = opencode(&address, folder).await;
        handle.abort();
        result
    }

    #[tokio::test]
    async fn resume_checks_the_exact_active_id_and_propagates_unavailable_status() {
        for (status, body, expected) in [
            (200, json!({"data":{"ses_worker":{"type":"running"}}}), Some(true)),
            (200, json!({"data":{"ses_other":{"type":"running"}}}), Some(false)),
            (200, json!({"partial":true}), None),
            (403, json!({"data":{}}), None),
            (503, json!({"data":{}}), None),
        ] {
            let code = axum::http::StatusCode::from_u16(status).unwrap();
            let server = Router::new().route("/api/session/active", get(move || async move { (code, Json(body)) }));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap().to_string();
            let handle = tokio::spawn(async move { axum::serve(listener, server).await.unwrap() });
            let answer = opencode_running(&address, "ses_worker").await;
            handle.abort();
            assert_eq!(answer.ok(), expected);
        }
    }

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
                    "ses_worker":{"type":"running"},
                    "ses_archived":{"type":"running"}, "ses_relative":{"type":"running"}
                }}))
            }))
            .route("/api/session", get(move |Query(q): Query<HashMap<String, String>>| {
                let dir = expected.clone();
                let child = other.clone();
                async move {
                    if q.contains_key("cursor") {
                        assert_eq!(q.len(), 1);
                        assert_eq!(q["cursor"], "second/?&");
                        return Json(json!({"data":[
                            {"id":"ses_worker","parentID":"ses_here","title":"Worker","location":{"directory":dir}},
                            {"id":"ses_here","title":"Work","location":{"directory":dir},
                             "metadata":{"preview":"discard"}},
                            {"id":"ses_here","title":"Duplicate","location":{"directory":dir}}
                        ],"cursor":{"next":null}}));
                    }
                    assert_eq!(q["directory"], dir.to_str().unwrap());
                    assert_eq!(q["archived"], "false");
                    assert_eq!(q["parentID"], "null");
                    Json(json!({"data":[
                        {"id":"ses_other","location":{"directory":child}},
                        {"id":"ses_idle","location":{"directory":dir}},
                        {"id":"ses_archived","time":{"archived":1},"location":{"directory":dir}},
                        {"id":"ses_relative","location":{"directory":"."}}
                    ],"cursor":{"next":"second/?&"}}))
                }
            }));
        let rows = query(server, &folder).await.unwrap();
        assert_eq!(rows, vec![json!({
            "id":"ses_here", "title":"Work", "folder":canonical, "status":"running"
        })]);
    }

    #[tokio::test]
    async fn a_running_child_does_not_make_its_idle_parent_selectable() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().canonicalize().unwrap();
        let server = Router::new()
            .route("/api/session/active", get(|| async {
                Json(json!({"data":{"ses_child":{"type":"running"}}}))
            }))
            .route("/api/session", get(move || async move {
                Json(json!({"data":[
                    {"id":"ses_child","parentID":"ses_root","location":{"directory":path}},
                    {"id":"ses_root","location":{"directory":path}}
                ],"cursor":{"next":null,"previous":null}}))
            }));
        assert!(query(server, folder.path()).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn repeated_cursor_cannot_loop_or_return_an_incomplete_list() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().canonicalize().unwrap();
        let server = Router::new()
            .route("/api/session/active", get(|| async {
                Json(json!({"data":{"ses_one":{"type":"running"},"ses_two":{"type":"running"}}}))
            }))
            .route("/api/session", get(move || async move {
                Json(json!({"data":[{"id":"ses_one","location":{"directory":path}}],
                    "cursor":{"next":"same","previous":null}}))
            }));
        assert_eq!(query(server, folder.path()).await.unwrap_err(), INVALID);
    }

    #[tokio::test]
    async fn missing_or_restricted_live_api_stays_read_only_and_omits_response_bodies() {
        use axum::http::StatusCode;
        let folder = tempfile::tempdir().unwrap();
        for (status, expected) in [
            (StatusCode::NOT_FOUND, "/api/session"),
            (StatusCode::UNAUTHORIZED, "authentication"),
            (StatusCode::FORBIDDEN, "authentication"),
            (StatusCode::OK, INVALID),
        ] {
            let server = Router::new()
                .route("/api/session/active", get(move || async move { (status, "private server detail") }));
            let error = query(server, folder.path()).await.unwrap_err();
            assert!(error.contains(expected));
            assert!(!error.contains("private"));
        }
    }
}
