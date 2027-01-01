//! Antigravity's ACP list establishes project membership. A held CLI presence
//! lock establishes liveness. The transcript is read-only and never cached.
use std::collections::VecDeque;
use std::fs::{self, File, TryLockError};
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use super::SavedChat;

const UNAVAILABLE: &str = "Cannot check Antigravity here. Use agy agentview.";
const TAIL: u64 = 1024 * 1024;

pub(crate) fn uuid(id: &str) -> bool {
    id.len() == 36 && id.bytes().enumerate().all(|(i, b)| {
        if matches!(i, 8 | 13 | 18 | 23) { b == b'-' } else { b.is_ascii_hexdigit() }
    })
}

pub(crate) fn profile(home: Option<&Path>) -> Result<PathBuf, String> {
    let home = home.map(Path::to_owned).or_else(dirs::home_dir).ok_or(UNAVAILABLE)?;
    if !home.is_absolute() { return Err(UNAVAILABLE.into()); }
    home.canonicalize().map_err(|_| UNAVAILABLE.into())
}

// Only fixed relative components and validated UUIDs. Reject symlinks and
// special files. Missing presence files are normal for closed sessions.
pub(crate) fn directory(home: &Path, dirs: &[&str]) -> Result<Option<PathBuf>, String> {
    let mut path = home.to_owned();
    for part in [".gemini", "antigravity-cli"].into_iter().chain(dirs.iter().copied()) {
        path.push(part);
        let meta = match fs::symlink_metadata(&path) {
            Ok(info) => info,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(UNAVAILABLE.into()),
        };
        if !meta.is_dir() { return Err(UNAVAILABLE.into()); }
    }
    Ok(Some(path))
}

pub(crate) fn open(home: &Path, parts: &[&str]) -> Result<Option<File>, String> {
    let (leaf, dirs) = parts.split_last().ok_or(UNAVAILABLE)?;
    let Some(mut path) = directory(home, dirs)? else { return Ok(None) };
    path.push(leaf);
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_file() => {}
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        _ => return Err(UNAVAILABLE.into()),
    }
    match File::open(&path) {
        Ok(file) => Ok(Some(file)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(_) => Err(UNAVAILABLE.into()),
    }
}

pub(super) fn is_open(id: &str, home: Option<&Path>) -> Result<bool, String> {
    held(id, &profile(home)?)
}

fn held(id: &str, home: &Path) -> Result<bool, String> {
    if !uuid(id) { return Err(UNAVAILABLE.into()); }
    let Some(file) = open(home, &["presence", &format!("{id}.lock")])? else {
        return Ok(false);
    };
    match file.try_lock() {
        // Closing the file isn't enough: a program started meanwhile may have inherited it.
        Ok(()) => file.unlock().map(|()| false).map_err(|_| UNAVAILABLE.into()),
        Err(TryLockError::WouldBlock) => Ok(true),
        Err(_) => Err(UNAVAILABLE.into()),
    }
}

fn message(row: &Value) -> Option<(&'static str, &str)> {
    let content = row["content"].as_str()?;
    let (role, text) = match (row["type"].as_str()?, row["source"].as_str()?) {
        ("USER_INPUT", "USER_EXPLICIT") => {
            let (_, request) = content.split_once("<USER_REQUEST>")?;
            let (body, _) = request.split_once("</USER_REQUEST>")?;
            if body.contains("<ADDITIONAL_METADATA") { return None; }
            ("user", body)
        }
        ("PLANNER_RESPONSE", "MODEL") => ("agent", content),
        _ => return None,
    };
    Some((role, text.trim()))
}

fn recent(mut file: File) -> std::io::Result<Vec<Value>> {
    let end = file.metadata()?.len();
    // Include one preceding byte so the first row is accepted only if complete.
    let start = end.saturating_sub(TAIL + 1);
    file.seek(SeekFrom::Start(start))?;
    let mut tail = Vec::new();
    file.take(end - start).read_to_end(&mut tail)?;
    let mut rows = tail.split(|&b| b == b'\n');
    if start != 0 { rows.next(); }
    rows.next_back(); // The final write may still be in progress.
    let mut lines = super::live::RecentLines::default();
    for raw in rows.rev() {
        let Ok(row) = serde_json::from_slice::<Value>(raw) else { continue };
        if row["status"] != "DONE" || row["hidden"] == true || row["private"] == true { continue; }
        if lines.wants_tools() && row["type"] == "PLANNER_RESPONSE" && row["source"] == "MODEL" {
            // DONE refers to planning the call, not the tool's outcome.
            for call in row["tool_calls"].as_array().into_iter().flatten().rev() {
                if call["hidden"] == true || call["private"] == true { continue; }
                if let Some(name) = call["name"].as_str().and_then(super::live::tool_name) {
                    lines.tool(json!({"role":"tool","text":name,"status":"called"}));
                    if !lines.wants_tools() { break; }
                }
            }
        }
        if lines.wants_messages() && let Some((role, text)) = message(&row) {
            lines.message(role, text);
        }
        if lines.full() { break; }
    }
    Ok(lines.finish())
}

