//! Thisbe v1 requester. Only the local Thisbe process knows about peer addresses and grants.
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use axum::http::StatusCode;
use murmur_core::swarm::LendingSnapshot;
use percent_encoding::{NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue};
use reqwest::{Client, Response};
use serde::Deserialize;
use serde_json::Value;

const UNAVAILABLE: &str = "Thisbe is unavailable for this project.";
const MAX_FILE: u64 = 16 * 1024;

// Both sides admit the same v1 fields. Never propagate arbitrary transport metadata.
pub(crate) const CHAT_FIELDS: &[&str] = &[
    "model", "messages", "tools", "tool_choice", "response_format", "temperature", "top_p",
    "max_tokens", "max_completion_tokens", "stop", "seed", "stream", "stream_options",
    "no_think", "chat_template_kwargs", "frequency_penalty", "presence_penalty",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PeerModel {
    pub id: String,
    pub person: String,
    pub owner: Option<String>,
    pub model: String,
    pub project: String,
    pub auto: bool,
    pub available: bool,
}

impl PeerModel {
    pub fn route(&self) -> String {
        format!("thisbe/{}/{}", self.id, self.model)
    }
}

// Deliberately no Debug or Serialize for local credentials.
#[derive(Deserialize)]
struct Discovery {
    version: u8,
    url: String,
    key: String,
}

fn discovery_path() -> Option<PathBuf> {
    let home = match std::env::var_os("THISBE_HOME") {
        Some(dir) => PathBuf::from(dir),
        None => dirs::data_dir()?.join("thisbe"),
    };
    home.is_absolute().then(|| home.join("models.json"))
}

fn discover(path: &Path) -> Option<Discovery> {
    let metadata = path.symlink_metadata().ok()?;
    if !metadata.is_file() || metadata.len() > MAX_FILE {
        return None;
    }
    let file = std::fs::File::open(path).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let actual = file.metadata().ok()?;
        if actual.dev() != metadata.dev() || actual.ino() != metadata.ino()
            || actual.uid() != rustix::process::geteuid().as_raw() || actual.mode() & 0o077 != 0
        {
            return None;
        }
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > MAX_FILE {
        return None;
    }
    let info: Discovery = serde_json::from_slice(&bytes).ok()?;
    // Accept exactly a numeric port on literal IPv4 loopback, with no path or userinfo.
    let port = info.url.strip_prefix("http://127.0.0.1:")?.parse::<u16>().ok()?;
    if info.version != 1 || port == 0 || info.url != format!("http://127.0.0.1:{port}")
        || info.key.is_empty() || !info.key.bytes().all(|b| b.is_ascii_graphic())
    {
        return None;
    }
    Some(info)
}

#[derive(Deserialize)]
struct Listing {
    peers: Vec<Peer>,
}

#[derive(Deserialize)]
struct Peer {
    id: String,
    person: String,
    owner: Option<String>,
    online: bool,
    models: Vec<Model>,
}

#[derive(Deserialize)]
struct Model {
    id: String,
    project: String,
    #[serde(rename = "auto", default)]
    automatic: bool,
    #[serde(default)]
    available: bool,
}

fn label(s: &str) -> bool {
    !s.is_empty() && s.trim() == s && !s.contains(char::is_control)
}

fn listed(project: &str, listing: Listing) -> Vec<PeerModel> {
    let mut out = Vec::new();
    for peer in listing.peers {
        // The peer id becomes a single URL segment. Never accept escapes, paths or dot segments.
        if peer.id.is_empty() || !peer.id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            || peer.id.len() > 128 || peer.person.len() > 256 || !label(&peer.person)
        {
            continue;
        }
        for model in peer.models {
            if model.project != project
                || model.id.len() > 512 || !model.id.split('/').all(label)
            {
                continue;
            }
            out.push(PeerModel {
                id: peer.id.clone(),
                person: peer.person.clone(),
                owner: peer.owner.clone(),
                model: model.id,
                project: model.project,
                auto: model.automatic,
                available: peer.online && model.available,
            });
        }
    }
    out
}

async fn json<T: serde::de::DeserializeOwned>(mut response: Response, limit: usize) -> Option<T> {
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if data.len() + chunk.len() > limit {
            return None;
        }
        data.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&data).ok()
}

