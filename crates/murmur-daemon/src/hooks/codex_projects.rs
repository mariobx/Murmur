//! A Codex tool's cwd can be a temporary worktree. Use the session's project
//! for its tasks, traces and pulses. An orchestrator's display name alone
//! cannot distinguish two folders with the same basename.
use std::collections::VecDeque;
use std::path::Path;

use super::{Value, extract_workspace_path_from_payload, json, non_empty_str, payload_event_name};

struct Project {
    id: String,
    path: String,
    parent: Option<String>,
}

#[derive(Default)]
pub(crate) struct CodexProjects(VecDeque<Project>);

impl CodexProjects {
    #[cfg(unix)]
    pub(super) fn known(&self, id: &str) -> bool {
        self.0.iter().any(|p| p.id == id)
    }

    #[cfg(unix)]
    pub(super) fn restore(&mut self, session: &str, root: String, project: &Path) {
        let Some(path) = project.to_str() else { return };
        if self.known(session) || !project.is_absolute() { return; }
        if !self.known(&root) { self.remember(root.clone(), path, None); }
        if root != session { self.remember(session.into(), path, Some(root)); }
    }

    fn remember(&mut self, id: String, path: &str, parent: Option<String>) {
        self.0.retain(|p| p.id != id);
        if self.0.len() >= 256 {
            self.0.pop_front();
        }
        self.0.push_back(Project { id, path: path.into(), parent });
    }

