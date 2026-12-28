use super::*;
use crate::agents::{LiveChats, LiveDelivery};

pub(super) fn thread_label(title: &str, id: &str) -> String {
    let trimmed = title.trim();
    let base = if trimmed.is_empty() {
        "Chat".to_string()
    } else {
        trimmed.chars().take(17).collect::<String>()
    };

    let id_suffix: String = id.chars().rev().take(6).collect::<String>().chars().rev().collect();

    if id_suffix.is_empty() {
        base
    } else {
        format!("{} {}", base, id_suffix)
    }
}

pub(super) fn slash_name(text: &str) -> Option<&str> {
    let name = text.split_whitespace().next()?.strip_prefix('/')?;
    (!name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | ':' | '.')))
        .then_some(name)
}

pub(super) fn unique_path<'a>(paths: impl Iterator<Item=&'a str>) -> Option<String> {
    let mut absolute = paths.filter(|p| p.starts_with('/') || p.starts_with("\\\\")
        || matches!(p.as_bytes(), [b'a'..=b'z' | b'A'..=b'Z', b':', b'/' | b'\\', ..]));
    let only = absolute.next()?;
    absolute.all(|p| p == only).then(|| only.to_owned())
}

fn identity(instance: Option<&str>, id: &str) -> String {
    format!("live:{}:{id}", instance.unwrap_or("view"))
}

impl ChatState {
    pub(super) fn choose(&mut self, id: Option<String>) {
        self.picker.select(&self.folder, self.harness.as_deref().unwrap_or_default(), id.clone());
        self.show_agent(id);
        self.poll = None;
    }

    pub(super) fn scoped(&self, agent: &AgentView) -> bool {
        if self.agent.as_ref() == Some(&agent.id) { return true; }
        if self.folder != agent.folder { return false; }
        let name = SwarmGraph::normalize_orch_key(&agent.node);
        let vendor = name.split('·').next().unwrap_or_default().trim();
        self.harness.as_deref().map_or(name == self.core, |h| {
            vendor == murmur_core::normalize_harness_name(h).to_lowercase()
                || vendor.replace(' ', "-") == h
        })
    }

    pub(super) fn live_id(&self, live: &LiveDataState) -> Option<String> {
        let selected = self.agent.as_deref()?;
        let view = &live.agents.live;
        if !self.same_scope(live) { return None; }
        view.threads.iter().find(|t| identity(view.instance.as_deref(), &t.id) == selected).map(|t| t.id.clone())
    }

    pub(super) fn same_scope(&self, live: &LiveDataState) -> bool {
        self.folder == live.agents.live.folder && self.harness.as_ref() == Some(&live.agents.live.harness)
    }

    pub(super) fn candidates(&self, live: &LiveDataState) -> Vec<(String, String, Color)> {
        let mut list = Vec::new();
        for agent in live.agents.agents.iter().filter(|a| self.scoped(a)) {
            list.push((agent.id.clone(), thread_label(agent.account.as_deref().unwrap_or("ACP"), &agent.id), agent_status(agent).1));
        }
        let view = &live.agents.live;
        if self.same_scope(live) {
            for t in &view.threads {
                if live.agents.agents.iter().any(|a| self.scoped(a) && a.session_id == t.id) { continue; }
                let key = identity(view.instance.as_deref(), &t.id);
                let label = thread_label(t.title.as_deref().unwrap_or("Live"), &t.id);
                let color = match t.status.as_str() {
                    "busy" | "active" | "running" => DOT_OK,
                    "waiting" => SEMANTIC_AMBER,
                    _ => DOT_IDLE,
                };
                list.push((key, format!("Live · {label}"), color));
            }
        }
        list
    }

    fn finish_delivery(&mut self, view: &LiveChats) {
        let Some((target, before, _)) = &self.queueing else { return };
        if view.complete && view.attempts == *before { return; }
        let accepted = view.attempts > *before && view.receipt.as_deref()
            .is_some_and(|id| identity(view.instance.as_deref(), id) == *target);
        if let Some((key, _, draft)) = self.queueing.take() {
            self.finish_submission(key, draft, accepted);
        }
        self.poll = None;
    }

