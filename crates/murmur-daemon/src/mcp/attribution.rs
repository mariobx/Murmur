//! Display attribution only. A linked checkout can be the agent's working
//! directory while its conversation still belongs to the original project.
use std::fs::{self, File};
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use murmur_core::{SwarmOrchestratorState, split_orchestrator_id};
use serde_json::Value;

use crate::state::{DaemonState, is_generic_transport_client};

pub(super) struct Owner {
    pub name: String,
    pub workspace: String,
}

impl Owner {
    fn from_chat(chat: &SwarmOrchestratorState) -> Option<Self> {
        Some(Self { name: chat.name.clone(), workspace: chat.workspace.clone()? })
    }
}

pub(super) async fn owner(state: &DaemonState, args: &Value, local: bool) -> Option<Owner> {
    // LAN clients may pass arbitrary workspace labels. Never inspect local
    // paths or consult private chat bindings on their behalf.
    if !local { return None; }
    let (harness, _) = split_orchestrator_id(args["orchestrator"].as_str()?);
    if is_generic_transport_client(&harness) { return None; }
    if let Some(id) = args.get("session_id").filter(|v| !v.is_null()) {
        // An unknown, stale or malformed ID is not permission to guess.
        let id = id.as_str()?.trim();
        if id.is_empty() { return None; }
        let known = state.mcp_chat_owners(&harness, Some(id));
        let [chat] = known.as_slice() else { return None };
        return Owner::from_chat(chat);
    }

    let folder = PathBuf::from(args["workspace"].as_str()?);
    if !folder.is_absolute() { return None; }
    let candidates = state.mcp_chat_owners(&harness, None);
    if candidates.is_empty() { return None; }
    tokio::task::spawn_blocking(move || linked_owner(&folder, &candidates)).await.ok()?
}

// Only read short, ordinary single-line Git markers. Never invoke git or
// follow a symlink supplied instead of one of these files.
fn marker(path: &Path) -> Option<String> {
    const LIMIT: u64 = 8192;
    let info = path.symlink_metadata().ok()?;
    if !info.is_file() || info.len() > LIMIT { return None; }
    let mut text = String::new();
    File::open(path).ok()?.take(LIMIT + 1).read_to_string(&mut text).ok()?;
    if text.len() as u64 > LIMIT { return None; }
    let mut lines = text.lines();
    let line = lines.next()?;
    (!line.is_empty() && lines.next().is_none()).then(|| line.to_owned())
}

// Git also supports relative links. Resolve them lexically, without opening
// any location named by untrusted marker contents.
fn link(base: &Path, text: &str) -> Option<PathBuf> {
    let mut result = PathBuf::new();
    for part in base.join(text).components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => { if !result.pop() { return None; } }
            part => result.push(part.as_os_str()),
        }
    }
    Some(result)
}