fn response_label(headers: &HeaderMap, key: &'static str) -> Option<String> {
    let mut values = headers.get_all(key).iter();
    let value = percent_decode_str(values.next()?.to_str().ok()?).decode_utf8().ok()?.into_owned();
    (values.next().is_none() && label(&value)).then_some(value)
}

struct Local {
    client: Client,
    url: String,
}

impl Local {
    async fn open(folder: &Path, path: PathBuf) -> Option<Self> {
        if !folder.is_absolute() {
            return None;
        }
        let folder = folder.to_path_buf();
        let (info, canonical) = tokio::task::spawn_blocking(move || {
            let canonical = folder.canonicalize().ok()?;
            if !canonical.is_dir() {
                return None;
            }
            Some((discover(&path)?, canonical))
        }).await.ok()??;
        Self::authenticated(info, Some(&canonical))
    }

    fn authenticated(info: Discovery, folder: Option<&Path>) -> Option<Self> {
        let mut auth = HeaderValue::from_str(&format!("Bearer {}", info.key)).ok()?;
        auth.set_sensitive(true);
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, auth);
        if let Some(folder) = folder {
            let encoded = utf8_percent_encode(folder.to_str()?, NON_ALPHANUMERIC).to_string();
            let mut local_path = HeaderValue::from_str(&encoded).ok()?;
            local_path.set_sensitive(true);
            headers.insert("x-thisbe-folder", local_path);
        }
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(1))
            .read_timeout(Duration::from_secs(120))
            .default_headers(headers)
            .build().ok()?;
        Some(Self { client, url: info.url })
    }

    async fn models(&self) -> Option<Vec<PeerModel>> {
        let response = self.client.get(format!("{}/v1/peers", self.url))
            .timeout(Duration::from_secs(3)).send().await.ok()?;
        if response.status() != reqwest::StatusCode::OK {
            return None;
        }
        // A server without folder-aware discovery cannot establish project scope.
        let project = response_label(response.headers(), "x-thisbe-project")?;
        Some(listed(&project, json(response, 1024 * 1024).await?))
    }

    async fn send(&self, target: &PeerModel, payload: &Value, automatic: bool) -> Result<Response, String> {
        // Resolve again on the same local client immediately before posting. Thisbe itself
        // checks grants on each request and can revoke them mid-stream.
        let visible = self.models().await.ok_or(UNAVAILABLE)?;
        let mut matches = visible.iter().filter(|m| m.id == target.id && m.model == target.model);
        let current = matches.next().ok_or(UNAVAILABLE)?;
        if matches.next().is_some() || !current.available || (automatic && !current.auto)
            || current.person != target.person || current.project != target.project
        {
            return Err(UNAVAILABLE.into());
        }
        let body = request_body(&current.model, payload)?;
        let mut request = self.client.post(format!("{}/v1/peers/{}/chat/completions", self.url, current.id));
        if automatic {
            request = request.header("x-thisbe-auto", "1");
        }
        let response = request.json(&body).send().await.map_err(|_| UNAVAILABLE)?;
        if response.status() == reqwest::StatusCode::OK {
            if response_label(response.headers(), "x-thisbe-person").as_ref() != Some(&current.person)
                || response_label(response.headers(), "x-thisbe-model").as_ref() != Some(&current.model)
            {
                return Err(UNAVAILABLE.into());
            }
            // Leave streaming and cancellation to the caller. No retry or fallback.
            return Ok(response);
        }
        let error = tokio::time::timeout(Duration::from_secs(2), json::<Value>(response, 8192))
            .await.ok().flatten();
        let code = error.as_ref().and_then(|v| v["error"]["code"].as_str());
        match code {
            Some(known @ ("not_supported" | "project_unknown" | "project_off" | "model_off" | "secret_found"
                | "owner_busy" | "limit_reached" | "outside_hours" | "offline" | "paused" | "unavailable")) =>
                Err(format!("Thisbe declined the request ({known}).")),
            _ => Err(UNAVAILABLE.into()),
        }
    }
}

