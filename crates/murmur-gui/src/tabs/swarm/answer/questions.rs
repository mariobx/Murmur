//! ACP form drafts are shared by the inspector and the Swarm popover.
//! Never infer a request from prose or treat an approval as a question.
use super::super::*;
use crate::agents::{AgentCommand, AgentView, LiveDelivery};
use crate::requests::{Entry, Field, FieldKind, Request, answers, validate_field};

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct KeyForForm(String, String, u64, Option<String>);

impl KeyForForm {
    fn new(agent: &AgentView, id: u64) -> Self {
        Self(
            agent.id.clone(),
            agent.session_id.clone(),
            id,
            agent.live_instance.clone(),
        )
    }
}

#[derive(Clone, Default)]
struct Draft {
    page: usize,
    current: Option<String>,
    height: Option<f32>,
    entries: BTreeMap<String, Entry>,
    sending: Option<u64>,
    pulse: Option<(usize, bool, f64)>,
}

#[derive(Clone, Default)]
pub(in super::super) struct Questions {
    session: u64,
    drafts: BTreeMap<KeyForForm, Draft>,
    expanded: Option<KeyForForm>,
}

impl Questions {
    pub(in super::super) fn sync(
        &mut self,
        ctx: &mut Context,
        live: &LiveDataState,
        live_mode: bool,
    ) {
        let agents = &live.agents;
        if self.session != agents.session
            || !agents.on
            || agents.access != crate::agents::Access::In
        {
            *self = Self {
                session: agents.session,
                ..Default::default()
            };
        }
        let open = |key: &KeyForForm| {
            agents
                .agents
                .iter()
                .chain(agents.live.questions.as_deref())
                .any(|agent| {
                    !agent.ended
                        && agent.id == key.0
                        && agent.session_id == key.1
                        && agent.live_instance == key.3
                        && agent.pending_questions.iter().any(|(id, _)| *id == key.2)
                })
        };
        self.drafts.retain(|key, _| open(key));
        if let Some(key) = &self.expanded
            && (!live_mode || !open(key) || ctx.input.take_key(Key::Escape))
        {
            self.expanded = None;
            ctx.request_repaint();
        }
    }

