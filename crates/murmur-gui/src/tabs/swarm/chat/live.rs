use super::*;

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
            list.push((agent.id.clone(), thread_label("ACP", &agent.id), agent_status(agent).1));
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

    pub(super) fn poll_live(&mut self, live: &LiveDataState) -> Option<AgentCommand> {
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
        let id = self.live_id(live).filter(|_| view.instance.is_some());
        let interval = if id.is_some() { 2 } else { 8 };
        if view.busy || self.poll.is_some_and(|t| t.elapsed().as_secs() < interval) { return None; }
        self.poll = Some(web_time::Instant::now());
        Some(AgentCommand::Live { folder:self.folder.clone(), harness, id, instance:same.then(|| view.instance.clone()).flatten(), text:None })
    }
}

pub(super) fn draw_external(ui: &mut Ui, chat: &mut ChatState, live: &LiveDataState, command: &mut Option<AgentCommand>) {
    let view = &live.agents.live;
    let Some(id) = chat.live_id(live) else {
        draw_error(ui, "This chat is unavailable. Select a live chat to reconnect. Your draft is kept here.");
        if !chat.draft.is_empty() { ui.add(TextEdit::new(&mut chat.draft).rows(3)); }
        return;
    };
    if view.instance.is_none() {
        ui.styled_text("View only. Open the original client to read and reply.", small(11.0), TEXT_SECONDARY);
        return;
    }
    if view.shown.as_ref() != Some(&id) {
        ui.styled_text("Loading recent messages…", small(11.0), TEXT_SECONDARY);
        return;
    }
    if let Some((target, before, draft)) = &chat.queueing
        && view.sent > *before && view.receipt.as_ref() == Some(&id) && *target == id {
        if &chat.draft == draft { chat.draft.clear(); }
        chat.queueing = None;
    }
    let agent = AgentView { id:id.clone(), chat:view.lines.clone(), cut:true, ..Default::default() };
    draw_conversation(ui, &agent, chat, command);
    let top = ui.used().max.y;
    let enter = chat.typing_message && !ui.ctx.input.modifiers.shift && ui.ctx.input.take_key(Key::Enter);
    if enter { ui.ctx.input.text.retain(|c| c != '\n' && c != '\r'); }
    let width = ui.available_width();
    chat.typing_message = ui.add(TextEdit::new(&mut chat.draft).width(width).rows(3).hint("Queue in this Codex chat")).focused;
    chat.typing |= chat.typing_message;
    let slash = slash_name(&chat.draft).is_some();
    let ready = !view.busy && !chat.draft.trim().is_empty() && !slash;
    ui.horizontal(|ui| {
        if swarm_hud_button(ui, "Queue", None, 72.0, ready, ready) || (enter && ready) {
            chat.queueing = Some((id.clone(), view.sent, chat.draft.clone()));
            *command = Some(AgentCommand::Live { folder:chat.folder.clone(), harness:view.harness.clone(),
                id:Some(id.clone()), instance:view.instance.clone(), text:Some(chat.draft.clone()) });
        }
        ui.space(6.0);
        let msg = if slash { "Run this command in Codex." }
            else if view.receipt.as_ref() == Some(&id) { "Last message queued in Codex" }
            else { "Approvals stay in Codex" };
        ui.styled_text(msg, small(10.5), TEXT_MUTED);
    });
    chat.composer_h = ui.used().max.y - top + 4.0;
}

#[cfg(test)]
mod tests {
    use super::*;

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
