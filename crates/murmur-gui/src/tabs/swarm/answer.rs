#![forbid(unsafe_code)]

//! The part of the Chat view that answers an agent's requests.

use std::collections::BTreeMap;

use super::*;
use crate::agents::{AgentCommand, AgentView, ChatLine};
use crate::requests::{Allowance, Choice, Entry, Field, FieldKind, PartKind, Request, answers};

/// Buttons ignore clicks for this long after a request came or went, because one may have moved
/// under the pointer.
const SETTLE_SECS: f64 = 0.7;

#[derive(Clone, Default)]
pub(super) struct AnswerState {
    /// A text field in a form had the keyboard in this frame.
    pub(super) typing: bool,
    /// What was filled in so far, by request and field.
    forms: BTreeMap<u64, BTreeMap<String, Entry>>,
    open: Vec<u64>,
    /// When the buttons start to work.
    ready_at: f64,
}

impl AnswerState {
    pub(super) fn note_open(&mut self, agent: &AgentView, now: f64) {
        let open: Vec<u64> = agent
            .chat
            .iter()
            .filter_map(|line| match &**line {
                ChatLine::Asks { id, outcome: None, .. } => Some(*id),
                _ => None,
            })
            .collect();
        if open != self.open {
            self.forms.retain(|id, _| open.contains(id));
            self.open = open;
            self.ready_at = now + SETTLE_SECS;
        }
    }
}

pub(super) fn draw_request(
    ui: &mut Ui,
    agent: &AgentView,
    id: u64,
    request: &Request,
    state: &mut AnswerState,
    command: &mut Option<AgentCommand>,
) {
    let settling = ui.ctx.time < state.ready_at;
    if settling {
        ui.ctx.request_repaint_after(Duration::from_millis(100));
    }
    let ready = !settling && !agent.answering && !agent.ended;
    let agent = &agent.id;
    draw_tinted_card(ui, SEMANTIC_AMBER, |ui| {
        ui.spacing = 5.0;
        match request {
            Request::Permission { parts, options, allowance } => {
                eyebrow(ui, "ASKS PERMISSION", SEMANTIC_AMBER);
                for part in parts {
                    let (color, mono) = match part.kind {
                        PartKind::Plain => (TEXT_PRIMARY, true),
                        PartKind::Removed => (DOT_BAD, true),
                        PartKind::Added => (DOT_OK, true),
                        PartKind::Claim => (TEXT_SECONDARY, false),
                    };
                    eyebrow(ui, &part.label, TEXT_MUTED);
                    let style = if mono { small(11.0).mono() } else { small(11.0) };
                    ui.styled_text(&part.text, style, color);
                    ui.space(4.0);
                }
                let mut choose = |option, for_agent| {
                    *command = Some(AgentCommand::Choose { id: agent.clone(), request: id, option, for_agent });
                };
                if let Some(option) = draw_choices(ui, options, ready) {
                    choose(option, false);
                }
                let mut approvals = options.iter().filter(|option| option.allows);
                if let (Some(allowance), Some(option), None) = (allowance, approvals.next(), approvals.next()) {
                    ui.space(4.0);
                    ui.styled_text(allowance.warning(), small(10.5), TEXT_MUTED);
                    ui.space(4.0);
                    let width = ui.available_width();
                    if swarm_hud_button(ui, allowance.button(), Some(SEMANTIC_AMBER), width, ready, false) {
                        choose(Some(option.id.clone()), true);
                    }
                }
            }
            Request::Question { message, fields } => {
                eyebrow(ui, "ASKS YOU", SEMANTIC_AMBER);
                ui.styled_text(message, small(12.0), TEXT_PRIMARY);
                let form = state.forms.entry(id).or_default();
                for field in fields {
                    ui.space(4.0);
                    state.typing |= draw_field(ui, field, form.entry(field.key.clone()).or_default());
                }
                let filled = answers(fields, form);
                let mut reply = |answers| {
                    *command = Some(AgentCommand::Answer { id: agent.clone(), request: id, answers });
                };
                ui.space(4.0);
                ui.horizontal(|ui| {
                    ui.spacing = 6.0;
                    let can_send = ready && filled.is_ok();
                    if swarm_hud_button(ui, "Answer", Some(DOT_OK), 84.0, can_send, can_send)
                        && let Ok(answers) = &filled
                    {
                        reply(Some(answers.clone()));
                    }
                    if swarm_hud_button(ui, "Skip", None, 60.0, ready, false) {
                        reply(None);
                    }
                });
                if let Err(missing) = &filled {
                    ui.styled_text(missing, small(10.5), TEXT_MUTED);
                }
            }
        }
    });
}