    pub(super) fn draw(
        &mut self,
        ui: &mut Ui,
        agent: &AgentView,
        id: u64,
        request: &Request,
        typing: &mut bool,
        command: &mut Option<AgentCommand>,
    ) {
        let Request::Question { message, fields } = request else {
            return;
        };
        let key = KeyForForm::new(agent, id);
        let draft = self.drafts.entry(key.clone()).or_default();
        if draft
            .sending
            .is_some_and(|attempt| attempt != agent.answer_attempts)
        {
            draft.sending = None;
        }
        let pending = agent.pending_questions.iter().any(|(key, _)| *key == id);
        let busy = agent.answering || draft.sending.is_some();
        let enabled = pending && !busy && !agent.ended;
        if let Some(current) = &draft.current {
            draft.page = fields.iter().position(|f| f.key == *current).unwrap_or(0);
        }
        let page = draft.page.min(fields.len().saturating_sub(1));
        draft.page = page;
        let ink = AskInk::new(agent);
        let scope = ui.make_id(("question", &key, page));
        ui.scope_id(scope, |ui| draw_tinted_card(ui, ink.accent, |ui| {
            ui.spacing = 5.0;
            if fields.is_empty() {
                eyebrow(ui, "QUESTION", ink.accent);
            } else {
                eyebrow(ui, &format!("QUESTION   {}/{}", page + 1, fields.len()), ink.accent);
                ink.progress(ui, page, fields.len());
            }
            if !message.is_empty() {
                ui.styled_text(message, small(13.0).weight(Weight::Semibold).wrap(ui.available_width()), TEXT_PRIMARY);
            }
            if busy {
                ui.styled_text("Sending answer…", small(12.0), TEXT_SECONDARY);
                return;
            }
            let last = page + 1 >= fields.len();
            let mut valid = false;
            if let Some(field) = fields.get(page) {
                let entry = draft.entries.entry(field.key.clone()).or_default();
                *typing |= draw_field(ui, field, entry, ink.accent);
                valid = validate_field(field, entry).is_ok();
            } else {
                ui.styled_text("This agent supplied no supported form fields.", small(12.0).wrap(ui.available_width()), TEXT_MUTED);
            }
            let filled = last.then(|| answers(fields, &draft.entries));
            let ready = enabled && valid && filled.as_ref().is_none_or(Result::is_ok);
            let mut send = None;
            ui.space(5.0);
            ui.horizontal(|ui| {
                ui.spacing = 5.0;
                let w = ((ui.available_width() - 10.0) / 3.0).clamp(44.0, 88.0);
                if fields.len() > 1 && swarm_hud_button(ui, "Back", None, w, page > 0, false) {
                    draft.page = page.saturating_sub(1);
                }
                if swarm_hud_button(ui, if last { "Answer" } else { "Next" }, None, w, ready, ready) {
                    if let Some(Ok(value)) = filled {
                        send = Some(Some(value));
                    } else if !last {
                        draft.page = page + 1;
                    }
                }
                if agent.live_instance.is_none() && swarm_hud_button(ui, "Skip all", None, w, enabled, false) {
                    send = Some(None);
                }
            });
            draft.current = fields.get(draft.page).map(|f| f.key.clone());
            if draft.page != page {
                ui.ctx.request_repaint();
            }
            if let Some(answers) = send {
                draft.sending = Some(agent.answer_attempts);
                *command = Some(if let Some(server) = &agent.live_instance {
                    let Some(values) = answers else { draft.sending = None; return; };
                    let replies: Vec<_> = fields.iter().map(|field| serde_json::json!({
                        "questionItemId":field.key, "question":field.title, "answer":values[&field.key]
                    })).collect();
                    let body = serde_json::Value::Array(replies).to_string()
                        .replace('<', "\\u003c").replace('>', "\\u003e");
                    AgentCommand::Live {
                        folder: agent.folder.clone(), harness: "codex".into(), id: Some(agent.id.clone()),
                        instance: Some(server.clone()), delivery: LiveDelivery::Auto, images: vec![],
                        text: Some(format!("<send_user_message_question_reply>\n{body}\n</send_user_message_question_reply>")),
                    }
                } else {
                    AgentCommand::Answer { id: agent.id.clone(), request: id, answers }
                });
            }
        }));
    }
}

fn draw_field(ui: &mut Ui, field: &Field, entry: &mut Entry, accent: Color) -> bool {
    let label = if field.required {
        crate::requests::plain(&field.title)
    } else {
        format!("{} (optional)", field.title)
    };
    ui.styled_text(
        &label,
        small(14.0)
            .weight(Weight::Semibold)
            .wrap(ui.available_width()),
        TEXT_PRIMARY,
    );
    if !field.description.is_empty() {
        ui.styled_text(
            &field.description,
            small(12.0).wrap(ui.available_width()),
            TEXT_SECONDARY,
        );
    }
    match &field.kind {
        FieldKind::Pick {
            options,
            many,
            allow_custom,
        } => {
            if *many {
                ui.styled_text("Select all that apply", small(11.5), TEXT_SECONDARY);
            }
            for option in options {
                draw_pick(ui, &option.value, &option.label, *many, entry, accent);
                if !option.description.is_empty() {
                    ui.styled_text(
                        &option.description,
                        small(11.5).wrap(ui.available_width()),
                        TEXT_SECONDARY,
                    );
                }
            }
            if !allow_custom {
                return false;
            }
            let width = ui.available_width();
            let text = ui.add(
                TextEdit::new(&mut entry.text)
                    .hint("Your own answer")
                    .width(width),
            );
            if !many && !entry.text.trim().is_empty() {
                entry.picks.clear();
            }
            text.focused
        }
        FieldKind::YesNo => {
            for (value, label) in [("yes", "Yes"), ("no", "No")] {
                draw_pick(ui, value, label, false, entry, accent);
            }
            false
        }
        FieldKind::Text | FieldKind::Number { .. } => {
            let width = ui.available_width();
            let input = ui.add(
                TextEdit::new(&mut entry.text)
                    .hint("Your answer")
                    .width(width),
            );
            if !entry.text.trim().is_empty()
                && let Err(reason) = validate_field(field, entry)
            {
                ui.styled_text(&reason, small(11.0).wrap(width), DOT_WARN);
            }
            input.focused
        }
        FieldKind::Unknown => {
            ui.styled_text(
                "This field requires the original client.",
                small(12.0).wrap(ui.available_width()),
                TEXT_MUTED,
            );
            false
        }
    }
}

