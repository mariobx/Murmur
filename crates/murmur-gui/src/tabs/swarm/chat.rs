#![forbid(unsafe_code)]

//! The Chat view of an orchestrator's inspector: starts an agent and talks to it.

use murmur_core::SecretString;
use rust_glass::widgets::scroll::{scroll_offset, set_scroll_offset};

use super::*;
use crate::agents::{Access, AgentCommand, AgentView, ChatLine};

mod attachments;
mod picker;
mod live;
use self::live::{unique_path, slash_name, draw_external};

const CHAT_BODY: f32 = 14.5;
const SCROLL: &str = "swarm_chat_scroll";

/// What the user typed and chose in the Chat view.
#[derive(Clone, Default)]
pub(super) struct ChatState {
    pub(super) open: bool,
    /// A text field had the keyboard in the last frame, so letters are not shortcuts.
    pub(super) typing: bool,
    typing_message: bool,
    token: String,
    folder: String,
    /// Selected ACP harness ID (auto-picked from installed harnesses, never hardcoded to Claude).
    harness: Option<String>,
    /// Selected profile for New / Saved. Running chats keep their own account.
    account: Option<String>,
    /// Show all built-in harnesses in the picker, not only installed ones.
    show_all_harnesses: bool,
    /// Approve everything the next agent asks. Off again after each start.
    approve_all: bool,
    draft: String,
    drafts: std::collections::HashMap<String, String>,
    // A refused send can arrive while the user is already writing the next message.
    unsent: HashMap<String, Vec<(String, Vec<attachments::Attachment>)>>,
    images: attachments::Images,
    picker: picker::Picker,
    queueing: Option<(String, u64, String)>,
    poll: Option<web_time::Instant>,
    /// The node the view was last drawn for.
    core: String,
    /// The agent on view, or `None` to start another.
    agent: Option<String>,
    /// The start that was last noticed.
    started: Option<String>,
    /// The message on its way: the agent and how many it had taken before.
    sending: Option<(String, u64, u64, String)>,
    /// Re-enter the focused TextEdit next frame so its caret and undo stack apply.
    paste: Option<String>,
    /// Only set for a conversation we displayed in this exact folder.
    handoff: Option<(String, String)>,
    editing_folder: bool,
    /// The agent whose End button was pressed once.
    ending: Option<String>,
    /// The conversation was scrolled away from its end.
    scrolled_up: bool,
    /// How far the conversation can be scrolled.
    scroll_end: f32,
    pub(super) answers: AnswerState,
    /// The request that was last scrolled to.
    seen_request: Option<u64>,
    tools_open: bool,
    /// The list of what is allowed is open, and its height.
    allowed_open: bool,
    allowed_h: f32,
    /// Height of the message field and its buttons, below the conversation.
    composer_h: f32,
}

// Leaves out the token, which is a plain string while it is being typed.
impl std::fmt::Debug for ChatState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChatState").field("open", &self.open).finish_non_exhaustive()
    }
}

impl ChatState {
    pub(super) fn native_questions<'a>(&self, live: &'a LiveDataState) -> Option<&'a AgentView> {
        let view = &live.agents.live;
        let questions = view.questions.as_deref()?;
        (view.shown == self.live_id(live) && !self.editing_folder).then_some(questions)
    }

    pub(super) fn question_refresh(&mut self, live: &LiveDataState) -> Option<AgentCommand> {
        let view = &live.agents.live;
        if !live.agents.on || live.agents.access != Access::In || self.editing_folder
            || view.harness != "codex" || view.instance.is_none() || view.shown.is_none()
            || view.shown != self.live_id(live) || !view.threads.iter().any(|t|
                Some(&t.id) == view.shown.as_ref() && matches!(t.status.as_str(), "active" | "busy" | "running"))
            || self.poll.is_some_and(|time| time.elapsed() < Duration::from_secs(1))
        { return None; }
        self.poll_live(live)
    }

    fn show_agent(&mut self, agent: Option<String>) {
        if let Some(key) = self.agent.take() {
            self.drafts.insert(key, std::mem::take(&mut self.draft));
        }
        self.draft = agent.as_ref().and_then(|id| self.drafts.remove(id)).unwrap_or_default();
        self.paste = None;
        self.handoff = None;
        self.editing_folder = false;
        self.typing_message = false;
        self.agent = agent;
        self.ending = None;
        self.scrolled_up = false;
        self.answers.reset_chat();
        self.seen_request = None;
        self.allowed_open = false;
        self.tools_open = false;
    }

    fn finish_submission(&mut self, id: String, submitted: String, accepted: bool) {
        let images = self.images.finish(&id, accepted);
        if accepted { return; }
        let draft = if self.agent.as_ref() == Some(&id) {
            &mut self.draft
        } else {
            self.drafts.entry(id.clone()).or_default()
        };
        if draft.is_empty() && !self.images.has(&id) {
            *draft = submitted;
            self.images.replace(&id, images);
        } else {
            self.unsent.entry(id).or_default().push((submitted, images));
        }
    }

    fn finish_acp_send(&mut self, live: &LiveDataState) {
        let Some((id, sent, attempts, _)) = &self.sending else { return };
        let agent = live.agents.agents.iter().find(|a| a.id == *id);
        if agent.is_some_and(|a| !a.ended && (a.sending || (a.send_attempts == *attempts && a.sent == *sent))) {
            return;
        }
        let accepted = agent.is_some_and(|a| a.sent > *sent);
        if let Some((id, _, _, submitted)) = self.sending.take() {
            self.finish_submission(id, submitted, accepted);
        }
    }

    // A stale worktree node can survive in a client snapshot during a daemon
    // update. Do not let it reset the signed-in conversation or its draft.
    pub(super) fn clicked_core(&self, key: &str, live: &LiveDataState) -> String {
        if !self.open || self.core == key || self.harness.as_deref() != Some("codex")
            || resolve_core_harness(key, &live.agents.harnesses).as_deref() != Some("codex") {
            return key.to_owned();
        }
        if let Some(id) = self.live_id(live)
            && live.agents.live.shown.as_ref() == Some(&id)
            && live.swarm_orchestrators.iter().any(|o|
                SwarmGraph::normalize_orch_key(&o.name) == key
                && matches!(o.active_sessions.as_slice(), [only] if only == &id))
            && live.swarm_orchestrators.iter().any(|o|
                SwarmGraph::normalize_orch_key(&o.name) == self.core
                && o.workspace_path.as_ref() == Some(&self.folder)
                && o.active_sessions.contains(&id))
        {
            return self.core.clone();
        }
        key.to_owned()
    }

    /// Picks the agent to show after the node or the list of agents changed.
    fn follow(&mut self, core_key: &str, live: &LiveDataState) {
        let agents = &live.agents.agents;
        let has = |id: &String| agents.iter().any(|agent| agent.id == *id);
        if live.agents.started != self.started {
            self.started.clone_from(&live.agents.started);
            if let Some(id) = self.started.clone().filter(has) {
                self.core = core_key.to_string();
                let agent = agents.iter().find(|a| a.id == id).unwrap();
                self.folder.clone_from(&agent.folder);
                self.account.clone_from(&agent.account);
                self.harness = resolve_core_harness(&agent.node, &live.agents.harnesses);
                self.choose(Some(id));
                return;
            }
        }
        let switched_core = self.core != core_key;
        if switched_core || self.agent.as_ref().is_some_and(|id| !id.starts_with("live:") && !has(id)) {
            self.core = core_key.to_string();
            self.folder = resolve_core_folder(core_key, live).unwrap_or_default();
            self.account = None;
            self.harness = resolve_core_harness(core_key, &live.agents.harnesses);
            self.poll = None;
            let mut here = agents.iter().filter(|a| SwarmGraph::normalize_orch_key(&a.node) == core_key && a.folder == self.folder);
            let only = here.next().filter(|_| here.next().is_none() && self.harness.is_none());
            self.show_agent(only.map(|a| a.id.clone()));
        }
        if self.folder.trim().is_empty()
            && !self.typing && !self.editing_folder
            && let Some(folder) = resolve_core_folder(core_key, live)
        {
            self.folder = folder;
        }
        if self.harness.is_none()
            && let Some(h) = resolve_core_harness(core_key, &live.agents.harnesses)
        {
            self.harness = Some(h);
        }
    }
}

fn resolve_core_folder(core_key: &str, live: &LiveDataState) -> Option<String> {
    let same = |name: &str| SwarmGraph::normalize_orch_key(name) == core_key;
    let cores = live.swarm_orchestrators.iter().chain(std::iter::once(&live.swarm_orchestrator))
        .filter(|o| same(&o.name)).filter_map(|o| o.workspace_path.as_deref());
    let tasks = live.scheduled_tasks.iter().filter(|t| same(&t.orchestrator)).filter_map(|t| t.workspace.as_deref());
    let agents = live.agents.agents.iter().filter(|a| same(&a.node)).map(|a| a.folder.as_str());
    unique_path(cores.chain(tasks).chain(agents))
}