    pub(super) fn poll_live(&mut self, live: &LiveDataState) -> Option<AgentCommand> {
        self.finish_delivery(&live.agents.live);
        let harness = self.harness.clone()?;
        if self.folder.is_empty() || live.agents.harnesses.is_empty() { return None; }
        let view = &live.agents.live;
        let same = self.same_scope(live);
        if same && view.complete && self.agent.is_none() {
            let candidates = self.candidates(live).into_iter().map(|v| v.0).collect::<Vec<_>>();
            if let Some(id) = self.picker.choose(&self.folder, &harness, &candidates)
                && (id.starts_with("live:") || candidates.contains(&id))
            {
                self.show_agent(Some(id));
                self.poll = None;
            }
        }
        let id = self.live_id(live).filter(|_| view.instance.is_some() || matches!(harness.as_str(), "claude-code" | "antigravity"));
        if view.busy || self.queueing.is_some()
            || self.poll.is_some_and(|t| t.elapsed() < view.poll_interval(id.as_deref()))
        {
            return None;
        }
        self.poll = Some(web_time::Instant::now());
        Some(AgentCommand::Live {
            folder:self.folder.clone(), harness, id, instance:same.then(|| view.instance.clone()).flatten(),
            text:None, images:vec![], delivery:LiveDelivery::Auto,
        })
    }

    fn submit_live(&mut self, view: &LiveChats, id: String, delivery: LiveDelivery) -> AgentCommand {
        let text = std::mem::take(&mut self.draft);
        let key = identity(view.instance.as_deref(), &id);
        let images = self.images.submit(&key);
        self.queueing = Some((key, view.attempts, text.clone()));
        self.scrolled_up = false;
        AgentCommand::Live {
            folder:self.folder.clone(), harness:view.harness.clone(), id:Some(id),
            instance:view.instance.clone(), text:Some(text), images, delivery,
        }
    }
}

fn live_buttons(ui: &mut Ui, active: bool, ready: bool, status: &str) -> Option<LiveDelivery> {
    let width = ui.available_width();
    let button = if active { ((width - 6.0) / 2.0).clamp(52.0, 64.0) } else { width.min(64.0) };
    let row = if active { button * 2.0 + 6.0 } else { button };
    let inline = row + 6.0 + ui.layout_text(status, &small(10.5)).size.x <= width;
    let mut delivery = None;
    ui.horizontal(|ui| {
        ui.spacing = 6.0;
        if swarm_hud_button(ui, "Send", None, button, ready, true) {
            delivery = Some(LiveDelivery::Auto);
        }
        if active && row <= width && swarm_hud_button(ui, "Queue", None, button, ready, false) {
            delivery = Some(LiveDelivery::Queue);
        }
        if inline { ui.styled_text(status, small(10.5), TEXT_MUTED); }
    });
    if active && row > width && swarm_hud_button(ui, "Queue", None, button, ready, false) {
        delivery = Some(LiveDelivery::Queue);
    }
    if !inline { ui.styled_text(status, small(10.5), TEXT_MUTED); }
    delivery
}

fn continue_external(chat: &ChatState) -> Option<AgentCommand> {
    let (folder, id) = chat.handoff.as_ref()?;
    if chat.harness.as_deref() != Some("antigravity") || &chat.folder != folder
        || chat.agent.as_ref() != Some(&identity(None, id))
    {
        return None;
    }
    // Never start an empty session or transfer any permissions from another chat.
    Some(AgentCommand::Start {
        folder: folder.clone(), harness: chat.harness.clone(), chat: Some(id.clone()),
        account: None, approve_all: false,
    })
}

fn draw_handoff(ui: &mut Ui, chat: &ChatState, live: &LiveDataState, command: &mut Option<AgentCommand>) {
    ui.styled_text("Close this chat in Antigravity to reply here. Murmur will reopen the same conversation.",
        small(11.0).wrap(ui.available_width()), TEXT_SECONDARY);
    let ready = !live.agents.starting;
    if swarm_hud_button(ui, if ready { "Continue here" } else { "Opening…" }, None, 112.0, ready, false) {
        *command = continue_external(chat);
    }
    ui.space(6.0);
}