/// The local owner's grants are independent of the current project directory.
/// Distinguish withdrawal of the service from a temporary failure to read it.
pub(crate) async fn lending() -> Result<LendingSnapshot, StatusCode> {
    lending_at(discovery_path().ok_or(StatusCode::SERVICE_UNAVAILABLE)?).await
}

/// Never use a display label to route a request. Older Thisbe versions label additional
/// computers "Person (device)" and do not provide the owner's display name separately.
fn add_offers(snapshot: &mut LendingSnapshot, offers: Vec<PeerModel>) {
    for offer in offers {
        let person = offer.person.as_str();
        let owner = offer.owner.as_deref().unwrap_or_else(|| {
            if snapshot.peers.iter().any(|p| p.person == person) {
                return person;
            }
            person.strip_suffix(')').and_then(|s| s.rsplit_once(" ("))
                .filter(|(_, device)| !device.trim().is_empty())
                .map_or(person, |(name, _)| name)
        });
        let peer = snapshot.peers.iter_mut().find(|p| p.person == owner);
        let offer = murmur_core::swarm::BorrowedModel {
            machine: offer.person,
            model: offer.model,
            project: offer.project,
            available: offer.available,
        };
        if let Some(peer) = peer {
            peer.borrowed.push(offer.clone());
        }
        snapshot.offers.push(offer);
    }
    snapshot.offers.sort();
    snapshot.offers.dedup();
    for peer in &mut snapshot.peers {
        peer.borrowed.sort();
        peer.borrowed.dedup();
    }
}

pub(crate) async fn include_offers(snapshot: &mut LendingSnapshot, folders: std::collections::BTreeSet<PathBuf>) {
    use futures_util::{StreamExt, stream};
    // Only query the existing project-scoped service. A slow or unknown project must
    // never prevent a lending heartbeat or fall back to the entire local fleet.
    let offers = stream::iter(folders)
        .map(|folder| async move { models(&folder).await })
        .buffer_unordered(4)
        .take_until(tokio::time::sleep(Duration::from_millis(1400)))
        .collect::<Vec<_>>().await;
    add_offers(snapshot, offers.into_iter().flatten().collect());
}

async fn lending_at(path: PathBuf) -> Result<LendingSnapshot, StatusCode> {
    const FAILED: StatusCode = StatusCode::SERVICE_UNAVAILABLE;
    let info = tokio::task::spawn_blocking(move || {
        if path.symlink_metadata().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
            return Ok(None);
        }
        discover(&path).map(Some).ok_or(FAILED)
    }).await.map_err(|_| FAILED)??;
    let Some(info) = info else { return Ok(LendingSnapshot::default()) };
    let local = Local::authenticated(info, None).ok_or(FAILED)?;
    let response = local.client.get(format!("{}/v1/lending", local.url))
        .timeout(Duration::from_secs(2)).send().await.map_err(|_| FAILED)?;
    match response.status() {
        StatusCode::NOT_FOUND => return Err(StatusCode::NOT_FOUND),
        StatusCode::OK => {}
        _ => return Err(FAILED),
    }
    // Serialize only the typed projection, never the local service's headers,
    // error text, or unrecognized fields.
    let mut snapshot: LendingSnapshot = json(response, 1024 * 1024).await.ok_or(FAILED)?;
    snapshot.offers.clear();
    snapshot.peers.retain_mut(|peer| {
        peer.borrowed.clear();
        peer.grants.retain(|grant| {
            label(&grant.project) && grant.project.chars().count() <= 40
                && label(&grant.model) && grant.model.chars().count() <= 120
        });
        !peer.grants.is_empty() && label(&peer.person) && peer.person.chars().count() <= 64
            && peer.connected_at > 0 && peer.connected_at <= peer.last_seen
    });
    Ok(snapshot)
}