fn resolve_core_harness(core_key: &str, harnesses: &[crate::agents::HarnessOption]) -> Option<String> {
    let vendor = murmur_core::normalize_harness_name(core_key.split('·').next()?.trim());
    harnesses.iter().find(|h| {
        [h.name.as_str(), h.id.as_str()].into_iter().any(|name|
            murmur_core::normalize_harness_name(name).eq_ignore_ascii_case(&vendor))
    }).map(|h| h.id.clone())
}

/// The switch between the node's details and its chat.
pub(super) fn draw_core_view_switch(ui: &mut Ui, chat: &mut ChatState) {
    ui.horizontal(|ui| {
        ui.spacing = 6.0;
        if swarm_compact_pill_btn(ui, "Overview", 78.0, !chat.open, None) {
            chat.open = false;
        }
        if swarm_compact_pill_btn(ui, "Chat", 54.0, chat.open, None) {
            chat.open = true;
        }
    });
    ui.space(8.0);
}

pub(super) fn draw_chat(
    ui: &mut Ui,
    core_key: &str,
    chat: &mut ChatState,
    live: &LiveDataState,
) -> Option<AgentCommand> {
    let mut command = None;
    if live.agents.can_sign_in() {
        return Some(AgentCommand::SignIn(murmur_core::SecretString::new(String::new())));
    }
    if live.agents.access != Access::In {
        draw_sign_in(ui, chat, live, &mut command);
        return command;
    }
    if !live.agents.on {
        draw_recessed_card(ui, |ui| {
            eyebrow(ui, "AGENT CONTROL IS OFF", TEXT_MUTED);
            ui.styled_text(
                "Turn it on in the Models tab, under Agent Control.",
                small(11.0),
                TEXT_SECONDARY,
            );
        });
        return command;
    }
    chat.follow(core_key, live);

    chat.images.poll(ui.ctx);
    chat.finish_acp_send(live);
    let poll = if chat.editing_folder { None } else { chat.poll_live(live) };
    let picking = !chat.editing_folder && chat.harness.as_deref().is_some_and(|h|
        !live.agents.harnesses.is_empty() && !chat.folder.is_empty()
            && !chat.picker.starting_new(&chat.folder, h));
    if picking {
        ui.styled_text(&truncate_chars(&chat.folder, 56), small(10.5), TEXT_MUTED);
    }
    draw_agent_picker(ui, chat, live);
    if chat.same_scope(live) && let Some(msg) = &live.agents.live.notice {
        ui.styled_text(msg, small(10.5), TEXT_MUTED);
    }
    if live.agents.lost {
        draw_error(ui, "murmurd does not answer. Trying again…");
    }
    if let Some(error) = &live.agents.error {
        draw_error(ui, error);
    }
    match live.agents.agents.iter().find(|agent| Some(&agent.id) == chat.agent.as_ref()) {
        Some(agent) => {
            if agent.approve_all && !agent.ended {
                draw_rfc_pill(ui, "APPROVES EVERYTHING", Some(SEMANTIC_AMBER), false);
                ui.space(6.0);
            }
            draw_allowed(ui, agent, &mut chat.allowed_open, &mut chat.allowed_h, &mut command);
            draw_conversation(ui, agent, chat, &mut command, !live.agents.lost);
            let top = ui.used().max.y;
            if command.is_none() { draw_composer(ui, agent, chat, &mut command); }
            let height = ui.used().max.y - top;
            if (height - chat.composer_h).abs() > 0.5 {
                chat.composer_h = height;
                ui.ctx.request_repaint();
            }
            if live.agents.shown.as_ref() != Some(&agent.id) {
                command = command.or(Some(AgentCommand::Show(agent.id.clone())));
            }
        }
        None if chat.agent.as_deref().is_some_and(|id| id.starts_with("live:")) => {
            draw_external(ui, chat, live, &mut command);
        }
        None if picking && (!chat.same_scope(live) || !live.agents.live.complete) => {
            ui.styled_text("Checking for open chats…", small(11.0), TEXT_MUTED);
        }
        None if picking && !chat.candidates(live).is_empty() => {
            ui.styled_text("Select a chat above, or choose New / Saved.", small(11.0), TEXT_SECONDARY);
        }
        None => {
            draw_start(ui, chat, live, &mut command);
            draw_saved_chats(ui, chat, live, &mut command);
        }
    }
    if chat.editing_folder {
        if !chat.typing && !chat.folder.trim().is_empty() {
            chat.folder = chat.folder.trim().to_owned();
            chat.choose(None);
        }
        return command;
    }
    command.or(poll)
}

pub(super) fn small(size: f32) -> TextStyle {
    TextStyle::new(size)
}

pub(super) fn eyebrow(ui: &mut Ui, text: &str, color: Color) {
    ui.styled_text(text, small(9.5).weight(Weight::Semibold).mono(), color);
    ui.space(3.0);
}

fn draw_error(ui: &mut Ui, error: &str) {
    draw_tinted_card(ui, DOT_BAD, |ui| {
        ui.styled_text(error, small(11.0), TEXT_PRIMARY);
    });
    ui.space(8.0);
}

fn draw_sign_in(
    ui: &mut Ui,
    chat: &mut ChatState,
    live: &LiveDataState,
    command: &mut Option<AgentCommand>,
) {
    if let Some(error) = &live.agents.error {
        draw_error(ui, error);
    }
    draw_recessed_card(ui, |ui| {
        eyebrow(ui, "AGENT KEY", TEXT_MUTED);
        ui.styled_text(crate::agents::KEY_HELP, small(11.0), TEXT_SECONDARY);
        ui.space(8.0);
        let width = ui.available_width();
        let field = TextEdit::new(&mut chat.token).hint("Key").width(width).password();
        chat.typing |= ui.add(field).focused;
        ui.space(8.0);
        let checking = live.agents.access == Access::Checking;
        let label = if checking { "Checking…" } else { "Use key" };
        let ready = !checking && !chat.token.trim().is_empty();
        if swarm_hud_button(ui, label, None, 92.0, ready, ready) {
            let token = std::mem::take(&mut chat.token);
            *command = Some(AgentCommand::SignIn(SecretString::new(token.trim())));
        }
    });
}

/// One pill per agent. Nodes of idle agents fade from the swarm, so this lists them all.
fn draw_agent_picker(ui: &mut Ui, chat: &mut ChatState, live: &LiveDataState) {
    const GAP: f32 = 6.0;
    let mut pills = vec![(None, "New / Saved".to_string(), None)];
    pills.extend(chat.candidates(live).into_iter().map(|(id, label, color)| (Some(id), label, Some(color))));
    let style = small(10.5).weight(Weight::Semibold).mono();
    let width = |ui: &mut Ui, label: &str| ui.layout_text(label, &style).size.x + 32.0;
    let mut rows: Vec<Vec<_>> = vec![Vec::new()];
    let mut left = ui.available_width();
    for (id, label, dot) in pills {
        let w = width(ui, &label);
        if w > left && rows.last().is_some_and(|row| !row.is_empty()) {
            rows.push(Vec::new());
            left = ui.available_width();
        }
        left -= w + GAP;
        if let Some(row) = rows.last_mut() {
            row.push((id, label, dot, w));
        }
    }
    for row in rows {
        ui.horizontal(|ui| {
            ui.spacing = GAP;
            for (id, label, dot, w) in row {
                let active = if id.is_some() { chat.agent == id } else {
                    chat.agent.is_none() && (chat.harness.is_none() || chat.picker.starting_new(&chat.folder, chat.harness.as_deref().unwrap_or_default()))
                };
                if swarm_compact_pill_btn(ui, &label, w, active, dot) && (chat.agent != id || id.is_none()) {
                    chat.choose(id);
                }
            }
        });
        ui.space(GAP);
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn pick_folder(initial: &str) -> Option<String> {
    let start = if !initial.is_empty() && std::path::Path::new(initial).is_dir() {
        initial
    } else {
        "."
    };
    #[cfg(target_os = "linux")]
    {
        for (bin, args) in [
            ("kdialog", vec!["--getexistingdirectory", start]),
            ("zenity", vec!["--file-selection", "--directory", "--filename", start]),
        ] {
            if let Ok(output) = std::process::Command::new(bin).args(args).output()
                && output.status.success()
            {
                let picked = String::from_utf8_lossy(&output.stdout).trim().to_string();
                if !picked.is_empty() {
                    return Some(picked);
                }
            }
        }
        None
    }
    #[cfg(target_os = "macos")]
    {
        let script = format!(
            "POSIX path of (choose folder default location POSIX file \"{}\")",
            start.replace('"', "\\\"")
        );
        let output = std::process::Command::new("osascript")
            .args(["-e", &script])
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let picked = String::from_utf8_lossy(&output.stdout).trim().to_string();
        (!picked.is_empty()).then_some(picked)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = start;
        None
    }
}

fn matching_accounts<'a>(chat: &ChatState, live: &'a LiveDataState) -> Vec<&'a str> {
    let vendor = match chat.harness.as_deref() {
        Some("claude-code") => "claude",
        Some(id) => id,
        None => return Vec::new(),
    };
    live.agents.accounts.iter()
        .filter(|a| a.vendor == vendor && a.project == chat.folder.trim())
        .map(|a| a.name.as_str())
        .collect()
}

