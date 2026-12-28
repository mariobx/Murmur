//! Finds the Claude Code chats that are open on this machine. Read-only.
//!
//! It asks Claude Code itself, with `claude agents --json`, and never reads or returns what was
//! said in a chat. Errors name no folder, title or id, so they are safe to log.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::time::timeout;

use crate::cli_bridge::find_in_path;

/// It usually answers in less than a tenth of a second.
const LIMIT: Duration = Duration::from_secs(5);
const MAX_OUTPUT: u64 = 1024 * 1024;
const MAX_TITLE: usize = 200;
/// What an open chat can be doing, the most urgent last.
const STATUSES: [&str; 4] = ["unknown", "idle", "busy", "waiting"];

/// Lists the open chats of exactly this folder, not of folders inside it, as
/// `{id, title, folder, status}`.
///
/// `id` is Claude Code's full session id. `title` is null if the chat has none. `status` is
/// `idle`, `busy`, `waiting` (for the user) or `unknown`. A chat that several processes have open
/// is listed once, with its most urgent status.
pub(crate) async fn discover(folder: &Path) -> Result<Vec<Value>, String> {
    let claude = find_in_path("claude").ok_or("Claude Code is not installed")?;
    discover_with(&claude, folder, LIMIT, None).await
}

/// Whether this chat is open in Claude Code. An error means that it can't be known.
pub(super) async fn is_open(
    claude: Option<&Path>, folder: &Path, id: &str, account: Option<&murmur_core::AgentAccount>,
) -> Result<bool, String> {
    // Without Claude Code on this machine, nothing here can have the chat open.
    let Some(claude) = claude else { return Ok(false) };
    let chats = discover_with(claude, folder, LIMIT, account).await.map_err(|reason| {
        format!("Murmur can't check whether this chat is open elsewhere, so it was not continued: {reason}. \
            Try again, or continue it in Claude Code.")
    })?;
    Ok(chats.iter().any(|chat| chat["id"] == id))
}

async fn discover_with(
    claude: &Path, folder: &Path, limit: Duration, account: Option<&murmur_core::AgentAccount>,
) -> Result<Vec<Value>, String> {
    if !folder.is_absolute() {
        return Err("the folder must be a full path".into());
    }
    let search = async {
        let folder = tokio::fs::canonicalize(folder).await;
        let folder = folder.map_err(|_| "the folder can't be opened")?;
        let output = list(claude, account).await?;
        chats_in(&folder, &output).await
    };
    // This also stops the program, because dropping it kills it.
    timeout(limit, search).await.map_err(|_| "Claude Code took too long to list its chats")?
}

/// What `claude agents --json` prints.
async fn list(claude: &Path, account: Option<&murmur_core::AgentAccount>) -> Result<Vec<u8>, String> {
    let mut command = Command::new(claude);
    if let Some(account) = account {
        account.apply(command.as_std_mut());
    }
    let mut child = command
        .args(["agents", "--json"])
        // Not in the project, so that nothing there can influence it.
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| format!("Claude Code could not be started: {}", error.kind()))?;
    let mut output = Vec::new();
    let stdout = child.stdout.take().ok_or("Claude Code has no output")?;
    let read = stdout.take(MAX_OUTPUT + 1).read_to_end(&mut output).await;
    read.map_err(|_| "Claude Code's list of chats could not be read")?;
    if output.len() as u64 > MAX_OUTPUT {
        return Err("Claude Code's list of chats is too long".into());
    }
    match child.wait().await {
        Ok(status) if status.success() => Ok(output),
        _ => Err("Claude Code could not list its chats. It may be too old".into()),
    }
}