    pub(super) fn scope(&mut self, payload: &mut Value) {
        let identifier = |keys: &[&str]| {
            keys.iter()
                .find_map(|key| non_empty_str(payload.get(key)))
                .filter(|id| id.len() <= 256)
        };
        let session = identifier(&["session_id", "sessionId", "conversation_id", "conversationId"]);
        let agent = identifier(&["agent_id", "agentId", "subagent_id", "subagentId"]);
        if session.is_none() && agent.is_none() { return; }
        let event = payload_event_name(payload).to_ascii_lowercase().replace(['-', '_'], "");
        let root = matches!(event.as_str(), "sessionstart" | "userpromptsubmit" | "beforesubmitprompt");
        let dir = extract_workspace_path_from_payload(payload)
            .filter(|p| p.len() <= 4096 && Path::new(p).is_absolute());
        let known = self.0.iter().find(|p| Some(&p.id) == session.as_ref())
            .or_else(|| self.0.iter().find(|p| p.parent.is_some() && Some(&p.id) == agent.as_ref()
                && (session.is_none() || p.parent.as_ref() == session.as_ref())));
        let parent = known.and_then(|p| p.parent.clone());
        let path = known.filter(|_| parent.is_some() || !root || dir.is_none())
            .map(|p| p.path.clone()).or(dir);
        let Some(path) = path else { return };
        // Worker hooks may identify the worker as the session, omitting agent_id.
        // Restore the two identities before traces, tool pulses and tasks diverge.
        if let Some(owner) = parent {
            let child = known.unwrap().id.clone();
            payload["session_id"] = json!(owner);
            if agent.is_none() && matches!(event.as_str(), "pretooluse" | "posttooluse" | "beforemcpexecution"
                | "subagentstop" | "stop" | "assistantmessage" | "subagentmessage" | "subagentoutput") {
                payload["agent_id"] = json!(child);
            }
            if event == "stop" {
                payload["hook_event_name"] = json!("SubagentStop");
            }
            if event == "subagentstart" && agent.as_ref().is_some_and(|a| *a != child) {
                payload["parent_agent_id"] = json!(child);
            }
        } else if let Some(id) = session.clone() {
            if event == "sessionend" {
                self.0.retain(|p| p.id != id && p.parent.as_ref() != Some(&id));
            } else {
                self.remember(id, &path, None);
            }
        }
        // A completed worker may be resumed with its original id. Keep its
        // association in the bounded cache until the parent session ends.
        if event == "subagentstart"
            && let Some(id) = agent
            && let Some(owner) = non_empty_str(payload.get("session_id")).or(session)
            && id != owner
            && !self.0.iter().any(|p| p.id == id && p.parent.is_none())
        {
            self.remember(id, &path, Some(owner));
        }
        // Both workspace extractors prefer workspacePaths. Keep the original cwd
        // available to consumers that need the actual tool execution directory.
        payload["workspacePaths"] = json!([path]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn cold_tool_events_reuse_thread_metadata_without_rebinding_known_chats() {
        let mut projects = CodexProjects::default();
        projects.restore("child", "main".into(), Path::new("/project"));
        projects.restore("main", "main".into(), Path::new("/checkout"));
        for id in ["main", "child"] {
            let mut hook = json!({"session_id":id, "hook_event_name":"PreToolUse", "cwd":"/checkout"});
            projects.scope(&mut hook);
            assert_eq!(hook["workspacePaths"], json!(["/project"]));
            assert_eq!(hook["session_id"], "main");
        }
    }

    #[test]
    fn independent_sessions_same_basename_and_known_children() {
        let mut projects = CodexProjects::default();
        let project = |id: &str| std::env::temp_dir().join(id).join("project").to_string_lossy().into_owned();
        let mut scope = |mut hook: Value| {
            projects.scope(&mut hook);
            extract_workspace_path_from_payload(&hook).unwrap()
        };
        for sid in ["a", "b"] {
            let path = project(sid);
            scope(json!({"event":"UserPromptSubmit","session_id":sid,"cwd":path}));
        }
        for sid in ["a", "b"] {
            let hook = json!({"event":"PreToolUse","session_id":sid,"cwd":"/tmp/build"});
            assert_eq!(scope(hook), project(sid));
        }
        scope(json!({"event":"SubagentStart","session_id":"a","agent_id":"sub","cwd":"/tmp/work"}));
        let tool = json!({"event":"PreToolUse","session_id":"sub","cwd":"/tmp/build"});
        assert_eq!(scope(tool.clone()), project("a"));
        scope(json!({"event":"SubagentStop","session_id":"a","agent_id":"sub","cwd":"/tmp/work"}));
        assert_eq!(scope(tool.clone()), project("a"));
        scope(json!({"event":"SessionEnd","session_id":"a","cwd":"/tmp/work"}));
        assert_eq!(scope(tool), "/tmp/build");
        assert_eq!(scope(json!({"event":"PreToolUse","cwd":"/other"})), "/other");
    }

    #[test]
    fn child_output_keeps_an_explicit_unrelated_session_separate() {
        let mut projects = CodexProjects::default();
        let project = std::env::temp_dir().join("project");
        projects.scope(&mut json!({"event":"SubagentStart","session_id":"owner","agent_id":"child","cwd":project}));
        let mut update = json!({"event":"AssistantMessage","session_id":"child"});
        projects.scope(&mut update);
        assert_eq!(update["session_id"], "owner");
        assert_eq!(update["agent_id"], "child");
        let mut foreign = json!({"event":"AssistantMessage","session_id":"other","agent_id":"child"});
        projects.scope(&mut foreign);
        assert_eq!(foreign["session_id"], "other");
    }

    #[test]
    fn a_prompt_can_correct_the_first_tool_after_restart() {
        let mut projects = CodexProjects::default();
        let mut tool = json!({"event":"PreToolUse","session_id":"a","cwd":"/tmp/work"});
        projects.scope(&mut tool);
        let path = std::env::temp_dir().join("repo");
        projects.scope(&mut json!({"event":"BeforeSubmitPrompt","session_id":"a","cwd":path}));
        projects.scope(&mut tool);
        assert_eq!(tool["cwd"], "/tmp/work");
        assert_eq!(extract_workspace_path_from_payload(&tool).as_deref(), path.to_str());
    }
}