struct Listing {
    folder: PathBuf,
    home: PathBuf,
    at: Instant,
    chats: Vec<SavedChat>,
}

async fn listing(folder: &Path, home: &Path, secrets_env: &Path) -> Result<Vec<SavedChat>, String> {
    // Serialize refreshes so simultaneous viewers do not all start ACP.
    static CACHE: tokio::sync::Mutex<VecDeque<Listing>> = tokio::sync::Mutex::const_new(VecDeque::new());
    let mut cache = CACHE.lock().await;
    cache.retain(|item| item.at.elapsed() < Duration::from_secs(12));
    if let Some(item) = cache.iter().find(|item| item.folder == folder && item.home == home) {
        return Ok(item.chats.clone());
    }
    let launch = super::harnesses::build_launch(Some("antigravity"), None, secrets_env)
        .map_err(|_| UNAVAILABLE)?;
    let mut chats = super::saved_chats(launch, folder).await.map_err(|_| UNAVAILABLE)?;
    chats.retain(|chat| uuid(&chat.id));
    if cache.len() >= 4 { cache.pop_front(); }
    cache.push_back(Listing { folder:folder.into(), home:home.into(), at:Instant::now(), chats:chats.clone() });
    Ok(chats)
}

fn snapshot(folder: &Path, home: &Path, chats: &[SavedChat], id: Option<&str>) -> Result<Value, String> {
    let mut threads = Vec::new();
    let mut lines = Vec::new();
    for chat in chats {
        if !held(&chat.id, home)? { continue; }
        if id == Some(chat.id.as_str()) {
            let path = ["brain", chat.id.as_str(), ".system_generated", "logs", "transcript.jsonl"];
            if let Some(file) = open(home, &path)? {
                let messages = recent(file).map_err(|_| UNAVAILABLE)?;
                if !held(&chat.id, home)? { continue; }
                lines = messages;
            }
        }
        threads.push(json!({"id":chat.id, "folder":folder, "title":chat.title, "status":"active"}));
    }
    Ok(json!({"threads":threads, "lines":lines, "notice":"View only. Reply in Antigravity."}))
}