fn linked_owner(folder: &Path, candidates: &[SwarmOrchestratorState]) -> Option<Owner> {
    let root = folder.canonicalize().ok()?;
    let git_file = root.join(".git");
    let pointer = marker(&git_file)?;
    let admin = link(&root, pointer.strip_prefix("gitdir: ")?)?;
    let entries = admin.parent()?;
    let mut found = None;
    for chat in candidates {
        let Some(path) = chat.workspace_path.as_deref().map(Path::new) else { continue };
        if !path.is_absolute() { continue; }
        let Ok(parent) = path.canonicalize() else { continue };
        // A real chat already rooted in this checkout owns its own activity.
        if parent == root { return None; }
        if chat.status.eq_ignore_ascii_case("idle") || entries != parent.join(".git/worktrees") {
            continue;
        }
        if found.is_some() { return None; }
        found = Some(chat);
    }
    let chat = found?;
    // Only this exact active project's .git/worktrees/<entry>/gitdir is
    // eligible, and it must point back to the caller's actual checkout.
    for dir in [entries.parent()?, entries, &admin] {
        if !fs::symlink_metadata(dir).ok()?.is_dir() { return None; }
    }
    if link(&admin, &marker(&admin.join("gitdir"))?)? != git_file { return None; }
    Owner::from_chat(chat)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::handle_report_status;
    use crate::state::now_epoch_ms;
    use murmur_core::{AppConfig, SwarmEvent, TelemetryCollector, TelemetryStore};
    use serde_json::json;
    use std::sync::Arc;

    fn checkout() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let project = root.join("Main Project");
        let work = root.join("other");
        let admin = project.join(".git/worktrees/independent-name");
        fs::create_dir_all(&admin).unwrap();
        fs::create_dir(&work).unwrap();
        fs::write(work.join(".git"), format!("gitdir: {}\n", admin.display())).unwrap();
        fs::write(admin.join("gitdir"), format!("{}\n", work.join(".git").display())).unwrap();
        (tmp, project, work, admin)
    }

    #[tokio::test]
    async fn session_binding_beats_worktree_and_unknown_sessions_never_guess() {
        let (_tmp, project, work, _) = checkout();
        let mut config = AppConfig::default();
        config.storage.coding_evals_path = project.join("empty.jsonl");
        config.storage.model_profiles_path = project.join("empty.json");
        let state = Arc::new(DaemonState::new(
            config, TelemetryStore::open_in_memory().unwrap(), TelemetryCollector::new(),
        ));
        let pulse = |name: &str, path: &Path, sid: &str| {
            state.note_orchestrator_workspace_path(name, Some(sid), path.to_str().unwrap());
            state.record_swarm_event(SwarmEvent::OrchestratorPulse {
                ts_ms: now_epoch_ms(), orchestrator: name.into(), session_id: Some(sid.into()),
                status: "active".into(), goal: None, active_task: None, detail: None,
            });
        };
        pulse("Codex · Main Project", &project, "lead");
        let mut args = json!({"orchestrator":"codex-mcp-client", "workspace":work});
        let display = owner(&state, &args, true).await.unwrap();
        assert_eq!(display.name, "Codex · Main Project");
        assert_eq!(display.workspace, "Main Project");
        assert!(owner(&state, &args, false).await.is_none());
        assert!(handle_report_status(&state, &args, true).await["ok"] == true);
        assert_eq!(state.swarm_snapshot().orchestrators.len(), 1);

        args["session_id"] = json!("unknown");
        assert!(owner(&state, &args, true).await.is_none());
        args["session_id"] = json!("lead");
        args["orchestrator"] = json!("Antigravity");
        assert!(owner(&state, &args, true).await.is_none());

        pulse("Codex · other", &work, "independent");
        args["orchestrator"] = json!("Codex");
        assert_eq!(owner(&state, &args, true).await.unwrap().workspace, "Main Project");
        args["session_id"] = json!("independent");
        assert_eq!(owner(&state, &args, true).await.unwrap().workspace, "other");
        args["session_id"] = Value::Null;
        assert!(owner(&state, &args, true).await.is_none());
        assert_eq!(args["workspace"], json!(work));
    }

    #[test]
    fn verified_backlink_requires_one_active_parent_and_no_other_checkout() {
        let (_tmp, project, work, admin) = checkout();
        let chat = SwarmOrchestratorState {
            name: "Antigravity · Main Project".into(), workspace: Some("Main Project".into()),
            workspace_path: Some(project.display().to_string()), status: "active".into(),
            ..Default::default()
        };
        let matches = || linked_owner(&work, std::slice::from_ref(&chat)).is_some();
        assert!(matches());
        assert!(linked_owner(&work, &[chat.clone(), chat.clone()]).is_none());
        let mut other = chat.clone();
        other.status = "idle".into();
        assert!(linked_owner(&work, &[other]).is_none());
        let mut unrelated = chat.clone();
        unrelated.workspace_path = Some(admin.display().to_string());
        assert!(linked_owner(&work, &[unrelated]).is_none());

        fs::write(work.join(".git"), "gitdir: ../Main Project/.git/worktrees/independent-name\n").unwrap();
        fs::write(admin.join("gitdir"), "../../../../other/.git\n").unwrap();
        assert!(matches());
        fs::write(admin.join("gitdir"), "../../../../different/.git\n").unwrap();
        assert!(!matches());
        fs::write(admin.join("gitdir"), "x".repeat(8193)).unwrap();
        assert!(!matches());

        #[cfg(unix)]
        {
            fs::write(admin.join("target"), "../../../../other/.git\n").unwrap();
            fs::remove_file(admin.join("gitdir")).unwrap();
            std::os::unix::fs::symlink("target", admin.join("gitdir")).unwrap();
            assert!(!matches());
        }
    }
}