/// Never silently switch to the default login if a selected grant has disappeared.
fn draw_account_picker(ui: &mut Ui, chat: &mut ChatState, live: &LiveDataState) -> bool {
    if let Some(error) = &live.agents.account_error {
        ui.styled_text(error, small(10.5), SEMANTIC_AMBER);
    }
    let accounts = matching_accounts(chat, live);
    if accounts.is_empty() && chat.account.is_none() {
        return true;
    }
    let mut labels = vec!["Vendor default"];
    labels.extend_from_slice(&accounts);
    let mut index = chat.account.as_ref().map_or(0, |name| {
        accounts.iter().position(|a| *a == name.as_str()).map_or_else(|| {
            labels.push("Account unavailable");
            labels.len() - 1
        }, |i| i + 1)
    });
    ui.horizontal(|ui| {
        ui.spacing = 6.0;
        ui.styled_text("Account", small(11.0), TEXT_MUTED);
        if let Some(selected) = crate::tabs::models_settings::pick_account_option(
            ui, "chat_accounts", labels[index], &labels,
        ) && selected <= accounts.len() {
            index = selected;
            chat.account = index.checked_sub(1).map(|i| accounts[i].to_owned());
            chat.approve_all = false;
        }
    });
    ui.space(6.0);
    index <= accounts.len()
}

fn draw_start(
    ui: &mut Ui,
    chat: &mut ChatState,
    live: &LiveDataState,
    command: &mut Option<AgentCommand>,
) {
    draw_recessed_card(ui, |ui| {
        eyebrow(ui, "START A SEPARATE CHAT", TEXT_MUTED);
        // Murmur can only make Claude Code ask.
        let (about, color) = if chat.approve_all {
            ("It runs commands and changes files without asking you.", SEMANTIC_AMBER)
        } else if chat.harness.as_deref().is_none_or(|harness| harness == "claude-code") {
            ("It works in this folder and asks before it changes anything.", TEXT_SECONDARY)
        } else {
            ("Its own settings decide what it asks you first.", TEXT_SECONDARY)
        };
        ui.styled_text(about, small(11.0), color);
        if !live.agents.harnesses.is_empty() {
            ui.space(8.0);
            let installed_count = live.agents.harnesses.iter().filter(|h| h.installed).count();
            let total_count = live.agents.harnesses.len();
            ui.horizontal(|ui| {
                ui.spacing = 6.0;
                eyebrow(ui, "HARNESS", TEXT_MUTED);
                let toggle_lbl = if chat.show_all_harnesses {
                    format!("Installed ({installed_count})")
                } else {
                    format!("All ({total_count})")
                };
                if swarm_compact_pill_btn(ui, &toggle_lbl, 92.0, chat.show_all_harnesses, None) {
                    chat.show_all_harnesses = !chat.show_all_harnesses;
                }
            });
            ui.space(4.0);
            let visible: Vec<&crate::agents::HarnessOption> = live
                .agents
                .harnesses
                .iter()
                .filter(|h| chat.show_all_harnesses || h.installed || installed_count == 0)
                .collect();
            for row in visible.chunks(3) {
                ui.horizontal(|ui| {
                    ui.spacing = 4.0;
                    for h in row {
                        let active = chat.harness.as_deref() == Some(h.id.as_str());
                        let dot = if h.installed { Some(DOT_OK) } else { Some(DOT_IDLE) };
                        let pill_w = ((ui.available_width() - 8.0) / row.len() as f32).clamp(68.0, 118.0);
                        if swarm_compact_pill_btn(ui, &h.name, pill_w, active, dot) {
                            if !active {
                                chat.account = None;
                                chat.approve_all = false;
                            }
                            chat.harness = Some(h.id.clone());
                            chat.choose(None);
                        }
                    }
                });
                ui.space(4.0);
            }
            if let Some(selected) = chat
                .harness
                .as_deref()
                .and_then(|id| live.agents.harnesses.iter().find(|h| h.id == id))
                && !selected.installed
            {
                ui.styled_text(
                    &format!("Not installed: {}", selected.install_hint),
                    small(10.5),
                    SEMANTIC_AMBER,
                );
            }
        }
        ui.space(8.0);
        let previous_folder = chat.folder.clone();
        let width = ui.available_width();
        #[cfg(not(target_arch = "wasm32"))]
        {
            let browse_w = 72.0;
            ui.horizontal(|ui| {
                ui.spacing = 6.0;
                let field = TextEdit::new(&mut chat.folder)
                    .hint("Full path of a folder")
                    .width((width - browse_w - 6.0).max(80.0));
                chat.typing |= ui.add(field).focused;
                if swarm_hud_button(ui, "Browse", None, browse_w, true, false)
                    && let Some(picked) = pick_folder(chat.folder.trim())
                {
                    chat.folder = picked;
                }
            });
        }
        #[cfg(target_arch = "wasm32")]
        {
            let field = TextEdit::new(&mut chat.folder)
                .hint("Full path of a folder")
                .width(width);
            chat.typing |= ui.add(field).focused;
        }
        ui.space(6.0);
        if chat.folder != previous_folder {
            // Editing a path must not trigger discovery or re-pin another
            // conversation midway through typing the folder name.
            chat.editing_folder = true;
            chat.account = None;
            chat.approve_all = false;
            chat.poll = None;
        }
        let account_ready = draw_account_picker(ui, chat, live);
        // A warning, and the tick is white, like the accent of one theme.
        let accent = std::mem::replace(&mut ui.ctx.theme.accent, SEMANTIC_AMBER);
        ui.add(Checkbox::new(&mut chat.approve_all, "Approve everything"));
        ui.ctx.theme.accent = accent;
        ui.space(6.0);
        let label = if live.agents.starting { "Starting…" } else { "Start" };
        let ready = account_ready && !live.agents.starting && !chat.folder.trim().is_empty();
        ui.horizontal(|ui| {
            ui.spacing = 6.0;
            if swarm_hud_button(ui, label, None, 84.0, ready, ready) {
                *command = Some(AgentCommand::Start {
                    folder: chat.folder.trim().to_string(),
                    chat: None,
                    harness: chat.harness.clone(),
                    account: chat.account.clone(),
                    approve_all: std::mem::take(&mut chat.approve_all),
                });
            }
            if swarm_hud_button(ui, "Saved chats", None, 98.0, ready, false) {
                *command = Some(AgentCommand::ListChats {
                    folder: chat.folder.trim().to_string(),
                    harness: chat.harness.clone(),
                    account: chat.account.clone(),
                });
            }
            if live.agents.uses_token
                && swarm_hud_button(ui, "Forget key", None, 104.0, true, false)
            {
                *command = Some(AgentCommand::SignOut);
            }
        });
    });
}

/// The chosen harness's saved chats of the folder in the field, to continue one of them.
fn draw_saved_chats(ui: &mut Ui, chat: &mut ChatState, live: &LiveDataState, command: &mut Option<AgentCommand>) {
    let folder = chat.folder.trim();
    if let Some(name) = &chat.account
        && !matching_accounts(chat, live).contains(&name.as_str())
    {
        return;
    }
    let shown = |chats: &&crate::agents::SavedChats| {
        chats.folder == folder && chats.harness == chat.harness && chats.account == chat.account
    };
    let Some(chats) = live.agents.chats.as_ref().filter(shown) else { return };
    ui.space(8.0);
    if chats.loading || chats.list.is_empty() {
        let text = if chats.loading { "Looking for saved chats…" } else { "No saved chats in this folder." };
        ui.styled_text(text, small(11.0), TEXT_MUTED);
        return;
    }
    ui.styled_text(
        "Close a chat everywhere else before you continue it here. Two open copies don't see each \
         other's messages.",
        small(11.0),
        TEXT_SECONDARY,
    );
    ui.space(6.0);
    let height = ui.available_height().max(80.0);
    let agy_live = chat.harness.as_deref() == Some("antigravity") && chat.account.is_none() && chat.same_scope(live);
    ScrollArea::new().id("swarm_saved_chats").height(height).fade(10.0, 10.0).show(ui, |ui| {
        for saved in &chats.list {
            draw_recessed_card(ui, |ui| {
                let (when, color) = last_active(saved.age);
                eyebrow(ui, &when, color);
                let title = if saved.title.trim().is_empty() { "Untitled" } else { saved.title.trim() };
                ui.styled_text(&crate::requests::plain(&truncate_chars(title, 90)), small(11.5), TEXT_PRIMARY);
                ui.space(6.0);
                let open = agy_live && live.agents.live.threads.iter().any(|t| t.id == saved.id);
                let ready = !live.agents.starting && !open;
                if open {
                    ui.styled_text("Open in Antigravity. Close it there before continuing here.", small(10.5).wrap(ui.available_width()), TEXT_MUTED);
                }
                if swarm_hud_button(ui, "Continue", None, 80.0, ready, false) {
                    let (folder, chat_id) = (folder.to_string(), Some(saved.id.clone()));
                    *command = Some(AgentCommand::Start {
                        folder,
                        chat: chat_id,
                        harness: chat.harness.clone(),
                        account: chat.account.clone(),
                        approve_all: std::mem::take(&mut chat.approve_all),
                    });
                }
            });
            ui.space(6.0);
        }
    });
}

