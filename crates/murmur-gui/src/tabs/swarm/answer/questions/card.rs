//! Presentation only. Agent identity and answers stay with the shared form.
use super::*;

pub(super) fn question_core(
    agent: &AgentView,
    cores: &[(String, Vec2, SwarmOrchestratorState)],
) -> Option<Vec2> {
    let key = SwarmGraph::normalize_orch_key(&agent.node);
    let mut exact = Vec::new();
    let mut inferred = Vec::new();
    for (name, pos, core) in cores {
        if core.workspace_path.as_ref().is_some_and(|p| !agent.folder.is_empty() && p != &agent.folder) {
            continue;
        }
        if !agent.session_id.is_empty() && core.active_sessions.contains(&agent.session_id) {
            exact.push(*pos);
        } else if *name == key
            && !agent.node.trim().is_empty()
            && (agent.session_id.is_empty() || core.active_sessions.is_empty())
        {
            inferred.push(*pos);
        }
    }
    match (exact.as_slice(), inferred.as_slice()) {
        ([pos], _) | ([], [pos]) => Some(*pos),
        _ => None,
    }
}

pub(super) fn anchored(bounds: Rect, core: Option<Rect>, size: Vec2, obstacles: &[Rect], placed: &[Rect]) -> Rect {
    let size = size.min(bounds.size());
    let mut best = Rect::from_min_size(bounds.min, size);
    let mut cost = f32::INFINITY;
    let mut try_at = |center| {
        let r = Rect::from_center_size(center, size).clamp_inside(bounds);
        if placed.iter().any(|other| other.expand(5.).intersects(&r)) {
            return false;
        }
        let area = |other: &Rect| {
            let overlap = other.expand(6.).intersect(r);
            overlap.width().max(0.) * overlap.height().max(0.)
        };
        let penalty = obstacles.iter().map(area).sum::<f32>()
            + if core.is_some_and(|c| c.expand(16.).intersects(&r)) { size.x * size.y } else { 0. };
        if penalty < cost {
            best = r;
            cost = penalty;
        }
        penalty == 0.
    };
    if let Some(c) = core {
        let gap = (size + c.size()) * 0.5 + Vec2::splat(70.);
        for offset in [0., -1., 1.] {
            for side in [1., -1.] {
                if try_at(c.center() + vec2(side * gap.x, offset * gap.y)) {
                    return best;
                }
            }
            if offset == 0. {
                for side in [1., -1.] {
                    if try_at(c.center() + vec2(0., side * gap.y)) {
                        return best;
                    }
                }
            }
        }
    }
    // An unobserved or off-screen agent can still be answered.
    for i in 0..=placed.len() {
        if try_at(bounds.min + size * 0.5 + vec2(0., i as f32 * (size.y + 8.))) {
            break;
        }
    }
    best
}

impl Draft {
    pub(super) fn pulse(&mut self, ctx: &mut Context, expanded: bool) -> Option<f32> {
        let event = self.pulse.get_or_insert((self.page, expanded, ctx.time));
        if event.0 != self.page || event.1 != expanded {
            *event = (self.page, expanded, ctx.time);
        }
        let t = ((ctx.time - event.2) / 0.8) as f32;
        if ctx.theme.reduce_motion || !(0.0..1.).contains(&t) {
            return None;
        }
        ctx.request_repaint_after(Duration::from_millis(20));
        Some(t)
    }
}

pub(super) struct AskInk {
    brand: EndpointBrand,
    palette: [Color; 4],
    pub(super) accent: Color,
}

impl AskInk {
    pub(super) fn new(agent: &AgentView) -> Self {
        let (brand, base) = infer_orchestrator_brand(&agent.node);
        let accent = SEMANTIC_TEAL.lerp(base, 0.38).lerp(Color::WHITE, 0.24);
        Self {
            brand, accent,
            palette: brand_ink::active_palette(brand, SwarmPhase::ToolCalling, false)
                .unwrap_or([accent, SEMANTIC_TEAL, accent, SEMANTIC_TEAL]),
        }
    }

    pub(super) fn connect(&self, ui: &mut Ui, bounds: Rect, core: Option<Rect>, card: Rect, pulse: Option<f32>) {
        let mut p = ui.ctx.painter(ui.layer, bounds);
        brand_ink::frame(&mut p, card.shrink(1.), 14., self.palette, SEMANTIC_TEAL, false);
        if let Some(t) = pulse {
            brand_ink::draw_core_trace(&mut p, card.shrink(1.), 14., t, self.brand, self.accent);
        }
        let Some(c) = core.filter(|c| !c.expand(10.).intersects(&card)) else { return; };
        let radius = (42. * c.width() / CORE_SIZE.x).clamp(16., 56.);
        let (a, na) = rounded_rect_rim_port(c.center(), c.size(), radius, card.center());
        let (b, nb) = rounded_rect_rim_port(card.center(), card.size(), 15., c.center());
        let tangent = (b - a).length() * 0.4;
        let point = |t| cubic_bezier(a, a + na * tangent, b + nb * tangent, b, t);
        let color = |t| brand_ink::wire_tint(self.palette, t, SEMANTIC_TEAL);
        for i in 0..24 {
            let t = i as f32 / 24.;
            let start = point(t);
            let end = point(t + 1./24.);
            for (width, alpha) in [(10., 0.08), (5., 0.22), (2., 1.)] {
                p.line(start, end, width, color(t).alpha(alpha));
            }
        }
        for t in [Some(0.), Some(1.), pulse].into_iter().flatten() {
            let pin = Rect::from_center_size(point(t), Vec2::splat(8.));
            p.shadow(pin, Corner::Capsule, 8., color(t));
            p.fill(pin, Corner::Capsule, color(t));
            p.fill(pin.shrink(2.), Corner::Capsule, Color::WHITE);
        }
    }