async fn chats_in(folder: &Path, output: &[u8]) -> Result<Vec<Value>, String> {
    let unexpected = || "Claude Code's list of chats has an unexpected form".to_string();
    let listed: Vec<Value> = serde_json::from_slice(output).map_err(|_| unexpected())?;
    let mut chats: Vec<(&str, Option<String>, usize)> = Vec::new();
    for entry in &listed {
        let place = entry["cwd"].as_str().ok_or_else(unexpected)?;
        // Without a status no process has the chat open. Without an id it can't be told apart.
        let (Some(status), Some(id)) = (entry["status"].as_str(), entry.get("sessionId")) else {
            continue;
        };
        let id = id.as_str().filter(|id| is_session_id(id)).ok_or_else(unexpected)?;
        if !tokio::fs::canonicalize(place).await.is_ok_and(|place| place == folder) {
            continue;
        }
        let status = STATUSES.iter().position(|known| *known == status).unwrap_or(0);
        if let Some((.., known)) = chats.iter_mut().find(|(known, ..)| *known == id) {
            *known = status.max(*known);
            continue;
        }
        let title = entry["name"].as_str().map(|name| {
            let name: String = name.chars().filter(|c| !c.is_control()).take(MAX_TITLE).collect();
            name.trim().to_string()
        });
        chats.push((id, title.filter(|title| !title.is_empty()), status));
    }
    let folder = folder.to_str().ok_or("the folder's name is not valid text")?;
    let to_json = |(id, title, status): (&str, Option<String>, usize)| {
        json!({ "id": id, "title": title, "folder": folder, "status": STATUSES[status] })
    };
    Ok(chats.into_iter().map(to_json).collect())
}