fn request_body(model: &str, payload: &Value) -> Result<Value, String> {
    let mut body = serde_json::json!({});
    let messages = payload["messages"].as_array().ok_or("Thisbe requires messages.")?;
    for message in messages {
        let content = &message["content"];
        if !content.is_string() && !content.is_null() && !content.as_array().is_some_and(|parts| {
            parts.iter().all(|part| part["type"] == "text" && part["text"].is_string())
        }) {
            return Err("Thisbe v1 supports text only.".into());
        }
    }
    for &key in CHAT_FIELDS {
        if let Some(value) = payload.get(key) {
            body[key] = value.clone();
        }
    }
    body["model"] = Value::from(model);
    Ok(body)
}

pub(crate) async fn models(folder: &Path) -> Vec<PeerModel> {
    let Some(path) = discovery_path() else { return Vec::new() };
    let Some(local) = Local::open(folder, path.clone()).await else { return Vec::new() };
    if let Some(models) = local.models().await {
        return models;
    }
    // Thisbe may have restarted between reading models.json and the GET.
    // Refresh only discovery. Never replay a chat after an uncertain POST.
    let Some(fresh) = Local::open(folder, path).await else { return Vec::new() };
    fresh.models().await.unwrap_or_default()
}

pub(crate) async fn send(folder: &Path, target: &PeerModel, payload: &Value, automatic: bool) -> Result<Response, String> {
    let local = Local::open(folder, discovery_path().ok_or(UNAVAILABLE)?).await.ok_or(UNAVAILABLE)?;
    local.send(target, payload, automatic).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::response::IntoResponse;
    use axum::routing::{get, post};
    use axum::{Json, Router};
    use serde_json::json;
    use std::io::Write;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn file(url: &str) -> tempfile::NamedTempFile {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        let data = json!({"version":1, "url":url, "key":"fixture-only"});
        write!(file, "{data}").unwrap();
        file
    }

    #[test]
    fn discovery_accepts_only_literal_loopback_origins_and_private_regular_files() {
        let good = file("http://127.0.0.1:51234");
        assert!(discover(good.path()).is_some());
        for bad in [
            "http://localhost:51234", "http://127.0.0.1:0", "http://127.0.0.1:65536",
            "http://127.0.0.1:51234/path", "http://127.0.0.1:51234@localhost",
            "https://127.0.0.1:51234", "http://127.0.0.1:51234?args",
        ] {
            assert!(discover(file(bad).path()).is_none());
        }
        let dir = tempfile::tempdir().unwrap();
        assert!(discover(dir.path()).is_none());
        #[cfg(unix)]
        {
            use std::os::unix::fs::{PermissionsExt, symlink};
            let link = dir.path().join("models.json");
            symlink(good.path(), &link).unwrap();
            assert!(discover(&link).is_none());
            std::fs::set_permissions(good.path(), std::fs::Permissions::from_mode(0o644)).unwrap();
            assert!(discover(good.path()).is_none());
        }
    }

    #[test]
    fn project_scope_cannot_be_inferred_from_peer_list_and_offline_models_are_unavailable() {
        let entries: Listing = serde_json::from_value(json!({"peers":[
            {"id":"safe","person":"Local Test","online":false,"models":[
                {"id":"machine/ok","project":"a","available":true},
                {"id":"machine/other","project":"b","available":true}
            ]},
            {"id":"../other","person":"Test","online":true,"models":[
                {"id":"machine/ok","project":"a","available":true}
            ]}
        ]})).unwrap();
        let entries = listed("a", entries);
        assert_eq!(entries.len(), 1);
        assert!(!entries[0].auto && !entries[0].available);
        let mut headers = HeaderMap::new();
        assert!(response_label(&headers, "x-thisbe-project").is_none());
        for name in ["a", "b"] {
            headers.append("x-thisbe-project", HeaderValue::from_static(name));
        }
        assert!(response_label(&headers, "x-thisbe-project").is_none());
        let image = json!({"messages":[{"content":[{"type":"image_url"}]}]});
        assert!(request_body("machine/ok", &image).is_err());
        let message = json!({"model":"wrong", "messages":[{"role":"user","content":"Test"}],
            "presence_penalty":0.4,"frequency_penalty":0.7,"extra":"omit"});
        let forwarded = request_body("bare", &message).unwrap();
        assert_eq!(forwarded["model"], "bare");
        assert_eq!(forwarded["frequency_penalty"], 0.7);
        assert_eq!(forwarded["presence_penalty"], 0.4);
        assert!(forwarded.get("extra").is_none());
    }

    #[test]
    fn owner_display_groups_only_approved_machines_without_changing_routes() {
        let mut snapshot: LendingSnapshot = serde_json::from_value(json!({"peers":[
            {"person":"Alex", "connected_at":10, "last_seen":20, "grants":[]}
        ]})).unwrap();
        let peer = |person: &str| json!({
            "id":"device", "person":person, "online":true,
            "models":[{"project":"work","id":"a","available":true},
                      {"project":"other","id":"b","available":true}]
        });
        let mut named = peer("Laptop");
        named["owner"] = json!("Alex");
        let mut unrelated = peer("Alex (wrong)");
        unrelated["owner"] = json!("Another");
        let input = json!({"peers":[named, unrelated, peer("Alex (desktop)"),
            peer("Alexander (laptop)"), peer("Alex (desktop)")]});
        let offers = listed("work", serde_json::from_value(input).unwrap());
        assert_eq!(offers[0].route(), "thisbe/device/a");
        add_offers(&mut snapshot, offers);
        let rows = &snapshot.peers[0].borrowed;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].machine, "Alex (desktop)");
        assert_eq!(rows[1].machine, "Laptop");
        // Someone who gets nothing from here still shows up with what they offer.
        let machines: Vec<_> = snapshot.offers.iter().map(|o| o.machine.as_str()).collect();
        assert_eq!(machines, ["Alex (desktop)", "Alex (wrong)", "Alexander (laptop)", "Laptop"]);
        assert!(snapshot.offers.iter().all(|o| o.project == "work" && o.model == "a"));
    }

    #[tokio::test]
    async fn lending_reads_only_grants_from_the_authenticated_owner_service() {
        let app = Router::new().route("/v1/lending", get(|headers: HeaderMap| async move {
            assert_eq!(headers[AUTHORIZATION], "Bearer fixture-only");
            assert!(!headers.contains_key("x-thisbe-folder"));
            Json(json!({"key":"omit", "offers":[
                {"machine":"omit", "model":"a", "project":"work", "available":true}
            ], "peers":[
                {"person":"Alex", "connected_at":10, "last_seen":20, "machine":"omit", "grants":[
                    {"project":"work", "model":"local/one", "state":"ready", "extra":"omit"},
                    {"project":"work", "model":"", "state":"paused"}
                ]},
                {"person":"No grants", "connected_at":10, "last_seen":20, "grants":[]}
            ]}))
        }));
        let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let info = file(&format!("http://{}", tcp.local_addr().unwrap()));
        let server = tokio::spawn(async move { axum::serve(tcp, app).await });
        let snapshot = lending_at(info.path().into()).await.unwrap();
        assert_eq!(serde_json::to_value(snapshot).unwrap(), json!({"peers":[
            {"person":"Alex", "connected_at":10, "last_seen":20, "grants":[
                {"project":"work", "model":"local/one", "state":"ready"}
            ]}
        ]}));
        server.abort();
    }

    #[tokio::test]
    async fn lending_distinguishes_missing_discovery_old_services_and_errors() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(lending_at(dir.path().join("models.json")).await.unwrap(), LendingSnapshot::default());
        let failure = Err(StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(lending_at(dir.path().into()).await, failure);
        for (status, expected) in [
            (StatusCode::NOT_FOUND, Err(StatusCode::NOT_FOUND)),
            (StatusCode::UNAUTHORIZED, failure.clone()),
            (StatusCode::OK, failure),
        ] {
            let app = Router::new().route("/v1/lending", get(move || async move {
                (status, "unexpected upstream text")
            }));
            let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let info = file(&format!("http://{}", tcp.local_addr().unwrap()));
            let server = tokio::spawn(async move { axum::serve(tcp, app).await });
            assert_eq!(lending_at(info.path().into()).await, expected);
            server.abort();
        }
    }

    #[tokio::test]
    async fn fake_peer_checks_grants_before_post_and_sanitizes_errors() {
        let project = tempfile::Builder::new().prefix("fixture é ").tempdir().unwrap();
        let folder = project.path().canonicalize().unwrap();
        let folder = utf8_percent_encode(folder.to_str().unwrap(), NON_ALPHANUMERIC).to_string();
        let valid = move |h: &HeaderMap| {
            h.get(AUTHORIZATION).is_some_and(|v| v == "Bearer fixture-only")
                && h.get("x-thisbe-folder").is_some_and(|v| v == folder.as_str())
        };
        let check = valid.clone();
        let posts = Arc::new(AtomicUsize::new(0));
        let count = posts.clone();
        let app = Router::new()
            .route("/v1/peers", get(move |h: HeaderMap| async move {
                assert!(check(&h));
                ([("x-thisbe-project", "test")], Json(json!({"peers":[
                    {"id":"peer","person":"Test A","online":true,"models":[
                        {"id":"box/explicit","project":"test","available":true,"auto":false},
                        {"id":"box/any","project":"test","available":true,"auto":true}
                    ]}
                ]})))
            }))
            .route("/v1/peers/peer/chat/completions", post(move |h: HeaderMap, Json(body): Json<Value>| async move {
                assert!(valid(&h) && body.get("private").is_none());
                count.fetch_add(1, Ordering::SeqCst);
                if body["model"] == "box/any" {
                    assert_eq!(h["x-thisbe-auto"], "1");
                    return ([("x-thisbe-person", "Test%20A"), ("x-thisbe-model", "box%2Fany")],
                        "data: [DONE]\n\n").into_response();
                }
                assert!(h.get("x-thisbe-auto").is_none());
                if body["stream"] == true {
                    return ([("x-thisbe-person", "Other"), ("x-thisbe-model", "box/explicit")],
                        "mismatched owner").into_response();
                }
                (StatusCode::TOO_MANY_REQUESTS, Json(json!({
                    "error":{"code":"owner_busy","message":"untrusted message"}
                }))).into_response()
            }));
        let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let info = file(&format!("http://{}", tcp.local_addr().unwrap()));
        let server = tokio::spawn(async move { axum::serve(tcp, app).await });
        let local = Local::open(project.path(), info.path().into()).await.unwrap();
        let list = local.models().await.unwrap();
        let mut body = json!({"messages":[{"role":"user","content":"Hello"}],"stream":true,
            "private":"not forwarded", "model":"ignored"});
        assert!(local.send(&list[0], &body, true).await.is_err());
        let mut changed = list[1].clone();
        changed.project = "unrelated".into();
        assert!(local.send(&changed, &body, true).await.is_err());
        assert_eq!(posts.load(Ordering::SeqCst), 0);
        let response = local.send(&list[1], &body, true).await.unwrap();
        assert_eq!(response.text().await.unwrap(), "data: [DONE]\n\n");
        assert!(local.send(&list[0], &body, false).await.is_err());
        body["stream"] = Value::Bool(false);
        let err = local.send(&list[0], &body, false).await.unwrap_err();
        assert_eq!(err, "Thisbe declined the request (owner_busy).");
        assert_eq!(posts.load(Ordering::SeqCst), 3);
        server.abort();
    }
}