fn draw_pick(ui: &mut Ui, value: &str, label: &str, many: bool, entry: &mut Entry, accent: Color) {
    let picked = entry.picks.iter().any(|x| x == value);
    let width = ui.available_width();
    let layout = ui.layout_text(label, &small(13.0).wrap((width - 36.0).max(1.0)));
    let response = ui.allocate_response(vec2(width, layout.size.y + 14.0), Sense::Click);
    if response.hovered {
        ui.ctx.cursor = Cursor::Pointer;
    }
    let dot = vec2(response.rect.min.x + 14.0, response.rect.center().y);
    let marker = Rect::from_center_size(dot, Vec2::splat(11.0));
    let corner = if many {
        Corner::Radius(3.0)
    } else {
        Corner::Capsule
    };
    let tint = if picked { accent } else { BORDER_STRONG };
    let mut p = ui.painter();
    p.fill(
        response.rect,
        8.0,
        if picked {
            accent.alpha(0.15)
        } else if response.hovered {
            BG_ELEVATED
        } else {
            BG_BLACK.alpha(0.54)
        },
    );
    p.stroke(
        response.rect,
        8.0,
        1.0,
        tint.alpha(if picked { 0.7 } else { 0.32 }),
    );
    p.stroke(marker, corner, 1.2, if picked { tint } else { TEXT_MUTED });
    if picked {
        p.fill(marker.shrink(2.5), corner, tint);
    }
    p.text(response.rect.min + vec2(27.0, 7.0), &layout, TEXT_PRIMARY);
    if response.clicked {
        if !many {
            entry.picks.clear();
            entry.text.clear();
        }
        if picked {
            entry.picks.retain(|x| x != value);
        } else {
            entry.picks.push(value.into());
        }
    }
}

mod card;
use card::*;

impl SwarmCanvasState {
    pub(crate) fn preview_question(&mut self, live: &mut LiveDataState, expanded: bool) {
        let form = Request::question(&serde_json::json!({"form":{"properties":{
            "focus":{"type":"string","title":"Which part of Swarm should I test first?",
                "enum":["Worker colors and sparks","Question placement","Both"]},
            "scope":{"type":"string","title":"Which project should I use?"}
        },"required":["focus","scope"]}}));
        let agent = AgentView {
            id: "demo".into(), node: "Antigravity · Murmur".into(), session_id: "demo-session".into(),
            folder: "/demo/Murmur".into(), pending_questions: vec![(1,form)], ..Default::default()
        };
        live.swarm_orchestrator = SwarmOrchestratorState {
            name: agent.node.clone(), workspace: Some("Murmur".into()), workspace_path: Some(agent.folder.clone()),
            active_sessions: vec![agent.session_id.clone()], updated_at_ms: 1_766_500_000_000,
            ..Default::default()
        };
        live.swarm_orchestrators = vec![live.swarm_orchestrator.clone()];
        live.agents.on = true;
        live.agents.access = crate::agents::Access::In;
        live.agents.lost = false;
        let forms = &mut self.chat.answers.questions;
        forms.session = live.agents.session;
        forms.expanded = expanded.then(||KeyForForm::new(&agent,1));
        live.agents.agents = vec![agent];
    }
}

