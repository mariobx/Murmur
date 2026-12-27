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

/// Distance still to travel, in turns. No clock or estimated TPS can start a sweep.
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct OutputSweep {
    turns: f32,
    pending: f32,
}

impl OutputSweep {
    pub(super) fn push(&mut self, bytes: usize) {
        if bytes > 0 {
            // Keep the first few characters perceptible, but bound catch-up after a large paste.
            self.pending = (self.pending + bytes as f32 / 480.0).clamp(0.024, 0.24);
        }
    }

    pub(super) fn tick(&mut self, dt: f32) -> bool {
        if self.pending == 0.0 {
            return false;
        }
        let step = (self.pending * (1.0 - (-7.0 * dt).exp())).min(dt * 0.48);
        self.turns = (self.turns + step).fract();
        self.pending -= step;
        if self.pending < 0.001 {
            self.pending = 0.0;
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
        let d = entry - center;
        let angle = d.y.atan2(d.x) + self.turns * TAU;
        let intensity = (self.pending / 0.036).min(1.0);
        let scale = (rect.height() / 120.0).clamp(0.55, 1.65);
        let hue = |turn: f32| {
            let pos = turn.rem_euclid(1.0) * 4.0;
            let band = pos as u64;
            let at = |idx: u64| {
                if brand.vendor_color().is_none() {
                    base.lerp(Color::WHITE, if idx.is_multiple_of(2) { 0.6 } else { 0.18 })
                } else {
                    brand.action_ink(base, idx, 0.82)
                }
            };
            at(band).lerp(at(band + 1), pos.fract())
        };
        let rim = |a: f32| {
            let (sin, cos) = a.sin_cos();
            rounded_rect_rim_port(center, rect.size(), radius, center + vec2(cos, sin)).0
        };
        let mut prev = rim(angle - 1.45);
        for i in 1..=22 {
            let t = i as f32 / 22.0;
            let next = rim(angle - 1.45 + t * 1.60);
            let col = hue(self.turns - (1.0 - t) * 0.25);
            let alpha = (t * t * 1.4).min((1.0 - t) * 10.0) * intensity;
            p.line(prev, next, 6.0 * scale, col.alpha(0.20 * alpha));
            p.line(prev, next, 2.1 * scale, col.alpha(0.92 * alpha));
            prev = next;
        }
        let head = rim(angle);
        let tail = rim(angle + PI * 0.85);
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
            let ink = hue(self.turns + t * 0.35);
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
    assert!(!small.tick(0.016));
    small.push(6);
    let mut large = OutputSweep::default();
    large.push(usize::MAX);
    for _ in 0..60 {
        small.tick(1.0 / 60.0);
        large.tick(1.0 / 60.0);
    }
    assert!(small.phase() > 0.0 && small.phase() < large.phase());
    assert!(large.phase() <= 0.241);
    assert!(!small.active() && !large.active());
    let stopped = large.phase();
    assert!(!large.tick(0.5));
    assert_eq!(large.phase(), stopped);
}