/// A chat that changed just now is probably still open somewhere.
fn last_active(age: Option<u64>) -> (String, Color) {
    let count = |n: u64, unit: &str| format!("{n} {unit}{} AGO", if n == 1 { "" } else { "S" });
    match age.map(|age| age / 60) {
        None => ("SAVED".into(), TEXT_MUTED),
        Some(0..5) => ("ACTIVE JUST NOW, MAYBE STILL OPEN".into(), SEMANTIC_AMBER),
        Some(minutes @ 5..60) => (count(minutes, "MINUTE"), TEXT_MUTED),
        Some(minutes @ 60..1440) => (count(minutes / 60, "HOUR"), TEXT_MUTED),
        Some(minutes) => (count(minutes / 1440, "DAY"), TEXT_MUTED),
    }
}

fn agent_status(agent: &AgentView) -> (&'static str, Color) {
    if agent.ended {
        ("STOPPED", DOT_BAD)
    } else if agent.waiting {
        ("NEEDS YOU", SEMANTIC_AMBER)
    } else if agent.working {
        ("WORKING", DOT_OK)
    } else {
        ("READY", DOT_IDLE)
    }
}

fn activity(agent: &AgentView, connected: bool) -> Option<&'static str> {
    if !connected || agent.ended || agent.waiting || agent.permission_pending
        || !agent.pending_questions.is_empty() { return None; }
    if agent.sending { return Some("Sending"); }
    if !agent.working { return None; }
    Some(match agent.chat.last().map(|v| &**v) {
        Some(ChatLine::Tool { status, .. }) if status == "in_progress" => "Using a tool",
        Some(ChatLine::Thought(_)) => "Thinking",
        _ => "Working",
    })
}

fn draw_dots(ui: &mut Ui, vendor: &str, row: Rect) {
    let (brand, _) = infer_orchestrator_brand(vendor);
    let colors = brand_ink::active_palette(brand, SwarmPhase::Streaming, false)
        .unwrap_or([SEMANTIC_TEAL; 4]);
    let time = ui.ctx.time as f32;
    let motion = !ui.ctx.theme.reduce_motion;
    if motion { ui.ctx.request_repaint_after(std::time::Duration::from_millis(40)); }
    let mut p = ui.painter();
    for i in 0..3 {
        let pulse = if motion { ((time * 5.5 - i as f32 * 0.9).sin() * 0.5 + 0.5).powi(2) } else { 0.6 };
        let at = vec2(row.min.x + 5.0 + i as f32 * 10.0, row.center().y + 1.5 - 4.0 * pulse);
        let hue = colors[i].lerp(colors[i + 1], pulse).lerp(SEMANTIC_TEAL, 0.28);
        p.fill(Rect::from_center_size(at, Vec2::splat(4.5 + pulse)), Corner::Capsule,
            hue.alpha(0.48 + pulse * 0.52));
    }
}

const ACTIVITY_H: f32 = 26.0;
const TOOL_SCROLL: &str = "swarm_chat_tools";

/// A parallel call can still be running after a newer one finishes. Never
/// carry an unfinished status forward from a previous user turn.
fn tool_summary(agent: &AgentView, activity: Option<&str>) -> (String, Color) {
    let mut latest = None;
    let mut running = None;
    let mut pending = None;
    for line in agent.chat.iter().rev() {
        match &**line {
            ChatLine::You(_) => break,
            ChatLine::Tool { title, status, .. } => {
                latest.get_or_insert((title, status.as_str()));
                if status == "in_progress" {
                    running = Some(title);
                    break;
                }
                if status == "pending" { pending.get_or_insert(title); }
            }
            _ => {}
        }
    }
    let compact = |title: &str| truncate_chars(title, 120).split_whitespace().collect::<Vec<_>>().join(" ");
    if agent.working && !agent.sending && activity.is_some() {
        if let Some(title) = running { return (format!("Running · {}", compact(title)), SEMANTIC_TEAL); }
        if let Some(title) = pending { return (format!("Pending · {}", compact(title)), DOT_IDLE); }
    }
    if let Some((title, status)) = latest {
        let (label, color) = match status {
            "failed" => ("Failed", DOT_BAD),
            "completed" => ("Done", DOT_OK),
            "cancelled" => ("Cancelled", TEXT_MUTED),
            _ => ("Last call", TEXT_SECONDARY),
        };
        if let Some(label @ ("Thinking" | "Sending")) = activity {
            return (label.to_owned(), TEXT_SECONDARY);
        }
        return (format!("{label} · {}", compact(title)), color);
    }
    (activity.unwrap_or("Recent tools").to_owned(), TEXT_SECONDARY)
}

/// Keep a single slot outside the transcript so even the first call, a
/// multiline command or the end of a turn cannot change its scroll extent.
fn draw_activity(ui: &mut Ui, agent: &AgentView, activity: Option<&str>, count: usize, open: &mut bool) {
    let row = ui.allocate(vec2(ui.available_width(), ACTIVITY_H));
    if !row.intersects(&ui.clip) || (activity.is_none() && count == 0) { return; }
    let mut clip = row.intersect(ui.clip);
    if count > 0 {
        let button = ui.interact(ui.make_id(("tool_summary", &agent.id)), row, Sense::Click);
        if button.clicked {
            *open = !*open;
            set_scroll_offset(ui, TOOL_SCROLL, Vec2::ZERO);
            ui.ctx.request_repaint();
        }
        if button.hovered { ui.ctx.cursor = Cursor::Pointer; }
        let failed = agent.chat.iter().filter(|line| matches!(&***line,
            ChatLine::Tool { status, .. } if status == "failed")).count();
        let mut calls = if count == 1 { "1 call".into() } else { format!("{count} calls") };
        if failed > 0 { calls.push_str(&format!(" · {failed} failed")); }
        let badge = ui.layout_text(&calls, &small(10.5));
        let right = row.max.x - 22.0 - badge.size.x;
        let ink = if failed > 0 { DOT_BAD } else { TEXT_SECONDARY };
        let mut p = ui.painter();
        p.fill(row, Corner::Radius(7.0), if button.hovered { BG_ACTIVE } else { BG_SURFACE });
        p.text(vec2(right, row.center().y - badge.size.y * 0.5), &badge, ink);
        p.icon(vec2(row.max.x - 11.0, row.center().y), 13.0,
            if *open { Icon::ChevronUp } else { Icon::ChevronDown }, ink);
        clip.max.x = clip.max.x.min(right - 8.0);
    }
    let x = if activity.is_some() {
        draw_dots(ui, &agent.node, row);
        row.min.x + 36.0
    } else { row.min.x + 8.0 };
    if x >= clip.max.x { return; }
    let (label, color) = tool_summary(agent, activity);
    let text = ui.layout_text(&label, &small(11.5));
    let mut p = ui.ctx.painter(ui.layer, clip);
    p.text(vec2(x, row.center().y - text.size.y * 0.5), &text, color);
}