pub(in super::super) fn draw_questions(
    ctx: &mut Context,
    bounds: Rect,
    viewport: Vec2,
    state: &mut SwarmCanvasState,
    live: &LiveDataState,
    brands: &BrandTextureAtlas,
) -> Option<AgentCommand> {
    let native = state.chat.native_questions(live);
    if !live.agents.on
        || live.agents.access != crate::agents::Access::In
        || bounds.height() < 90.0
        || bounds.width() < 165.0
        || !live
            .agents
            .agents
            .iter()
            .chain(native)
            .any(|a| !a.ended && !a.pending_questions.is_empty())
    {
        return None;
    }
    let cores = state.live_graph.active_cores();
    let mut pending = Vec::new();
    for agent in live
        .agents
        .agents
        .iter()
        .chain(native)
        .filter(|a| !a.ended && !a.pending_questions.is_empty())
    {
        let rect = question_core(agent, &cores)
            .map(|pos| state.camera.world_rect_to_screen(pos, CORE_SIZE, viewport))
            .filter(|r| bounds.contains(r.center()));
        for (request, form) in &agent.pending_questions {
            pending.push((KeyForForm::new(agent, *request), agent, form, rect));
        }
    }
    let obstacles = state.live_graph.card_obstacles(state.camera, viewport, &cores);
    let forms = &mut state.chat.answers.questions;
    let Some(index) = pending
        .iter()
        .position(|(key, ..)| forms.expanded.as_ref() == Some(key))
    else {
        let mut placed = Vec::new();
        for (key, agent, form, core) in &pending {
            let size = vec2(bounds.width().min(238.0), 64.0);
            let rect = anchored(bounds, *core, size, &obstacles, &placed);
            if placed.iter().any(|r: &Rect| r.intersects(&rect)) {
                continue;
            }
            placed.push(rect);
            let ink = AskInk::new(agent);
            let draft = forms.drafts.entry(key.clone()).or_default();
            let pulse = draft.pulse(ctx, false);
            Panel::new(("question_badge", key), rect)
                .order(Order::Window)
                .material(card_glass_material(false))
                .corner(Corner::Radius(15.0))
                .padding(0.0)
                .show(ctx, |ui| {
                    ink.connect(ui, bounds, *core, rect, pulse);
                    if ink.badge(ui, agent, brands, form, draft.page) {
                        forms.expanded = Some(key.clone());
                        ui.ctx.set_focus(None);
                        ui.ctx.request_repaint();
                    }
                });
        }
        return None;
    };
    let (key, agent, request, core) = &pending[index];
    let max_h = bounds.height().min(422.0);
    let height = forms
        .drafts
        .get(key)
        .and_then(|draft| draft.height)
        .unwrap_or(max_h)
        .min(max_h);
    let size = vec2(bounds.width().min(388.0), height);
    let rect = anchored(bounds, *core, size, &obstacles, &[]);
    let ink = AskInk::new(agent);
    let pulse = forms.drafts.entry(key.clone()).or_default().pulse(ctx, true);
    let mut command = None;
    let mut typing = false;
    let mut mat = card_glass_material(false);
    mat.tint = Some(BG_SURFACE.alpha(0.95));
    Panel::new(("question_panel", key), rect)
        .order(Order::Window)
        .material(mat)
        .corner(Corner::Radius(16.0))
        .padding(12.0)
        .show(ctx, |ui| {
            ink.connect(ui, bounds, *core, rect, pulse);
            ui.spacing = 6.0;
            ui.horizontal(|ui| {
                let icon = ui.allocate(vec2(26., 28.));
                ink.emblem(ui, agent, brands, icon.center(), 12.);
                let extra = if pending.len() > 1 { 79.0 } else { 0.0 };
                let w = (ui.available_width() - 38.0 - extra).max(20.0);
                let name = truncate_chars(&agent.node, (w / 7.8) as usize);
                let area = ui.allocate(vec2(w, 28.0));
                let label = ui.layout_text(&name, &small(13.0).weight(Weight::Semibold));
                ui.painter()
                    .text(area.min + vec2(0.0, 5.0), &label, TEXT_PRIMARY);
                if pending.len() > 1
                    && swarm_hud_button(
                        ui,
                        &format!("Ask {}/{}", index + 1, pending.len()),
                        None,
                        73.0,
                        true,
                        false,
                    )
                {
                    forms.expanded = Some(pending[(index + 1) % pending.len()].0.clone());
                    ui.ctx.request_repaint();
                }
                if swarm_icon_close_button(ui) {
                    forms.expanded = None;
                    ui.ctx.request_repaint();
                }
            });
            let page = forms.drafts.get(key).map_or(0, |draft| draft.page);
            let group = ui.make_id(("question_body", key, page));
            ui.scope_id(group, |ui| {
                ScrollArea::new()
                    .id("fields")
                    .height(ui.available_height().max(42.0))
                    .show(ui, |ui| {
                        let start = ui.next_pos();
                        let w = (ui.available_width() - 10.0).max(100.0);
                        let inner = Rect {
                            min: start,
                            max: vec2(start.x + w, ui.max_rect.max.y),
                        };
                        let (_, used) = ui.in_rect_sized("form", inner, |ui| {
                            if let Some(error) = live.agents.error.as_deref() {
                                ui.styled_text(error, small(12.0).wrap(w), DOT_BAD);
                            }
                            forms.draw(ui, agent, key.2, request, &mut typing, &mut command);
                        });
                        ui.allocate(vec2(w, used.y));
                        let h = (used.y + 64.0).max(135.0);
                        if let Some(draft) = forms.drafts.get_mut(key) {
                            draft.height = Some(h);
                            if (h.min(max_h) - height).abs() > 0.5 {
                                ui.ctx.request_repaint();
                            }
                        }
                    });
            });
        });
    state.chat.typing |= typing;
    command
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_glass::input::Event;
    use serde_json::json;

    #[test]
    fn two_views_share_four_pages_and_send_only_once() {
        let mut ctx = Context::new();
        let mut forms = Questions::default();
        let mut agent = AgentView {
            id: "thread".into(),
            folder: "/p".into(),
            session_id: "session".into(),
            live_instance: Some("server".into()),
            ..Default::default()
        };
        let request = Request::question(&json!({"form":{"properties":{
            "a":{"type":"string"},"b":{"type":"string"},"c":{"type":"string"},"d":{"type":"string"}
        }, "required":["a","b","c","d"]}}));
        agent.pending_questions.push((0, request.clone()));
        let key = KeyForForm::new(&agent, 0);
        let draft = forms.drafts.entry(key.clone()).or_default();
        for name in ["a", "b", "c", "d"] {
            draft.entries.entry(name.into()).or_default().text = format!("<{name}>");
        }
        let mut time = 0.;
        let mut sent = Vec::new();
        for page in 0..=4 {
            let mut frame = |events: &[Event]| {
                time += 0.05;
                ctx.begin_frame(vec2(850., 450.), 1., time, events);
                let mut command = None;
                let mut bottom = 0.;
                for (name, x) in [("chat", 0.), ("popup", 420.)] {
                    region(&mut ctx, name, rect(x, 0., 400., 410.), |ui| {
                        let mut typing = false;
                        forms.draw(ui, &agent, 0, &request, &mut typing, &mut command);
                        bottom = ui.used().max.y;
                    });
                }
                ctx.end_frame();
                if let Some(cmd) = command {
                    sent.push(cmd);
                }
                bottom
            };
            frame(&[]);
            let bottom = frame(&[]);
            let x = if page % 2 == 0 { 150. } else { 570. };
            frame(&[Event::PointerMoved(vec2(x, bottom - 22.))]);
            frame(&[Event::PointerDown]);
            frame(&[Event::PointerUp]);
            assert_eq!(forms.drafts[&key].page, (page + 1).min(3));
            assert_eq!(sent.len(), usize::from(page >= 3));
        }
        let AgentCommand::Live {
            text: Some(text),
            id: Some(id),
            instance: Some(server),
            delivery: LiveDelivery::Auto,
            ..
        } = &sent[0]
        else {
            panic!()
        };
        assert_eq!((id.as_str(), server.as_str()), ("thread", "server"));
        let body: serde_json::Value = serde_json::from_str(text.lines().nth(1).unwrap()).unwrap();
        assert_eq!(body.as_array().unwrap().len(), 4);
        assert_eq!(body[3]["answer"], "<d>");
        assert_eq!(body[3]["questionItemId"], "d");
        assert!(!text.contains("<d>"));
    }
}