pub(super) fn draw_external(ui: &mut Ui, chat: &mut ChatState, live: &LiveDataState, command: &mut Option<AgentCommand>) {
    let view = &live.agents.live;
    let Some(id) = chat.live_id(live) else {
        if continue_external(chat).is_some() {
            draw_handoff(ui, chat, live, command);
            return;
        }
        draw_error(ui, "This chat is unavailable. Select a live chat to reconnect. Your draft is kept here.");
        if !chat.draft.is_empty() { ui.add(TextEdit::new(&mut chat.draft).rows(3)); }
        return;
    };
    if view.instance.is_none() && !matches!(view.harness.as_str(), "claude-code" | "antigravity") {
        ui.styled_text("View only. Open the original client to read and reply.", small(11.0), TEXT_SECONDARY);
        return;
    }
    // Request a timed frame even when no animation or input is waking Swarm.
    // In-flight work wakes the UI itself on completion.
    if !view.busy && chat.queueing.is_none() && let Some(last) = chat.poll {
        let remaining = view.poll_interval(Some(&id)).saturating_sub(last.elapsed());
        ui.ctx.request_repaint_after(remaining);
    }
    if view.shown.as_ref() != Some(&id) {
        ui.styled_text("Loading recent messages…", small(11.0), TEXT_SECONDARY);
        return;
    }
    // Antigravity calls a held session active even when the model is idle.
    let working = view.harness != "antigravity" && view.active(&id);
    let agent = AgentView { id:id.clone(), chat:view.lines.clone(), cut:true,
        node: view.harness.clone(), working, sending: view.sending && chat.queueing.is_some(),
        ..view.questions.as_deref().cloned().unwrap_or_default() };
    if view.instance.is_none() {
        if view.harness == "antigravity" {
            chat.handoff = Some((view.folder.clone(), id));
            draw_handoff(ui, chat, live, command);
        } else if view.notice.is_none() {
            ui.styled_text("View only. Reply in Claude Code.", small(11.0), TEXT_SECONDARY);
        }
        chat.composer_h = 0.0;
        chat.typing_message = false;
        if agent.chat.is_empty() {
            ui.styled_text("No messages available.", small(11.0), TEXT_MUTED);
        } else {
            draw_conversation(ui, &agent, chat, command, !live.agents.lost);
        }
        return;
    }
    draw_conversation(ui, &agent, chat, command, !live.agents.lost);
    let top = ui.used().max.y;
    let target = identity(view.instance.as_deref(), &id);
    let supports_images = view.harness == "codex";
    let enter = draw_message_input(ui, chat, "Message Codex", supports_images);
    let slash = slash_name(&chat.draft).is_some();
    let active = view.threads.iter().any(|t| t.id == id && t.status == "active");
    let sending = view.sending || chat.queueing.is_some();
    let ready = command.is_none() && !sending && !slash && chat.images.ready(&target)
        && if chat.images.has(&target) { supports_images } else { !chat.draft.trim().is_empty() };
    let msg = if slash { "Run this in Codex." }
        else if sending { "Sending…" }
        else if active { "Send steers this turn" }
        else { "Approvals stay in Codex" };
    let clicked = live_buttons(ui, active, ready, msg);
    if let Some(delivery) = clicked.or_else(|| (enter && ready).then_some(LiveDelivery::Auto)) {
        *command = Some(chat.submit_live(view, id, delivery));
        ui.ctx.request_repaint();
    }
    let height = ui.used().max.y - top + 4.0;
    if (height - chat.composer_h).abs() > 0.5 {
        chat.composer_h = height;
        ui.ctx.request_repaint();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_glass::input::Event;

    fn open_chat() -> (ChatState, LiveDataState) {
        let mut live = LiveDataState::default();
        live.agents.live = LiveChats {
            folder: "/project".into(), harness: "codex".into(), instance: Some("server".into()),
            shown: Some("one".into()), complete: true,
            threads: serde_json::from_value(serde_json::json!([
                {"id":"one","folder":"/project","status":"active"}
            ])).unwrap(),
            ..Default::default()
        };
        let chat = ChatState {
            folder: "/project".into(), harness: Some("codex".into()), agent: Some("live:server:one".into()),
            draft: "send this".into(), typing_message: true, composer_h: 120.0, ..Default::default()
        };
        (chat, live)
    }

    #[test]
    fn active_chat_requests_a_timed_frame_and_polls_immediately_after_receipt() {
        let (mut chat, mut live) = open_chat();
        live.agents.harnesses.push(crate::agents::HarnessOption {
            id: "codex".into(), name: "Codex".into(), vendor: "OpenAI".into(),
            installed: true, install_hint: String::new(),
        });
        let mut ctx = Context::new();
        let mut command = None;
        chat.typing_message = false;
        assert!(chat.poll_live(&live).is_some());
        assert!(chat.poll_live(&live).is_none());
        ctx.begin_frame(vec2(300.0, 440.0), 1.0, 0.0, &[]);
        region(&mut ctx, "refresh", rect(0.0, 0.0, 300.0, 440.0), |ui| {
            draw_external(ui, &mut chat, &live, &mut command);
        });
        assert!(ctx.repaint_deadline().is_some_and(|time| time < 0.5));
        ctx.end_frame();
        chat.submit_live(&live.agents.live, "one".into(), LiveDelivery::Auto);
        assert!(chat.poll_live(&live).is_none());
        live.agents.live.attempts += 1;
        live.agents.live.receipt = Some("one".into());
        assert!(matches!(chat.poll_live(&live), Some(AgentCommand::Live {
            id: Some(id), text: None, ..
        }) if id == "one"));
        assert!(chat.draft.is_empty());
    }

    #[test]
    fn antigravity_follows_project_and_requires_explicit_resume_of_that_id() {
        let (mut chat, mut live) = open_chat();
        chat.harness = Some("antigravity".into());
        chat.agent = Some("live:view:one".into());
        live.agents.live.harness = "antigravity".into();
        live.agents.live.instance = None;
        live.agents.harnesses.push(crate::agents::HarnessOption {
            id: "antigravity".into(), name: "Antigravity".into(), vendor: "Google".into(),
            installed: true, install_hint: String::new(),
        });
        assert!(matches!(chat.poll_live(&live), Some(AgentCommand::Live {
            id: Some(id), text: None, instance: None, ..
        }) if id == "one"));
        let mut ctx = Context::new();
        let mut command = None;
        ctx.begin_frame(vec2(320.0, 440.0), 1.0, 0.0, &[Event::Key(Key::Enter)]);
        region(&mut ctx, "view", rect(0.0, 0.0, 320.0, 440.0), |ui| {
            draw_external(ui, &mut chat, &live, &mut command);
        });
        ctx.end_frame();
        assert!(command.is_none());
        live.agents.live.threads.clear();
        assert!(matches!(continue_external(&chat), Some(AgentCommand::Start {
            folder, chat: Some(id), harness: Some(h), account: None, approve_all: false
        }) if id == "one" && folder == "/project" && h == "antigravity"));
        chat.folder = "/different/project".into();
        assert!(continue_external(&chat).is_none());
    }

    #[test]
    fn claude_transcript_is_polled_but_enter_never_sends() {
        let (mut chat, mut live) = open_chat();
        chat.harness = Some("claude-code".into());
        chat.agent = Some("live:view:one".into());
        live.agents.harnesses.push(crate::agents::HarnessOption {
            id: "claude-code".into(), name: "Claude Code".into(), vendor: "Anthropic".into(),
            installed: true, install_hint: String::new(),
        });
        live.agents.live.harness = "claude-code".into();
        live.agents.live.instance = None;
        live.agents.live.lines.push(std::sync::Arc::new(ChatLine::Agent("**Read only**".into())));
        assert!(matches!(chat.poll_live(&live), Some(AgentCommand::Live {
            id: Some(id), text: None, instance: None, ..
        }) if id == "one"));
        let mut command = None;
        let mut ctx = Context::new();
        ctx.begin_frame(vec2(300.0, 440.0), 1.0, 0.0, &[Event::Key(Key::Enter)]);
        region(&mut ctx, "view", rect(0.0, 0.0, 300.0, 440.0), |ui| {
            draw_external(ui, &mut chat, &live, &mut command);
        });
        ctx.end_frame();
        assert!(command.is_none());
        assert!(!chat.typing_message);
        assert_eq!(chat.draft, "send this");
    }

    #[test]
    fn enter_during_a_poll_sends_auto_and_preserves_an_edited_draft() {
        let (mut chat, mut live) = open_chat();
        live.agents.live.busy = true;
        let mut command = None;
        let mut ctx = Context::new();
        ctx.begin_frame(vec2(192.0, 440.0), 1.0, 0.0, &[Event::Key(Key::Enter), Event::Text("\n".into())]);
        region(&mut ctx, "compose", rect(0.0, 0.0, 192.0, 440.0), |ui| {
            draw_external(ui, &mut chat, &live, &mut command);
            assert!(ui.used().max.x <= 192.5);
        });
        ctx.end_frame();
        assert!(matches!(command, Some(AgentCommand::Live {
            id: Some(id), text: Some(text), delivery: LiveDelivery::Auto, ..
        }) if id == "one" && text == "send this"));
        assert!(chat.draft.is_empty());
        chat.draft = "next draft".into();
        live.agents.live.attempts += 1;
        live.agents.live.receipt = Some("one".into());
        chat.finish_delivery(&live.agents.live);
        assert_eq!(chat.draft, "next draft");
        assert!(chat.queueing.is_none());
    }

    #[test]
    fn queue_keeps_failed_drafts_and_clears_only_the_acknowledged_chat() {
        let (mut chat, mut live) = open_chat();
        let view = &mut live.agents.live;
        let queue = chat.submit_live(view, "one".into(), LiveDelivery::Queue);
        assert!(matches!(queue, AgentCommand::Live { delivery: LiveDelivery::Queue, .. }));
        view.attempts += 1;
        chat.finish_delivery(view);
        assert!(chat.queueing.is_none());
        assert_eq!(chat.draft, "send this");
        chat.submit_live(view, "one".into(), LiveDelivery::Queue);
        chat.choose(Some("live:server:two".into()));
        chat.draft = "other draft".into();
        view.attempts += 1;
        view.receipt = Some("one".into());
        chat.finish_delivery(view);
        assert_eq!(chat.draft, "other draft");
        chat.choose(Some("live:server:one".into()));
        assert!(chat.draft.is_empty());
    }

    #[test]
    fn failure_after_typing_preserves_both_drafts_for_the_same_chat() {
        let (mut chat, mut live) = open_chat();
        chat.submit_live(&live.agents.live, "one".into(), LiveDelivery::Auto);
        assert!(chat.draft.is_empty());
        chat.draft = "next".into();
        live.agents.live.attempts += 1;
        chat.finish_delivery(&live.agents.live);
        assert_eq!(chat.draft, "next");
        assert_eq!(chat.unsent["live:server:one"][0].0, "send this");
    }

    #[test]
    fn scope_requires_exact_path() {
        assert_eq!(unique_path(["/a/project", "/b/project"].into_iter()), None);
        assert_eq!(unique_path(["project", "/a/project", "/a/project"].into_iter()).as_deref(), Some("/a/project"));
        assert_eq!(unique_path(["C:\\work"].into_iter()).as_deref(), Some("C:\\work"));
    }

    #[test]
    fn commands_and_labels() {
        assert_eq!(slash_name("  /project:build --fast"), Some("project:build"));
        assert_eq!(slash_name("/home/me/repo"), None);
        assert_eq!(thread_label("  ", "012345678"), "Chat 345678");
        assert_eq!(thread_label("模型", "短"), "模型 短");
    }
}