/// Whether this is a full session id (a UUID), and not the short id of a background session.
fn is_session_id(id: &str) -> bool {
    id.len() == 36
        && id.char_indices().all(|(at, c)| match at {
            8 | 13 | 18 | 23 => c == '-',
            _ => c.is_ascii_hexdigit(),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONE: &str = "11111111-1111-4111-8111-111111111111";
    const TWO: &str = "22222222-2222-4222-8222-222222222222";

    fn entry(folder: &Path, id: &str, status: &str) -> Value {
        json!({ "pid": 1, "cwd": folder, "kind": "interactive", "startedAt": 1, "sessionId": id,
            "name": "Fix the login", "status": status })
    }

    /// The chats found in `folder` when Claude Code prints `list`.
    async fn found(folder: &Path, list: Value) -> Result<Vec<Value>, String> {
        chats_in(&folder.canonicalize().unwrap(), list.to_string().as_bytes()).await
    }

    #[tokio::test]
    async fn only_chats_of_exactly_this_folder_are_listed() {
        let dir = tempfile::tempdir().unwrap();
        let [app, longer, inside, other] = ["app", "app-2", "app/inside", "other/app"].map(|name| {
            let folder = dir.path().join(name);
            std::fs::create_dir_all(&folder).unwrap();
            folder
        });
        let list = json!([
            entry(&longer, TWO, "busy"),
            entry(&inside, TWO, "busy"),
            entry(&other, TWO, "busy"),
            entry(&dir.path().join("gone"), TWO, "busy"),
            entry(&app.join("../app"), ONE, "idle"),
        ]);
        let folder = app.canonicalize().unwrap();
        let expected = json!({ "id": ONE, "title": "Fix the login", "folder": folder, "status": "idle" });
        assert_eq!(found(&app, list.clone()).await.unwrap(), [expected]);
        let chats = found(&longer, list).await.unwrap();
        assert_eq!(chats.iter().map(|chat| &chat["id"]).collect::<Vec<_>>(), [TWO]);
    }

    #[tokio::test]
    async fn only_open_chats_with_a_full_id_are_listed_and_each_once() {
        let dir = tempfile::tempdir().unwrap();
        let here = dir.path();
        let mut unnamed = entry(here, TWO, "something new");
        unnamed.as_object_mut().unwrap().remove("name");
        let list = json!([
            { "cwd": here, "kind": "background", "id": "1a2b3c4d", "sessionId": ONE, "state": "done" },
            { "cwd": here, "kind": "interactive", "pid": 1, "status": "busy" },
            entry(here, ONE, "idle"),
            entry(here, ONE, "waiting"),
            entry(here, ONE, "busy"),
            unnamed,
        ]);
        let chats = found(here, list).await.unwrap();
        assert_eq!(chats.len(), 2);
        assert_eq!((&chats[0]["id"], &chats[0]["status"]), (&json!(ONE), &json!("waiting")));
        assert_eq!((&chats[1]["title"], &chats[1]["status"]), (&Value::Null, &json!("unknown")));

        let mut long = entry(here, ONE, "idle");
        long["name"] = json!(format!("\u{1b}[31m{}", "é".repeat(500)));
        let title = found(here, json!([long])).await.unwrap()[0]["title"].clone();
        assert_eq!(title.as_str().unwrap().chars().count(), MAX_TITLE);
        assert!(!title.as_str().unwrap().contains('\u{1b}'));
    }

    #[tokio::test]
    async fn an_unexpected_answer_is_an_error_that_repeats_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let here = dir.path().canonicalize().unwrap();
        let short = json!([entry(&here, "1a2b3c4d", "idle")]).to_string();
        let number = json!([entry(&here, ONE, "idle"), { "cwd": here, "sessionId": 5, "status": "idle" }]);
        let answers = ["", "private text", r#"{"cwd":"private"}"#, r#"["private"]"#, r#"[{"cwd":5}]"#];
        for answer in answers.into_iter().chain([short.as_str(), &number.to_string()]) {
            let error = chats_in(&here, answer.as_bytes()).await.unwrap_err();
            assert_eq!(error, "Claude Code's list of chats has an unexpected form", "{answer}");
        }
        assert!(chats_in(&here, b"[]").await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_missing_program_or_folder_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing");
        let error = discover_with(&missing, dir.path(), LIMIT, None).await.unwrap_err();
        assert!(error.contains("could not be started"), "{error}");
        assert!(discover_with(&missing, &missing, LIMIT, None).await.unwrap_err().contains("can't be opened"));
        assert!(discover(Path::new("app")).await.is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_program_is_limited_in_time_and_output() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let claude = dir.path().join("claude");
        let run = async |script: String, limit| {
            std::fs::write(&claude, format!("#!/bin/sh\n{script}\n")).unwrap();
            std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
            loop {
                let found = discover_with(&claude, dir.path(), limit, None).await;
                // Another test that starts a program at this moment can keep the file busy.
                if !found.as_ref().is_err_and(|error| error.contains("busy")) {
                    return found;
                }
            }
        };
        let list = json!([entry(dir.path(), ONE, "busy")]);
        let good = format!("[ \"$*\" = 'agents --json' ] && [ \"$PWD\" = / ] && echo '{list}'");
        assert_eq!(run(good.clone(), LIMIT).await.unwrap()[0]["id"], ONE);
        assert!(run(format!("{good}; exit 1"), LIMIT).await.unwrap_err().contains("could not list"));
        assert!(run("yes".into(), LIMIT).await.unwrap_err().contains("is too long"));
        let start = std::time::Instant::now();
        let slow = run("exec sleep 30".into(), Duration::from_millis(300)).await;
        assert!(slow.unwrap_err().contains("too long to list") && start.elapsed() < Duration::from_secs(5));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_chat_that_cannot_be_checked_does_not_count_as_closed() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let claude = dir.path().join("claude");
        let open = async |script: String, id: &str| {
            std::fs::write(&claude, format!("#!/bin/sh\n{script}\n")).unwrap();
            std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
            loop {
                let open = is_open(Some(&claude), dir.path(), id, None).await;
                if !open.as_ref().is_err_and(|error| error.contains("busy")) {
                    return open;
                }
            }
        };
        let list = json!([entry(dir.path(), ONE, "idle")]);
        assert_eq!(open(format!("echo '{list}'"), ONE).await, Ok(true));
        assert_eq!(open(format!("echo '{list}'"), TWO).await, Ok(false));
        assert_eq!(open("echo '[]'".into(), ONE).await, Ok(false));
        for script in ["exit 1", "echo private", "exec sleep 30"] {
            let error = open(script.into(), ONE).await.unwrap_err();
            assert!(error.contains("was not continued") && !error.contains("private"), "{error}");
        }
        assert_eq!(is_open(None, dir.path(), ONE, None).await, Ok(false), "not installed");
    }
}