fn draw_conversation(
    ui: &mut Ui,
    agent: &AgentView,
    chat: &mut ChatState,
    command: &mut Option<AgentCommand>,
    connected: bool,
) {
    let activity = activity(agent, connected);
    chat.answers.note_open(agent, ui.ctx.time);
    let mut request_top = None;
    let tools = agent.chat.iter().filter(|line| line.is_tool());
    let count = tools.clone().count();
    if count == 0 { chat.tools_open = false; }
    let available = ui.available_height() - chat.composer_h - ACTIVITY_H - ui.spacing;
    let history_h = if chat.tools_open {
        (available * 0.3).min(160.0).min(available - 80.0 - ui.spacing)
    } else { 0.0 };
    let height = if history_h > 0.0 { available - history_h - ui.spacing } else { available.max(80.0) };
    if !chat.scrolled_up {
        set_scroll_offset(ui, SCROLL, vec2(0.0, chat.scroll_end));
    }
    let content_h = ScrollArea::new().id(SCROLL).height(height).fade(10.0, 10.0).show(ui, |ui| {
        // Leaves room for the scroll bar.
        let start = ui.next_pos();
        let width = (ui.available_width() - 12.0).max(160.0);
        let inner = Rect { min: start, max: vec2(start.x + width, ui.max_rect.max.y) };
        let (_, used) = ui.in_rect_sized(("swarm_chat_lines", &agent.id), inner, |ui| {
            if agent.cut {
                ui.styled_text("Older messages are not shown.", small(10.5), TEXT_MUTED);
                ui.space(8.0);
            }
            if activity.is_none() && agent.chat.is_empty() && agent.pending_questions.is_empty() {
                ui.styled_text("Send a message to begin.", small(11.5), TEXT_MUTED);
            }
            for line in agent.chat.iter().filter(|line| !line.is_tool()) {
                if let ChatLine::Asks { id, request, outcome: None, .. } = &**line {
                    request_top = request_top.or(Some((*id, ui.next_pos().y - start.y)));
                    draw_request(ui, agent, *id, request, &mut chat.answers, command);
                } else {
                    draw_line(ui, line);
                }
                ui.space(12.0);
            }
            // Background agents can be waiting before this chat's event page arrives.
            for (id, request) in &agent.pending_questions {
                if !agent.chat.iter().any(|line| matches!(&**line,
                    ChatLine::Asks { id: key, outcome: None, .. } if key == id))
                {
                    request_top = request_top.or(Some((*id, ui.next_pos().y - start.y)));
                    draw_request(ui, agent, *id, request, &mut chat.answers, command);
                    ui.space(12.0);
                }
            }
        });
        ui.allocate(vec2(ui.available_width(), used.y));
        used.y
    });
    let offset = scroll_offset(ui, SCROLL).y;
    let end = (content_h - height).max(0.0);
    chat.scrolled_up = offset < chat.scroll_end.min(end) - 8.0;
    if (end - chat.scroll_end).abs() > 0.5 {
        chat.scroll_end = end;
        ui.ctx.request_repaint();
    }
    chat.typing |= std::mem::take(&mut chat.answers.typing);
    // A request that does not fit is shown from its start, so its buttons come after all of it.
    if let Some((id, top)) = request_top
        && chat.seen_request != Some(id)
        && !chat.scrolled_up
    {
        chat.seen_request = Some(id);
        if top < end {
            set_scroll_offset(ui, SCROLL, vec2(0.0, top));
            chat.scrolled_up = true;
            ui.ctx.request_repaint();
        }
    }
    let activity = activity.filter(|_| request_top.is_none());
    draw_activity(ui, agent, activity, count, &mut chat.tools_open);
    if history_h > 0.0 {
        ScrollArea::new().id(TOOL_SCROLL).height(history_h).show(ui, |ui| {
            for line in tools.rev() {
                draw_line(ui, line);
                ui.space(5.0);
            }
        });
    }
}

fn copy_message(ui: &mut Ui, text: &str) {
    let button = ui.allocate_response(vec2(58.0, 20.0), Sense::Click);
    let color = if button.hovered { SEMANTIC_TEAL } else { TEXT_MUTED };
    if button.hovered { ui.ctx.cursor = Cursor::Pointer; }
    let label = ui.layout_text("Copy", &small(10.5));
    let mut painter = ui.painter();
    painter.icon(vec2(button.rect.min.x + 8.0, button.rect.center().y), 12.0, Icon::Copy, color);
    painter.text(vec2(button.rect.min.x + 19.0, button.rect.center().y - label.size.y * 0.5), &label, color);
    if button.clicked {
        ui.ctx.copy_text(text);
        ui.ctx.toast(Some(Icon::Copy), "Message copied");
    }
    let _ = button.on_hover_text(ui, "Copy the original message, including Markdown");
}

fn draw_line(ui: &mut Ui, line: &ChatLine) {
    match line {
        // Not the accent colour: amber is for what needs an answer.
        ChatLine::You(text) => draw_tinted_card(ui, TEXT_PRIMARY, |ui| {
            ui.horizontal(|ui| { eyebrow(ui, "YOU", TEXT_MUTED); copy_message(ui, text); });
            draw_markdown(ui, text, CHAT_BODY, TEXT_PRIMARY);
        }),
        ChatLine::Queued(text) => draw_tinted_card(ui, SEMANTIC_TEAL, |ui| {
            ui.horizontal(|ui| { eyebrow(ui, "QUEUED", SEMANTIC_TEAL); copy_message(ui, text); });
            draw_markdown(ui, text, CHAT_BODY, TEXT_SECONDARY);
        }),
        ChatLine::Agent(text) => {
            draw_markdown(ui, text, CHAT_BODY, SWARM_OUTPUT_INK);
            copy_message(ui, text);
        }
        ChatLine::Thought(text) => {
            draw_markdown(ui, text, 13.0, SWARM_THINK_INK);
            copy_message(ui, text);
        }
        ChatLine::Tool { title, status, .. } => {
            let (label, color) = match status.as_str() {
                "completed" => ("DONE", DOT_OK),
                "failed" => ("FAILED", DOT_BAD),
                "in_progress" => ("RUNNING", SEMANTIC_TEAL),
                "called" => ("CALLED", TEXT_MUTED),
                "cancelled" => ("CANCELLED", TEXT_MUTED),
                _ => ("PENDING", DOT_IDLE),
            };
            draw_recessed_card(ui, |ui| {
                ui.horizontal(|ui| { eyebrow(ui, label, color); copy_message(ui, title); });
                super::markdown::draw_plain(ui, title, small(12.5).mono(), SWARM_TOOL_INK);
            });
        }
        ChatLine::Asks { what, outcome, .. } => {
            let outcome = outcome.unwrap_or("Waiting");
            super::markdown::draw_plain(ui, &format!("{outcome}: {what}"), small(12.5), TEXT_SECONDARY);
        }
        ChatLine::Note(text) => {
            super::markdown::draw_plain(ui, text, small(12.5), TEXT_MUTED);
        }
    }
}