pub(super) async fn discover(folder: &Path, id: Option<&str>, secrets_env: &Path) -> Result<Value, String> {
    if !folder.is_absolute() || id.is_some_and(|id| !uuid(id)) { return Err(UNAVAILABLE.into()); }
    let folder = tokio::fs::canonicalize(folder).await.map_err(|_| UNAVAILABLE)?;
    let home = profile(None)?;
    let chats = listing(&folder, &home, secrets_env).await?;
    let id = id.map(str::to_owned);
    tokio::task::spawn_blocking(move || snapshot(&folder, &home, &chats, id.as_deref()))
        .await.map_err(|_| UNAVAILABLE)?
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "0145b073-3311-4987-ac63-c65399ac2c92";
    const OTHER: &str = "dad5a103-0333-4111-98fd-d454887f3738";

    #[test]
    fn open_requires_project_listing_and_held_lock() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let root = home.join(".gemini/antigravity-cli");
        let presence = root.join("presence");
        let logs = root.join("brain").join(ID).join(".system_generated/logs");
        fs::create_dir_all(&presence).unwrap();
        fs::create_dir_all(&logs).unwrap();
        let chats = [SavedChat { id:ID.into(), title:"Here".into(), age:None }];
        let read = |id: &str| snapshot(home, home, &chats, Some(id)).unwrap();
        assert!(is_open("../other", Some(home)).is_err());
        assert!(!is_open(ID, Some(home)).unwrap());
        let lock = File::create(presence.join(format!("{ID}.lock"))).unwrap();
        assert_eq!(read(ID)["threads"], json!([]));
        lock.try_lock().unwrap();
        assert!(is_open(ID, Some(home)).unwrap());

        let user = json!({"type":"USER_INPUT","source":"USER_EXPLICIT","status":"DONE",
            "content":"<USER_REQUEST>hello</USER_REQUEST><ADDITIONAL_METADATA>hidden"});
        let answer = json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE",
            "content":"reply","thinking":"hidden"});
        let mut partial = answer.clone();
        partial["status"] = json!("RUNNING");
        let mut implicit = user.clone();
        implicit["source"] = json!("SYSTEM");
        fs::write(logs.join("transcript.jsonl"),
            format!("{user}\n{partial}\n{implicit}\ninvalid\n{answer}\n{user}")).unwrap();
        let view = read(ID);
        assert_eq!(view["threads"][0]["id"], ID);
        assert!(view.get("instance").is_none());
        assert_eq!(view["lines"], json!([{"role":"user","text":"hello"},{"role":"agent","text":"reply"}]));
        assert_eq!(read(OTHER)["lines"], json!([]));
        assert_eq!(snapshot(home, home, &[], Some(ID)).unwrap()["lines"], json!([]));
        lock.unlock().unwrap();
        assert_eq!(read(ID)["lines"], json!([]));
    }

    #[test]
    #[cfg(unix)]
    fn checking_a_closed_chat_never_leaves_it_locked() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let tmp = tempfile::tempdir().unwrap();
        let presence = tmp.path().join(".gemini/antigravity-cli/presence");
        fs::create_dir_all(&presence).unwrap();
        File::create(presence.join(format!("{ID}.lock"))).unwrap();
        let done = AtomicBool::new(false);
        let wrong = std::thread::scope(|scope| {
            // A program that starts during a check inherits the open file for a moment.
            for _ in 0..3 {
                scope.spawn(|| while !done.load(Ordering::Relaxed) {
                    let _ = std::process::Command::new("true").status();
                });
            }
            let wrong = (0..2000).filter(|_| held(ID, tmp.path()) != Ok(false)).count();
            done.store(true, Ordering::Relaxed);
            wrong
        });
        assert_eq!(wrong, 0);
    }

    #[test]
    fn named_tools_without_text_do_not_expose_inputs_or_assume_success() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events");
        let row = json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE",
            "thinking":"secret", "tool_calls":[{"name":"view_file","args":"secret"},
            {"name":"run_command","args":"secret"},{"hidden":true,"name":"hidden"}]});
        fs::write(&path, format!("{row}\n")).unwrap();
        assert_eq!(recent(File::open(path).unwrap()).unwrap(), vec![
            json!({"role":"tool","text":"view_file","status":"called"}),
            json!({"role":"tool","text":"run_command","status":"called"})
        ]);
    }

    #[test]
    fn latest_tool_calls_leave_room_for_their_message() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events");
        let tools: Vec<_> = (0..70).map(|n| json!({"name":format!("tool{n}"), "args":"secret"})).collect();
        let row = json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE",
            "content":"starting","tool_calls":tools});
        let reply = json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE","content":"finished"});
        fs::write(&path, format!("{row}\n{reply}\n")).unwrap();
        let lines = recent(File::open(path).unwrap()).unwrap();
        assert_eq!(lines.len(), 66);
        assert_eq!(lines[0]["text"], "starting");
        assert_eq!(lines[1]["text"], "tool6");
        assert_eq!(lines[64]["text"], "tool69");
        assert_eq!(lines[65]["text"], "finished");
        assert!(!json!(lines).to_string().contains("secret"));
    }

    #[test]
    fn giant_partial_row_and_old_messages_are_excluded() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("transcript.jsonl");
        let mut log = "a".repeat(TAIL as usize + 1);
        for n in 0..70 {
            let event = json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE","content":n.to_string()});
            log.push_str(&format!("\n{event}"));
        }
        fs::write(&path, log).unwrap();
        let lines = recent(File::open(path).unwrap()).unwrap();
        assert_eq!(lines.len(), 64);
        assert_eq!(lines[0]["text"], "5");
        assert_eq!(lines[63]["text"], "68");
    }

    #[cfg(unix)]
    #[test]
    fn lock_symlink_is_not_followed() {
        let tmp = tempfile::tempdir().unwrap();
        let presence = tmp.path().join(".gemini/antigravity-cli/presence");
        fs::create_dir_all(&presence).unwrap();
        std::os::unix::fs::symlink("another", presence.join(format!("{ID}.lock"))).unwrap();
        assert!(is_open(ID, Some(tmp.path())).is_err());
    }
}
