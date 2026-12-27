#![forbid(unsafe_code)]

//! The part of the Chat view that answers an agent's requests.

mod questions;
pub(super) use questions::draw_questions;

use super::*;
use crate::agents::{AgentCommand, AgentView, ChatLine};
use crate::requests::{Allowance, Choice, PartKind, Request};

/// Buttons ignore clicks for this long after a request came or went, because one may have moved
/// under the pointer.
const SETTLE_SECS: f64 = 0.7;

#[derive(Clone, Default)]
pub(super) struct AnswerState {
    /// A text field in a form had the keyboard in this frame.
    pub(super) typing: bool,
    /// What was filled in so far, by request and field.
    pub(super) questions: questions::Questions,
    open: Vec<u64>,
    /// When the buttons start to work.
    ready_at: f64,
}

impl AnswerState {
    pub(super) fn reset_chat(&mut self) {
        self.open.clear();
        self.ready_at = 0.0;
        self.typing = false;
    }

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
    if matches!(request, Request::Question { .. }) {
        state.questions.draw(ui, agent, id, request, &mut state.typing, command);
        return;
    }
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
            Request::Question { .. } => unreachable!("questions have their own shared form"),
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