    pub(super) fn emblem(&self, ui: &mut Ui, agent: &AgentView, brands: &BrandTextureAtlas, center: Vec2, radius: f32) {
        let tex = brands.image_for(&agent.node, "", None, None);
        let mono = (self.brand == EndpointBrand::Generic && tex.is_none()).then(|| {
            let first = agent.node.chars().next().unwrap_or('?').to_string();
            ui.layout_text(&first, &small(12.).weight(Weight::Bold))
        });
        draw_brand_emblem(&mut ui.painter(), center, radius, self.brand, tex, self.accent, mono.as_ref());
    }

    pub(super) fn progress(&self, ui: &mut Ui, page: usize, count: usize) {
        if count < 2 { return; }
        let track = ui.allocate(vec2(ui.available_width(), 3.));
        let mut p = ui.painter();
        let step = track.width() / count as f32;
        if step < 8. {
            p.fill(track, Corner::Capsule, BORDER_STRONG);
            p.fill(Rect::from_min_size(track.min, vec2(step * (page+1) as f32, 3.)), Corner::Capsule, self.accent);
            return;
        }
        for i in 0..count {
            let bar = Rect::from_min_size(track.min + vec2(i as f32 * step, 0.), vec2(step - 4., 3.));
            p.fill(bar, Corner::Capsule, if i <= page { self.palette[i % 4].lerp(self.accent, 0.38) } else { BORDER_STRONG });
        }
    }

    pub(super) fn badge(&self, ui: &mut Ui, agent: &AgentView, brands: &BrandTextureAtlas, form: &Request, page: usize) -> bool {
        let Request::Question { fields, .. } = form else { return false; };
        let response = ui.allocate_response(ui.max_rect.size(), Sense::Click);
        let r = response.rect;
        if response.hovered {
            ui.ctx.cursor = Cursor::Pointer;
            ui.painter().fill(r.shrink(2.), 13., self.accent.alpha(0.12));
        }
        self.emblem(ui, agent, brands, r.min + vec2(29.,32.), 17.);
        let count = fields.len().max(1);
        let ask = format!("QUESTION   {} / {}", (page+1).min(count), count);
        let title = ui.layout_text(&ask, &small(11.).weight(Weight::Bold));
        let name = truncate_chars(&agent.node, ((r.width()-85.) / 7.5) as usize);
        let who = ui.layout_text(&name, &small(14.).weight(Weight::Semibold));
        let mut p = ui.painter();
        let clip = p.clip;
        p.clip.max.x = p.clip.max.x.min(r.max.x - 24.);
        p.text(r.min + vec2(55., 13.), &title, self.accent);
        p.text(r.min + vec2(55., 30.), &who, TEXT_PRIMARY);
        p.clip = clip;
        let tip = vec2(r.max.x - 14., r.center().y);
        for dy in [-5., 5.] {
            p.line(tip + vec2(-5., dy), tip, 2., self.accent);
        }
        response.clicked
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_only_the_requesting_session_or_a_unique_quiet_core() {
        let mut agent = AgentView {
            node: "Codex · Murmur".into(),
            folder: "/project/Murmur".into(),
            session_id: "mine".into(),
            ..Default::default()
        };
        let key = SwarmGraph::normalize_orch_key(&agent.node);
        let core = |x, id: &str| {
            let info = SwarmOrchestratorState {
                workspace_path: Some("/project/Murmur".into()),
                active_sessions: if id.is_empty() { vec![] } else { vec![id.into()] },
                ..Default::default()
            };
            (key.clone(), vec2(x, 1.), info)
        };
        assert_eq!(question_core(&agent, &[core(0., "other")]), None);
        assert_eq!(question_core(&agent, &[core(1., "")]), Some(vec2(1., 1.)));
        let cores = [core(0., "other"), core(1., "mine")];
        assert_eq!(question_core(&agent, &cores), Some(vec2(1., 1.)));
        assert_eq!(question_core(&agent, &[core(1., "mine"), core(2., "mine")]), None);
        agent.folder = "/other/Murmur".into();
        assert_eq!(question_core(&agent, &cores), None);
    }

    #[test]
    fn fits_left_or_below_when_the_right_is_occupied() {
        let bounds = rect(0., 0., 800., 600.);
        let core = rect(510., 210., 180., 180.);
        let size = vec2(200., 64.);
        let left = anchored(bounds, Some(core), size, &[], &[]);
        assert_eq!(left.min.x, 240.);
        let next = anchored(bounds, Some(core), size, &[left], &[]);
        assert!(!next.intersects(&left) && !next.intersects(&core));
        assert_eq!(next, anchored(bounds, Some(core), size, &[], &[left]));
        let narrow = rect(8., 12., 320., 360.);
        assert_eq!(anchored(narrow, Some(core), vec2(388., 422.), &[], &[]), narrow);
        let orphan = anchored(narrow, None, size, &[], &[]);
        assert!(!anchored(narrow, None, size, &[], &[orphan]).intersects(&orphan));
    }

    #[test]
    fn pending_pulse_settles_and_respects_reduced_motion() {
        let mut ctx = Context::new();
        let mut draft = Draft::default();
        ctx.theme.reduce_motion = false;
        assert_eq!(draft.pulse(&mut ctx, false), Some(0.));
        ctx.time += 1.;
        assert_eq!(draft.pulse(&mut ctx, false), None);
        assert_eq!(draft.pulse(&mut ctx, true), Some(0.));
        ctx.time += 1.;
        draft.page += 1;
        assert_eq!(draft.pulse(&mut ctx, true), Some(0.));
        ctx.theme.reduce_motion = true;
        assert_eq!(draft.pulse(&mut ctx, false), None);
    }
}