/// Lists what the agent may do without asking, so that the user can take it back.
pub(super) fn draw_allowed(
    ui: &mut Ui,
    agent: &AgentView,
    open: &mut bool,
    height: &mut f32,
    command: &mut Option<AgentCommand>,
) {
    const TALLEST: f32 = 190.0;
    if agent.allowed.is_empty() || agent.ended {
        return;
    }
    // The list would push the start of a request out of view, but not its buttons.
    *open &= !agent.waiting;
    let label = format!("Allowed: {}", agent.allowed.len());
    let style = small(10.5).weight(Weight::Semibold).mono();
    let width = ui.layout_text(&label, &style).size.x + 32.0;
    if swarm_compact_pill_btn(ui, &label, width, *open, Some(SEMANTIC_AMBER)) {
        *open = !*open && !agent.waiting;
    }
    ui.space(6.0);
    if !*open {
        return;
    }
    let shown = height.clamp(40.0, TALLEST);
    let content = ScrollArea::new().id("swarm_chat_allowed").height(shown).fade(10.0, 10.0).show(ui, |ui| {
        let top = ui.next_pos();
        for (id, allowance) in &agent.allowed {
            draw_recessed_card(ui, |ui| {
                match allowance {
                    Allowance::Edits => ui.styled_text("Edits in its folder", small(11.0), TEXT_PRIMARY),
                    Allowance::WebSearches => ui.styled_text("Web searches", small(11.0), TEXT_PRIMARY),
                    Allowance::Command(text) => ui.styled_text(text, small(11.0).mono(), TEXT_PRIMARY),
                };
                ui.space(4.0);
                if swarm_hud_button(ui, "Ask again", None, 84.0, true, false) {
                    *command = Some(AgentCommand::TakeBack { id: agent.id.clone(), allowed: *id });
                }
            });
            ui.space(6.0);
        }
        ui.next_pos().y - top.y
    });
    if (content - *height).abs() > 0.5 {
        *height = content;
        ui.ctx.request_repaint();
    }
    ui.space(6.0);
}

/// Returns the answer that was clicked: an option, or `None` to refuse.
fn draw_choices(ui: &mut Ui, options: &[Choice], ready: bool) -> Option<Option<String>> {
    let count = |allows| options.iter().filter(|option| option.allows == allows).count();
    let (one_allows, one_refuses) = (count(true) == 1, count(false) == 1);
    let mut buttons: Vec<_> = options
        .iter()
        .map(|option| {
            let label = match option.allows {
                true if one_allows => "Approve",
                false if one_refuses => "Deny",
                _ => &option.name,
            };
            (Some(option.id.clone()), label, option.allows)
        })
        .collect();
    if count(false) == 0 {
        buttons.push((None, "Deny", false));
    }
    let mut clicked = None;
    let mut draw = |ui: &mut Ui, (option, label, allows): &(Option<String>, &str, bool), width| {
        let dot = if *allows { DOT_OK } else { DOT_BAD };
        if swarm_hud_button(ui, label, Some(dot), width, ready, false) {
            clicked = Some(option.clone());
        }
    };
    ui.space(4.0);
    if buttons.len() == 2 && one_allows {
        ui.horizontal(|ui| {
            ui.spacing = 6.0;
            for button in &buttons {
                draw(ui, button, 92.0);
            }
        });
    } else {
        // An agent can ask a question this way. Its names can be long, so they get a line each.
        for button in &buttons {
            let width = ui.available_width();
            let label = truncate_chars(button.1, 40);
            if label != button.1 {
                ui.styled_text(button.1, small(11.0), TEXT_PRIMARY);
            }
            draw(ui, &(button.0.clone(), &label, button.2), width);
        }
    }
    clicked
}

/// Returns whether a text field has the keyboard.
fn draw_field(ui: &mut Ui, field: &Field, entry: &mut Entry) -> bool {
    let needed = if field.required { " · REQUIRED" } else { "" };
    eyebrow(ui, &format!("{}{needed}", field.title), TEXT_MUTED);
    if !field.description.is_empty() {
        ui.styled_text(&field.description, small(11.0), TEXT_SECONDARY);
    }
    match &field.kind {
        FieldKind::Pick { options, many } => {
            for option in options {
                draw_pick(ui, &option.value, &option.label, *many, entry);
                if !option.description.is_empty() {
                    ui.styled_text(&option.description, small(10.5), TEXT_SECONDARY);
                }
            }
            false
        }
        FieldKind::YesNo => {
            ui.horizontal(|ui| {
                ui.spacing = 6.0;
                draw_pick(ui, "yes", "Yes", false, entry);
                draw_pick(ui, "no", "No", false, entry);
            });
            false
        }
        FieldKind::Text | FieldKind::Number { .. } => {
            let width = ui.available_width();
            ui.add(TextEdit::new(&mut entry.text).hint("Type here").width(width)).focused
        }
        FieldKind::Unknown => {
            ui.styled_text("Murmur cannot show this field.", small(11.0), TEXT_MUTED);
            false
        }
    }
}

fn draw_pick(ui: &mut Ui, value: &str, label: &str, many: bool, entry: &mut Entry) {
    let picked = entry.picks.iter().any(|pick| pick == value);
    let shown = truncate_chars(label, 38);
    if shown != label {
        ui.styled_text(label, small(11.0), TEXT_PRIMARY);
    }
    let style = small(10.5).weight(Weight::Semibold).mono();
    let width = ui.layout_text(&shown, &style).size.x + 32.0;
    if swarm_compact_pill_btn(ui, &shown, width, picked, picked.then_some(DOT_OK)) {
        if !many {
            entry.picks.clear();
        }
        if picked {
            entry.picks.retain(|pick| pick != value);
        } else {
            entry.picks.push(value.to_string());
        }
    }
}
