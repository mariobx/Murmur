//! Only the currently selected project's authenticated view. No public swarm payloads.
use super::*;
use web_time::Instant;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LiveDelivery {
    Auto,
    Queue,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Thread {
    pub id: String,
    pub title: Option<String>,
    pub folder: String,
    pub status: String,
}

#[derive(Default, Clone, Debug)]
pub struct LiveChats {
    pub folder: String,
    pub harness: String,
    pub instance: Option<String>,
    pub threads: Vec<Thread>,
    pub lines: Vec<Arc<ChatLine>>,
    pub shown: Option<String>,
    pub notice: Option<String>,
    pub busy: bool,
    pub sending: bool,
    pub complete: bool,
    /// Completed send attempts, including failures, so a stale poll cannot replace the new view.
    pub attempts: u64,
    pub receipt: Option<String>,
    pub(crate) sent_at: Option<Instant>,
    pub(crate) discovered_at: Option<Instant>,
    pub(crate) poll_cost: Duration,
    /// A send can finish before the read it superseded. Wait for that read
    /// to exit before starting another, and ignore its stale contents.
    pub(crate) pending_poll: Option<u64>,
    pub(crate) questions: Option<Arc<AgentView>>,
    pub(crate) sent_questions: Vec<String>,
}

impl LiveChats {
    fn recent_send(&self, id: &str) -> bool {
        self.receipt.as_deref() == Some(id)
            && self.sent_at.is_some_and(|at| at.elapsed() < Duration::from_secs(3))
    }

    pub(crate) fn active(&self, id: &str) -> bool {
        self.threads.iter().any(|t| {
            t.id == id && matches!(t.status.as_str(), "active" | "busy" | "running")
        })
    }

    fn focused(&self, id: Option<&str>, instance: Option<&str>) -> bool {
        self.harness == "codex" && instance.is_some() && self.instance.as_deref() == instance
            && self.discovered_at.is_some_and(|at| at.elapsed() < Duration::from_secs(5))
            && id.is_some_and(|id| self.active(id) || self.recent_send(id))
    }

    /// Start-to-start spacing for the visible conversation. Briefly refresh
    /// faster after delivery even when the last snapshot still says idle.
    pub(crate) fn poll_interval(&self, id: Option<&str>) -> Duration {
        let Some(id) = id else { return Duration::from_secs(8) };
        let active = self.active(id);
        let base = if self.instance.is_none() {
            // A read-only Claude refresh starts both the CLI and the SDK.
            Duration::from_secs(if active { 2 } else { 8 })
        } else if self.recent_send(id) {
            Duration::from_millis(180)
        } else if active {
            Duration::from_millis(350)
        } else {
            Duration::from_secs(2)
        };
        // Keep a quiet interval between expensive transcript reads.
        base.max(self.poll_cost.saturating_mul(2).min(Duration::from_secs(12)))
    }

    fn begin(&mut self, folder: &str, harness: &str, sending: bool) -> Option<u64> {
        // Send takes priority over background refresh, even if the poll is already in flight.
        if self.sending || (self.busy && !sending) { return None; }
        if self.folder != folder || self.harness != harness {
            if sending { return None; }
            *self = Self {
                folder: folder.into(), harness: harness.into(), attempts: self.attempts, ..Default::default()
            };
        }
        if !sending { self.pending_poll = Some(self.attempts); }
        self.busy = true;
        self.sending = sending;
        if sending && let Some(agent) = self.questions.as_mut() {
            Arc::make_mut(agent).answering = true;
        }
        Some(self.attempts)
    }

    fn finish(&mut self, attempts: u64, sending: bool) -> bool {
        if sending {
            if !self.sending || self.attempts != attempts { return false; }
            self.sending = false;
            self.busy = self.pending_poll.is_some();
            self.attempts += 1;
            if let Some(agent) = self.questions.as_mut() {
                let agent = Arc::make_mut(agent);
                agent.answer_attempts = self.attempts;
                agent.answering = false;
            }
            self.receipt = None;
            self.sent_at = None;
        } else {
            if self.pending_poll != Some(attempts) { return false; }
            self.pending_poll = None;
            self.busy = self.sending;
            if self.sending || self.attempts != attempts { return false; }
        }
        self.complete = true;
        true
    }

    fn apply(&mut self, requested: Option<String>, mut reply: Value) {
        let threads: Vec<Thread> = serde_json::from_value(reply["threads"].take()).unwrap_or_default();
        let mut threads: Vec<_> = threads.into_iter()
            .filter(|t| t.folder == self.folder && !t.id.is_empty()).collect();
        let instance = reply["instance"].as_str().map(String::from);
        // Only an explicitly partial reply preserves sibling chats. Older
        // daemons ignore the query parameter and return a full listing.
        if reply["focused"] == true {
            if instance.is_none() || instance != self.instance || threads.len() != 1
                || requested.as_ref() != Some(&threads[0].id)
            {
                self.discovered_at = None;
                return;
            }
            let selected = threads.pop().unwrap();
            if let Some(row) = self.threads.iter_mut().find(|row| row.id == selected.id) {
                *row = selected;
            } else {
                self.discovered_at = None;
                return;
            }
        } else {
            self.discovered_at = Some(Instant::now());
            self.threads = threads;
        }
        let shown = requested.filter(|id| self.threads.iter().any(|t| t.id == *id));
        if instance != self.instance || shown != self.shown {
            self.sent_questions.clear();
        }
        if instance != self.instance {
            self.sent_at = None;
            self.receipt = None;
        }
        let mut lines = if shown.is_some() { chat_lines(&reply) } else { Vec::new() };
        if instance == self.instance && shown == self.shown {
            for (new, old) in lines.iter_mut().zip(&self.lines) {
                if **new == **old { *new = Arc::clone(old); }
            }
        }
        self.instance = instance;
        self.shown = shown;
        self.notice = reply["notice"].as_str().map(String::from);
        self.lines = lines;
        self.questions = self.question_agent(&reply).map(Arc::new);
    }

    fn question_agent(&self, reply: &Value) -> Option<AgentView> {
        use crate::requests::{Field, FieldKind, PickOption};
        let id = self.shown.as_ref()?;
        let instance = self.instance.as_ref()?;
        if self.harness != "codex" || !self.active(id) { return None; }
        let mut fields = Vec::new();
        for q in reply["questions"].as_array()? {
            let key = q["questionItemId"].as_str()?.to_owned();
            if self.sent_questions.contains(&key) { continue; }
            let options: Vec<PickOption> = q["options"].as_array().into_iter().flatten()
                .filter_map(Value::as_str)
                .map(|s| PickOption { value: s.to_owned(), label: plain(s), description: String::new() }).collect();
            let kind = if options.is_empty() { FieldKind::Text } else {
                FieldKind::Pick { options, many: false, allow_custom: true }
            };
            fields.push(Field { key, title: q["title"].as_str()?.to_owned(), description: String::new(), required: true, kind });
        }
        if fields.is_empty() { return None; }
        let project = std::path::Path::new(&self.folder).file_name()?.to_str()?;
        Some(AgentView {
            id: id.clone(), session_id: id.clone(), live_instance: Some(instance.clone()),
            folder: self.folder.clone(), node: format!("Codex · {project}"),
            pending_questions: vec![(0, Request::Question { message: String::new(), fields })],
            answer_attempts: self.attempts, ..Default::default()
        })
    }

    fn confirm_questions(&mut self, text: Option<&str>) {
        let Some(body) = text.and_then(|s| s.trim().strip_prefix("<send_user_message_question_reply>"))
            .and_then(|s| s.strip_suffix("</send_user_message_question_reply>")) else { return };
        let Ok(rows) = serde_json::from_str::<Vec<Value>>(body) else { return };
        let Some(agent) = &mut self.questions else { return };
        let pending = &mut Arc::make_mut(agent).pending_questions;
        pending.retain_mut(|(_, request)| {
            let Request::Question { fields, .. } = request else { return true };
            fields.retain(|field| {
                if rows.iter().any(|r| r["questionItemId"] == field.key && r["question"] == field.title) {
                    self.sent_questions.push(field.key.clone());
                    return false;
                }
                true
            });
            !fields.is_empty()
        });
        if pending.is_empty() { self.questions = None; }
    }
}

impl Session {
    pub(super) async fn live(&self, folder: String, harness: String, id: Option<String>,
                            instance: Option<String>, message: (Option<String>, Vec<String>), delivery: LiveDelivery) {
        let (mut text, images) = message;
        // A null text is a poll. An image-only message must still use the send path.
        if !images.is_empty() { text.get_or_insert_with(String::new); }
        let sending = text.is_some();
        let Some(Some((attempts, focused))) = self.update(|state| {
            if !state.on { return None; }
            let attempts = state.live.begin(&folder, &harness, sending)?;
            let focused = !sending && state.live.focused(id.as_deref(), instance.as_deref());
            Some((attempts, focused))
        }) else { return };
        let mut body = json!({"folder":folder,"harness":harness,"id":id,"instance":instance,"text":text});
        if sending { body["delivery"] = json!(delivery); }
        let start = Instant::now();
        let path = if focused { "/live?focused=true" } else { "/live" };
        let reply = self.call(Method::POST, path, Some(with_images(body, images))).await;
        let elapsed = start.elapsed();
        self.update(|state| {
            let live = &mut state.live;
            if !state.on || live.folder != folder || live.harness != harness { return; }
            if !live.finish(attempts, sending) { return; }
            match reply {
                Ok(value) if !sending => {
                    live.poll_cost = elapsed;
                    live.apply(id, value);
                }
                Ok(value) if value["queued"] == true || (delivery == LiveDelivery::Auto && value["steered"] == true) => {
                    if live.shown == id && live.instance == instance {
                        live.confirm_questions(text.as_deref());
                    }
                    live.receipt = id;
                    live.sent_at = Some(Instant::now());
                    state.error = None;
                }
                result if sending => {
                    state.error = Some(result.err().map(|e| e.error)
                        .unwrap_or_else(|| "Check the original chat before retrying.".into()));
                }
                Err(failure) => {
                    live.notice = Some(if failure.status.is_some_and(|s| s.as_u16() == 404 || s.as_u16() == 405) {
                        "Update and restart murmurd to open existing chats.".into()
                    } else { failure.error });
                    live.threads.clear();
                    live.shown = None;
                    live.lines.clear();
                    live.questions = None;
                    live.instance = None;
                    live.discovered_at = None;
                    live.sent_at = None;
                    live.receipt = None;
                }
                _ => {}
            }
        });
    }
}

fn chat_lines(reply: &serde_json::Value) -> Vec<Arc<ChatLine>> {
    let mut lines: Vec<_> = reply
        .get("lines")
        .and_then(|v| v.as_array())
        .map(|arr| {
            let mut tools = MAX_TOOLS;
            let mut messages = 64;
            arr.iter().enumerate().rev()
                .filter_map(|(index, line)| {
                    let role = line.get("role")?.as_str()?;
                    let text = line.get("text")?.as_str()?;
                    let remaining = match role {
                        "tool" => &mut tools,
                        "user" | "agent" => &mut messages,
                        _ => return None,
                    };
                    if *remaining == 0 { return None; }
                    *remaining -= 1;
                    let cl = match role {
                        "user" => ChatLine::You(text.to_string()),
                        "agent" => ChatLine::Agent(text.to_string()),
                        "tool" => ChatLine::Tool {
                            id: format!("transcript-{index}"),
                            title: text.to_string(),
                            status: line["status"].as_str().unwrap_or("called").into(),
                        },
                        _ => return None,
                    };
                    Some(Arc::new(cl))
                })
                .take(64 + MAX_TOOLS)
                .collect()
        })
        .unwrap_or_default();
    lines.reverse();
    lines.extend(reply["pending"].as_array().into_iter().flatten()
        .filter_map(Value::as_str).filter(|text| !text.trim().is_empty())
        .take(64).map(|text| Arc::new(ChatLine::Queued(text.into()))));
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn attached_chat_retains_text_and_newest_tools_independently() {
        let mut lines = vec![json!({"role":"user","text":"first"})];
        lines.extend((0..100).map(|i| json!({"role":"tool","text":i.to_string()})));
        lines.push(json!({"role":"agent","text":"last"}));
        let out = chat_lines(&json!({"lines":lines}));
        assert_eq!(out.len(), MAX_TOOLS + 2);
        assert_eq!(*out[0], ChatLine::You("first".into()));
        assert!(matches!(&*out[MAX_TOOLS], ChatLine::Tool { title, .. } if title == "99"));
        assert_eq!(*out[MAX_TOOLS+1], ChatLine::Agent("last".into()));
    }

    #[test]
    fn maps_known_roles_and_skips_bad() {
        let v = json!({
            "lines": [
                {"role": "user", "text": "hi"},
                {"role": "agent", "text": "hello"},
                {"role": "system", "text": "skip"},
                {"role": "user"},
                {"text": "no role"},
                {"role": "agent", "text": 42},
                "junk"
            ]
        });
        let out = chat_lines(&v);
        assert_eq!(out.len(), 2);
        assert_eq!(*out[0], ChatLine::You("hi".into()));
        assert_eq!(*out[1], ChatLine::Agent("hello".into()));
    }

    #[test]
    fn queued_lines_only_follow_the_selected_threads_current_snapshot() {
        let mut view = LiveChats { folder: "/project".into(), ..Default::default() };
        let mut snapshot = json!({
            "threads":[{"id":"chat","folder":"/project","status":"active"}],
            "lines":[{"role":"agent","text":"working"}],
            "pending":["**next**", null, {"text":"ignore"}, " ", "then"]
        });
        view.apply(None, snapshot.clone());
        assert!(view.lines.is_empty());
        view.apply(Some("chat".into()), snapshot.clone());
        assert_eq!(view.lines.len(), 3);
        assert_eq!(*view.lines[1], ChatLine::Queued("**next**".into()));
        assert_eq!(*view.lines[2], ChatLine::Queued("then".into()));
        snapshot["pending"] = json!([]);
        view.apply(Some("chat".into()), snapshot);
        assert_eq!(view.lines.len(), 1);
        assert_eq!(*view.lines[0], ChatLine::Agent("working".into()));
    }

    fn discovered() -> LiveChats {
        let mut view = LiveChats { folder: "/p".into(), harness: "codex".into(), ..Default::default() };
        view.apply(Some("one".into()), json!({
            "instance":"server",
            "threads":[{"id":"one","folder":"/p","status":"active"},
                       {"id":"two","folder":"/p","status":"idle"}],
            "lines":[{"role":"agent","text":"hello"}]
        }));
        view
    }

    #[test]
    fn question_receipts_only_hide_matching_fields_in_the_selected_active_chat() {
        let mut view = discovered();
        let mut snapshot = json!({"instance":"server", "focused":true,
            "threads":[{"id":"one","folder":"/p","status":"active"}],
            "questions":[{"questionItemId":"a","title":"Which?","options":["First","Second"]},
                         {"questionItemId":"b","title":"Why?","options":null}]});
        let read = |view: &mut LiveChats, snapshot: &Value| view.apply(Some("one".into()), snapshot.clone());
        read(&mut view, &snapshot);
        let keys = |view: &LiveChats| {
            let agent = view.questions.as_deref().unwrap();
            assert_eq!(agent.id, "one");
            assert_eq!(agent.live_instance.as_deref(), Some("server"));
            let Request::Question { fields, .. } = &agent.pending_questions[0].1 else { panic!() };
            fields.iter().map(|f| f.key.clone()).collect::<Vec<_>>()
        };
        assert_eq!(keys(&view), ["a","b"]);
        view.confirm_questions(Some("normal message"));
        view.confirm_questions(Some(r#"<send_user_message_question_reply>[{"questionItemId":"a","question":"Which?","answer":"Custom"}]</send_user_message_question_reply>"#));
        assert_eq!(keys(&view), ["b"]);
        read(&mut view, &snapshot);
        assert_eq!(keys(&view), ["b"]);
        snapshot["threads"][0]["status"] = json!("idle");
        read(&mut view, &snapshot);
        assert!(view.questions.is_none());
    }

    #[test]
    fn selected_chat_polls_faster_but_idle_and_slow_reads_back_off() {
        let mut view = discovered();
        assert_eq!(view.poll_interval(None), Duration::from_secs(8));
        assert!(view.poll_interval(Some("one")) < Duration::from_millis(500));
        assert_eq!(view.poll_interval(Some("two")), Duration::from_secs(2));
        assert!(view.focused(Some("one"), Some("server")));
        assert!(!view.focused(Some("one"), Some("different")));
        assert!(!view.focused(Some("two"), Some("server")));
        assert!(!view.focused(None, Some("server")));
        view.receipt = Some("two".into());
        view.sent_at = Some(Instant::now());
        assert!(view.poll_interval(Some("two")) < Duration::from_millis(250));
        assert!(view.focused(Some("two"), Some("server")));
        view.poll_cost = Duration::from_millis(510);
        assert!(view.poll_interval(Some("two")) >= Duration::from_secs(1));
        view.discovered_at = Some(Instant::now() - Duration::from_secs(6));
        assert!(!view.focused(Some("one"), Some("server")));
    }

    #[test]
    fn focused_snapshot_updates_only_the_requested_conversation_until_rediscovery() {
        let mut view = discovered();
        let first = Arc::clone(&view.lines[0]);
        let discovery = view.discovered_at;
        let mut reply = json!({
            "instance":"server", "focused":true,
            "threads":[{"id":"one","folder":"/p","status":"idle"}],
            "lines":[{"role":"agent","text":"hello"}, {"role":"user","text":"new"}]
        });
        view.apply(Some("one".into()), reply.clone());
        assert_eq!(view.discovered_at, discovery);
        assert_eq!(view.threads.len(), 2);
        assert_eq!(view.threads[0].status, "idle");
        assert_eq!(view.threads[1].id, "two");
        assert!(Arc::ptr_eq(&first, &view.lines[0]));
        assert_eq!(view.lines.len(), 2);
        // An older daemon responds with a complete list even for a focused request.
        reply.as_object_mut().unwrap().remove("focused");
        view.apply(Some("one".into()), reply);
        assert_eq!(view.threads.len(), 1);
        assert_eq!(view.lines.len(), 2);
    }

    #[test]
    fn focused_snapshot_never_imports_another_server_project_or_chat() {
        for (server, folder, id) in [("different", "/p", "one"), ("server", "/other", "one"),
                                      ("server", "/p", "two")] {
            let mut view = discovered();
            view.apply(Some("one".into()), json!({
                "instance":server, "focused":true,
                "threads":[{"id":id,"folder":folder,"status":"idle"}],
                "lines":[{"role":"agent","text":"wrong"}]
            }));
            assert_eq!(*view.lines[0], ChatLine::Agent("hello".into()));
            assert_eq!(view.threads.len(), 2);
            assert!(view.discovered_at.is_none());
        }
    }

    #[test]
    fn a_send_that_finishes_first_does_not_start_a_second_overlapping_poll() {
        let mut view = discovered();
        let poll = view.begin("/p", "codex", false).unwrap();
        let send = view.begin("/p", "codex", true).unwrap();
        assert!(view.finish(send, true));
        assert!(!view.sending);
        assert!(view.begin("/p", "codex", false).is_none());
        assert!(!view.finish(poll, false));
        assert!(!view.busy);
        assert!(view.begin("/p", "codex", false).is_some());
    }

    #[test]
    fn send_supersedes_a_poll_and_blocks_repeated_sends() {
        assert_eq!(json!(LiveDelivery::Auto), "auto");
        assert_eq!(json!(LiveDelivery::Queue), "queue");
        let mut view = LiveChats::default();
        let poll = view.begin("/project", "codex", false).unwrap();
        assert!(view.begin("/other", "codex", true).is_none());
        let send = view.begin("/project", "codex", true).unwrap();
        assert!(view.begin("/project", "codex", true).is_none());
        assert!(view.begin("/project", "codex", false).is_none());
        assert!(!view.finish(poll, false));
        assert!(view.sending);
        assert!(view.finish(send, true));
        let refresh = view.begin("/project", "codex", false).unwrap();
        assert!(!view.finish(poll, false));
        assert!(view.finish(refresh, false));
    }
}
