//! Stable action colors keyed to the source of each spark.
use super::*;

impl EndpointBrand {
    /// The seed belongs to the event or ember. The same source stays the same
    /// color through animation, including when the painter fades its opacity.
    pub(super) fn action_ink(self, base: Color, seed: u64, amount: f32) -> Color {
        let Some(primary) = self.vendor_color() else {
            return base;
        };
        let ink = match self {
            Self::Antigravity | Self::Gemini | Self::Model(BrandIconKey::Gemma) => {
                GOOGLE_WAVE_COLORS[(seed % GOOGLE_WAVE_COLORS.len() as u64) as usize]
            }
            // Black is the underlying glass. Lift the dark stroke to graphite
            // so it remains visible over the black Swarm canvas.
            Self::OpenAi if seed % 2 == 1 => Color::hex(0xA1A1A1),
            // Use a restrained tint of the primary for secondary embers.
            _ if seed % 2 == 1 => primary.lerp(self.highlight_color(primary), 0.42),
            _ => primary,
        };
        base.lerp(ink.alpha(base.a), amount.clamp(0.0, 1.0))
    }
}

impl SwarmGraph {
    pub(super) fn anchor_brand(&self, anchor: &SparkAnchor) -> EndpointBrand {
        match anchor {
            SparkAnchor::Core(key) => infer_orchestrator_brand(key).0,
            SparkAnchor::Pod(id) => self
                .pods
                .get(id)
                .map(|p| p.brand)
                .unwrap_or(EndpointBrand::Generic),
            // Cross-vendor children can belong to a different provider than the parent pod.
            SparkAnchor::Petal(id) => self
                .runs
                .get(id)
                .map(|r| {
                    self.pods
                        .get(&r.endpoint_id)
                        .filter(|pod| pod.node == r.node && pod.model == r.model)
                        .map(|pod| pod.brand)
                        .unwrap_or(r.brand)
                })
                .unwrap_or(EndpointBrand::Generic),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn google_waves_use_four_stable_colors_and_preserve_action_alpha() {
        let action = SparkKind::Mcp.accent_color().alpha(0.25);
        for brand in [EndpointBrand::Gemini, EndpointBrand::Antigravity] {
            for (seed, hue) in GOOGLE_WAVE_COLORS.into_iter().enumerate() {
                let ink = brand.action_ink(action, seed as u64, 1.0);
                assert_eq!(ink.to_hex(), hue.to_hex());
                assert_eq!(ink.a, action.a);
                assert_eq!(ink, brand.action_ink(action, seed as u64 + 4, 1.0));
            }
        }
    }

    #[test]
    fn monochrome_ink_keeps_contrast_and_low_blends_keep_status() {
        let brand = EndpointBrand::OpenAi;
        let action = SparkKind::VerifyFail.accent_color();
        let white = brand.action_ink(action, 0, 1.0);
        let graphite = brand.action_ink(action, 1, 1.0);
        assert_eq!(white, Color::WHITE);
        assert_eq!(graphite.r, graphite.g);
        assert!(graphite.luma() > 0.55 && graphite.luma() < white.luma());
        let tinted = brand.action_ink(action, 0, 0.18);
        assert!(tinted.r > tinted.g && tinted.r > tinted.b);
        assert_eq!(brand.action_ink(action, 0, -1.0), action);
        assert_eq!(EndpointBrand::Generic.action_ink(action, 23, 0.7), action);
    }

    #[test]
    fn nested_activity_uses_the_child_source_brand() {
        let mut graph = SwarmGraph::default();
        for (id, node, model, parent) in [
            ("one", "kimi", "k3", None),
            ("two", "nous", "deepseek/deepseek-v4", Some("one")),
        ] {
            let dispatch = serde_json::from_value(serde_json::json!({
                "kind": "dispatch", "ts_ms": 42, "request_id": id, "parent_request_id": parent,
                "orchestrator": "Codex", "node": node, "backend": "remote", "model": model,
                "asked_model": model,
            }))
            .unwrap();
            graph.ingest_event(&dispatch, None);
        }
        let pod = SparkAnchor::Pod(graph.runs["one"].endpoint_id.clone());
        assert_eq!(graph.anchor_brand(&pod), EndpointBrand::Kimi);
        assert_eq!(
            graph.anchor_brand(&SparkAnchor::Petal("two".into())),
            EndpointBrand::DeepSeek
        );
    }

    #[test]
    fn harness_identity_beats_project_names_and_unrelated_models() {
        let graph = SwarmGraph::default();
        for (name, brand) in [
            ("codex · claude-tools", EndpointBrand::OpenAi),
            ("agy · codex", EndpointBrand::Antigravity),
            ("google · openai", EndpointBrand::Gemini),
            ("hermes · gemini", EndpointBrand::Nous),
            ("thisbe · Claude", EndpointBrand::Generic),
        ] {
            assert_eq!(graph.anchor_brand(&SparkAnchor::Core(name.into())), brand);
        }
        assert_eq!(
            graph.anchor_brand(&SparkAnchor::Petal("gone".into())),
            EndpointBrand::Generic
        );
        for (node, model, brand) in [
            ("codex-cli", "gemini", EndpointBrand::OpenAi),
            ("hermes-acp", "deepseek", EndpointBrand::Nous),
            ("gemini-cli", "claude", EndpointBrand::Gemini),
            ("nous", "deepseek/deepseek-v4", EndpointBrand::DeepSeek),
            ("openrouter", "moonshotai/k3", EndpointBrand::Kimi),
            ("nous", "nous/deepseek/v4", EndpointBrand::DeepSeek),
            ("local", "Qwen3-Coder", EndpointBrand::LocalGpu),
            (
                "openrouter",
                "gemma-4",
                EndpointBrand::Model(BrandIconKey::Gemma),
            ),
        ] {
            assert_eq!(
                infer_endpoint_brand(node, model, BackendKind::Remote, None, None),
                brand
            );
        }
    }
}

/// Arc length on one quadrant, mirrored for the other three. Phase zero
/// starts at top center, clockwise. A straight edge and a corner have the
/// same speed in screen pixels, even on a wide worker card.
struct Rim {
    center: Vec2,
    flat: Vec2,
    r: f32,
    quarter: f32,
}

impl Rim {
    fn new(rect: Rect, radius: f32) -> Self {
        let half = rect.size() * 0.5;
        let r = radius.min(half.x.min(half.y));
        let flat = half - Vec2::splat(r);
        Self {
            center: rect.center(),
            flat,
            r,
            quarter: flat.x + flat.y + r * FRAC_PI_2,
        }
    }

    fn entry_turn(&self, entry: Vec2) -> f32 {
        let size = (self.flat + Vec2::splat(self.r)) * 2.0;
        let d = rounded_rect_rim_port(self.center, size, self.r, entry).0 - self.center;
        let x = d.x.abs();
        let y = d.y.abs();
        let arc = if x <= self.flat.x {
            x
        } else if y <= self.flat.y {
            self.quarter - y
        } else {
            self.flat.x + self.r * (x - self.flat.x).atan2(y - self.flat.y)
        };
        let q = arc / self.quarter;
        let half = if d.y > 0.0 { 2.0 - q } else { q };
        if d.x < 0.0 {
            1.0 - half * 0.25
        } else {
            half * 0.25
        }
    }

    fn point(&self, turn: f32) -> Vec2 {
        let phase = turn.rem_euclid(1.0) * 4.0;
        let q = phase % 2.0;
        let s = q.min(2.0 - q) * self.quarter;
        let (x, y) = if s <= self.flat.x {
            (s, self.flat.y + self.r)
        } else if s >= self.quarter - self.flat.y {
            (self.flat.x + self.r, self.quarter - s)
        } else {
            let (sin, cos) = ((s - self.flat.x) / self.r).sin_cos();
            (self.flat.x + self.r * sin, self.flat.y + self.r * cos)
        };
        self.center
            + vec2(
                if phase < 2.0 { x } else { -x },
                if phase < 1.0 || phase >= 3.0 { -y } else { y },
            )
    }
}

/// A persistent provider frame while work is in flight. Some adapters
/// announce a tool or dispatch, then publish no text until completion.
pub(super) fn active_palette(
    brand: EndpointBrand,
    phase: SwarmPhase,
    warning: bool,
) -> Option<[Color; 4]> {
    if phase.is_terminal() || warning {
        return None;
    }
    let primary = brand.vendor_color()?;
    let light = brand.highlight_color(primary);
    Some(match brand {
        EndpointBrand::Antigravity
        | EndpointBrand::Gemini
        | EndpointBrand::Model(BrandIconKey::Gemma) => GOOGLE_WAVE_COLORS,
        EndpointBrand::OpenAi => [
            Color::hex(0xF5F7FA),
            Color::hex(0x626D79),
            Color::hex(0xCBD4DF),
            Color::hex(0x7B8794),
        ],
        _ => [primary, light, primary, light],
    })
}

/// The glass carries the action, so even a monochrome frame leaves the
/// worker state visible. Keep the fill dark enough for secondary text.
pub(super) fn action_glass(
    brand: EndpointBrand,
    phase: SwarmPhase,
    action: Color,
    route: Color,
) -> Color {
    let hue = match phase {
        SwarmPhase::ToolCalling => action.lerp(SEMANTIC_BLUE, 0.74),
        SwarmPhase::Streaming => action.lerp(Color::hex(0x00B350), 0.68),
        SwarmPhase::Done => DOT_OK,
        SwarmPhase::Error => DOT_BAD,
        SwarmPhase::Prompting | SwarmPhase::Thinking => action,
    };
    let tint = if phase.is_terminal() {
        hue
    } else {
        // A local worker's assigned color is its identity.
        hue.lerp(route, if brand.vendor_color().is_none() { 0.62 } else { 0.12 })
    };
    brand.card_glass_tint(route).lerp(tint, 0.23)
}

pub(super) fn task_palette(brand: EndpointBrand, state: TaskOrbState) -> Option<[Color; 4]> {
    if state == TaskOrbState::Running {
        active_palette(brand, SwarmPhase::ToolCalling, false)
    } else {
        None
    }
}

pub(super) fn frame(
    p: &mut Painter<'_>,
    rect: Rect,
    radius: f32,
    palette: [Color; 4],
    action: Color,
    emphasis: bool,
) {
    let r = radius.min(rect.width().min(rect.height()) * 0.5);
    let size = rect.size();
    let width = (size.y * 0.022).clamp(1.7, 2.55) + if emphasis { 0.6 } else { 0.0 };
    let inner = rect.shrink(r);
    let corners = [
        inner.min,
        vec2(inner.max.x, inner.min.y),
        inner.max,
        vec2(inner.min.x, inner.max.y),
    ];
    let normals = [vec2(0., -1.), vec2(1., 0.), vec2(0., 1.), vec2(-1., 0.)];
    let colors = palette.map(|c| c.lerp(action, 0.12));
    for i in 0..4 {
        let j = (i + 1) % 4;
        let c = colors[i];
        let corner = corners[i];
        let start = PI + i as f32 * FRAC_PI_2;
        // Color the glass at all four corners without painting over the text.
        // On the rounder core a full corner diameter would wash out the center label.
        let spread = (1.9 * r).min(size.y * 0.29);
        let glow = Rect::from_center_size(corner, Vec2::splat(spread));
        p.shadow(
            glow,
            Corner::Capsule,
            size.y * 0.32,
            c.alpha(0.37 * spread / (1.9 * r).max(1.0)),
        );
        p.arc(
            corner,
            r,
            width,
            start,
            FRAC_PI_2,
            c.alpha(0.95),
            c.alpha(0.95),
        );
        let from = corner + normals[i] * r;
        let to = corners[j] + normals[i] * r;
        const N: usize = 10;
        for k in 0..N {
            let t = (k as f32 + 0.5) / N as f32;
            let mix = ((t - 0.28) / 0.44).clamp(0.0, 1.0);
            let col = c.lerp(colors[j], mix);
            let a = from.lerp(to, k as f32 / N as f32);
            let b = from.lerp(to, (k + 1) as f32 / N as f32);
            p.line(a, b, width, col.alpha(0.91));
        }
    }
}

/// Match the child rather than borrowing a single color from its parent.
pub(super) fn wire_tint(palette: [Color; 4], t: f32, action: Color) -> Color {
    let t = (t * 4.0 - 0.5).clamp(0.0, 3.0);
    let idx = t as usize;
    let blend = ((t.fract() - 0.25) * 2.0).clamp(0.0, 1.0);
    palette[idx]
        .lerp(palette[(idx + 1).min(3)], blend)
        .lerp(action, 0.18)
}

fn rim_palette(brand: EndpointBrand, base: Color) -> [Color; 4] {
    match brand {
        EndpointBrand::Antigravity
        | EndpointBrand::Gemini
        | EndpointBrand::Model(BrandIconKey::Gemma) => GOOGLE_WAVE_COLORS,
        EndpointBrand::OpenAi => [
            Color::WHITE,
            Color::hex(0x939DA8),
            Color::hex(0xE1E6EC),
            Color::hex(0x66727F),
        ],
        _ => {
            let ink = brand.vendor_color().unwrap_or(base);
            let light = brand.highlight_color(ink);
            [ink, light, light, ink]
        }
    }
}

/// One pair of counterbalanced tips. The four colors travel with the tips
/// rather than cross-fading the whole card through an average of the palette.
fn trace_rim(
    p: &mut Painter<'_>,
    rim: &Rim,
    turn: f32,
    light: f32,
    scale: f32,
    palette: [Color; 4],
) -> (Vec2, Vec2) {
    const SEGMENTS: usize = 24;
    const LENGTH: f32 = 0.355;
    let width = (3.1 * scale).clamp(2.15, 4.0);
    let opposite = |point: Vec2| rim.center * 2.0 - point;
    let mut prev = rim.point(turn - LENGTH);
    for step in 1..=SEGMENTS {
        let t = step as f32 / SEGMENTS as f32;
        let next = rim.point(turn - LENGTH * (1.0 - t));
        let strength = (1.0 - (1.0 - t).powi(3)) * light;
        let blend = ((t - 0.38) / 0.14).clamp(0.0, 1.0);
        let w = width * (0.55 + 0.45 * t);
        for (from, to, i) in [(prev, next, 0), (opposite(prev), opposite(next), 2)] {
            let ink = palette[i + 1].lerp(palette[i], blend);
            p.line(from, to, w * 2.65, ink.alpha(0.22 * strength));
            p.line(from, to, w, ink.alpha(0.98 * strength));
        }
        prev = next;
    }
    for (point, ink) in [(prev, palette[0]), (opposite(prev), palette[2])] {
        let tip = Rect::from_center_size(point, Vec2::splat(width * 1.85));
        p.shadow(tip, Corner::Capsule, width * 3.2, ink.alpha(0.85 * light));
        p.fill(tip, Corner::Capsule, ink.alpha(light));
        p.fill(
            tip.shrink(width * 0.49),
            Corner::Capsule,
            ink.lerp(Color::WHITE, 0.74).alpha(light),
        );
    }
    (prev, opposite(prev))
}

/// A new dispatch or tool pulse drives the orchestrator border once. This
/// shares the pulse clock and cannot keep an idle core moving.
pub(super) fn draw_core_trace(
    p: &mut Painter<'_>,
    rect: Rect,
    radius: f32,
    t: f32,
    brand: EndpointBrand,
    base: Color,
) {
    let light = (1.0 - t * t).clamp(0.0, 1.0);
    let rim = Rim::new(rect, radius);
    trace_rim(
        p,
        &rim,
        t * 0.50,
        light,
        rect.height() / 190.0,
        rim_palette(brand, base),
    );
}

/// Distance still to travel, in turns. No clock or estimated TPS can start a sweep.
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct OutputSweep {
    turns: f32,
    pending: f32,
    rate_gain: f32,
}

impl OutputSweep {
    pub(super) fn push(&mut self, bytes: usize) {
        if bytes > 0 {
            // Keep the first few characters perceptible, but bound catch-up after a large paste.
            self.pending = (self.pending + bytes as f32 / 340.0).clamp(0.095, 0.24);
        }
    }

    pub(super) fn stop(&mut self) {
        self.pending = 0.0;
        self.rate_gain = 0.0;
    }

    pub(super) fn tick(&mut self, dt: f32, tps: f64) -> bool {
        if !self.active() {
            return false;
        }
        // Smooth rate changes over ~110 ms. Only the distance queued by
        // actual output can move the tips, regardless of the reported rate.
        let rate = if tps.is_finite() { tps.clamp(0.0, 240.0) as f32 } else { 0.0 };
        let target = rate / (rate + 55.0);
        self.rate_gain += (target - self.rate_gain) * (1.0 - (-9.0 * dt).exp());
        let travel = dt * (1.0 + 2.6 * self.rate_gain);
        let step = (self.pending * (1.0 - (-7.0 * travel).exp())).min(travel * 0.48);
        self.turns = (self.turns + step).fract();
        self.pending -= step;
        if self.pending < 0.001 {
            self.stop();
        }
        true
    }

    pub(super) fn active(self) -> bool {
        self.pending > 0.0
    }

    pub(super) fn phase(self) -> f32 {
        self.turns
    }

    /// Trace the rounded rim from the real cable entry. A much softer curve
    /// inside the glass meets it at the head and stays behind all typography.
    pub(super) fn draw(
        self,
        p: &mut Painter<'_>,
        rect: Rect,
        radius: f32,
        entry: Vec2,
        brand: EndpointBrand,
        base: Color,
    ) {
        if !self.active() {
            return;
        }
        let center = rect.center();
        let rim = Rim::new(rect, radius);
        let intensity = (self.pending / 0.012).min(1.0);
        let scale = (rect.height() / 120.0).clamp(0.55, 1.65);
        let palette = rim_palette(brand, base);
        let (head, tail) = trace_rim(
            p,
            &rim,
            rim.entry_turn(entry) + self.turns,
            intensity,
            scale,
            palette,
        );
        let mut prev = head;
        for i in 1..=16 {
            let t = i as f32 / 16.0;
            let next = cubic_bezier(
                head,
                center + vec2(0.0, -rect.height() * 0.47),
                center + vec2(0.0, rect.height() * 0.47),
                tail,
                t,
            );
            let ink = palette[0].lerp(palette[2], t);
            let fade = intensity * (1.0 - t);
            let width = (t * PI).sin() * scale;
            p.line(prev, next, 13.0 * width + 0.5, ink.alpha(0.052 * fade));
            p.line(prev, next, 2.2 * width + 0.5, ink.alpha(0.13 * fade));
            prev = next;
        }
    }
}

#[test]
fn output_motion_is_bounded_and_settles_after_each_burst() {
    let mut small = OutputSweep::default();
    small.push(0);
    assert!(!small.tick(0.016, 100.0));
    small.push(6);
    let mut large = OutputSweep::default();
    large.push(usize::MAX);
    for _ in 0..60 {
        small.tick(1.0 / 60.0, 0.0);
        large.tick(1.0 / 60.0, 0.0);
    }
    assert!(small.phase() > 0.0 && small.phase() < large.phase());
    assert!(large.phase() <= 0.241);
    assert!(!small.active() && !large.active());
    let stopped = large.phase();
    assert!(!large.tick(0.5, 100.0));
    assert_eq!(large.phase(), stopped);
}

#[test]
fn output_rate_is_smoothed_clamped_and_cannot_restart_motion() {
    let distance = |rate| {
        let mut sweep = OutputSweep::default();
        sweep.push(400);
        for _ in 0..8 {
            sweep.tick(1.0 / 60.0, rate);
        }
        sweep.phase()
    };
    assert_eq!(distance(f64::NAN), distance(0.0));
    assert_eq!(distance(-5.0), distance(0.0));
    assert!(distance(10.0) < distance(50.0));
    assert!(distance(50.0) < distance(240.0));
    assert_eq!(distance(240.0), distance(f64::MAX));

    let mut sweep = OutputSweep::default();
    sweep.push(400);
    sweep.tick(0.016, 240.0);
    let first = sweep.phase();
    sweep.tick(0.016, 240.0);
    assert!(sweep.phase() - first > first);
    sweep.stop();
    assert!(!sweep.tick(0.016, 240.0));
}

#[test]
fn worker_motion_uses_its_reported_or_measured_rate_until_a_tool_call() {
    let mut canvas = SwarmCanvasState::default();
    for (id, rate) in [("estimated", 0.0), ("reported", 50.0), ("fast", 180.0)] {
        let dispatch = serde_json::from_value(serde_json::json!({
            "kind": "dispatch", "ts_ms": 100, "request_id": id, "orchestrator": "Codex",
            "node": "kimi", "backend": "remote", "model": "k3", "asked_model": "k3",
            "stream": true,
        })).unwrap();
        canvas.live_graph.ingest_event(&dispatch, None);
        for ts_ms in [110, 310] {
            canvas.live_graph.ingest_event(&SwarmEvent::Token {
                ts_ms, request_id: id.into(), correlation_id: None, node: "kimi".into(),
                model: "k3".into(), token_kind: SwarmTokenKind::Output,
                text: "x".repeat(36), decode_tps: rate,
            }, None);
        }
    }
    // 36 bytes in 200 ms at 3.6 bytes/token = 50 tokens/s.
    canvas.tick(0.04, None);
    let graph = &mut canvas.live_graph;
    let distance = |id: &str| graph.wire_anims[id].sweep.phase();
    assert!(distance("estimated") > 0.0);
    assert!((distance("estimated") - distance("reported")).abs() < 0.0001);
    assert!(distance("reported") < distance("fast"));
    graph.ingest_event(&SwarmEvent::Token {
        ts_ms: 400, request_id: "fast".into(), correlation_id: None,
        node: "kimi".into(), model: "k3".into(), token_kind: SwarmTokenKind::ToolCall,
        text: "shell".into(), decode_tps: 180.0,
    }, None);
    assert!(!graph.wire_anims["fast"].sweep.active());
    assert!(graph.wire_anims["reported"].sweep.active());
}

#[test]
fn glass_retains_blue_commands_green_output_and_distinct_terminal_states() {
    for brand in [
        EndpointBrand::OpenAi, EndpointBrand::Antigravity, EndpointBrand::Anthropic,
        EndpointBrand::DeepSeek, EndpointBrand::Kimi, EndpointBrand::Nous,
    ] {
        let route = brand.vendor_color().unwrap();
        let cmd = action_glass(brand, SwarmPhase::ToolCalling, SEMANTIC_TEAL, route);
        let output = action_glass(brand, SwarmPhase::Streaming, DOT_OK, route);
        let done = action_glass(brand, SwarmPhase::Done, DOT_OK, route);
        let error = action_glass(brand, SwarmPhase::Error, DOT_BAD, route);
        assert!(cmd.b > cmd.g && cmd.b > cmd.r, "{brand:?}");
        assert!(output.g > output.b && output.g > output.r, "{brand:?}");
        assert!(done.g > done.r && done.g > done.b, "{brand:?}");
        assert!(error.r > error.g && error.r > error.b, "{brand:?}");
        for glass in [cmd, output, done, error] {
            assert!(glass.luma() < 0.32, "{brand:?}");
        }
    }
}

#[test]
fn opposite_tips_follow_the_actual_port_at_every_zoom() {
    for zoom in [0.4, 0.68, 1.0, 1.65] {
        for (size, r) in [(POD_SIZE, 16.0), (PETAL_SIZE, 13.0), (CORE_SIZE, 42.0)] {
            let rect = Rect::from_center_size(vec2(567., 432.), size * zoom);
            let radius = (r * zoom).max(8.0);
            let rim = Rim::new(rect, radius);
            for step in 0..144 {
                let (sin, cos) = (TAU * step as f32 / 144.0).sin_cos();
                let port = rect.center() + vec2(cos, sin) * 230.;
                let start = rim.entry_turn(port);
                let edge = rounded_rect_rim_port(rect.center(), rect.size(), radius, port).0;
                assert!((rim.point(start) - edge).length() < 0.1);
                assert!((rim.point(start + 0.5) + edge - rect.center() * 2.).length() < 0.1);
                let ds = (rim.point(start + 0.001) - rim.point(start)).length();
                assert!((ds - rim.quarter * 0.004).abs() < 0.012);
            }
        }
    }
}

#[test]
fn trails_keep_four_google_hues_and_local_hardware_colors() {
    let action = Color::hex(0x00B785);
    for brand in [EndpointBrand::Gemini, EndpointBrand::Antigravity] {
        assert_eq!(rim_palette(brand, action), GOOGLE_WAVE_COLORS);
    }
    assert_eq!(rim_palette(EndpointBrand::LocalGpu, action)[0], action);
    let mono = rim_palette(EndpointBrand::OpenAi, action);
    assert_eq!(mono[0], Color::WHITE);
    assert!(mono[0].luma() - mono[3].luma() > 0.35);
}

#[test]
fn full_brand_frame_survives_tool_waits_then_yields_to_status() {
    use SwarmPhase::*;
    for phase in [Prompting, Thinking, Streaming, ToolCalling] {
        for brand in [EndpointBrand::Antigravity, EndpointBrand::Gemini] {
            let ink = active_palette(brand, phase, false).unwrap();
            assert_eq!(ink, GOOGLE_WAVE_COLORS);
            for (i, hue) in ink.into_iter().enumerate() {
                let tint = wire_tint(ink, (i as f32 + 0.5) / 4.0, DOT_OK);
                assert_eq!(tint, hue.lerp(DOT_OK, 0.18));
            }
        }
        for brand in [
            EndpointBrand::OpenAi,
            EndpointBrand::Kimi,
            EndpointBrand::Anthropic,
            EndpointBrand::DeepSeek,
            EndpointBrand::Nous,
            EndpointBrand::Copilot,
            EndpointBrand::Mistral,
        ] {
            let ink = active_palette(brand, phase, false).unwrap();
            assert_ne!(ink[0], ink[1]);
            assert_ne!(ink[2], ink[3]);
            assert_eq!(active_palette(brand, phase, true), None);
        }
        assert_eq!(active_palette(EndpointBrand::LocalGpu, phase, false), None);
    }
    for phase in [Done, Error] {
        assert_eq!(active_palette(EndpointBrand::Gemini, phase, false), None);
    }
}