/// Use the same editor for attached vendor threads and ACP. Clipboard text
/// enters through TextEdit so replacing a selection and undo work normally.
fn draw_message_input(ui: &mut Ui, chat: &mut ChatState, hint: &str, _images: bool) -> bool {
    if let Some(id) = &chat.agent && let Some(saved) = chat.unsent.get_mut(id)
        && !saved.is_empty() {
        let empty = chat.draft.is_empty() && !chat.images.has(id);
        let label = if empty { "Restore unsent message" } else { "Swap with unsent message" };
        if swarm_hud_button(ui, label, Some(SEMANTIC_AMBER), ui.available_width(), true, false)
            && let Some((previous, images)) = saved.pop() {
            let next = std::mem::replace(&mut chat.draft, previous);
            let previous_images = chat.images.replace(id, images);
            if !empty { saved.insert(0, (next, previous_images)); }
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(id) = &chat.agent { chat.images.controls(ui, id, _images); }
    let composing = ui.ctx.input.preedit.is_some();
    let enter = chat.typing_message && !composing && !ui.ctx.input.modifiers.shift
        && ui.ctx.input.take_key(Key::Enter);
    if enter && matches!(ui.ctx.input.text.as_str(), "\n" | "\r" | "\r\n") {
        ui.ctx.input.text.clear();
    }
    let id = ui.make_id(("composer", &chat.agent));
    ui.scope_id(id, |ui| ui.horizontal(|ui| {
        ui.spacing = 6.0;
        let width = ui.available_width();
        let show_paste = cfg!(not(target_arch = "wasm32")) && width >= 206.0;
        let field_w = if show_paste { width - 62.0 } else { width };
        let original = std::mem::take(&mut ui.ctx.input.text);
        let mut typed = if composing { String::new() } else { chat.paste.take().unwrap_or_default() };
        typed.push_str(&original);
        ui.ctx.input.text = if typed.contains(['\t', '\r']) {
            typed.replace("\r\n", "\n").replace('\r', "\n").replace('\t', "    ")
        } else { typed };
        let field = ui.add(TextEdit::new(&mut chat.draft).hint(hint).rows(3).width(field_w));
        ui.ctx.input.text = original;
        chat.typing_message = field.focused;
        if show_paste && swarm_hud_button(ui, "Paste", None, 56.0, !composing, false) {
            if let Some(clip) = crate::platform::read_clipboard() {
                chat.paste = Some(clip);
                ui.ctx.set_focus(Some(field.id));
                chat.typing_message = true;
                ui.ctx.request_repaint();
            } else {
                #[cfg(not(target_arch = "wasm32"))]
                if _images && let Some(id) = &chat.agent {
                    chat.images.pick(ui.ctx, id.clone(), true);
                } else {
                    ui.ctx.toast(None, "Clipboard text unavailable. Try the paste shortcut.");
                }
            }
        }
        chat.typing |= chat.typing_message;
    }));
    enter
}

fn draw_composer(
    ui: &mut Ui,
    agent: &AgentView,
    chat: &mut ChatState,
    command: &mut Option<AgentCommand>,
) {
    ui.space(8.0);
    let hint = if agent.ended { "This agent has stopped" } else { "Message" };
    let enter = draw_message_input(ui, chat, hint, agent.supports_images && !agent.ended);
    let pending = agent.sending || chat.sending.is_some();
    let name = slash_name(&chat.draft);
    let supported = name.is_none_or(|name| agent.commands.iter().any(|cmd| cmd.name == name));
    if !supported {
        ui.styled_text("Run this command in the agent’s terminal or IDE. Draft kept.", small(10.5), SEMANTIC_AMBER);
    }
    if chat.draft.trim_start().starts_with('/') {
        let prefix = name.unwrap_or_default();
        for cmd in agent.commands.iter().filter(|c| c.name.starts_with(prefix)).take(3) {
            let label = format!("/{}  {}", cmd.name, truncate_chars(&cmd.description, 34));
            ui.styled_text(&label, small(10.5), TEXT_SECONDARY);
        }
    }
    let ready = supported && !agent.ended && !agent.working && !pending
        && chat.images.ready(&agent.id)
        && if chat.images.has(&agent.id) { agent.supports_images } else { !chat.draft.trim().is_empty() };
    ui.space(8.0);

    ui.horizontal(|ui| {
        ui.spacing = 6.0;
        let (status, color) = agent_status(agent);
        draw_rfc_pill(ui, status, Some(color), agent.working || agent.waiting);
        let ending = chat.ending.as_ref() == Some(&agent.id);
        let (end_label, end_w) = if ending { ("End for good?", 104.0) } else { ("End", 48.0) };
        ui.space((ui.available_width() - end_w - 64.0 - 6.0 * 2.0).max(0.0));
        if swarm_hud_button(ui, end_label, ending.then_some(DOT_BAD), end_w, true, false) {
            if ending {
                *command = Some(AgentCommand::End(agent.id.clone()));
            }
            chat.ending = (!ending).then(|| agent.id.clone());
        }
        if agent.working {
            if swarm_hud_button(ui, "Stop", None, 64.0, true, false) {
                *command = Some(AgentCommand::Cancel(agent.id.clone()));
            }
        } else if swarm_hud_button(ui, if pending { "Sending…" } else { "Send" }, None, 64.0, ready, ready) || (enter && ready) {
            let submitted = std::mem::take(&mut chat.draft);
            let text = submitted.trim().to_string();
            chat.sending = Some((agent.id.clone(), agent.sent, agent.send_attempts, submitted));
            ui.ctx.request_repaint();
            chat.scrolled_up = false;
            *command = Some(AgentCommand::Send { id: agent.id.clone(), text, images: chat.images.submit(&agent.id) });
        }
    });
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use rust_glass::input::Event;

    use super::*;

    struct Screen {
        ctx: Context,
        brands: BrandTextureAtlas,
        state: SwarmCanvasState,
        live: LiveDataState,
        time: f64,
    }

    fn chat_left() -> f32 {
        18.0 + 1244.0 - 14.0 - super::super::canvas::inspector_width(1244.0, true)
    }

    impl Screen {
        fn new() -> Self {
            let mut ctx = Context::new();
            let brands = BrandTextureAtlas::load(&mut ctx);
            let mut state = SwarmCanvasState::default();
            state.select_core();
            state.chat.open = true;
            let mut live = LiveDataState::default();
            live.agents.access = Access::In;
            live.agents.on = true;
            let mut screen = Self { ctx, brands, state, live, time: 0.0 };
            screen.wait();
            screen
        }

        fn frame(&mut self, events: &[Event]) -> SwarmAction {
            self.time += 0.05;
            self.ctx.begin_frame(vec2(1280.0, 800.0), 1.0, self.time, events);
            let action = show_swarm_fullscreen(
                &mut self.ctx,
                rect(18.0, 76.0, 1244.0, 712.0),
                Material::THICK,
                AccentPreset::ProMonochrome,
                &self.brands,
                &mut self.state,
                &self.live,
            );
            self.ctx.end_frame();
            action
        }

        fn wait(&mut self) {
            for _ in 0..30 {
                self.frame(&[]);
            }
        }

        fn click(&mut self, x: f32, y: f32) {
            self.frame(&[Event::PointerMoved(vec2(x, y))]);
            self.frame(&[Event::PointerDown]);
            self.frame(&[Event::PointerUp]);
        }

        fn add_agent(&mut self, id: &str, folder: &str) {
            let node = format!("Claude Code · {folder}");
            let folder = format!("/home/me/{folder}");
            self.live.agents.agents.push(AgentView { id: id.into(), node, folder, ..Default::default() });
        }
    }

    #[test]
    fn tool_line_tracks_parallel_calls_and_resets_at_a_new_turn() {
        let mut agent = AgentView { working: true, ..Default::default() };
        let tool = |title: &str, status: &str| Arc::new(ChatLine::Tool {
            id: title.into(), title: title.into(), status: status.into(),
        });
        let label = |agent: &AgentView| tool_summary(agent, activity(agent, true)).0;
        agent.chat.push(tool("Read\n  文本", "in_progress"));
        agent.chat.push(tool("Write", "in_progress"));
        assert_eq!(label(&agent), "Running · Write");
        agent.chat[1] = tool("Write", "failed");
        assert_eq!(label(&agent), "Running · Read 文本");
        assert_eq!(tool_summary(&agent, None).0, "Failed · Write");
        agent.chat[0] = tool("Read", "completed");
        assert_eq!(label(&agent), "Failed · Write");
        agent.chat.push(Arc::new(ChatLine::You("next".into())));
        assert_eq!(label(&agent), "Working");
    }

    #[test]
    fn chat_activity_requires_live_work_and_yields_to_approval() {
        let mut agent = AgentView::default();
        assert_eq!(activity(&agent, true), None);
        agent.working = true;
        assert_eq!(activity(&agent, true), Some("Working"));
        assert_eq!(activity(&agent, false), None);
        agent.chat.push(Arc::new(ChatLine::Tool {
            id:"t".into(), title:"Read".into(), status:"in_progress".into(),
        }));
        assert_eq!(activity(&agent, true), Some("Using a tool"));
        agent.waiting = true;
        assert_eq!(activity(&agent, true), None);
        agent.waiting = false;
        agent.ended = true;
        assert_eq!(activity(&agent, true), None);
    }

    #[test]
    fn typing_a_message_is_not_a_shortcut() {
        let mut screen = Screen::new();
        screen.add_agent("a", "site");
        screen.live.agents.started = Some("a".into());
        assert_eq!(screen.frame(&[]), SwarmAction::Agent(AgentCommand::Show("a".into())));
        screen.live.agents.shown = Some("a".into());

        screen.click(1050.0, 690.0);
        for letter in ["f", "r", "0"] {
            let key = Key::Char(letter.chars().next().unwrap());
            screen.frame(&[Event::Key(key), Event::Text(letter.into())]);
        }
        assert_eq!(screen.state.chat.draft, "fr0");
        assert!(screen.state.mode == SwarmMode::Live && screen.state.auto_fit);

        // Clear immediately and block key repeat until the agent answers.
        let sent = AgentCommand::Send { id: "a".into(), text: "fr0".into(), images: vec![] };
        let enter = [Event::Key(Key::Enter), Event::Text("\n".into())];
        assert_eq!(screen.frame(&enter), SwarmAction::Agent(sent.clone()));
        assert_ne!(screen.frame(&enter), SwarmAction::Agent(sent.clone()), "second Enter before acknowledgment");
        screen.live.agents.agents[0].sending = true;
        screen.frame(&[]);
        assert!(screen.state.chat.draft.is_empty());
        screen.live.agents.agents[0].sending = false;
        screen.live.agents.agents[0].send_attempts += 1;
        screen.frame(&[]);
        assert_eq!(screen.state.chat.draft, "fr0", "the agent refused it");
        assert_eq!(screen.frame(&enter), SwarmAction::Agent(sent));
        screen.live.agents.agents[0].sent = 1;
        screen.frame(&[]);
        assert_eq!(screen.state.chat.draft, "");

        // Outside the field, the shortcuts work again.
        screen.frame(&[Event::Key(Key::Escape)]);
        screen.frame(&[]);
        screen.frame(&[Event::Key(Key::Char('f'))]);
        assert!(!screen.state.auto_fit);
    }

    #[test]
    fn paste_replaces_the_selection_and_can_be_undone() {
        use rust_glass::input::Modifiers;
        let mut screen = Screen::new();
        screen.add_agent("a", "site");
        screen.live.agents.started = Some("a".into());
        screen.frame(&[]);
        screen.live.agents.shown = Some("a".into());
        screen.click(1050.0, 690.0);
        screen.frame(&[Event::Text("café".into())]);
        let ctrl = Modifiers { command: true, ctrl: true, ..Default::default() };
        screen.frame(&[Event::Modifiers(ctrl), Event::Key(Key::Char('a'))]);
        screen.frame(&[Event::Paste("first\r\n\tsecond".into())]);
        assert_eq!(screen.state.chat.draft, "first\n    second");
        screen.frame(&[Event::Key(Key::Char('z'))]);
        assert_eq!(screen.state.chat.draft, "café");
        // The Paste button feeds the same editor rather than appending at the end.
        screen.state.chat.paste = Some("λ".into());
        screen.frame(&[]);
        assert_eq!(screen.state.chat.draft, "λ");
        screen.frame(&[]);
        assert_eq!(screen.state.chat.draft, "λ");
    }

    #[test]
    fn ack_keeps_later_edits_and_never_clears_the_other_chat() {
        let mut chat = ChatState {
            agent: Some("a".into()), draft: "new edit".into(),
            sending: Some(("a".into(), 0, 0, "submitted".into())), ..Default::default()
        };
        let mut live = LiveDataState::default();
        live.agents.agents.push(AgentView {
            id: "a".into(), sent: 1, send_attempts: 1, ..Default::default()
        });
        chat.show_agent(Some("b".into()));
        chat.draft = "second chat".into();
        chat.finish_acp_send(&live);
        assert_eq!(chat.draft, "second chat");
        chat.show_agent(Some("a".into()));
        assert_eq!(chat.draft, "new edit");
        assert!(chat.sending.is_none());
    }

    #[test]
    fn a_saved_chat_is_continued_only_with_its_own_folder_and_harness() {
        use crate::agents::{SavedChat, SavedChats};
        let mut screen = Screen::new();
        let saved = SavedChat { id: "old".into(), title: "Blue".into(), age: Some(7200) };
        let harness = Some("claude-code".to_string());
        let chats = SavedChats {
            folder: "/home/me/site".into(), harness: harness.clone(), account: None, loading: false, list: vec![saved],
        };
        screen.live.agents.chats = Some(chats);
        let open = SwarmAction::Agent(AgentCommand::Start {
            folder: "/home/me/site".into(),
            chat: Some("old".into()),
            harness: harness.clone(),
            account: None,
            approve_all: false,
        });
        let click_all = |screen: &mut Screen| {
            screen.wait();
            let clicks = (440..700).step_by(8).map(|y| {
                screen.frame(&[Event::PointerMoved(vec2(chat_left() + 44.0, y as f32))]);
                screen.frame(&[Event::PointerDown]);
                screen.frame(&[Event::PointerUp])
            });
            clicks.collect::<Vec<_>>()
        };
        screen.state.chat.folder = "/home/me/other".into();
        let continues = |action: &SwarmAction| {
            matches!(action, SwarmAction::Agent(AgentCommand::Start { chat: Some(_), .. }))
        };
        screen.state.chat.harness = harness.clone();
        assert!(!click_all(&mut screen).iter().any(continues));
        screen.state.chat.folder = "/home/me/site".into();
        screen.state.chat.harness = Some("hermes".into());
        assert!(!click_all(&mut screen).iter().any(continues));
        screen.state.chat.harness = harness;
        screen.live.agents.chats.as_mut().unwrap().account = Some("work".into());
        assert!(!click_all(&mut screen).iter().any(continues));
        screen.live.agents.chats.as_mut().unwrap().account = None;
        assert!(click_all(&mut screen).contains(&open));
        screen.live.agents.starting = true;
        assert!(!click_all(&mut screen).contains(&open));

        assert_eq!(last_active(Some(7200)).0, "2 HOURS AGO");
        assert_eq!(last_active(Some(86400)).0, "1 DAY AGO");
        assert_eq!(last_active(Some(30)).1, SEMANTIC_AMBER);
    }

    #[test]
    fn account_choices_are_scoped_to_the_harness_and_exact_project() {
        use crate::agents::AccountOption;
        let mut live = LiveDataState::default();
        let chat = ChatState {
            harness: Some("claude-code".into()), folder: "/project".into(), ..Default::default()
        };
        for (vendor, project, name) in [
            ("claude", "/project", "Work"), ("claude", "/project", "Research"),
            ("codex", "/project", "Other"), ("claude", "/other/project", "No"),
            ("claude", "/project/child", "No"),
        ] {
            live.agents.accounts.push(AccountOption {
                vendor: vendor.into(), project: project.into(), name: name.into(),
            });
        }
        assert_eq!(matching_accounts(&chat, &live), ["Work", "Research"]);
        let mut chat = chat;
        chat.account = Some("Removed".into());
        let mut ctx = Context::new();
        ctx.begin_frame(vec2(300.0, 120.0), 1.0, 0.0, &[]);
        region(&mut ctx, "account", rect(0.0, 0.0, 300.0, 120.0), |ui| {
            assert!(!draw_account_picker(ui, &mut chat, &live));
        });
        ctx.end_frame();
        assert_eq!(chat.account.as_deref(), Some("Removed"));
    }

    #[test]
    fn everything_is_approved_only_for_the_agent_started_with_that() {
        let mut screen = Screen::new();
        screen.state.chat.folder = "/home/me/site".into();
        screen.wait();
        // Clicks down the left edge of the card: the box, then Start.
        let mut started = Vec::new();
        for _ in 0..2 {
            for y in (300..640).step_by(8) {
                screen.frame(&[Event::PointerMoved(vec2(chat_left() + 49.0, y as f32))]);
                screen.frame(&[Event::PointerDown]);
                if let SwarmAction::Agent(AgentCommand::Start { approve_all, .. }) = screen.frame(&[Event::PointerUp]) {
                    started.push(approve_all);
                    assert!(!screen.state.chat.approve_all, "off again after a start");
                    break;
                }
                // The second time, the box stays as it is.
                if started.len() == 1 {
                    screen.state.chat.approve_all = false;
                }
            }
        }
        assert_eq!(started, [true, false]);
    }

    #[test]
    fn a_burst_of_tools_leaves_the_transcript_in_place_until_history_is_opened() {
        let mut screen = Screen::new();
        screen.add_agent("a", "site");
        screen.live.agents.started = Some("a".into());
        let agent = &mut screen.live.agents.agents[0];
        agent.working = true;
        for i in 0..16 {
            agent.chat.push(Arc::new(ChatLine::You(format!("message {i}"))));
        }
        screen.wait();
        let end = screen.state.chat.scroll_end;
        assert!(end > 100.0);
        let append = |screen: &mut Screen, i: usize| {
            screen.live.agents.agents[0].chat.push(Arc::new(ChatLine::Tool {
                id: i.to_string(), title: format!("Read {i}\n{}", "long title ".repeat(20)),
                status: if i == 1 { "failed" } else { "in_progress" }.into(),
            }));
        };
        append(&mut screen, 0);
        screen.wait();
        assert_eq!(screen.state.chat.scroll_end, end);
        assert!(!screen.state.chat.scrolled_up);
        screen.frame(&[Event::PointerMoved(vec2(1050.0, 400.0))]);
        screen.frame(&[Event::Scroll(vec2(0.0, 300.0))]);
        screen.wait();
        assert!(screen.state.chat.scrolled_up);
        for i in 1..64 { append(&mut screen, i); }
        screen.live.agents.agents[0].working = false;
        screen.wait();
        assert_eq!(screen.state.chat.scroll_end, end);
        assert!(screen.state.chat.scrolled_up);
        assert!(!screen.state.chat.tools_open);
        // The summary opens a bounded, independently scrollable list.
        for y in (540..690).step_by(12) {
            screen.click(1050.0, y as f32);
            if screen.state.chat.tools_open { break; }
        }
        assert!(screen.state.chat.tools_open);
        screen.wait();
        let expanded = screen.state.chat.scroll_end - end;
        assert!(expanded > 0.0 && expanded < 180.0);
        screen.state.chat.show_agent(Some("other".into()));
        assert!(!screen.state.chat.tools_open);
    }

    #[test]
    fn the_chat_follows_its_end_until_scrolled_up() {
        let mut screen = Screen::new();
        screen.add_agent("a", "site");
        screen.live.agents.started = Some("a".into());
        let say = |screen: &mut Screen| {
            for i in 0..20 {
                let line = Arc::new(ChatLine::You(format!("message {i}")));
                screen.live.agents.agents[0].chat.push(line);
            }
            screen.wait();
            screen.state.chat.scroll_end
        };
        let end = say(&mut screen);
        assert!(end > 100.0 && !screen.state.chat.scrolled_up);
        assert!(say(&mut screen) > end && !screen.state.chat.scrolled_up);

        screen.frame(&[Event::PointerMoved(vec2(1050.0, 400.0))]);
        screen.frame(&[Event::Scroll(vec2(0.0, 300.0))]);
        screen.wait();
        assert!(screen.state.chat.scrolled_up);
        say(&mut screen);
        assert!(screen.state.chat.scrolled_up);
        screen.frame(&[Event::Scroll(vec2(0.0, -9000.0))]);
        screen.wait();
        assert!(!screen.state.chat.scrolled_up);
    }

    fn ask(screen: &mut Screen, id: u64, command: &str) {
        let data = serde_json::json!({
            "call": { "title": "Harmless", "rawInput": { "command": command } },
            "options": [{ "id": "yes", "name": "Yes", "allows": true },
                        { "id": "no", "name": "No", "allows": false }],
        });
        let request = crate::requests::Request::permission(&data);
        let line = ChatLine::Asks { id, what: command.into(), request, outcome: None };
        screen.live.agents.agents[0].chat.push(Arc::new(line));
    }

    /// Clicks down the left edge of the buttons until something is sent.
    fn click_first_button(screen: &mut Screen) -> SwarmAction {
        for y in (300..640).step_by(8) {
            screen.frame(&[Event::PointerMoved(vec2(chat_left() + 44.0, y as f32))]);
            screen.frame(&[Event::PointerDown]);
            let action = screen.frame(&[Event::PointerUp]);
            if action != SwarmAction::None {
                return action;
            }
        }
        SwarmAction::None
    }

    #[test]
    fn a_request_is_approved_only_on_purpose() {
        let mut screen = Screen::new();
        screen.add_agent("a", "site");
        screen.live.agents.started = Some("a".into());
        screen.live.agents.shown = Some("a".into());
        screen.click(1050.0, 690.0);
        ask(&mut screen, 7, "make");
        screen.wait();
        assert_eq!(screen.frame(&[Event::Key(Key::Enter)]), SwarmAction::None);

        let approve = AgentCommand::Choose { id: "a".into(), request: 7, option: Some("yes".into()), for_agent: false };
        assert_eq!(click_first_button(&mut screen), SwarmAction::Agent(approve));
        let place = screen.ctx.input.press_origin;

        // The next request takes its place. A second click of a double click must not approve it.
        screen.live.agents.agents[0].chat.clear();
        ask(&mut screen, 8, "make");
        screen.frame(&[]);
        screen.frame(&[Event::PointerDown]);
        assert_eq!(screen.frame(&[Event::PointerUp]), SwarmAction::None);
        screen.wait();
        screen.click(place.x, place.y);
        let approve = AgentCommand::Choose { id: "a".into(), request: 8, option: Some("yes".into()), for_agent: false };
        screen.frame(&[Event::PointerDown]);
        assert_eq!(screen.frame(&[Event::PointerUp]), SwarmAction::Agent(approve));

        // Not while an answer is on its way.
        screen.live.agents.agents[0].answering = true;
        assert_eq!(click_first_button(&mut screen), SwarmAction::None);
    }

    #[test]
    fn allowing_more_takes_its_own_button() {
        let mut screen = Screen::new();
        screen.add_agent("a", "site");
        screen.live.agents.started = Some("a".into());
        screen.live.agents.shown = Some("a".into());
        let data = serde_json::json!({
            "call": { "rawInput": { "command": "make" } },
            "options": [{ "id": "yes", "name": "Yes", "allows": true },
                        { "id": "no", "name": "No", "allows": false }],
            "allowance": { "kind": "command", "input": { "command": "make" } },
        });
        let request = crate::requests::Request::permission(&data);
        let line = ChatLine::Asks { id: 7, what: "make".into(), request, outcome: None };
        screen.live.agents.agents[0].chat.push(Arc::new(line));
        screen.wait();
        let choose = |for_agent| {
            SwarmAction::Agent(AgentCommand::Choose {
                id: "a".into(), request: 7, option: Some("yes".into()), for_agent,
            })
        };
        assert_eq!(click_first_button(&mut screen), choose(false));
        let first = screen.ctx.input.press_origin;
        let mut below = Vec::new();
        for y in (first.y as i32..660).step_by(8) {
            screen.frame(&[Event::PointerMoved(vec2(chat_left() + 44.0, y as f32))]);
            screen.frame(&[Event::PointerDown]);
            below.push(screen.frame(&[Event::PointerUp]));
        }
        assert!(below.contains(&choose(true)), "{below:?}");

        // What was allowed is listed, and can be taken back.
        screen.live.agents.agents[0].chat.clear();
        screen.live.agents.agents[0].allowed = vec![(7, crate::requests::Allowance::Edits)];
        screen.wait();
        let mut taken = false;
        for y in (300..640).step_by(6) {
            let open = screen.state.chat.allowed_open;
            screen.frame(&[Event::PointerMoved(vec2(chat_left() + 44.0, y as f32))]);
            screen.frame(&[Event::PointerDown]);
            let action = screen.frame(&[Event::PointerUp]);
            taken |= action == SwarmAction::Agent(AgentCommand::TakeBack { id: "a".into(), allowed: 7 });
            // The next click may be on the same button, which would close the list.
            screen.state.chat.allowed_open |= open;
        }
        assert!(taken);

        // The list must not hide part of a request.
        screen.live.agents.agents[0].waiting = true;
        screen.frame(&[]);
        assert!(!screen.state.chat.allowed_open);
    }

    #[test]
    fn a_long_request_is_shown_from_its_start() {
        let mut screen = Screen::new();
        screen.add_agent("a", "site");
        screen.live.agents.started = Some("a".into());
        screen.live.agents.shown = Some("a".into());
        for _ in 0..20 {
            screen.live.agents.agents[0].chat.push(Arc::new(ChatLine::You("before".into())));
        }
        screen.wait();
        let before = screen.state.chat.scroll_end;
        ask(&mut screen, 7, &"echo\n".repeat(200));
        screen.wait();
        assert!(screen.state.chat.scroll_end > before + 1000.0);
        assert!(screen.state.chat.scrolled_up);
        assert_eq!(click_first_button(&mut screen), SwarmAction::None, "the buttons come after the text");
    }

    #[test]
    fn each_node_shows_its_own_agent() {
        let mut live = LiveDataState::default();
        let mut chat = ChatState::default();
        for (id, node) in [("a", "Claude Code · One"), ("b", "Claude Code · Two")] {
            live.agents.agents.push(AgentView { id: id.into(), node: node.into(), ..Default::default() });
        }
        chat.follow("claude code · two", &live);
        assert_eq!(chat.agent.as_deref(), Some("b"));
        chat.follow("claude code · one", &live);
        assert_eq!(chat.agent.as_deref(), Some("a"));
        live.agents.agents.clear();
        chat.follow("claude code · one", &live);
        assert_eq!(chat.agent, None);
    }

    #[test]
    fn a_half_typed_token_is_not_printed() {
        let chat = ChatState { token: "secret".into(), ..Default::default() };
        assert!(!format!("{chat:?}").contains("secret"));
    }
}

#[cfg(test)]
mod live_chat_tests {
    use super::*;
    use crate::agents::{HarnessOption, LiveChats};

    #[test]
    fn discovery_pins_only_the_project_chat_and_keeps_a_draft_across_server_replacement() {
        let mut state = LiveDataState::default();
        let mut chat = ChatState::default();
        state.agents.harnesses.push(HarnessOption {
            id: "codex".into(), name: "Codex CLI".into(), installed: true, vendor: "OpenAI".into(), install_hint: String::new()
        });
        state.swarm_orchestrator = SwarmOrchestratorState { name:"Codex · site".into(), workspace_path:Some("/one/site".into()), ..Default::default() };
        chat.follow("codex · site", &state);
        assert_eq!(chat.folder, "/one/site");
        let mut view = LiveChats { harness:"codex".into(), folder:"/one/site".into(), instance:Some("server1".into()), complete:true, ..Default::default() };
        view.threads = serde_json::from_value(serde_json::json!([{"id":"one","title":"Project","status":"active","folder":"/one/site"}])).unwrap();
        state.agents.live = view;
        assert!(matches!(chat.poll_live(&state), Some(AgentCommand::Live { id:Some(id), text:None, .. }) if id=="one"));
        chat.draft = "keep this draft".into();
        chat.open = true;
        state.agents.live.shown = Some("one".into());
        let mut original = state.swarm_orchestrator.clone();
        original.active_sessions = vec!["one".into()];
        let duplicate = SwarmOrchestratorState { name:"Codex · temp".into(), workspace_path:Some("/temp".into()), ..original.clone() };
        state.swarm_orchestrators = vec![original, duplicate];
        let clicked = chat.clicked_core("codex · temp", &state);
        assert_eq!(clicked, "codex · site");
        chat.follow(&clicked, &state);
        assert_eq!(chat.live_id(&state).as_deref(), Some("one"));
        assert_eq!(chat.draft, "keep this draft");
        state.swarm_orchestrators[1].active_sessions.push("independent".into());
        assert_eq!(chat.clicked_core("codex · temp", &state), "codex · temp");
        state.swarm_orchestrators[1].active_sessions.remove(0);
        assert_eq!(chat.clicked_core("codex · temp", &state), "codex · temp");
        state.agents.live.instance = Some("server2".into());
        assert!(chat.live_id(&state).is_none());
        assert_eq!(chat.draft, "keep this draft");
        chat.choose(Some("live:server2:one".into()));
        assert!(chat.draft.is_empty());
        chat.choose(Some("live:server1:one".into()));
        assert_eq!(chat.draft, "keep this draft");
        state.agents.agents.push(AgentView { id:"other".into(), node:"Codex · site".into(), folder:"/two/site".into(), ..Default::default() });
        assert_eq!(resolve_core_folder("codex · site", &state), None);
        assert_eq!(chat.candidates(&state).len(), 1);
    }
}
