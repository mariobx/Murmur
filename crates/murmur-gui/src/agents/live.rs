//! Only the currently selected project's authenticated view. No public swarm payloads.
use super::*;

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
}

impl LiveChats {
    fn begin(&mut self, folder: &str, harness: &str, sending: bool) -> Option<u64> {
        // Send takes priority over background refresh, even if the poll is already in flight.
        if self.sending || (self.busy && !sending) { return None; }
        if self.folder != folder || self.harness != harness {
            if sending { return None; }
            *self = Self {
                folder: folder.into(), harness: harness.into(), attempts: self.attempts, ..Default::default()
            };
        }
        self.busy = true;
        self.sending = sending;
        Some(self.attempts)
    }

    fn finish(&mut self, attempts: u64, sending: bool) -> bool {
        if self.attempts != attempts || self.sending != sending { return false; }
        self.busy = false;
        self.sending = false;
        self.complete = true;
        if sending {
            self.attempts += 1;
            self.receipt = None;
        }
        true
    }

    fn apply(&mut self, requested: Option<String>, mut reply: Value) {
        let threads: Vec<Thread> = serde_json::from_value(reply["threads"].take()).unwrap_or_default();
        self.threads = threads.into_iter().filter(|t| t.folder == self.folder && !t.id.is_empty()).collect();
        self.instance = reply["instance"].as_str().map(String::from);
        self.notice = reply["notice"].as_str().map(String::from);
        self.shown = requested.filter(|id| self.threads.iter().any(|t| t.id == *id));
        self.lines = if self.shown.is_some() { chat_lines(&reply) } else { Vec::new() };
    }
}

impl Session {
    pub(super) async fn live(&self, folder: String, harness: String, id: Option<String>,
                            instance: Option<String>, text: Option<String>, delivery: LiveDelivery) {
        let sending = text.is_some();
        let Some(Some(attempts)) = self.update(|state| {
            if !state.on { return None; }
            state.live.begin(&folder, &harness, sending)
        }) else { return };
        let mut body = json!({"folder":folder,"harness":harness,"id":id,"instance":instance,"text":text});
        if sending { body["delivery"] = json!(delivery); }
        let reply = self.call(Method::POST, "/live", Some(body)).await;
        self.update(|state| {
            let live = &mut state.live;
            if !state.on || live.folder != folder || live.harness != harness { return; }
            if !live.finish(attempts, sending) { return; }
            match reply {
                Ok(value) if !sending => live.apply(id, value),
                Ok(value) if value["queued"] == true || (delivery == LiveDelivery::Auto && value["steered"] == true) => {
                    live.receipt = id;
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
                    live.instance = None;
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
            arr.iter()
                .filter_map(|line| {
                    let role = line.get("role")?.as_str()?;
                    let text = line.get("text")?.as_str()?;
                    let cl = match role {
                        "user" => ChatLine::You(text.to_string()),
                        "agent" => ChatLine::Agent(text.to_string()),
                        _ => return None,
                    };
                    Some(Arc::new(cl))
                })
                .take(64)
                .collect()
        })
        .unwrap_or_default();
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
