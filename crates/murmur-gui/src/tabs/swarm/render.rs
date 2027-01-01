#![forbid(unsafe_code)]

use super::*;
use crate::theme::glass_label;

pub(super) fn draw_oled_dot_grid(
    p: &mut Painter<'_>,
    area: Rect,
    viewport_center: Vec2,
    camera: SwarmCamera,
    accent: AccentPreset,
    has_active: bool,
    time: f32,
) {
    let corner = Corner::Radius(16.0);
    p.fill(area, corner, BG_BLACK);
    p.stroke(area, corner, 1.0, BORDER);

    let base_spacing = 36.0_f32;
    let screen_step = base_spacing * camera.zoom;
    if screen_step >= 12.0 {
        let dot_alpha = ((screen_step - 12.0) / 22.0).clamp(0.0, 1.0) * SWARM_DOT_GRID.a;
        let dot_col = Color::white(dot_alpha);
        let dot_size = (1.7 * camera.zoom.sqrt()).clamp(1.2, 2.4);

        let top_left_w = camera.screen_to_world(area.min, viewport_center);
        let bot_right_w = camera.screen_to_world(area.max, viewport_center);

        let start_gx = (top_left_w.x / base_spacing).floor() as i32;
        let end_gx = (bot_right_w.x / base_spacing).ceil() as i32;
        let start_gy = (top_left_w.y / base_spacing).floor() as i32;
        let end_gy = (bot_right_w.y / base_spacing).ceil() as i32;

        let count_x = (end_gx - start_gx).max(0);
        let count_y = (end_gy - start_gy).max(0);
        let stride = if count_x * count_y > 1800 { 2 } else { 1 };

        let mut gy = start_gy;
        while gy <= end_gy {
            let wy = gy as f32 * base_spacing;
            let sy = viewport_center.y + (wy - camera.pan.y) * camera.zoom;
            if sy >= area.min.y + 4.0 && sy <= area.max.y - 4.0 {
                let mut gx = start_gx;
                while gx <= end_gx {
                    let wx = gx as f32 * base_spacing;
                    let sx = viewport_center.x + (wx - camera.pan.x) * camera.zoom;
                    if sx >= area.min.x + 4.0 && sx <= area.max.x - 4.0 {
                        p.fill(
                            Rect::from_center_size(vec2(sx, sy), Vec2::splat(dot_size)),
                            Corner::Capsule,
                            dot_col,
                        );
                    }
                    gx += stride;
                }
            }
            gy += stride;
        }
    }

    let core_screen = camera.world_to_screen(Vec2::ZERO, viewport_center);
    let breathe = if has_active { 0.5 + 0.5 * (time * 1.4).sin() } else { 0.0 };
    let aura_r = (140.0 + breathe * 18.0) * camera.zoom;
    let aura_col = if has_active {
        phase_primary_color(SwarmPhase::Streaming, accent)
            .lerp(accent.accent_color(), 0.45)
            .alpha(0.11 + breathe * 0.04)
    } else if accent.is_monochrome() {
        Color::white(0.055 + breathe * 0.02)
    } else {
        accent.accent_color().alpha(0.08 + breathe * 0.03)
    };
    p.shadow(
        Rect::from_center_size(core_screen, Vec2::splat(aura_r)),
        Corner::Capsule,
        92.0 * camera.zoom.clamp(0.5, 1.5),
        aura_col,
    );
}

// ---------------------------------------------------------------------------
// Pass 2: Braided Bi-Directional Conduits, Traveling Beams & Spark Tethers
// ---------------------------------------------------------------------------

/// Match the endpoint and its route, keeping terminal status and hardware colors legible.
fn route_ink(brand: EndpointBrand, seed: u64, phase: SwarmPhase, node: Color, action: Color) -> Color {
    match phase {
        SwarmPhase::Error => brand.action_ink(DOT_BAD, seed, 0.15),
        SwarmPhase::Done => brand.action_ink(DOT_OK, seed, 0.18),
        _ if brand == EndpointBrand::OpenAi => {
            brand.action_ink(action.lerp(Color::hex(0x10B987), 0.65), seed, 0.23)
        }
        _ => {
            let amount = if brand.vendor_color().is_some() { 0.25 } else { 0.78 };
            brand.action_ink(action.lerp(node, amount), seed, 0.40)
        }
    }
}

pub(super) fn draw_all_conduits(
    p: &mut Painter<'_>,
    wires: &[ComputedWireGeom],
    anims: &HashMap<String, WireAnimState>,
    zoom: f32,
    accent: AccentPreset,
    time: f32,
) {
    for w in wires {
        if w.alpha <= 0.02 {
            continue;
        }
        let anim = anims.get(&w.request_id);
        let travel_t = anim.map(|a| a.travel_t).unwrap_or(1.0).clamp(0.0, 1.0);
        let end_t = ease_out_cubic(travel_t).clamp(0.02, 1.0);
        let is_deploying = travel_t < 0.995;
        let flash = anim.map(|a| a.flash_t).unwrap_or(0.0);
        let flash_err = anim.is_some_and(|a| a.flash_is_error);

        let phase_col = phase_primary_color(w.phase, accent);
        let base_col = route_ink(w.brand, w.palette_seed, w.phase, w.node_color, phase_col);
        let wire_col = if w.phase.is_terminal() && flash > 0.01 {
            let target = if flash_err { DOT_BAD } else { DOT_OK };
            base_col.lerp(target, (flash * 0.80).clamp(0.0, 1.0))
        } else {
            base_col
        };

        let emphasis = if w.is_selected {
            1.35
        } else if w.is_hovered {
            1.18
        } else if w.phase.is_terminal() {
            0.55
        } else {
            1.0
        };

        let strands = if !w.is_ring2 && w.thread_count >= 2 {
            w.thread_count.min(5)
        } else {
            1
        };

        let chord = w.p3_screen - w.p0_screen;
        let chord_dir = chord.normalized();
        let perp = vec2(-chord_dir.y, chord_dir.x);
        let braid_spread = (15.0 * zoom.clamp(0.55, 1.35)).max(8.0);

        let progress = anim.map_or(0.0, |a| a.sweep.phase()) * TAU;
        let strand_controls = |s: usize| -> (Vec2, Vec2) {
            if strands <= 1 {
                return (w.p1_screen, w.p2_screen);
            }
            let rel = s as f32 - (strands as f32 - 1.0) * 0.5;
            let weave = (progress + s as f32 * 1.15).sin() * 2.2 * zoom.clamp(0.6, 1.2);
            let p1 = w.p1_screen + perp * (rel * braid_spread + weave);
            let p2 = w.p2_screen + perp * (rel * braid_spread * 0.88 - weave * 0.7);
            (p1, p2)
        };

        let thickness_scale = if w.is_ring2 { 0.82 } else { 1.0 } * zoom.clamp(0.55, 1.5);
        let strand_width_mul = if strands >= 2 { 0.78 } else { 1.0 };
        let glow_w = 8.4 * thickness_scale * emphasis * strand_width_mul;
        let core_w = 2.25 * thickness_scale * emphasis * strand_width_mul;
        let filament_w = 0.92 * thickness_scale;

        let glow_alpha =
            ((if strands >= 2 { 0.12 } else { 0.16 }) * emphasis + flash * 0.22) * w.alpha;
        let core_alpha = (0.62 * emphasis + flash * 0.28).clamp(0.0, 0.96) * w.alpha;
        let fil_alpha = (0.44 * emphasis + flash * 0.34).clamp(0.0, 0.92) * w.alpha;

        for s in 0..strands {
            let (p1_s, p2_s) = strand_controls(s);
            let mut pts = [Vec2::ZERO; BEZIER_SEGMENTS + 1];
            for (i, slot) in pts.iter_mut().enumerate() {
                let t = (i as f32 / BEZIER_SEGMENTS as f32) * end_t;
                *slot = cubic_bezier(w.p0_screen, p1_s, p2_s, w.p3_screen, t);
            }

            let strand_col = if s > 0 && w.brand.vendor_color().is_some() {
                let amount = if w.phase.is_terminal() { 0.10 } else { 0.46 };
                w.brand.action_ink(wire_col, w.palette_seed.wrapping_add(s as u64), amount)
            } else if strands >= 2 {
                match s % 4 {
                    0 => wire_col,
                    1 => wire_col.lerp(Color::WHITE, 0.22),
                    2 => wire_col.lerp(SEMANTIC_TEAL, 0.24),
                    _ => wire_col.lerp(SEMANTIC_PURPLE, 0.22),
                }
            } else {
                wire_col
            };

            let palette = brand_ink::active_palette(w.brand, w.phase, false);
            let tint = |idx:usize| palette.map_or(strand_col, |ink| {
                brand_ink::wire_tint(ink, (idx as f32 + 0.5) / BEZIER_SEGMENTS as f32, strand_col)
            });
            for (idx, seg) in pts.windows(2).enumerate() {
                p.line(seg[0], seg[1], glow_w, tint(idx).alpha(glow_alpha));
            }

            let wave_speed = 3.6 + (s as f32) * 0.55;
            for (idx, seg) in pts.windows(2).enumerate() {
                let seg_t = idx as f32 / BEZIER_SEGMENTS as f32;
                let shimmer = if w.phase == SwarmPhase::Thinking {
                    0.72 + 0.38
                        * ((seg_t * 10.5 - progress * wave_speed + s as f32 * 1.4).sin() * 0.5 + 0.5)
                } else if strands >= 2 && !w.phase.is_terminal() {
                    0.78 + 0.28
                        * ((seg_t * 9.0 - progress * (wave_speed + 1.2) + s as f32 * 1.7).sin() * 0.5
                            + 0.5)
                } else {
                    1.0
                };
                p.line(
                    seg[0],
                    seg[1],
                    if palette.is_some() { core_w.max(1.85) } else { core_w },
                    tint(idx).alpha((core_alpha * shimmer).clamp(0.0, 0.98)),
                );
            }

            for (idx, seg) in pts.windows(2).enumerate() {
                p.line(
                    seg[0],
                    seg[1],
                    filament_w,
                    tint(idx).lerp(Color::WHITE, if palette.is_some() { 0.12 } else { 0.58 }).alpha(fil_alpha),
                );
            }
        }

        if is_deploying {
            let (p1_0, p2_0) = strand_controls(0);
            let tip = cubic_bezier(w.p0_screen, p1_0, p2_0, w.p3_screen, end_t);
            let spark_r = (7.2 * thickness_scale).clamp(3.6, 13.0);
            p.shadow(
                Rect::from_center_size(tip, Vec2::splat(spark_r * 2.6)),
                Corner::Capsule,
                spark_r * 3.0,
                wire_col.alpha(0.88 * w.alpha),
            );
            p.fill(
                Rect::from_center_size(tip, Vec2::splat(spark_r * 1.45)),
                Corner::Capsule,
                wire_col.lerp(Color::WHITE, 0.82).alpha(0.98 * w.alpha),
            );
        }

        // Return a pulse along the actual wire on completion or a retry dispatch.
        let retry = is_deploying && anim.is_some_and(|a| a.retry);
        if retry || (w.phase.is_terminal() && flash > 0.01) {
            let t = if retry { 1.0 - travel_t } else { flash };
            let at = cubic_bezier(w.p0_screen, w.p1_screen, w.p2_screen, w.p3_screen, t);
            let tint = if retry { SEMANTIC_AMBER } else if flash_err { DOT_BAD } else { DOT_OK };
            let color = w.brand.action_ink(tint, w.palette_seed, 0.18);
            let dot = Rect::from_center_size(at, Vec2::splat(7.0 * thickness_scale));
            p.shadow(dot, Corner::Capsule, 12.0 * thickness_scale, color.alpha(0.85 * w.alpha));
            p.fill(dot, Corner::Capsule, color.lerp(Color::WHITE, 0.25).alpha(w.alpha));
        }

        let port_r = (6.8 * thickness_scale * if strands >= 2 { 1.15 } else { 1.0 }).clamp(3.2, 13.0);
        let port_glow = wire_col.alpha((0.60 + flash * 0.34).min(0.96) * w.alpha);
        let draw_port = |p: &mut Painter<'_>, endpoint: Vec2| {
            p.shadow(
                Rect::from_center_size(endpoint, Vec2::splat(port_r * 2.1)),
                Corner::Capsule,
                port_r * 2.6,
                port_glow,
            );
            p.fill(
                Rect::from_center_size(endpoint, Vec2::splat(port_r * 0.95)),
                Corner::Capsule,
                wire_col.lerp(Color::WHITE, 0.68).alpha(0.88 * w.alpha),
            );
        };
        draw_port(p, w.p0_screen);
        if end_t >= 0.92 {
            draw_port(p, w.p3_screen);
        }

        if !is_deploying
            && let Some(anim) = anim
        {
            const TRAIL_SEGS: usize = 6;
            for pt in &anim.particles {
                let (p1_s, p2_s) = strand_controls((pt.strand as usize) % strands);
                let pos = cubic_bezier(w.p0_screen, p1_s, p2_s, w.p3_screen, pt.t);
                let edge_fade = (pt.t.min(1.0 - pt.t) * 9.0).clamp(0.18, 1.0) * w.alpha;
                let pulse = 1.0 + 0.14 * (time * 6.5 + pt.phase_offset).sin();
                let pr = pt.size * pulse * zoom.clamp(0.74, 1.45);

                let action = if w.phase.is_terminal() {
                    base_col
                } else if pt.dir < 0.0 {
                    if w.phase == SwarmPhase::Thinking {
                        SWARM_THINK_INK.lerp(Color::WHITE, 0.30)
                    } else {
                        DOT_OK.lerp(Color::WHITE, 0.38)
                    }
                } else {
                    phase_col.lerp(w.node_color, 0.32)
                };
                // The oscillator offset is fixed at birth, unlike position or the
                // particle's index in the shrinking list. Its trail keeps the same hue.
                let seed = w.palette_seed.wrapping_add((pt.phase_offset * 10.0).round() as u64);
                let amount = if w.phase.is_terminal() {
                    0.06
                } else if seed.is_multiple_of(3) {
                    0.14
                } else {
                    1.0
                };
                let p_col = w.brand.action_ink(action, seed, amount);

                let tail_span = (0.048 + pt.speed * 0.036).clamp(0.06, 0.23);
                let mut prev = pos;
                for seg_idx in 1..=TRAIL_SEGS {
                    let frac_back = seg_idx as f32 / TRAIL_SEGS as f32;
                    let fade = (1.0 - frac_back).powf(1.55);
                    let sample_t = (pt.t - pt.dir * tail_span * frac_back).clamp(0.0, 1.0);
                    let next = cubic_bezier(w.p0_screen, p1_s, p2_s, w.p3_screen, sample_t);
                    p.line(
                        prev,
                        next,
                        pr * (0.45 + fade * 1.25),
                        p_col.alpha(0.28 * fade * edge_fade),
                    );
                    p.line(
                        prev,
                        next,
                        pr * (0.20 + fade * 0.68),
                        p_col
                            .lerp(Color::WHITE, 0.09 * fade)
                            .alpha(0.94 * fade * edge_fade),
                    );
                    prev = next;
                }

                p.shadow(
                    Rect::from_center_size(pos, Vec2::splat(pr * 2.2)),
                    Corner::Capsule,
                    pr * 2.8,
                    p_col.alpha(0.68 * edge_fade),
                );
                p.fill(
                    Rect::from_center_size(pos, Vec2::splat(pr * 1.45)),
                    Corner::Capsule,
                    p_col.lerp(Color::WHITE, 0.18).alpha(0.98 * edge_fade),
                );
            }
        }
    }
}

pub(super) const SPARK_MIN_ZOOM: f32 = 0.36;

pub(super) fn draw_spark_tethers(
    p: &mut Painter<'_>,
    graph: &SwarmGraph,
    camera: SwarmCamera,
    viewport_center: Vec2,
) {
    let z = camera.zoom;
    if z < SPARK_MIN_ZOOM {
        return;
    }
    for sp in graph.ordered_sparks() {
        if !graph.spark_anchor_alive(&sp.anchor) {
            continue;
        }
        let alpha = (ease_out_cubic(sp.spawn_t) * sp.fade_t).clamp(0.0, 1.0);
        if alpha <= 0.04 {
            continue;
        }
        let anchor_c = graph.spark_anchor_pos(&sp.anchor);
        let anchor_s = graph.spark_anchor_size(&sp.anchor);
        let anchor_r = match &sp.anchor {
            SparkAnchor::Core(_) => CORE_SIZE.x * 0.5,
            SparkAnchor::Pod(_) => 14.0,
            SparkAnchor::Petal(_) => 11.0,
        };
        let (raw_a, n0) = rounded_rect_rim_port(anchor_c, anchor_s, anchor_r, sp.pos);
        let (raw_s, n1) =
            rounded_rect_rim_port(sp.pos, SPARK_SIZE, SPARK_SIZE.y * 0.5, anchor_c);
        let ray = (sp.pos - anchor_c).normalized();
        let a_port_w = raw_a - ray * 1.5;
        let s_port_w = raw_s + ray * 1.5;

        let p0 = camera.world_to_screen(a_port_w, viewport_center);
        let p3 = camera.world_to_screen(s_port_w, viewport_center);
        let span = (p3 - p0).length();
        let ctrl_len = (span * 0.35).clamp(8.0, 36.0);
        let p1 = p0 + n0 * ctrl_len;
        let p2 = p3 + n1 * ctrl_len;

        let hot = (1.0 - sp.cooldown_elapsed / 1.4).clamp(0.0, 1.0);
        let brand = graph.anchor_brand(&sp.anchor);
        let pin = sp.kind.ink(brand, sp.order_idx, 1.0);
        let ink = sp.kind.label_ink(brand);
        let mut prev = p0;
        for i in 1..=12 {
            let t = i as f32 / 12.0;
            let mut next = cubic_bezier(p0, p1, p2, p3, t);
            if sp.kind == SparkKind::Mcp && i < 12 {
                // A short electrical discharge, tapered to both contact points.
                let zig = (t * 28.0 + hot * 19.0).sin() * (PI * t).sin();
                next += vec2(-ray.y, ray.x) * (zig * hot * 5.5 * z);
            }
            // Fade from the owning agent's rim color to the action at the pill.
            let col = ink.lerp(pin, (1.0 - t).powi(2)).alpha((0.46 + hot * 0.36) * alpha);
            p.line(prev, next, ((1.25 + hot * 0.65) * z).clamp(0.8, 2.2), col);
            prev = next;
        }
        if hot > 0.0 {
            let age = 1.0 - hot;
            match sp.kind {
                SparkKind::Read | SparkKind::Write | SparkKind::Mcp => {
                    for i in 0..3 {
                        let t = (age * 1.45 - i as f32 * 0.15).clamp(0.0, 1.0);
                        let t = if sp.kind == SparkKind::Read { 1.0 - t } else { t };
                        let at = cubic_bezier(p0, p1, p2, p3, t);
                        let size = (4.8 - i as f32) * z.max(0.72);
                        let dot = sp.kind.particle_ink(brand, sp.order_idx, i);
                        p.fill(Rect::from_center_size(at, Vec2::splat(size)), Corner::Capsule,
                            dot.alpha(alpha * (PI * t).sin().max(0.0)));
                    }
                }
                SparkKind::Skill | SparkKind::Compact | SparkKind::Permission
                | SparkKind::VerifyPass | SparkKind::VerifyFail => {
                    let count = match sp.kind {
                        SparkKind::VerifyFail => 7,
                        SparkKind::VerifyPass | SparkKind::Permission => 1,
                        _ => 3,
                    };
                    for i in 0..count {
                        let (radius, start, arc) = match sp.kind {
                            SparkKind::VerifyFail => ((8.0 + age * 26.0) * z, i as f32 * TAU / 7.0, 0.54),
                            SparkKind::Permission => ((12.0 + 4.0 * (age * TAU).sin()) * z, 0.0, TAU),
                            SparkKind::Compact => ((5.0 + hot * (14.0 + i as f32 * 7.0)) * z, 0.0, TAU),
                            _ => ((5.0 + age * (28.0 - i as f32 * 8.0)) * z, 0.0, TAU),
                        };
                        let ring = sp.kind.particle_ink(brand, sp.order_idx, i);
                        p.arc(p0, radius, (1.6 * z).max(1.2), start, start + arc,
                            ring.alpha(alpha * hot), ring.alpha(alpha * hot * 0.78));
                    }
                }
                SparkKind::Tool => {}
            }
        }
        // Crisp hot anchor pin right on the owning Core/Pod rim so attachment is unmistakable
        let pin_r = (3.4 * z).clamp(2.0, 4.8);
        p.fill(
            Rect::from_center_size(p0, Vec2::splat(pin_r * 2.0)),
            Corner::Capsule,
            pin.alpha((0.88 + hot * 0.12) * alpha),
        );
    }
}

/// The card, rim, countdown and traveling beads all use the actual task owner.
/// Cap the brand contribution for success, failure and pause indicators.
fn task_ink(
    graph: &SwarmGraph,
    orb: &TaskOrbNode,
    cores: &[(String, Vec2, SwarmOrchestratorState)],
    highlighted: bool,
) -> (EndpointBrand, impl Fn(u64, f32) -> Color) {
    let from_pod = |pod: &EndpointPod| (pod.brand, pod.color);
    let (brand, owner) = match &orb.anchor {
        TaskOrbAnchor::Core(key) => {
            Some((infer_orchestrator_brand(key).0, graph.core_rim_color(key, cores)))
        }
        TaskOrbAnchor::Pod(id) => graph.pods.get(id).map(from_pod),
        TaskOrbAnchor::Petal(id) => graph.runs.get(id).map(|run| {
            graph.pods.get(&run.endpoint_id)
                .filter(|p| p.node == run.node && p.model == run.model)
                .map(from_pod)
                .unwrap_or_else(|| (run.brand, run.brand.vendor_color().unwrap_or(SEMANTIC_TEAL)))
        }),
    }.unwrap_or((EndpointBrand::Generic, SEMANTIC_TEAL));
    let (action, limit) = match orb.task.state {
        TaskOrbState::Failed => (DOT_BAD, 0.15),
        TaskOrbState::Done => (DOT_OK, 0.18),
        TaskOrbState::Paused => (SEMANTIC_AMBER, 0.18),
        TaskOrbState::Killed => (DOT_IDLE.lerp(owner, 0.20), 0.80),
        TaskOrbState::Armed | TaskOrbState::Waiting if orb.heartbeat_t <= 0.05 => {
            if highlighted {
                (SEMANTIC_TEAL.lerp(owner, 0.25), 0.40)
            } else {
                (TEXT_SECONDARY.lerp(owner, 0.12), 0.18)
            }
        }
        TaskOrbState::Running => (SEMANTIC_TEAL.lerp(SEMANTIC_BLUE, 0.62).lerp(owner, 0.14), 0.84),
        _ => (SEMANTIC_TEAL.lerp(owner, 0.14), 0.84),
    };
    let seed = orb.order_idx;
    (brand, move |offset, amount: f32| {
        brand.action_ink(action, seed.wrapping_add(offset), amount.min(limit))
    })
}

/// Pass 2: Curved Bezier conduits with living heartbeat motion for glassed-out Task Orbs.
/// Drawn STRICTLY underneath Cores, Pods, and Task Orbs using exact rim ports (`rect_rim_port`)
/// so wires never cross through any card and match the organic life of the main Swarm conduits.
pub(super) fn draw_task_orb_conduits(
    p: &mut Painter<'_>,
    graph: &SwarmGraph,
    state: &SwarmCanvasState,
    viewport_center: Vec2,
    anim_time: f32,
) {
    let z = state.camera.zoom;
    let cores = graph.active_cores();

    for orb in graph.ordered_task_orbs() {
        let fade = orb.fade_t.clamp(0.0, 1.0);
        if fade <= 0.02 {
            continue;
        }
        if let TaskOrbAnchor::Core(ck) = &orb.anchor
            && !cores.iter().any(|(k, _, _)| k == ck)
        {
            continue;
        }
        let owner_core_key = match &orb.anchor {
            TaskOrbAnchor::Core(ck) => Some(ck.as_str()),
            _ => None,
        };
        let focus_dim = state
            .focused_core_key
            .as_deref()
            .and_then(|fk| owner_core_key.map(|ck| if ck == fk { 1.0 } else { 0.16 }))
            .unwrap_or(1.0);
        let fade = fade * focus_dim;
        let sc = ease_out_cubic(orb.spawn_t).max(0.25);
        let Some(anchor_c) = graph.task_orb_anchor_pos(&orb.anchor) else { continue };
        let anchor_s = graph.task_orb_anchor_size(&orb.anchor);
        let anchor_r = match &orb.anchor {
            TaskOrbAnchor::Core(_) => CORE_SIZE.x * 0.5,
            TaskOrbAnchor::Petal(_) => 11.0,
            TaskOrbAnchor::Pod(_) => 14.0,
        };
        let orb_size = TASK_ORB_SIZE * sc;
        let (raw_a, n0) = rounded_rect_rim_port(anchor_c, anchor_s, anchor_r, orb.pos);
        let (raw_o, n1) = rounded_rect_rim_port(orb.pos, orb_size, 13.0 * sc, anchor_c);
        let ray = (orb.pos - anchor_c).normalized();
        let a_port_w = raw_a - ray * 1.5;
        let o_port_w = raw_o + ray * 1.5;

        let p0 = state.camera.world_to_screen(a_port_w, viewport_center);
        let p3 = state.camera.world_to_screen(o_port_w, viewport_center);
        let span = (p3 - p0).length();
        if span < 2.0 {
            continue;
        }
        let ctrl_len = (span * 0.46).clamp(24.0, 96.0 * z.clamp(0.6, 1.4));
        // Subtle organic S-sway even when directly vertical so every task tether curves cleanly
        let dir = (p3 - p0) / span.max(1.0);
        let perp = vec2(-dir.y, dir.x);
        let sway_sign = if orb.order_idx % 2 == 0 { 1.0 } else { -1.0 };
        let sway_mag = (span * 0.08).clamp(4.0, 18.0 * z.clamp(0.6, 1.3)) * sway_sign;
        let p1 = p0 + n0 * ctrl_len + perp * sway_mag;
        let p2 = p3 + n1 * ctrl_len - perp * (sway_mag * 0.65);

        let is_selected =
            matches!(&state.selection, Some(SwarmSelection::TaskOrb(id)) if id == &orb.task.id);
        let is_hovered = matches!(&state.hovered, HitTarget::TaskOrb(id) if id == &orb.task.id);
        let is_running = orb.task.state == TaskOrbState::Running;
        let is_pulsing = is_running || orb.heartbeat_t > 0.05;

        let (_, ink) = task_ink(graph, orb, &cores, is_selected || is_hovered);
        let base_col = ink(0, 0.36);

        let wire_alpha = if is_selected || is_hovered {
            0.92
        } else if is_pulsing {
            0.78 + 0.22 * orb.heartbeat_t
        } else {
            0.54
        } * fade;

        // Dual-layer curved Bezier conduit (soft ambient glass halo + crisp core filament)
        const SEGS: usize = 20;
        let bloom_w = ((if is_pulsing { 6.2 } else { 4.6 }) * z).clamp(2.2, 8.6);
        let core_w = ((if is_pulsing || is_selected { 2.0 } else { 1.45 }) * z).clamp(1.0, 2.8);
        let mut prev = p0;
        for i in 1..=SEGS {
            let t = i as f32 / SEGS as f32;
            let next = cubic_bezier(p0, p1, p2, p3, t);
            p.line(prev, next, bloom_w, base_col.alpha(0.24 * wire_alpha));
            p.line(
                prev,
                next,
                core_w,
                base_col
                    .lerp(Color::WHITE, if is_pulsing { 0.45 } else { 0.22 })
                    .alpha(wire_alpha),
            );
            prev = next;
        }

        // Living heartbeat beads traveling smoothly along the curved Bezier conduit!
        let beat_phase = (anim_time * 0.28 + (orb.order_idx as f32) * 0.37) % 1.0;
        if is_pulsing {
            // Active heartbeat / running: bright comet pulses gliding Core -> Orb & return wave
            let active_ts: [f32; 2] = if is_running {
                [
                    (anim_time * 0.85 + (orb.order_idx as f32) * 0.23) % 1.0,
                    1.0 - ((anim_time * 0.65 + (orb.order_idx as f32) * 0.41) % 1.0),
                ]
            } else {
                [(1.0 - orb.heartbeat_t).clamp(0.0, 1.0), beat_phase]
            };
            for (index, bt) in active_ts.into_iter().enumerate() {
                let bead = ink(1 + index as u64, 0.76);
                let edge_fade = (bt * 7.0).min(1.0) * ((1.0 - bt) * 7.0).min(1.0);
                if edge_fade <= 0.02 {
                    continue;
                }
                let pt = cubic_bezier(p0, p1, p2, p3, bt);
                let pr = (4.0 * z).clamp(2.2, 5.8);
                p.shadow(
                    Rect::from_center_size(pt, Vec2::splat(pr * 2.5)),
                    Corner::Capsule,
                    pr * 3.2,
                    bead.alpha(0.80 * edge_fade * fade),
                );
                p.fill(
                    Rect::from_center_size(pt, Vec2::splat(pr * 1.6)),
                    Corner::Capsule,
                    bead.lerp(Color::WHITE, 0.46).alpha(0.96 * edge_fade * fade),
                );
            }
        } else if orb.task.state != TaskOrbState::Paused && orb.task.state != TaskOrbState::Killed {
            // Standby frosted watchdog: continuous slow glass heartbeat pearl with a soft wake
            let t = 0.12 + beat_phase * 0.76;
            let edge_fade = (beat_phase * 5.0).min(1.0) * ((1.0 - beat_phase) * 5.0).min(1.0);
            let ef = edge_fade.max(0.45);
            let mut prev_w = cubic_bezier(p0, p1, p2, p3, t);
            for wi in 1..=3 {
                let wt = (t - wi as f32 * 0.045).max(0.02);
                let next_w = cubic_bezier(p0, p1, p2, p3, wt);
                let wf = (1.0 - wi as f32 / 4.0) * ef;
                p.line(
                    prev_w,
                    next_w,
                    (2.8 * z).clamp(1.4, 4.0) * wf,
                    base_col.lerp(Color::WHITE, 0.45).alpha(0.55 * wf * fade),
                );
                prev_w = next_w;
            }
            let pt = cubic_bezier(p0, p1, p2, p3, t);
            let pr = (2.8 * z).clamp(1.8, 4.2);
            p.shadow(
                Rect::from_center_size(pt, Vec2::splat(pr * 2.4)),
                Corner::Capsule,
                pr * 3.0,
                base_col.alpha(0.58 * ef * fade),
            );
            p.fill(
                Rect::from_center_size(pt, Vec2::splat(pr * 1.5)),
                Corner::Capsule,
                base_col.lerp(Color::WHITE, 0.72).alpha(0.88 * ef * fade),
            );
        }

        // Glowing rim port pins on both Core rim and Task Card rim
        let pin_r = (3.0 * z).clamp(1.8, 4.4);
        let pin_halo = base_col.alpha((if is_pulsing { 0.52 } else { 0.30 }) * fade);
        let pin_col = base_col
            .lerp(Color::WHITE, if is_pulsing { 0.62 } else { 0.36 })
            .alpha((if is_pulsing { 0.96 } else { 0.72 }) * fade);
        for &pin_pt in &[p0, p3] {
            p.shadow(
                Rect::from_center_size(pin_pt, Vec2::splat(pin_r * 2.2)),
                Corner::Capsule,
                pin_r * 2.4,
                pin_halo,
            );
            p.fill(
                Rect::from_center_size(pin_pt, Vec2::splat(pin_r * 1.85)),
                Corner::Capsule,
                pin_col,
            );
        }
    }
}

/// Renders ballistic flint-and-steel ember streaks + incandescent impact flashes at exact Core/Pod rims.
pub(super) fn draw_flint_particles(
    p: &mut Painter<'_>,
    graph: &SwarmGraph,
    camera: SwarmCamera,
    viewport_center: Vec2,
) {
    let z = camera.zoom.clamp(0.45, 1.8);

    // 1. Hot flint strike impact flare & mini expanding spark-ring
    for fl in &graph.flint_flashes {
        let t = (fl.age / fl.duration.max(0.01)).clamp(0.0, 1.0);
        let fade = (1.0 - t).powi(2);
        if fade <= 0.02 {
            continue;
        }
        let sc = camera.world_to_screen(fl.pos, viewport_center);
        let ring_r = (5.0 + ease_out_cubic(t) * 24.0) * z;
        p.arc(
            sc,
            ring_r,
            (2.2 * z * fade).max(0.8),
            0.0,
            TAU,
            fl.color.alpha(0.85 * fade),
            fl.color.alpha(0.55 * fade),
        );
        // Incandescent 4-point flint strike glint
        let arm = (11.0 * (1.0 - t * 0.55)) * z;
        let glint = fl.color.alpha(0.95 * fade);
        p.line(sc - vec2(arm, 0.0), sc + vec2(arm, 0.0), (1.8 * z).max(1.0), glint);
        p.line(sc - vec2(0.0, arm), sc + vec2(0.0, arm), (1.8 * z).max(1.0), glint);
        p.shadow(
            Rect::from_center_size(sc, Vec2::splat(10.0 * z)),
            Corner::Capsule,
            14.0 * z,
            fl.color.alpha(0.72 * fade),
        );
        p.fill(
            Rect::from_center_size(sc, Vec2::splat((6.5 * fade * z).max(2.0))),
            Corner::Capsule,
            fl.color.alpha(0.98 * fade),
        );
    }

    // 2. Heat changes intensity, never the color chosen when the ember was born.
    for fp in &graph.flint_particles {
        let heat = (1.0 - fp.age / fp.lifetime.max(0.01)).clamp(0.0, 1.0);
        if heat <= 0.02 {
            continue;
        }
        let head = camera.world_to_screen(fp.pos, viewport_center);
        // Keep the head on its trajectory. A screen-space minimum makes the
        // tail legible even when the camera fits a large fleet into the view.
        let tail = head - fp.vel * (0.048 * z.max(0.84));
        let w = (fp.size * z.max(0.72) * (0.45 + 0.55 * heat)).clamp(1.45, 4.2);
        p.line(tail, head, w * 2.5, fp.accent.alpha(0.30 * heat));
        p.line(tail.lerp(head, 0.14), head, w, fp.accent.alpha(heat));
        if heat > 0.35 {
            p.fill(
                Rect::from_center_size(head, Vec2::splat((w * 1.22).max(2.0))),
                Corner::Capsule,
                fp.accent.alpha(heat),
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Pass 3 + 4A: Center Orchestrator Core (Real Fleet Share Segmented Ring)
// ---------------------------------------------------------------------------

pub(super) fn orchestrator_status_presentation(
    raw_status: &str,
    active_routes: usize,
    mode: SwarmMode,
    replay_playing: bool,
) -> (&'static str, Color, bool) {
    if mode == SwarmMode::Replay {
        return if replay_playing {
            ("REPLAYING", SEMANTIC_TEAL, true)
        } else {
            ("PAUSED", SEMANTIC_TEAL, false)
        };
    }
    let st = raw_status.trim().to_ascii_lowercase();
    match st.as_str() {
        "verifying" | "testing" | "validating" | "verify" => ("VERIFYING", SEMANTIC_TEAL, true),
        "planning" | "thinking" | "reasoning" | "plan" => ("PLANNING", SEMANTIC_PURPLE, true),
        "triage" | "auditing" | "reviewing" | "audit" => ("TRIAGE", SEMANTIC_AMBER, true),
        // An agent started from Murmur waits for an approval or an answer.
        "waiting" => ("NEEDS YOU", SEMANTIC_AMBER, true),
        "error" | "failed" | "blocked" => ("ERROR", DOT_BAD, true),
        "" | "idle" | "done" | "ready" | "standby" => {
            if active_routes > 0 {
                ("ORCHESTRATING", DOT_OK, true)
            } else {
                ("IDLE", DOT_IDLE, false)
            }
        }
        _ => ("ORCHESTRATING", DOT_OK, true),
    }
}

pub(super) fn format_core_orchestrator_title(raw: &str) -> (String, Option<String>) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return ("Orchestrator".to_string(), None);
    }
    if let Some((head, tail)) = trimmed.split_once(" · ") {
        let h = head.trim();
        let t = tail.trim();
        if !h.is_empty() && !t.is_empty() {
            return (truncate_chars(h, 16), Some(truncate_chars(t, 16)));
        }
    }
    (truncate_chars(trimmed, 16), None)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_center_core(
    ui: &mut Ui,
    clip: Rect,
    viewport_center: Vec2,
    card_mat: Material,
    accent: AccentPreset,
    brands: &BrandTextureAtlas,
    state: &SwarmCanvasState,
    graph: &SwarmGraph,
    live: &LiveDataState,
    agg: FleetAggregate,
) {
    let z = state.camera.zoom;
    let cores = graph.active_cores();
    let multi_core = cores.len() > 1;
    let online_nodes = count_online_nodes(live.snapshot.as_ref(), live.connected);

    let corner = Corner::Radius((42.0 * z).clamp(16.0, 56.0));

    for (core_idx, (core_key, core_pos, core_orch)) in cores.iter().enumerate() {
        let core_rect = state
            .camera
            .world_rect_to_screen(*core_pos, CORE_SIZE, viewport_center);
        if !core_rect.expand(48.0).intersects(&clip) {
            continue;
        }

        let core_fade = graph.core_fade.get(core_key).copied().unwrap_or(1.0);
        let focus_alpha = (state
            .focused_core_key
            .as_deref()
            .map(|fk| if fk == core_key { 1.0 } else { 0.22 })
            .unwrap_or(1.0)
            * core_fade)
            .clamp(0.0, 1.0);
        if focus_alpha <= 0.02 {
            continue;
        }

        let (core_brand, _) = infer_orchestrator_brand(&core_orch.name);
        let core_rim_col = graph.core_rim_color(core_key, &cores);
        let core_brand_tex = brands.image_for(&core_orch.name, "", None, None);
        let mut permission = false;
        let mut response = 0.0_f32;
        if state.mode == SwarmMode::Live && !live.agents.lost && live.connected {
            for agent in &live.agents.agents {
                if agent.ended || (!agent.permission_pending && agent.permission_answered.is_none())
                    || SwarmGraph::normalize_orch_key(&agent.node) != *core_key
                    || core_orch.workspace_path.as_ref().is_some_and(|path| *path != agent.folder)
                {
                    continue;
                }
                permission |= agent.permission_pending;
                if !ui.ctx.theme.reduce_motion && let Some(at) = agent.permission_answered {
                    response = response.max(1.0 - at.elapsed().as_secs_f32() / 0.52);
                }
            }
            if response > 0.0 { ui.ctx.request_repaint(); }
        }

        let mut active_shares: Vec<(Color, f32)> = Vec::new();
        let mut core_active_routes = 0usize;
        let mut core_total_routes = 0usize;
        let mut core_tps = 0.0f64;

        let peer = peer_capacity(graph, core_key);
        if multi_core || peer.is_some() {
            for run in graph.runs.values() {
                if SwarmGraph::normalize_orch_key(&run.orchestrator) == *core_key {
                    core_total_routes += 1;
                    if !run.phase.is_terminal() {
                        core_active_routes += 1;
                        core_tps += run.effective_tps();
                    }
                }
            }
            for pod in graph.ordered_pods() {
                let belongs = graph
                    .pod_owning_cores(pod, &cores)
                    .iter()
                    .any(|(ck, _)| ck == core_key);
                if !belongs {
                    continue;
                }
                let (threads, combined_tps, _) = graph.pod_endpoint_stats(pod);
                if threads > 0 {
                    let weight = if combined_tps > 0.0 {
                        combined_tps as f32
                    } else {
                        threads as f32 * 25.0
                    };
                    let hue = pod.brand.action_ink(pod.color, fnv1a_index(&pod.id, 256) as u64, 0.52);
                    active_shares.push((hue, weight.max(1.0)));
                }
            }
        } else {
            core_active_routes = agg.active_routes;
            core_total_routes = agg.total_routes;
            core_tps = agg.aggregate_tps;
            for pod in graph.ordered_pods() {
                let (threads, combined_tps, _) = graph.pod_endpoint_stats(pod);
                if threads > 0 {
                    let weight = if combined_tps > 0.0 {
                        combined_tps as f32
                    } else {
                        threads as f32 * 25.0
                    };
                    let hue = pod.brand.action_ink(pod.color, fnv1a_index(&pod.id, 256) as u64, 0.52);
                    active_shares.push((hue, weight.max(1.0)));
                }
            }
        }

        let (status_text, status_col, is_active) = graph.core_status(
            core_key, &core_orch.status,
            core_active_routes,
            state.mode,
            state.replay.playing,
        );
        let motion = !ui.ctx.theme.reduce_motion;
        let breathe = if is_active && motion { 0.5 + 0.5 * (state.anim_time * 1.5).sin() } else { 0.0 };
        let status_col = core_brand.action_ink(status_col, core_orch.updated_at_ms as u64, 0.19);
        let is_selected = matches!(&state.selection, Some(SwarmSelection::Core(k)) if k == core_key);
        let is_hovered = matches!(&state.hovered, HitTarget::Core(k) if k == core_key);

        let core_id = ui.make_id(("swarm_core_glass", core_idx, core_key.as_str()));
        let mut g = Glass::new(core_rect, corner, card_mat).presence(focus_alpha);
        if is_active || is_selected || is_hovered {
            let strength = if is_selected {
                0.62
            } else if is_active {
                0.26 + breathe * 0.14
            } else {
                0.24
            };
            g = g.glow(core_rect.center(), strength * focus_alpha);
        }
        ui.ctx.prepare_glass(core_id, &mut g, false);

        let standby_colors: Vec<Color> = if peer.is_none() && active_shares.is_empty() {
            collect_fleet_dock_entries(graph, live.snapshot.as_ref(), None)
                .into_iter()
                .filter(|e| e.online)
                .take(8)
                .map(|e| e.color)
                .collect()
        } else {
            Vec::new()
        };

        {
            let mut p = ui.ctx.painter(ui.layer, clip);
            p.opacity = focus_alpha;
            p.glass(&g);

            let c = core_rect.center();
            let ring_r = core_rect.width() * 0.52 + 6.5 * z;
            let ring_w = (2.8 * z).max(1.4);
            let is_antigravity_core = core_brand == EndpointBrand::Antigravity;

            if is_antigravity_core {
                let wave_speed = if is_active && motion {
                    0.85
                } else {
                    0.0
                };
                let wave_phase = -FRAC_PI_2 + state.anim_time * wave_speed + core_idx as f32 * 0.9;
                let wave_alpha = if is_active || is_selected {
                    0.96
                } else {
                    0.68 + breathe * 0.18
                };
                let wave_r = if !active_shares.is_empty() {
                    ring_r - 2.6 * z
                } else {
                    ring_r
                };
                draw_google_wave_ring(
                    &mut p,
                    c,
                    wave_r,
                    (2.3 * z).clamp(1.3, 3.4),
                    wave_phase,
                    wave_alpha,
                );
            } else {
                p.arc(
                    c,
                    ring_r,
                    (1.2 * z).max(0.8),
                    0.0,
                    TAU,
                    core_rim_col.alpha(if multi_core { 0.22 } else { 0.07 }),
                    core_rim_col.alpha(if multi_core { 0.22 } else { 0.07 }),
                );
            }

            if !active_shares.is_empty() {
                let share_r = if is_antigravity_core {
                    ring_r + 3.4 * z
                } else {
                    ring_r
                };
                let total_w: f32 = active_shares.iter().map(|(_, w)| *w).sum();
                let gap = if active_shares.len() > 1 { 0.075 } else { 0.0 };
                let usable_tau = (TAU - gap * active_shares.len() as f32).max(0.2);
                let mut cursor = -FRAC_PI_2;
                for &(col, w) in &active_shares {
                    let sweep = ((w / total_w.max(1e-3)) * usable_tau).max(0.08);
                    p.arc(
                        c,
                        share_r,
                        ring_w,
                        cursor,
                        sweep,
                        col.lerp(Color::WHITE, 0.16).alpha(0.92),
                        col.alpha(0.86),
                    );
                    cursor += sweep + gap;
                }
            } else if !is_antigravity_core {
                let idle_alpha = if is_active {
                    0.44 + breathe * 0.24
                } else {
                    0.32 + breathe * 0.18
                };
                let tick_count = if let Some(capacity) = &peer {
                    capacity.nodes().min(8)
                } else if !standby_colors.is_empty() {
                    standby_colors.len()
                } else {
                    online_nodes.clamp(1, 8)
                };
                let tick_step = TAU / tick_count.max(1) as f32;
                let tick_sweep = (0.24_f32).min(tick_step * 0.38);
                for i in 0..tick_count {
                    let start = -FRAC_PI_2 + i as f32 * tick_step - tick_sweep * 0.5;
                    let tick_col = if is_active {
                        status_col.alpha(idle_alpha)
                    } else if let Some(&c) = standby_colors.get(i) {
                        c.alpha(idle_alpha)
                    } else if accent.is_monochrome() {
                        core_rim_col.alpha(idle_alpha)
                    } else {
                        accent.accent_color().alpha(idle_alpha)
                    };
                    p.arc(
                        c,
                        ring_r,
                        (2.2 * z).max(1.2),
                        start,
                        tick_sweep,
                        tick_col,
                        tick_col,
                    );
                }
            }

            if let Some(&(pulse_t, pulse_col)) = graph.core_pulses.get(core_key) {
                let t = pulse_t.clamp(0.0, 1.0);
                let wave_r = ring_r + ease_out_cubic(t) * 34.0 * z;
                let fade = (1.0 - t).powi(2);
                if fade > 0.02 {
                    p.arc(
                        c,
                        wave_r,
                        (3.6 * z).max(1.4),
                        0.0,
                        TAU,
                        pulse_col.alpha(0.18 * fade),
                        pulse_col.alpha(0.18 * fade),
                    );
                    p.arc(
                        c,
                        wave_r,
                        (1.3 * z).max(0.8),
                        0.0,
                        TAU,
                        pulse_col.lerp(Color::WHITE, 0.35).alpha(0.58 * fade),
                        pulse_col.lerp(Color::WHITE, 0.35).alpha(0.58 * fade),
                    );
                }
            }

            let border_col = if is_selected {
                core_rim_col.lerp(TEXT_PRIMARY, 0.30).alpha(0.95)
            } else if is_hovered {
                core_rim_col.lerp(TEXT_PRIMARY, 0.45).alpha(0.80)
            } else if peer.is_some() && !is_active {
                status_col.alpha(0.36 + breathe * 0.18)
            } else if multi_core {
                core_rim_col.alpha(if is_active { 0.72 } else { 0.46 })
            } else if is_active {
                core_rim_col.lerp(Color::WHITE, 0.40).alpha(0.52)
            } else {
                BORDER
            };
            p.stroke(
                core_rect,
                corner,
                if is_selected {
                    2.0
                } else if multi_core {
                    1.45
                } else {
                    1.1
                },
                border_col,
            );
            if is_active && !permission && response <= 0.0
                && let Some(palette) = brand_ink::active_palette(core_brand, SwarmPhase::Streaming, false)
            {
                brand_ink::frame(&mut p, core_rect, (42.0 * z).clamp(16.0, 56.0), palette, core_rim_col, is_hovered || is_selected);
            }
            if motion && !permission && response <= 0.0 && core_brand.vendor_color().is_some()
                && let Some(&(t, _)) = graph.core_pulses.get(core_key)
            {
                brand_ink::draw_core_trace(&mut p, core_rect, (42.0 * z).clamp(16.0, 56.0), t, core_brand, core_rim_col);
            }
            if permission || response > 0.0 {
                let notch = Rect::from_center_size(vec2(c.x, core_rect.min.y),
                    vec2((25.0 + 14.0 * response) * z, (4.0 * z).max(2.0)));
                let ink = core_brand.action_ink(SEMANTIC_AMBER, 0, 0.13).lerp(Color::WHITE, response);
                let alpha = if permission { 1.0 } else { response };
                p.shadow(notch, Corner::Capsule, 10.0 * z, ink.alpha(0.52 * alpha));
                p.fill(notch, Corner::Capsule, ink.alpha(alpha));
            }
        }

        let inner_clip = core_rect.shrink((8.0 * z).max(4.0)).intersect(clip);
        if !inner_clip.is_positive() || core_rect.width() < 54.0 {
            continue;
        }

        let (parsed_harness, parsed_ws) = split_orchestrator_id(&core_orch.name);
        let ws_opt = core_orch.workspace.clone().or(parsed_ws);
        let has_project_ws = ws_opt.is_some();

        // Always promote Project Folder (`FuzzerLLM`, `Local-AI-Dash`) to bold hero title
        // with the harness (`Antigravity`) as the clean badge underneath so titles stay
        // consistent whether 1 or 2+ project tabs are awake (and never duplicate `Antigravity`
        // under `Antigravity`).
        let (name_text, orch_tag) = if let Some(ref ws) = ws_opt {
            (
                truncate_chars(ws, 14),
                Some(truncate_chars(&parsed_harness, 14)),
            )
        } else {
            format_core_orchestrator_title(&core_orch.name)
        };
        let chat_count = core_orch.active_sessions.len();
        let policy_opt = match_orch_policy(&live.orch_policies, ws_opt.as_deref())
            .filter(|_| peer.is_none());
        let mode_pill: Option<String> = policy_opt
            .filter(|pol| pol.mode != murmur_core::OrchestratorMode::Off)
            .map(|pol| {
                let m = match pol.mode {
                    murmur_core::OrchestratorMode::Orchestrate => "ORCHESTRATE",
                    murmur_core::OrchestratorMode::Triage => "TRIAGE",
                    murmur_core::OrchestratorMode::Off => "OFF",
                };
                if pol.silent {
                    format!("{m} · SILENT")
                } else {
                    m.to_string()
                }
            });
        let meta_badge: Option<String> = match (
            has_project_ws.then_some(parsed_harness.as_str()),
            chat_count >= 2,
            mode_pill,
        ) {
            (Some(h), true, Some(mp)) => Some(format!("{} · {chat_count} chats · {mp}", truncate_chars(h, 9))),
            (Some(h), false, Some(mp)) => Some(format!("{} · {mp}", truncate_chars(h, 10))),
            (None, true, Some(mp)) => Some(format!("{chat_count} chats · {mp}")),
            (None, false, Some(mp)) => Some(mp),
            (Some(h), true, None) => Some(format!("{} · {chat_count} chats", truncate_chars(h, 11))),
            (Some(h), false, None) => Some(truncate_chars(h, 16)),
            (None, true, None) => Some(format!("{chat_count} chats")),
            (None, false, None) => None,
        };

        let meta_badge = graph.presence.incoming(core_key)
            .map(PeerCapacity::incoming_label).or(meta_badge);
        let peer_count = live.swarm_connected_peers.len();
        let sub_line = if let Some(capacity) = &peer {
            capacity.outgoing_label()
        } else if let Some(hero) = core_orch.hero_subtitle()
            && (is_active || state.mode == SwarmMode::Replay || core_orch.status_report.is_some())
        {
            truncate_chars(hero, 72)
        } else if peer_count > 0 && !multi_core {
            format!(
                "{online_nodes} nodes online · {peer_count} peer{}",
                if peer_count == 1 { "" } else { "s" }
            )
        } else if let Some(tag) = orch_tag
            && !has_project_ws
        {
            format!(
                "{tag} · {online_nodes} node{}",
                if online_nodes == 1 { "" } else { "s" }
            )
        } else {
            format!(
                "{online_nodes} node{} online",
                if online_nodes == 1 { "" } else { "s" }
            )
        };

        let private_worker = peer.as_ref().and_then(|_| graph.runs.values().find(|r|
            !r.phase.is_terminal() && presence::is_private_worker(r)
                && SwarmGraph::normalize_orch_key(&r.orchestrator) == *core_key));
        let footer_text = if let Some(r) = private_worker {
            format!("{} · {}", truncate_chars(&r.model, 12), private_elapsed(r))
        } else if status_text == "NEEDS YOU" {
            "Waiting for your answer".to_string()
        } else if core_active_routes > 0 {
            format!(
                "{core_active_routes} route{} · {}",
                if core_active_routes == 1 { "" } else { "s" },
                format_compact_tps(core_tps)
            )
        } else if status_text == "RECONNECTING" {
            "Awaiting heartbeat".to_string()
        } else if peer.is_some() {
            "No active requests".to_string()
        } else if core_total_routes > 0 {
            format!("{core_total_routes} recent · ready")
        } else {
            "Listening on fleet".to_string()
        };

        let status_st = TextStyle::new((9.0 * z).clamp(7.5, 13.0))
            .weight(Weight::Semibold)
            .mono();
        let name_st = TextStyle::new((13.4 * z).clamp(9.2, 20.0)).weight(Weight::Bold);
        let badge_st = TextStyle::new((8.2 * z).clamp(6.8, 11.2))
            .weight(Weight::Semibold)
            .mono();
        let sub_st = TextStyle::new((9.2 * z).clamp(7.5, 12.8))
            .weight(Weight::Medium)
            .wrap((core_rect.width() - 32.0 * z).max(40.0))
            .align(TextAlign::Center);
        let sub_single_st = TextStyle::new((9.2 * z).clamp(7.5, 12.8)).weight(Weight::Medium);
        let foot_st = TextStyle::new((9.0 * z).clamp(6.4, 13.0))
            .weight(Weight::Semibold)
            .mono();

        let status_lay = ui.layout_text(status_text, &status_st);
        let name_lay = ui.layout_text(&name_text, &name_st);
        let meta_lay = meta_badge.as_deref().map(|m| ui.layout_text(m, &badge_st));
        let sub_lay = ui.layout_text(&sub_line, &sub_st);
        let sub_single_lay = ui.layout_text(&sub_line, &sub_single_st);
        let mut foot_lay = ui.layout_text(&footer_text, &foot_st);
        let max_foot_w = (core_rect.width() * 0.76).max(32.0);
        if foot_lay.size.x > max_foot_w && core_active_routes > 0 {
            let compact_foot = format!(
                "{core_active_routes} · {}",
                format_compact_tps(core_tps)
            );
            foot_lay = ui.layout_text(&compact_foot, &foot_st);
        }
        let mono_ch: String = core_orch
            .name
            .chars()
            .next()
            .unwrap_or('O')
            .to_ascii_uppercase()
            .to_string();
        let mono_lay = (core_brand == EndpointBrand::Generic && core_brand_tex.is_none()).then(|| {
            ui.layout_text(
                &mono_ch,
                &TextStyle::new((9.0 * z).clamp(7.0, 12.0)).weight(Weight::Bold),
            )
        });

        let mut needs_marquee_repaint = false;
        {
            let mut p = ui.ctx.painter(ui.layer, inner_clip);
            p.opacity = focus_alpha;
            let cx = core_rect.center().x;

            let pill_w = (status_lay.size.x + 20.0 * z).min(core_rect.width() - 30.0 * z);
            let pill_h = (17.0 * z).clamp(12.0, 22.0);
            let pill_y = core_rect.min.y + 15.0 * z;
            let pill_rect =
                Rect::from_center_size(vec2(cx, pill_y + pill_h * 0.5), vec2(pill_w, pill_h));
            p.fill(pill_rect, Corner::Capsule, BG_BLACK.alpha(0.76));
            p.stroke(pill_rect, Corner::Capsule, 1.0, status_col.alpha(0.45));
            let dot_r = (3.0 * z).clamp(2.0, 4.5);
            let dot_pos = vec2(pill_rect.min.x + 8.0 * z, pill_rect.center().y);
            p.fill(
                Rect::from_center_size(dot_pos, Vec2::splat(dot_r * 2.0)),
                Corner::Capsule,
                status_col,
            );
            let status_clip = Rect {
                min: vec2(dot_pos.x + 4.5 * z, pill_rect.min.y),
                max: vec2(pill_rect.max.x - 5.0 * z, pill_rect.max.y),
            }
            .intersect(inner_clip);
            if status_clip.is_positive() {
                let saved = p.clip;
                p.clip = status_clip;
                p.text(
                    vec2(
                        dot_pos.x + 5.5 * z,
                        pill_rect.center().y - status_lay.size.y * 0.5,
                    ),
                    &status_lay,
                    if is_active { TEXT_PRIMARY } else { TEXT_SECONDARY },
                );
                p.clip = saved;
            }

            // Real full-color harness logo medallion + Hero Title centered cleanly
            let emb_r = (8.8 * z).clamp(5.4, 12.0);
            let max_row_w = (core_rect.width() - 24.0 * z).max(40.0);
            let row_w = (emb_r * 2.0 + 5.5 * z + name_lay.size.x).min(max_row_w);
            let name_y = pill_rect.max.y + 8.0 * z;
            let row_cy = name_y + name_lay.size.y * 0.5;
            let start_x = cx - row_w * 0.5;
            draw_brand_emblem(
                &mut p,
                vec2(start_x + emb_r, row_cy),
                emb_r,
                core_brand,
                core_brand_tex,
                core_rim_col,
                mono_lay.as_ref(),
            );
            let name_clip = Rect {
                min: vec2(start_x + emb_r * 2.0 + 4.0 * z, name_y - 2.0),
                max: vec2(cx + max_row_w * 0.5 + 2.0, name_y + name_lay.size.y + 2.0),
            }
            .intersect(inner_clip);
            if name_clip.is_positive() {
                let saved = p.clip;
                p.clip = name_clip;
                p.text(
                    vec2(start_x + emb_r * 2.0 + 5.5 * z, name_y),
                    &name_lay,
                    TEXT_PRIMARY,
                );
                p.clip = saved;
            }

            // Meta badge pill under folder title: strictly clipped inside pill with smooth
            // continuous sliding marquee whenever text exceeds the pill's inner window!
            let mut cursor_y = name_y + name_lay.size.y + 4.5 * z;
            if let Some(ref ml) = meta_lay {
                let mh = (14.5 * z).clamp(11.0, 19.0);
                let max_mw = (core_rect.width() - 30.0 * z).max(36.0);
                let mw = (ml.size.x + 12.0 * z).min(max_mw);
                let mr = Rect::from_center_size(vec2(cx, cursor_y + mh * 0.5), vec2(mw, mh));
                p.fill(mr, Corner::Capsule, BG_BLACK.lerp(core_rim_col, 0.16).alpha(0.84));
                p.stroke(mr, Corner::Capsule, 0.9, core_rim_col.alpha(0.62));
                let text_win = mr.shrink2(vec2((6.0 * z).clamp(3.0, 8.0), 0.5)).intersect(inner_clip);
                if text_win.is_positive() {
                    let badge_col = glass_label(core_rim_col);
                    if draw_marquee_text(
                        &mut p,
                        text_win,
                        ml,
                        badge_col,
                        state.anim_time,
                        (26.0 * z).clamp(16.0, 38.0),
                    ) {
                        needs_marquee_repaint = true;
                    }
                }
                cursor_y = mr.max.y + 4.0 * z;
            }

            let foot_y = core_rect.max.y - 24.0 * z - foot_lay.size.y * 0.5;
            let foot_col = if core_active_routes > 0 {
                glass_label(DOT_OK)
            } else {
                TEXT_SECONDARY
            };

            let sub_max_y = foot_y - 4.0 * z;
            let sub_avail_h = sub_max_y - cursor_y;
            if sub_avail_h >= 10.0 {
                let sub_win = Rect {
                    min: vec2(core_rect.min.x + 16.0 * z, cursor_y),
                    max: vec2(core_rect.max.x - 16.0 * z, sub_max_y),
                }
                .intersect(inner_clip);
                if sub_win.is_positive() {
                    if sub_lay.size.y > sub_avail_h + 1.5 && sub_single_lay.size.x > sub_win.width() {
                        // Overflowing status/prompt text: smooth rolling single-line marquee!
                        if draw_marquee_text(
                            &mut p,
                            sub_win,
                            &sub_single_lay,
                            TEXT_SECONDARY,
                            state.anim_time + 0.6,
                            (30.0 * z).clamp(18.0, 44.0),
                        ) {
                            needs_marquee_repaint = true;
                        }
                    } else {
                        let old_clip = p.clip;
                        p.clip = sub_win;
                        p.text(
                            vec2(cx - sub_lay.size.x * 0.5, cursor_y),
                            &sub_lay,
                            TEXT_SECONDARY,
                        );
                        p.clip = old_clip;
                    }
                }
            }

            let foot_clip = Rect {
                min: vec2(core_rect.min.x + 18.0 * z, foot_y - 2.0),
                max: vec2(core_rect.max.x - 18.0 * z, core_rect.max.y - 8.0 * z),
            }
            .intersect(inner_clip);
            if foot_clip.is_positive() {
                let saved = p.clip;
                p.clip = foot_clip;
                p.text(vec2(cx - foot_lay.size.x * 0.5, foot_y), &foot_lay, foot_col);
                p.clip = saved;
            }
        }
        if needs_marquee_repaint {
            ui.ctx.request_repaint();
        }
    }
}

// ---------------------------------------------------------------------------
// Pass 3 + 4B: Ring 1 Endpoint Pods (Brand Emblems + Thermal Micro-Footer)
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_endpoint_pods(
    ui: &mut Ui,
    clip: Rect,
    viewport_center: Vec2,
    card_mat: Material,
    accent: AccentPreset,
    brands: &BrandTextureAtlas,
    state: &SwarmCanvasState,
    graph: &SwarmGraph,
    live: &LiveDataState,
    wires: &[ComputedWireGeom],
) {
    let z = state.camera.zoom;
    let cores = graph.active_cores();

    for pod in graph.ordered_pods() {
        let owners = graph.pod_owning_cores(pod, &cores);
        let focus_dim = state
            .focused_core_key
            .as_deref()
            .map(|fk| {
                if owners.iter().any(|(ck, _)| ck == fk) {
                    1.0
                } else {
                    0.18
                }
            })
            .unwrap_or(1.0);
        let presence = (ease_out_cubic(pod.spawn_t) * pod.fade_t * focus_dim).clamp(0.0, 1.0);
        if presence <= 0.02 {
            continue;
        }
        let scale = lerp(0.84, 1.0, ease_out_cubic(pod.spawn_t));
        let pod_rect = state
            .camera
            .world_rect_to_screen(pod.pos, POD_SIZE * scale, viewport_center);
        if !pod_rect.expand(28.0).intersects(&clip) {
            continue;
        }

        let run = graph.runs.get(&pod.primary_run_id);
        let (active_threads, combined_tps, active_phase) = graph.pod_endpoint_stats(pod);
        let phase = if active_threads > 0 {
            active_phase
        } else {
            run.map(|r| r.phase).unwrap_or(SwarmPhase::Done)
        };
        let tps = if active_threads > 0 {
            combined_tps
        } else {
            run.map(SwarmRun::effective_tps).unwrap_or(0.0)
        };
        let tokens = run
            .map(|r| r.effective_completion_tokens().max(r.reasoning_tokens))
            .unwrap_or(0);
        let action = phase_primary_color(phase, accent);
        let node_col = route_ink(pod.brand, pod.order_idx, phase, pod.color, action);
        let phase_col = pod.brand.action_ink(
            action, pod.order_idx, if phase.is_terminal() { 0.14 } else { 0.28 },
        );
        let arc_col = pod.brand.action_ink(
            node_col, pod.order_idx.wrapping_add(1), if phase.is_terminal() { 0.05 } else { 0.32 },
        );

        let (footer_str, thermal_warn) =
            pod_micro_footer(&pod.node, pod.brand, live.snapshot.as_ref());

        let is_selected = matches!(&state.selection, Some(SwarmSelection::Pod(id)) if id == &pod.id);
        let dock_linked = state
            .hovered_dock_node
            .as_deref()
            .is_some_and(|k| k == pod.node.trim().to_ascii_lowercase());
        let is_hovered =
            matches!(&state.hovered, HitTarget::Pod(id) if id == &pod.id) || dock_linked;

        let petal_count = graph
            .petals
            .values()
            .filter(|pt| {
                pt.endpoint_id == pod.id
                    || matches!(&pt.parent, PetalParent::Pod(ep) if ep == &pod.id)
            })
            .count();

        // A shared endpoint can receive traffic from more than one core.
        let source = pod.run_ids.iter()
            .filter_map(|id| graph.runs.get(id))
            .filter(|r| !r.is_petal && !r.phase.is_terminal())
            .max_by_key(|r| r.last_activity).or(run);
        let source_id = source.map_or(&pod.primary_run_id, |r| &r.request_id);
        let sweep = graph.wire_anims.get(source_id).map(|a| a.sweep).unwrap_or_default();
        let motion = !ui.ctx.theme.reduce_motion && !phase.is_terminal() && !thermal_warn
            && source.is_some_and(|r| !r.phase.is_terminal());
        let entry_port = wires
            .iter()
            .find(|w| &w.request_id == source_id)
            .or_else(|| wires.iter().find(|w| w.request_id == pod.primary_run_id))
            .map(|w| w.p3_screen)
            .unwrap_or_else(|| pod_rect.center());

        let corner = Corner::Radius((16.0 * z).clamp(8.0, 22.0));
        let pod_id = ui.make_id(("swarm_pod_glass", &pod.id));
        let glow_strength = if is_selected {
            0.78
        } else if dock_linked {
            0.70
        } else if !phase.is_terminal() {
            0.52 + pod.flash_t * 0.34
        } else {
            0.16 + pod.flash_t * 0.40
        };

        let mut pod_mat = card_mat;
        if !ui.ctx.theme.reduce_transparency {
            let tint_col = brand_ink::action_glass(pod.brand, phase, action, node_col);
            pod_mat.tint = Some(tint_col.alpha(if pod.brand == EndpointBrand::Kimi {
                0.86
            } else {
                0.78
            }));
        }

        let mut g = Glass::new(pod_rect, corner, pod_mat)
            .presence(presence)
            .glow(entry_port, glow_strength);
        ui.ctx.prepare_glass(pod_id, &mut g, false);

        {
            let mut p = ui.ctx.painter(ui.layer, clip);
            p.opacity = presence;
            p.glass(&g);

            let rim_tint = if thermal_warn { DOT_WARN } else { node_col };
            let hi_tint = if thermal_warn || phase.is_terminal() {
                rim_tint
            } else {
                pod.brand.highlight_color(node_col).lerp(node_col, 0.32)
            };

            // Subtle outer vendor halo so Kimi (cobalt black-blue), Claude (orange), and
            // Local hardware nodes (emerald/orchid/coral/lime) are immediately unmistakable.
            if !phase.is_terminal() || is_selected || is_hovered {
                p.stroke(
                    pod_rect.expand((1.3 * z).clamp(0.8, 2.0)),
                    corner,
                    (2.8 * z).clamp(1.6, 3.6),
                    rim_tint.alpha(if is_selected { 0.30 } else { 0.20 }),
                );
            }

            let palette = brand_ink::active_palette(pod.brand, phase, thermal_warn);
            let bar_inset = (14.0 * z).clamp(6.0, 20.0);
            if palette.is_none() && pod_rect.width() > bar_inset * 2.0 + 16.0 {
                let y = pod_rect.min.y + 1.4;
                let w = (2.2 * z).clamp(1.3, 2.8);
                let alpha = if !phase.is_terminal() || is_selected || thermal_warn { 0.94 } else { 0.54 };
                let mid = vec2(pod_rect.center().x, y);
                p.line(vec2(pod_rect.min.x + bar_inset, y), mid, w, rim_tint.alpha(alpha));
                p.line(mid, vec2(pod_rect.max.x - bar_inset, y), w, hi_tint.alpha(alpha));
            }

            let stroke_col = if thermal_warn {
                DOT_WARN.alpha(0.92)
            } else if is_selected {
                hi_tint.lerp(TEXT_PRIMARY, 0.22).alpha(0.98)
            } else if is_hovered {
                hi_tint.alpha(0.90)
            } else if phase == SwarmPhase::Error {
                DOT_BAD.alpha(0.76)
            } else if !phase.is_terminal() {
                node_col.lerp(hi_tint, 0.20).alpha(0.82 + pod.flash_t * 0.16)
            } else {
                node_col.alpha(0.50)
            };
            p.stroke(
                pod_rect,
                corner,
                if is_selected || thermal_warn {
                    2.0
                } else if !phase.is_terminal() {
                    1.55
                } else {
                    1.25
                },
                stroke_col,
            );
            if let Some(ink) = palette {
                brand_ink::frame(&mut p, pod_rect, (16.0 * z).clamp(8.0, 22.0), ink, node_col, is_hovered || is_selected);
            }
            if motion {
                sweep.draw(&mut p, pod_rect, (16.0 * z).clamp(8.0, 22.0), entry_port, pod.brand, node_col);
            }
        }

        let pad = (10.0 * z).clamp(4.0, 14.0);
        let inner = pod_rect.shrink(pad);
        let inner_clip = inner.intersect(clip);
        if !inner_clip.is_positive() || inner.width() < 56.0 {
            continue;
        }

        let node_badge = format!("[{}]", truncate_chars(&pod.node.to_ascii_uppercase(), 8));
        let model_label = if let Some(r) = run
            && r.task_type.as_deref() == Some("subagent")
            && let Some(role) = r.agent_name.as_deref().map(str::trim).filter(|s| !s.is_empty())
        {
            if role.eq_ignore_ascii_case("default") {
                let suffix: String = r.request_id.chars().rev().take(5).collect::<Vec<_>>().into_iter().rev().collect();
                truncate_chars(&format!("Worker {suffix} · {}", pod.model), 22)
            } else {
                truncate_chars(&format!("{role} · {}", pod.model), 22)
            }
        } else {
            truncate_chars(&pod.model, 15)
        };
        let private = run.filter(|r| presence::is_private_worker(r));
        let phase_label = if private.is_some() && phase == SwarmPhase::Prompting { "RUNNING" } else { phase.label() };
        let tps_label = if let Some(r) = private {
            private_elapsed(r)
        } else if let Some(r) = run
            && active_threads == 1 && !r.phase.is_terminal() && tps > 0.0
        {
            run_speed_label(r)
        } else if tps > 0.0 {
            format_compact_tps(tps)
        } else if phase == SwarmPhase::Prompting {
            "prefill".to_string()
        } else {
            "—".to_string()
        };
        let tok_label = if tokens > 0 {
            format!("{tokens}t")
        } else {
            String::new()
        };
        let has_cross_endpoint_child = graph.petals.values().any(|pt| {
            matches!(&pt.parent, PetalParent::Pod(ep) if ep == &pod.id) && pt.endpoint_id != pod.id
        });
        let sub_badge = if owners.len() >= 2 {
            format!("SHARED · {}", owners.len())
        } else if has_cross_endpoint_child {
            format!("SUB-ORCH · +{petal_count}")
        } else if petal_count > 0 {
            format!("+{petal_count} sub")
        } else {
            String::new()
        };

        let prev_font_sz = (9.2 * z).clamp(7.5, 12.2);
        let prev_cols = (((inner.width() - 12.0 * z) / (prev_font_sz * 0.62)).floor() as usize)
            .clamp(12, 32);
        let (preview_lines, preview_col) = run_rolling_preview(run, 3, prev_cols);

        let badge_st = TextStyle::new((8.8 * z).clamp(7.0, 11.8))
            .weight(Weight::Semibold)
            .mono();
        let title_st = TextStyle::new((11.2 * z).clamp(8.5, 15.5)).weight(Weight::Semibold);
        let phase_st = TextStyle::new((8.6 * z).clamp(7.0, 11.2))
            .weight(Weight::Semibold)
            .mono();
        let meta_st = TextStyle::new((9.0 * z).clamp(7.4, 12.0))
            .weight(Weight::Medium)
            .mono();
        let prev_st = TextStyle::new(prev_font_sz).weight(Weight::Medium).mono();
        let foot_st = TextStyle::new((8.8 * z).clamp(7.2, 11.6))
            .weight(Weight::Semibold)
            .mono();
        let mono_char_st = TextStyle::new((8.4 * z).clamp(6.8, 11.0)).weight(Weight::Bold);

        let node_lay = ui.layout_text(&node_badge, &badge_st);
        let model_lay = ui.layout_text(&model_label, &title_st);
        let phase_lay = ui.layout_text(phase_label, &phase_st);
        let tps_lay = ui.layout_text(&tps_label, &meta_st);
        let tok_lay = (!tok_label.is_empty()).then(|| ui.layout_text(&tok_label, &meta_st));
        let sub_lay = (!sub_badge.is_empty()).then(|| ui.layout_text(&sub_badge, &badge_st));
        let foot_lay = ui.layout_text(&footer_str, &foot_st);
        let monogram_str: String = pod
            .node
            .chars()
            .next()
            .unwrap_or('E')
            .to_ascii_uppercase()
            .to_string();
        let mono_lay = (pod.brand == EndpointBrand::Generic)
            .then(|| ui.layout_text(&monogram_str, &mono_char_st));

        let arc_txt = if phase == SwarmPhase::Prompting {
            let secs = run
                .map(|r| r.started_instant.elapsed().as_secs_f32())
                .unwrap_or(0.0);
            format!("{secs:.1}s")
        } else if tps >= 1.0 {
            format!("{tps:.0}")
        } else {
            String::new()
        };
        let arc_font_sz = if arc_txt.len() >= 3 {
            (6.8 * z).clamp(5.8, 9.6)
        } else {
            (7.8 * z).clamp(6.5, 11.0)
        };
        let arc_num_fit_st = TextStyle::new(arc_font_sz).weight(Weight::Bold).mono();
        let arc_lay = (!arc_txt.is_empty()).then(|| ui.layout_text(&arc_txt, &arc_num_fit_st));
        let prev_lays: Vec<_> = preview_lines
            .iter()
            .map(|l| ui.layout_text(l, &prev_st))
            .collect();

        let pod_elapsed_s = run
            .map(|r| r.started_instant.elapsed().as_secs_f32())
            .unwrap_or(0.0);
        let pod_think_ratio = run
            .map(|r| {
                let th = r.reasoning_tokens as f32;
                let tot = r.effective_completion_tokens().max(r.reasoning_tokens) as f32;
                if tot > 0.0 {
                    (th / tot).clamp(0.0, 1.0)
                } else if r.phase == SwarmPhase::Thinking {
                    1.0
                } else {
                    0.0
                }
            })
            .unwrap_or(0.0);
        let pod_exit_dur = presence::worker_exit(run, phase).1;
        let pod_cooldown_rem = (1.0 - pod.cooldown_elapsed / pod_exit_dur).clamp(0.0, 1.0);

        let mut p = ui.ctx.painter(ui.layer, inner_clip);
        p.opacity = presence;

        // Top row: Brand Emblem Medallion + [node] badge + model name + GPU TPS Ring
        let arc_r = (13.3 * z).clamp(8.2, 18.5);
        let arc_center = vec2(inner.max.x - arc_r - 1.0, inner.min.y + arc_r + 1.0);

        let remote_url = live.snapshot.as_ref().and_then(|s| {
            s.remote_nodes
                .iter()
                .find(|rn| rn.name.eq_ignore_ascii_case(&pod.node))
                .map(|rn| rn.url.as_str())
        });
        let pod_brand_tex = brands.image_for(&pod.node, &pod.model, remote_url, Some(pod.backend));
        let emb_r = (8.8 * z).clamp(5.8, 12.2);
        let emb_center = vec2(inner.min.x + emb_r, inner.min.y + emb_r + 1.0);
        draw_brand_emblem(
            &mut p,
            emb_center,
            emb_r,
            pod.brand,
            pod_brand_tex,
            node_col,
            mono_lay.as_ref(),
        );

        let nb_w = node_lay.size.x + 7.0 * z;
        let nb_h = (16.0 * z).clamp(11.0, 21.0);
        let nb_rect = Rect::from_min_size(
            vec2(emb_center.x + emb_r + 4.5 * z, emb_center.y - nb_h * 0.5),
            vec2(nb_w, nb_h),
        );
        p.fill(
            nb_rect,
            Corner::Radius(4.5 * z),
            BG_BLACK.lerp(node_col, 0.14).alpha(0.84),
        );
        p.stroke(nb_rect, Corner::Radius(4.5 * z), 1.0, node_col.alpha(0.75));
        p.text_centered(nb_rect, &node_lay, glass_label(node_col), 1.0);

        let model_x = nb_rect.max.x + 5.0 * z;
        let model_max_x = arc_center.x - arc_r - 5.0 * z;
        if model_max_x > model_x + 14.0 {
            let model_clip = Rect {
                min: vec2(model_x, inner.min.y),
                max: vec2(model_max_x, inner.min.y + 22.0 * z),
            }
            .intersect(inner_clip);
            let old_clip = p.clip;
            p.clip = model_clip;
            p.text(
                vec2(model_x, nb_rect.center().y - model_lay.size.y * 0.5),
                &model_lay,
                TEXT_PRIMARY,
            );
            p.clip = old_clip;
        }

        draw_tps_phase_arc(
            &mut p,
            arc_center,
            arc_r,
            (2.6 * z).clamp(1.5, 3.6),
            phase,
            tps,
            pod_elapsed_s,
            pod_think_ratio,
            pod_cooldown_rem,
            arc_col,
            arc_lay.as_ref(),
        );

        // Status row
        let row2_y = inner.min.y + (26.0 * z).max(nb_h + 6.0 * z);
        let ph_h = (16.0 * z).clamp(11.5, 20.5);
        let ph_w = phase_lay.size.x + 15.0 * z;
        let ph_rect = Rect::from_min_size(vec2(inner.min.x, row2_y), vec2(ph_w, ph_h));
        p.fill(ph_rect, Corner::Capsule, BG_BLACK.alpha(0.75));
        p.stroke(ph_rect, Corner::Capsule, 1.0, phase_col.alpha(0.55));
        let dot_c = vec2(ph_rect.min.x + 6.5 * z, ph_rect.center().y);
        p.fill(
            Rect::from_center_size(dot_c, Vec2::splat((4.8 * z).clamp(3.0, 6.2))),
            Corner::Capsule,
            phase_col,
        );
        p.text(
            vec2(
                dot_c.x + 4.5 * z,
                ph_rect.center().y - phase_lay.size.y * 0.5,
            ),
            &phase_lay,
            TEXT_PRIMARY,
        );

        let sub_reserved = sub_lay
            .as_ref()
            .map(|sl| sl.size.x + 13.0 * z)
            .unwrap_or(0.0);
        let row2_right_limit = inner.max.x - sub_reserved;
        let mut sx = ph_rect.max.x + 5.5 * z;
        let cy2 = ph_rect.center().y;
        if sx + tps_lay.size.x <= row2_right_limit + 2.0 {
            p.text(
                vec2(sx, cy2 - tps_lay.size.y * 0.5),
                &tps_lay,
                if tps > 0.0 { glass_label(DOT_OK) } else { TEXT_SECONDARY },
            );
            sx += tps_lay.size.x + 5.0 * z;
            if let Some(ref tl) = tok_lay
                && sx + tl.size.x <= row2_right_limit
            {
                p.text(vec2(sx, cy2 - tl.size.y * 0.5), tl, TEXT_SECONDARY);
            }
        }
        if let Some(ref sl) = sub_lay {
            let sw = sl.size.x + 10.0 * z;
            let sx_pill = inner.max.x - sw;
            // Guard against overlapping the phase pill (`STREAMING` / `THINKING`) when zoomed out!
            if sx_pill >= ph_rect.max.x + 3.0 {
                let sr = Rect::from_min_size(vec2(sx_pill, row2_y), vec2(sw, ph_h));
                p.fill(sr, Corner::Capsule, node_col.alpha(0.20));
                p.stroke(sr, Corner::Capsule, 1.0, node_col.alpha(0.68));
                p.text_centered(sr, sl, glass_label(node_col), 1.0);
            }
        }

        // Micro-footer reserved strictly at bottom (ZERO overlap with rolling preview!)
        let foot_h = (foot_lay.size.y + 4.0 * z).clamp(11.0, 18.0);
        let foot_y = inner.max.y - foot_lay.size.y;
        let prev_top = ph_rect.max.y + 5.5 * z;
        let prev_bottom = (inner.max.y - foot_h - 3.5 * z).max(prev_top);
        let prev_rect = Rect {
            min: vec2(inner.min.x, prev_top),
            max: vec2(inner.max.x, prev_bottom),
        };
        if prev_rect.height() >= 14.0 {
            p.fill(prev_rect, Corner::Radius(6.5 * z), BG_BLACK.alpha(0.68));
            p.stroke(prev_rect, Corner::Radius(6.5 * z), 1.0, BORDER_SUBTLE);

            let text_clip = prev_rect.shrink((4.0 * z).max(2.0)).intersect(inner_clip);
            if text_clip.is_positive() {
                let old_clip = p.clip;
                p.clip = text_clip;
                let line_step = (12.2 * z).clamp(9.2, 16.0);
                let mut ly = text_clip.min.y + 0.5;
                for lay in &prev_lays {
                    if ly + 6.0 > text_clip.max.y {
                        break;
                    }
                    p.text(vec2(text_clip.min.x + 2.0, ly), lay, glass_label(preview_col));
                    ly += line_step;
                }
                p.clip = old_clip;
            }
        }

        // Bottom 1-line GPU Thermal / Power / VRAM / Remote / CLOUD · BYOK micro-footer
        let foot_col = if thermal_warn {
            DOT_WARN
        } else if pod.brand.is_cloud_vendor() {
            glass_label(node_col)
        } else {
            TEXT_SECONDARY
        };
        let foot_dot_r = (2.2 * z).clamp(1.5, 3.0);
        let foot_dot_c = vec2(inner.min.x + foot_dot_r + 1.0, foot_y + foot_lay.size.y * 0.5);
        p.fill(
            Rect::from_center_size(foot_dot_c, Vec2::splat(foot_dot_r * 2.0)),
            Corner::Capsule,
            if thermal_warn {
                DOT_WARN
            } else {
                node_col.alpha(0.75)
            },
        );
        let foot_text_x = foot_dot_c.x + foot_dot_r + 4.5 * z;
        p.text(vec2(foot_text_x, foot_y), &foot_lay, foot_col);

        // Right-aligned live per-endpoint ECG throughput sparkline (strictly bounded to free space)
        let spark_avail = inner.max.x - (foot_text_x + foot_lay.size.x + 8.0 * z);
        if spark_avail >= 26.0 * z && pod.tps_history.len() >= 2 {
            let sw = spark_avail.clamp(26.0 * z, 54.0 * z);
            let sh = (10.5 * z).clamp(7.0, 13.0);
            let spark_rect = Rect::from_min_size(
                vec2(inner.max.x - sw, foot_y + foot_lay.size.y * 0.5 - sh * 0.5),
                vec2(sw, sh),
            );
            draw_tps_sparkline(
                &mut p,
                spark_rect,
                &pod.tps_history,
                arc_col,
                !phase.is_terminal(),
            );
        }
    }
}

/// Pure-vector Apple Dark OLED ECG throughput sparkline (`tok/s` history).
/// Draws a subtle baseline, translucent area stems, soft bloom stroke, crisp bright line,
/// and a glowing live endpoint marker when active.
pub(super) fn draw_tps_sparkline(
    p: &mut Painter<'_>,
    rect: Rect,
    samples: &VecDeque<f32>,
    color: Color,
    active: bool,
) {
    if rect.width() < 10.0 || rect.height() < 5.0 || samples.len() < 2 {
        return;
    }
    let max_val = samples
        .iter()
        .copied()
        .fold(0.0_f32, f32::max);
    let baseline_y = rect.max.y - 1.0;
    p.line(
        vec2(rect.min.x, baseline_y),
        vec2(rect.max.x, baseline_y),
        0.75,
        color.alpha(0.16),
    );
    if max_val <= 0.5 {
        return;
    }

    let scale_max = (max_val * 1.12).max(20.0);
    let n = samples.len();
    let step_x = rect.width() / (n - 1) as f32;
    let usable_h = (rect.height() - 2.5).max(2.0);
    let mut prev_pt: Option<Vec2> = None;
    let mut last_pt = vec2(rect.min.x, baseline_y);

    for (i, &val) in samples.iter().enumerate() {
        let frac_x = i as f32 / (n - 1) as f32;
        let norm = (val.max(0.0) / scale_max).clamp(0.0, 1.0);
        let pt = vec2(
            rect.min.x + i as f32 * step_x,
            baseline_y - norm * usable_h,
        );
        // Gentle tail fade on oldest samples so waveform dissolves cleanly into dark glass
        let tail_fade = (0.35 + 0.65 * frac_x).clamp(0.35, 1.0);

        if norm > 0.03 {
            p.line(
                pt,
                vec2(pt.x, baseline_y),
                (step_x * 0.85).clamp(1.0, 3.0),
                color.alpha(0.11 * tail_fade),
            );
        }
        if let Some(a) = prev_pt {
            p.line(a, pt, 2.4, color.alpha(0.24 * tail_fade));
            p.line(
                a,
                pt,
                1.2,
                color.lerp(TEXT_PRIMARY, 0.28).alpha(0.90 * tail_fade),
            );
        }
        prev_pt = Some(pt);
        last_pt = pt;
    }

    if active {
        p.fill(
            Rect::from_center_size(last_pt, Vec2::splat(5.0)),
            Corner::Capsule,
            color.alpha(0.30),
        );
        p.fill(
            Rect::from_center_size(last_pt, Vec2::splat(2.6)),
            Corner::Capsule,
            color.lerp(Color::WHITE, 0.45),
        );
    }
}

// ---------------------------------------------------------------------------
// Pass 3 + 4C: Ring 2 Branching Subagent / Worker Petals
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_subagent_petals(
    ui: &mut Ui,
    clip: Rect,
    viewport_center: Vec2,
    card_mat: Material,
    accent: AccentPreset,
    brands: &BrandTextureAtlas,
    state: &SwarmCanvasState,
    graph: &SwarmGraph,
    wires: &[ComputedWireGeom],
) {
    let z = state.camera.zoom;

    for petal in graph.ordered_petals() {
        let run = graph.runs.get(&petal.request_id);
        let focus_dim = state
            .focused_core_key
            .as_deref()
            .map(|fk| {
                if run.is_some_and(|r| SwarmGraph::normalize_orch_key(&r.orchestrator) == fk) {
                    1.0
                } else {
                    0.18
                }
            })
            .unwrap_or(1.0);
        let presence = (ease_out_cubic(petal.spawn_t) * petal.fade_t * focus_dim).clamp(0.0, 1.0);
        if presence <= 0.02 {
            continue;
        }
        let scale = lerp(0.80, 1.0, ease_out_cubic(petal.spawn_t));
        let petal_rect = state
            .camera
            .world_rect_to_screen(petal.pos, PETAL_SIZE * scale, viewport_center);
        if !petal_rect.expand(24.0).intersects(&clip) {
            continue;
        }

        let phase = run.map(|r| r.phase).unwrap_or(SwarmPhase::Done);
        let tps = run.map(SwarmRun::effective_tps).unwrap_or(0.0);
        let wire = wires.iter().find(|w| w.is_ring2 && w.request_id == petal.request_id);
        let phase_col = phase_primary_color(phase, accent);
        let motion = !ui.ctx.theme.reduce_motion && !phase.is_terminal();
        let petal_brand = wire.map(|w| w.brand).or_else(|| run.map(|r| r.brand)).unwrap_or(EndpointBrand::Generic);
        let parent_col = wire.map_or(phase_col, |w| w.node_color);
        let petal_accent = route_ink(petal_brand, petal.order_idx, phase, parent_col, phase_col);

        let is_selected =
            matches!(&state.selection, Some(SwarmSelection::Petal(id)) if id == &petal.request_id);
        let is_hovered =
            matches!(&state.hovered, HitTarget::Petal(id) if id == &petal.request_id);

        let entry_port = wire
            .map(|w| w.p3_screen)
            .unwrap_or_else(|| petal_rect.center());

        let corner = Corner::Radius((13.0 * z).clamp(7.0, 18.0));
        let glass_id = ui.make_id(("swarm_petal_glass", &petal.request_id));
        let glow_strength = if is_selected {
            0.72
        } else if !phase.is_terminal() {
            0.46 + petal.flash_t * 0.30
        } else {
            0.14 + petal.flash_t * 0.32
        };

        let petal_hi = petal_brand.action_ink(
            petal_accent.lerp(Color::WHITE, 0.30),
            petal.order_idx.wrapping_add(1),
            if phase.is_terminal() { 0.08 } else { 0.46 },
        );
        let mut petal_mat = card_mat;
        if !ui.ctx.theme.reduce_transparency {
            let tint = brand_ink::action_glass(petal_brand, phase, phase_col, petal_accent);
            petal_mat.tint = Some(tint.alpha(if petal_brand == EndpointBrand::Kimi {
                0.86
            } else {
                0.78
            }));
        }

        let mut g = Glass::new(petal_rect, corner, petal_mat)
            .presence(presence)
            .glow(entry_port, glow_strength);
        ui.ctx.prepare_glass(glass_id, &mut g, false);

        {
            let mut p = ui.ctx.painter(ui.layer, clip);
            p.opacity = presence;
            p.glass(&g);

            if !phase.is_terminal() || is_selected || is_hovered {
                p.stroke(
                    petal_rect.expand((1.1 * z).clamp(0.7, 1.8)),
                    corner,
                    (2.3 * z).clamp(1.4, 3.0),
                    petal_accent.alpha(if is_selected { 0.28 } else { 0.18 }),
                );
            }

            let bar_inset = (12.0 * z).clamp(5.0, 16.0);
            let palette = brand_ink::active_palette(petal_brand, phase, false);
            if palette.is_none() && petal_rect.width() > bar_inset * 2.0 + 12.0 {
                let top_y = petal_rect.min.y + 1.2;
                let bar_w = (1.8 * z).clamp(1.1, 2.4);
                let bar_a = if !phase.is_terminal() || is_selected {
                    0.88
                } else {
                    0.46
                };
                let x0 = petal_rect.min.x + bar_inset;
                let x1 = petal_rect.max.x - bar_inset;
                let xm = (x0 + x1) * 0.5;
                p.line(vec2(x0, top_y), vec2(xm, top_y), bar_w, petal_accent.alpha(bar_a));
                p.line(vec2(xm, top_y), vec2(x1, top_y), bar_w, petal_hi.alpha(bar_a));
            }

            let stroke_col = if is_selected {
                petal_hi.lerp(TEXT_PRIMARY, 0.25).alpha(0.98)
            } else if is_hovered {
                petal_hi.alpha(0.88)
            } else if !phase.is_terminal() {
                petal_accent.lerp(petal_hi, 0.18).alpha(0.76)
            } else {
                petal_accent.alpha(0.46)
            };
            p.stroke(
                petal_rect,
                corner,
                if is_selected {
                    1.8
                } else if !phase.is_terminal() {
                    1.4
                } else {
                    1.15
                },
                stroke_col,
            );
            if let Some(ink) = palette {
                brand_ink::frame(&mut p, petal_rect, (13.0 * z).clamp(7.0, 18.0), ink, petal_accent, is_hovered || is_selected);
            }
            if motion && let Some(a) = graph.wire_anims.get(&petal.request_id) {
                a.sweep.draw(&mut p, petal_rect, (13.0 * z).clamp(7.0, 18.0), entry_port, petal_brand, petal_accent);
            }
        }

        let pad = (8.0 * z).clamp(4.0, 12.0);
        let inner = petal_rect.shrink(pad);
        let inner_clip = inner.intersect(clip);
        if !inner_clip.is_positive() || inner.width() < 44.0 {
            continue;
        }

        let task_tag = run
            .and_then(|r| r.task_type.as_deref())
            .map(|t| truncate_chars(t, 10));
        let tps_str = if let Some(r) = run && tps > 0.0 {
            run_speed_label(r)
        } else {
            phase.label().to_ascii_lowercase()
        };
        let prev_font_sz = (8.8 * z).clamp(7.2, 11.5);
        let prev_cols = (((inner.width() - 10.0 * z) / (prev_font_sz * 0.62)).floor() as usize)
            .clamp(10, 26);
        let (preview_lines, preview_col) = run_rolling_preview(run, 2, prev_cols);

        let lbl_st = TextStyle::new((10.5 * z).clamp(8.0, 14.0)).weight(Weight::Semibold);
        let tag_st = TextStyle::new((8.5 * z).clamp(7.0, 11.5))
            .weight(Weight::Medium)
            .mono();
        let prev_st = TextStyle::new(prev_font_sz).weight(Weight::Medium).mono();

        let badge_lay = ui.layout_text(&petal.badge_label, &lbl_st);
        let task_lay = task_tag.as_deref().map(|t| ui.layout_text(t, &tag_st));
        let show_child_model = run.is_some_and(|r| {
            matches!(&petal.parent, PetalParent::Petal(_))
                || graph
                    .pods
                    .get(&petal.endpoint_id)
                    .is_some_and(|pod| !pod.model.eq_ignore_ascii_case(&r.model))
        });
        let child_model_lay = if show_child_model {
            run.filter(|r| !r.model.trim().is_empty()).map(|r| {
                let short_m = r.model.rsplit('/').next().unwrap_or(&r.model);
                ui.layout_text(&truncate_chars(short_m, 12), &tag_st)
            })
        } else {
            None
        };
        let tps_lay = ui.layout_text(&tps_str, &tag_st);
        let prev_lays: Vec<_> = preview_lines
            .iter()
            .map(|l| ui.layout_text(l, &prev_st))
            .collect();

        let petal_elapsed_s = run
            .map(|r| r.started_instant.elapsed().as_secs_f32())
            .unwrap_or(0.0);
        let petal_think_ratio = run
            .map(|r| {
                let th = r.reasoning_tokens as f32;
                let tot = r.effective_completion_tokens().max(r.reasoning_tokens) as f32;
                if tot > 0.0 {
                    (th / tot).clamp(0.0, 1.0)
                } else if r.phase == SwarmPhase::Thinking {
                    1.0
                } else {
                    0.0
                }
            })
            .unwrap_or(0.0);
        let petal_exit_dur = presence::worker_exit(run, phase).1;
        let petal_cooldown_rem = (1.0 - petal.cooldown_elapsed / petal_exit_dur).clamp(0.0, 1.0);

        let petal_mono_ch: String = run
            .map(|r| r.node.as_str())
            .unwrap_or(&petal.badge_label)
            .chars()
            .next()
            .unwrap_or('S')
            .to_ascii_uppercase()
            .to_string();
        let petal_mono_lay = (petal_brand == EndpointBrand::Generic).then(|| {
            ui.layout_text(
                &petal_mono_ch,
                &TextStyle::new((8.0 * z).clamp(6.5, 11.0)).weight(Weight::Bold),
            )
        });

        let mut p = ui.ctx.painter(ui.layer, inner_clip);
        p.opacity = presence;

        let mini_r = (8.0 * z).clamp(5.5, 11.0);
        let mini_c = vec2(inner.max.x - mini_r - 1.0, inner.min.y + mini_r + 1.0);
        draw_tps_phase_arc(
            &mut p,
            mini_c,
            mini_r,
            (2.0 * z).clamp(1.2, 2.8),
            phase,
            tps,
            petal_elapsed_s,
            petal_think_ratio,
            petal_cooldown_rem,
            petal_accent,
            None,
        );

        let petal_brand_tex = run.and_then(|r| {
            brands.image_for(&r.node, &r.model, None, Some(r.backend))
        });
        let row1_cy = mini_c.y;
        let emb_r = (7.6 * z).clamp(5.0, 10.0);
        let emb_c = vec2(inner.min.x + emb_r, row1_cy);
        draw_brand_emblem(
            &mut p,
            emb_c,
            emb_r,
            petal_brand,
            petal_brand_tex,
            if phase == SwarmPhase::Error {
                DOT_BAD
            } else {
                petal_accent
            },
            petal_mono_lay.as_ref(),
        );
        let name_x = emb_c.x + emb_r + 4.5 * z;
        let name_max_x = (mini_c.x - mini_r - 4.0 * z).max(name_x + 12.0);
        {
            let old_clip = p.clip;
            p.clip = Rect {
                min: vec2(name_x, inner.min.y),
                max: vec2(name_max_x, inner.max.y),
            }
            .intersect(inner_clip);
            p.text(
                vec2(name_x, row1_cy - badge_lay.size.y * 0.5),
                &badge_lay,
                TEXT_PRIMARY,
            );
            p.clip = old_clip;
        }

        let row2_y = inner.min.y + (19.0 * z).max(mini_r * 2.0 + 3.0 * z);
        let mut mx = inner.min.x;
        if let Some(ref m_lay) = child_model_lay {
            p.text(
                vec2(mx, row2_y),
                m_lay,
                glass_label(petal_accent),
            );
            mx += m_lay.size.x + 6.0 * z;
        }
        if let Some(ref tl) = task_lay {
            p.text(vec2(mx, row2_y), tl, glass_label(petal_accent));
            mx += tl.size.x + 6.0 * z;
        }
        p.text(
            vec2(mx, row2_y),
            &tps_lay,
            if tps > 0.0 { glass_label(DOT_OK) } else { TEXT_SECONDARY },
        );

        let prev_top = row2_y + tps_lay.size.y + 4.0 * z;
        let prev_rect = Rect {
            min: vec2(inner.min.x, prev_top),
            max: inner.max,
        };
        if prev_rect.height() >= 12.0 {
            p.fill(prev_rect, Corner::Radius(5.5 * z), BG_BLACK.alpha(0.68));
            let text_clip = prev_rect.shrink((3.0 * z).max(1.5)).intersect(inner_clip);
            if text_clip.is_positive() {
                p.clip = text_clip;
                let step = (11.5 * z).clamp(8.5, 14.5);
                let mut ly = text_clip.min.y + 0.5;
                for lay in &prev_lays {
                    if ly + 5.0 > text_clip.max.y {
                        break;
                    }
                    p.text(vec2(text_clip.min.x + 1.5, ly), lay, glass_label(preview_col));
                    ly += step;
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Pass 4D: Context-Anchored Tool & Verify Sparks (~106×24pt Liquid Glass Pills)
// ---------------------------------------------------------------------------

pub(super) fn draw_tool_sparks(
    ui: &mut Ui,
    clip: Rect,
    viewport_center: Vec2,
    glass_mat: Material,
    state: &SwarmCanvasState,
    graph: &SwarmGraph,
) {
    let z = state.camera.zoom;
    if z < SPARK_MIN_ZOOM {
        return;
    }
    let pill_mat = swarm_pill_glass_material(glass_mat, ui.ctx.theme.reduce_transparency);
    let font_sz = (9.2 * z.clamp(0.76, 1.12)).clamp(7.5, 11.2);
    let st = TextStyle::new(font_sz).weight(Weight::Semibold).mono();

    let cores = graph.active_cores();
    for sp in graph.ordered_sparks() {
        if !graph.spark_anchor_alive(&sp.anchor) {
            continue;
        }
        let focus_dim = state
            .focused_core_key
            .as_deref()
            .map(|fk| match &sp.anchor {
                SparkAnchor::Core(ck) => {
                    if ck == fk { 1.0 } else { 0.18 }
                }
                SparkAnchor::Pod(ep) => {
                    if graph
                        .pods
                        .get(ep)
                        .is_some_and(|p| graph.pod_owning_cores(p, &cores).iter().any(|(ck, _)| ck == fk))
                    {
                        1.0
                    } else {
                        0.18
                    }
                }
                SparkAnchor::Petal(rid) => {
                    if graph
                        .runs
                        .get(rid)
                        .is_some_and(|r| SwarmGraph::normalize_orch_key(&r.orchestrator) == fk)
                    {
                        1.0
                    } else {
                        0.18
                    }
                }
            })
            .unwrap_or(1.0);
        let presence = (ease_out_cubic(sp.spawn_t) * sp.fade_t * focus_dim).clamp(0.0, 1.0);
        if presence <= 0.05 {
            continue;
        }
        let sc = lerp(0.84, 1.0, ease_out_cubic(sp.spawn_t));
        let sp_rect = state
            .camera
            .world_rect_to_screen(sp.pos, SPARK_SIZE * sc, viewport_center);
        if !sp_rect.expand(14.0).intersects(&clip) {
            continue;
        }

        let is_selected = matches!(&state.selection, Some(SwarmSelection::Spark(id)) if id == &sp.id);
        let is_hovered = matches!(&state.hovered, HitTarget::Spark(id) if id == &sp.id);
        let brand = graph.anchor_brand(&sp.anchor);
        let col = sp.kind.label_ink(brand);
        let dot = sp.kind.ink(brand, sp.order_idx, 1.0);
        let lay = ui.layout_text(&sp.label, &st);

        let mut mat = pill_mat;
        if !ui.ctx.theme.reduce_transparency {
            mat.tint = Some(BG_SURFACE.lerp(col, 0.14).alpha(0.84));
        }
        let id = ui.make_id(("swarm_spark_glass", &sp.id));
        let mut g = Glass::new(sp_rect, Corner::Capsule, mat).presence(presence);
        if is_selected || is_hovered {
            g = g.glow(sp_rect.center(), 0.65);
        }
        ui.ctx.prepare_glass(id, &mut g, false);

        let mut p = ui.ctx.painter(ui.layer, clip);
        p.opacity = presence;
        p.glass(&g);

        let stroke = if is_selected {
            col.lerp(TEXT_PRIMARY, 0.35).alpha(0.96)
        } else if is_hovered {
            BORDER_STRONG
        } else {
            col.alpha(0.58)
        };
        p.stroke(
            sp_rect,
            Corner::Capsule,
            if is_selected { 1.45 } else { 1.0 },
            stroke,
        );

        let dot_r = (2.6 * z.clamp(0.75, 1.15)).clamp(1.8, 3.4);
        let dot_x = sp_rect.min.x + 8.5 * z.clamp(0.75, 1.12);
        let cy = sp_rect.center().y;
        p.fill(
            Rect::from_center_size(vec2(dot_x, cy), Vec2::splat(dot_r * 2.0)),
            Corner::Capsule,
            dot,
        );
        let tx = dot_x + dot_r + 4.5;
        let lbl_clip = Rect {
            min: vec2(tx, sp_rect.min.y),
            max: vec2(sp_rect.max.x - 5.0, sp_rect.max.y),
        }
        .intersect(clip);
        if lbl_clip.is_positive() {
            p.clip = lbl_clip;
            p.text(
                vec2(tx, cy - lay.size.y * 0.5),
                &lay,
                if is_selected || is_hovered {
                    TEXT_PRIMARY
                } else {
                    glass_label(col)
                },
            );
        }
    }
}

/// Estimates elapsed cycle progress `[0.0, 1.0]` toward `next_run_at_ms` for the circular
/// Task Orb cadence ring so every cron/timer visibly fills up toward its next heartbeat!
pub(super) fn effective_next_run_ms(task: &ScheduledTaskRecord, now_ms: i64) -> Option<i64> {
    if let Some(next_ms) = task.next_run_at_ms
        && next_ms > now_ms
    {
        return Some(next_ms);
    }
    if let Some(ref expr) = task.cron_expr
        && let Ok(rolled) = murmur_core::compute_next_run_ms(expr, now_ms)
    {
        return Some(rolled);
    }
    task.next_run_at_ms
}

fn task_orb_cycle_progress(task: &ScheduledTaskRecord, now_ms: i64) -> f32 {
    if task.state == TaskOrbState::Running {
        return 1.0;
    }
    let Some(next_ms) = effective_next_run_ms(task, now_ms) else {
        return 0.35;
    };
    let remaining = (next_ms - now_ms).max(0) as f64;
    let period_ms = task
        .cron_expr
        .as_deref()
        .and_then(|e| murmur_core::compute_next_run_ms(e, next_ms).ok())
        .map(|following| (following - next_ms).max(5_000) as f64)
        .or_else(|| {
            task.last_run_at_ms
                .map(|last| (next_ms - last).max(5_000) as f64)
        })
        .unwrap_or(((task.timeout_secs.max(60)) * 1_000) as f64);
    (1.0 - (remaining / period_ms)).clamp(0.06, 1.0) as f32
}

/// Draws text strictly clipped inside `win`. If the text fits, centers it; if wider than
/// `win`, smoothly scrolls it left in a seamless continuous marquee loop and returns `true`.
fn draw_marquee_text(
    p: &mut Painter<'_>,
    win: Rect,
    lay: &Rc<TextLayout>,
    color: Color,
    anim_time: f32,
    speed_px: f32,
) -> bool {
    let saved = p.clip;
    p.clip = win.intersect(saved);
    if !p.clip.is_positive() {
        p.clip = saved;
        return false;
    }
    if lay.size.x <= win.width() + 0.5 {
        p.text_centered(win, lay, color, 1.0);
        p.clip = saved;
        return false;
    }
    let gap = 24.0_f32.max(win.width() * 0.28);
    let period = lay.size.x + gap;
    let offset = (anim_time.max(0.0) * speed_px) % period;
    let y = win.center().y - lay.size.y * 0.5;
    let x1 = win.min.x - offset;
    p.text(vec2(x1, y), lay, color);
    p.text(vec2(x1 + period, y), lay, color);
    p.clip = saved;
    true
}

fn compact_ring_countdown(task: &ScheduledTaskRecord, now_ms: i64) -> String {
    match task.state {
        TaskOrbState::Running => {
            let started = task.last_run_at_ms.unwrap_or(task.created_at_ms);
            let elapsed_s = (now_ms.saturating_sub(started) / 1_000).max(0);
            if elapsed_s < 60 {
                format!("{elapsed_s}s")
            } else if elapsed_s < 3_600 {
                format!("{}m", elapsed_s / 60)
            } else {
                "RUN".to_string()
            }
        }
        TaskOrbState::Paused => "II".to_string(),
        TaskOrbState::Done => "OK".to_string(),
        TaskOrbState::Failed => "ERR".to_string(),
        TaskOrbState::Killed => "END".to_string(),
        TaskOrbState::Armed | TaskOrbState::Waiting => {
            if let Some(next_ms) = effective_next_run_ms(task, now_ms) {
                let diff_s = ((next_ms - now_ms).max(0) + 999) / 1_000;
                if diff_s <= 0 {
                    "NOW".to_string()
                } else if diff_s < 60 {
                    format!("{diff_s}s")
                } else if diff_s < 3_600 {
                    format!("{}m", (diff_s + 59) / 60)
                } else {
                    format!("{}h", (diff_s + 3_599) / 3_600)
                }
            } else if task.trigger_kind == TaskTriggerKind::Daemon {
                "ON".to_string()
            } else {
                "ARM".to_string()
            }
        }
    }
}

/// Pass 4E: Bespoke Liquid Glass Task Satellite Cards (matching Pods & Petals in quality,
/// greyed-out translucent glass in standby, bursting alive on heartbeat, fully draggable).
pub(super) fn draw_task_orbs(
    ui: &mut Ui,
    graph: &SwarmGraph,
    state: &SwarmCanvasState,
    card_mat: Material,
    vp_center: Vec2,
    clip: Rect,
) {
    let now_ms = chrono::Utc::now().timestamp_millis();
    let z = state.camera.zoom;
    let orbs = graph.ordered_task_orbs();
    if orbs.is_empty() {
        return;
    }
    let cores = graph.active_cores();

    for orb in orbs {
        let fade = orb.fade_t.clamp(0.0, 1.0);
        if fade <= 0.02 {
            continue;
        }
        if let TaskOrbAnchor::Core(ck) = &orb.anchor
            && !cores.iter().any(|(k, _, _)| k == ck)
        {
            continue;
        }
        let focus_dim = state
            .focused_core_key
            .as_deref()
            .and_then(|fk| match &orb.anchor {
                TaskOrbAnchor::Core(ck) => Some(if ck == fk { 1.0 } else { 0.16 }),
                _ => None,
            })
            .unwrap_or(1.0);
        let fade = fade * focus_dim;
        let sc = lerp(0.84, 1.0, ease_out_cubic(orb.spawn_t));
        let orb_rect = state
            .camera
            .world_rect_to_screen(orb.pos, TASK_ORB_SIZE * sc, vp_center);
        if !orb_rect.expand(48.0).intersects(&clip) {
            continue;
        }
        let is_selected =
            matches!(&state.selection, Some(SwarmSelection::TaskOrb(id)) if id == &orb.task.id);
        let is_hovered = matches!(&state.hovered, HitTarget::TaskOrb(id) if id == &orb.task.id);
        let is_running = orb.task.state == TaskOrbState::Running;
        let is_pulsing = is_running || orb.heartbeat_t > 0.05;
        let is_sleeping = orb.task.state.is_sleeping() && !is_pulsing;

        // Greyed-out frosted glass presence while sleeping; full crisp refraction on heartbeat/hover/select!
        let presence = if is_selected || is_hovered {
            0.96
        } else if is_pulsing {
            0.92 + 0.08 * orb.heartbeat_t
        } else if is_sleeping {
            0.66
        } else {
            0.90
        } * fade;

        let (brand, ink) = task_ink(graph, orb, &cores, is_selected || is_hovered);
        let palette = brand_ink::task_palette(brand, orb.task.state);
        let accent_col = ink(0, 0.36);
        let hi_col = ink(1, 0.62).lerp(Color::WHITE, if is_pulsing { 0.32 } else { 0.22 });

        let is_shell_cmd = orb.task.action_kind == murmur_core::TaskActionKind::Shell
            && orb.task.trigger_kind == TaskTriggerKind::OneShot;
        let kind_tag = if is_shell_cmd {
            "CMD"
        } else {
            match orb.task.trigger_kind {
                TaskTriggerKind::Cron => "CRON",
                TaskTriggerKind::ConditionCheck => "WATCH",
                TaskTriggerKind::Daemon => "DAEMON",
                TaskTriggerKind::OneShot => "ONCE",
                TaskTriggerKind::ExternalHook => "HOOK",
            }
        };
        let status_word = match orb.task.state {
            TaskOrbState::Running => {
                if is_shell_cmd {
                    "RUNNING"
                } else {
                    "FIRING"
                }
            }
            TaskOrbState::Paused => "PAUSED",
            TaskOrbState::Done => "DONE",
            TaskOrbState::Failed => "FAILED",
            TaskOrbState::Killed => "STOPPED",
            TaskOrbState::Armed | TaskOrbState::Waiting => {
                if orb.heartbeat_t > 0.05 {
                    "PULSE"
                } else {
                    "STANDBY"
                }
            }
        };
        let detail_sub = if is_shell_cmd {
            orb.task
                .command
                .as_deref()
                .map(|c| c.split_whitespace().collect::<Vec<_>>().join(" "))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "shell command".to_string())
        } else if orb.task.run_count > 0 {
            format!("{} · {}x", orb.task.cadence_label(), orb.task.run_count)
        } else if let Some(next_ms) = orb.task.next_run_at_ms {
            format!("{} · {}", orb.task.cadence_label(), format_countdown(next_ms, now_ms))
        } else {
            orb.task.cadence_label()
        };
        let ring_txt = compact_ring_countdown(&orb.task, now_ms);
        let cycle_frac = task_orb_cycle_progress(&orb.task, now_ms);

        let badge_st = TextStyle::new((7.6 * z).clamp(6.4, 10.0))
            .weight(Weight::Semibold)
            .mono();
        let name_st = TextStyle::new((10.0 * z).clamp(7.8, 13.5)).weight(Weight::Semibold);
        let status_st = TextStyle::new((7.8 * z).clamp(6.4, 10.2))
            .weight(Weight::Semibold)
            .mono();
        let sub_st = TextStyle::new((8.6 * z).clamp(7.0, 11.0)).weight(Weight::Medium).mono();
        let ring_st = TextStyle::new((6.8 * z).clamp(5.6, 9.2))
            .weight(Weight::Bold)
            .mono();

        let badge_lay = ui.layout_text(kind_tag, &badge_st);
        let name_txt = truncate_chars(&orb.task.name, 19);
        let name_lay = ui.layout_text(&name_txt, &name_st);
        let status_lay = ui.layout_text(status_word, &status_st);
        let sub_lay = ui.layout_text(&truncate_chars(&detail_sub, 20), &sub_st);
        let ring_lay = ui.layout_text(&ring_txt, &ring_st);

        let Some(anchor_c) = graph.task_orb_anchor_pos(&orb.anchor) else { continue };
        let (o_port_w, _) =
            rounded_rect_rim_port(orb.pos, TASK_ORB_SIZE * sc, 13.0 * sc, anchor_c);
        let entry_port = state.camera.world_to_screen(o_port_w, vp_center);

        let radius = (13.0 * z).clamp(7.5, 17.5);
        let corner = Corner::Radius(radius);
        let mut orb_mat = card_mat;
        if !ui.ctx.theme.reduce_transparency {
            let tint_col = if is_running {
                brand_ink::action_glass(brand, SwarmPhase::ToolCalling, SEMANTIC_TEAL, accent_col)
            } else if is_sleeping && !is_selected && !is_hovered {
                BG_SURFACE.lerp(TEXT_MUTED, 0.08)
            } else {
                BG_SURFACE.lerp(accent_col, if is_pulsing { 0.14 } else { 0.07 })
            };
            orb_mat.tint = Some(tint_col.alpha(if is_sleeping { 0.72 } else { 0.84 }));
        }
        let gid = ui.make_id(("swarm_task_orb_glass", &orb.task.id));
        let glow_strength = if is_selected {
            0.74
        } else if is_pulsing {
            0.55 + 0.32 * orb.heartbeat_t
        } else if is_hovered {
            0.48
        } else {
            0.12
        };
        let mut g = Glass::new(orb_rect, corner, orb_mat)
            .presence(presence)
            .glow(entry_port, glow_strength);
        ui.ctx.prepare_glass(gid, &mut g, false);

        {
            let mut p = ui.ctx.painter(ui.layer, clip);
            p.opacity = presence;
            p.glass(&g);

            if orb.task.state == TaskOrbState::Killed {
                let t = 1.0 - orb.fade_t;
                for i in 0..22 {
                    let angle = TAU * i as f32 / 22.0;
                    let offset = vec2(angle.cos() * TASK_ORB_SIZE.x, angle.sin() * TASK_ORB_SIZE.y);
                    let drift = (0.52 + t * (0.18 + (i % 4) as f32 * 0.07)) * z;
                    let at = orb_rect.center() + offset * drift;
                    let radius = (4.0 - t * 3.0) * z;
                    p.fill(Rect::from_center_size(at, Vec2::splat(radius)), Corner::Capsule, ink(i as u64, 0.75));
                }
            } else if is_pulsing {
                let expand = (1.0 - orb.heartbeat_t) * 14.0 * z.clamp(0.6, 1.4);
                let ring_rect = orb_rect.expand(2.5 + expand);
                let ring_alpha = (0.26 + 0.44 * orb.heartbeat_t) * fade;
                p.stroke(
                    ring_rect,
                    Corner::Radius((15.0 * z).clamp(8.5, 20.0)),
                    (1.7 * z).clamp(1.0, 2.4),
                    accent_col.lerp(Color::WHITE, 0.30).alpha(ring_alpha),
                );
            } else if is_selected || is_hovered {
                p.stroke(
                    orb_rect.expand((1.1 * z).clamp(0.7, 1.8)),
                    corner,
                    (2.2 * z).clamp(1.2, 2.8),
                    accent_col.alpha(0.24),
                );
            }

            // Signature 2-tone Liquid Glass top specular bar (matching Pods & Petals!)
            let bar_inset = (12.0 * z).clamp(5.0, 16.0);
            if palette.is_none() && orb_rect.width() > bar_inset * 2.0 + 12.0 {
                let top_y = orb_rect.min.y + 1.2;
                let bar_w = (1.7 * z).clamp(1.0, 2.4);
                let bar_a = if is_pulsing || is_selected { 0.88 } else { 0.42 };
                let x0 = orb_rect.min.x + bar_inset;
                let x1 = orb_rect.max.x - bar_inset;
                let xm = (x0 + x1) * 0.5;
                p.line(vec2(x0, top_y), vec2(xm, top_y), bar_w, accent_col.alpha(bar_a));
                p.line(vec2(xm, top_y), vec2(x1, top_y), bar_w, hi_col.alpha(bar_a));
            }

            let stroke_col = if is_selected {
                hi_col.lerp(TEXT_PRIMARY, 0.25).alpha(0.96)
            } else if is_hovered {
                hi_col.alpha(0.84)
            } else if is_pulsing {
                accent_col.lerp(hi_col, 0.22).alpha(0.82)
            } else {
                accent_col.alpha(0.42)
            };
            p.stroke(
                orb_rect,
                corner,
                if is_selected {
                    1.7
                } else if is_pulsing {
                    1.4
                } else {
                    1.1
                },
                stroke_col,
            );
            if let Some(colors) = palette {
                brand_ink::frame(
                    &mut p, orb_rect, radius, colors, accent_col, is_hovered || is_selected,
                );
            }
        }

        let pad = (8.0 * z).clamp(4.0, 11.0);
        let inner = orb_rect.shrink(pad);
        let inner_clip = inner.intersect(clip);
        if !inner_clip.is_positive() || inner.width() < 56.0 {
            continue;
        }

        let mut p = ui.ctx.painter(ui.layer, inner_clip);
        // Dim the sleeping task's glass separately so its countdown and command
        // stay readable. Preserve the existing selection focus and exit fade.
        p.opacity = fade;

        // Right-aligned bespoke circular Cadence / Countdown Progress Ring (unique to Tasks!)
        let ring_r = (13.0 * z).clamp(8.5, 17.5);
        let ring_c = vec2(inner.max.x - ring_r - 0.5, inner.center().y);
        let ring_w = (2.3 * z).clamp(1.4, 3.1);
        p.fill(
            Rect::from_center_size(ring_c, Vec2::splat(ring_r * 1.92)),
            Corner::Capsule,
            BG_BLACK.alpha(0.54),
        );
        p.arc(
            ring_c,
            ring_r,
            ring_w,
            0.0,
            TAU,
            BG_BLACK.lerp(accent_col, 0.24).alpha(0.76),
            BG_BLACK.lerp(accent_col, 0.24).alpha(0.76),
        );
        let sweep = if is_running {
            TAU * 0.72
        } else if orb.task.trigger_kind == TaskTriggerKind::Daemon {
            let breath = 0.35 + 0.35 * ((state.anim_time * 1.4).sin() * 0.5 + 0.5);
            TAU * breath
        } else {
            (TAU * cycle_frac).max(0.32)
        };
        let start_ang = if is_running {
            -FRAC_PI_2 + state.anim_time * 2.4
        } else {
            -FRAC_PI_2
        };
        let arc_head_col = ink(3, 0.58).lerp(Color::WHITE, if is_pulsing { 0.38 } else { 0.26 });
        p.arc(
            ring_c,
            ring_r,
            ring_w,
            start_ang,
            sweep,
            arc_head_col,
            accent_col.alpha(0.92),
        );
        // Leading-edge glowing tick dot at the head of the countdown progress arc
        let tip_ang = start_ang + sweep;
        let tip_pt = ring_c + vec2(tip_ang.cos(), tip_ang.sin()) * ring_r;
        let tip_r = (2.0 * z).clamp(1.3, 2.8);
        p.fill(
            Rect::from_center_size(tip_pt, Vec2::splat(tip_r * 2.0)),
            Corner::Capsule,
            arc_head_col.lerp(Color::WHITE, 0.45).alpha(0.95),
        );
        p.text_centered(
            Rect::from_center_size(ring_c, Vec2::splat(ring_r * 1.9)),
            &ring_lay,
            if is_pulsing {
                TEXT_PRIMARY
            } else {
                TEXT_SECONDARY.lerp(TEXT_PRIMARY, 0.30)
            },
            1.0,
        );

        // Left-aligned vector Task Medallion (clock hands / radar / daemon orbit)
        let med_r = (7.4 * z).clamp(5.0, 10.0);
        let med_c = vec2(inner.min.x + med_r, inner.min.y + med_r + 1.0);
        p.fill(
            Rect::from_center_size(med_c, Vec2::splat(med_r * 2.0)),
            Corner::Capsule,
            BG_BLACK.lerp(accent_col, 0.16).alpha(0.84),
        );
        p.stroke(
            Rect::from_center_size(med_c, Vec2::splat(med_r * 2.0)),
            Corner::Capsule,
            1.0,
            accent_col.alpha(if is_pulsing { 0.88 } else { 0.52 }),
        );
        let icon_col = accent_col.lerp(Color::WHITE, if is_pulsing { 0.45 } else { 0.25 });
        if is_shell_cmd {
            // Crisp vector terminal `>_` prompt chevron for live running shell commands
            let s = med_r * 0.42;
            let lw = (1.25 * z).clamp(0.9, 1.8);
            let p_top = med_c + vec2(-s * 0.9, -s * 0.65);
            let p_mid = med_c + vec2(-s * 0.1, 0.0);
            let p_bot = med_c + vec2(-s * 0.9, s * 0.65);
            p.line(p_top, p_mid, lw, icon_col);
            p.line(p_mid, p_bot, lw, icon_col);
            p.line(
                med_c + vec2(s * 0.15, s * 0.55),
                med_c + vec2(s * 0.95, s * 0.55),
                lw,
                icon_col,
            );
        } else {
            match orb.task.trigger_kind {
                TaskTriggerKind::ConditionCheck => {
                    p.fill(
                        Rect::from_center_size(med_c, Vec2::splat((2.8 * z).clamp(1.8, 3.8))),
                        Corner::Capsule,
                        icon_col,
                    );
                    p.arc(
                        med_c,
                        med_r * 0.58,
                        (1.1 * z).clamp(0.8, 1.6),
                        -0.9,
                        1.8,
                        icon_col,
                        icon_col.alpha(0.4),
                    );
                }
                TaskTriggerKind::Daemon => {
                    p.arc(
                        med_c,
                        med_r * 0.52,
                        (1.2 * z).clamp(0.8, 1.7),
                        -0.4,
                        2.2,
                        icon_col,
                        icon_col,
                    );
                    p.arc(
                        med_c,
                        med_r * 0.52,
                        (1.2 * z).clamp(0.8, 1.7),
                        PI - 0.4,
                        2.2,
                        icon_col.alpha(0.65),
                        icon_col.alpha(0.65),
                    );
                }
                _ => {
                    let h_len = med_r * 0.48;
                    let m_len = med_r * 0.62;
                    p.line(
                        med_c,
                        med_c + vec2(0.0, -m_len),
                        (1.2 * z).clamp(0.9, 1.8),
                        icon_col,
                    );
                    p.line(
                        med_c,
                        med_c + vec2(h_len * 0.85, h_len * 0.45),
                        (1.2 * z).clamp(0.9, 1.8),
                        icon_col,
                    );
                }
            }
        }

        // Row 1: [CRON] pill + bold Task Name
        let text_max_x = (ring_c.x - ring_r - 5.0 * z).max(med_c.x + med_r + 12.0);
        let nb_w = badge_lay.size.x + 6.5 * z;
        let nb_h = (13.0 * z).clamp(9.5, 17.0);
        let nb_rect = Rect::from_min_size(
            vec2(med_c.x + med_r + 4.5 * z, med_c.y - nb_h * 0.5),
            vec2(nb_w, nb_h),
        );
        if nb_rect.max.x < text_max_x {
            p.fill(
                nb_rect,
                Corner::Radius(4.0 * z),
                BG_BLACK.lerp(accent_col, 0.14).alpha(0.82),
            );
            p.stroke(nb_rect, Corner::Radius(4.0 * z), 0.9, accent_col.alpha(0.62));
            p.text_centered(nb_rect, &badge_lay, glass_label(accent_col), 1.0);
        }
        let name_x = (nb_rect.max.x + 4.5 * z).min(text_max_x);
        if text_max_x > name_x + 8.0 {
            let old_clip = p.clip;
            p.clip = Rect {
                min: vec2(name_x, inner.min.y),
                max: vec2(text_max_x, inner.min.y + 20.0 * z),
            }
            .intersect(inner_clip);
            p.text(
                vec2(name_x, med_c.y - name_lay.size.y * 0.5),
                &name_lay,
                TEXT_PRIMARY,
            );
            p.clip = old_clip;
        }

        // Row 2: Live status pill (`STANDBY` / `FIRING`) + cadence/run count
        let row2_y = inner.max.y - (15.0 * z).clamp(11.0, 19.0);
        let st_h = (14.0 * z).clamp(10.0, 18.0);
        let st_w = status_lay.size.x + 13.0 * z;
        let st_rect = Rect::from_min_size(vec2(inner.min.x, row2_y), vec2(st_w, st_h));
        p.fill(st_rect, Corner::Capsule, BG_BLACK.alpha(0.72));
        p.stroke(st_rect, Corner::Capsule, 0.9, accent_col.alpha(0.48));
        let dot_c = vec2(st_rect.min.x + 5.5 * z, st_rect.center().y);
        p.fill(
            Rect::from_center_size(dot_c, Vec2::splat((4.0 * z).clamp(2.6, 5.4))),
            Corner::Capsule,
            accent_col,
        );
        p.text(
            vec2(dot_c.x + 4.0 * z, st_rect.center().y - status_lay.size.y * 0.5),
            &status_lay,
            if is_pulsing { TEXT_PRIMARY } else { TEXT_SECONDARY },
        );

        let sub_x = st_rect.max.x + 5.0 * z;
        if text_max_x > sub_x + 8.0 {
            let old_clip = p.clip;
            p.clip = Rect {
                min: vec2(sub_x, row2_y - 1.0),
                max: vec2(text_max_x, inner.max.y + 1.0),
            }
            .intersect(inner_clip);
            p.text(
                vec2(sub_x, st_rect.center().y - sub_lay.size.y * 0.5),
                &sub_lay,
                TEXT_SECONDARY,
            );
            p.clip = old_clip;
        }
    }
}

// ---------------------------------------------------------------------------
// Pass 5: Clickable Mid-Wire Glass Pills
// ---------------------------------------------------------------------------

pub(super) fn draw_wire_pills(
    ui: &mut Ui,
    clip: Rect,
    glass_mat: Material,
    accent: AccentPreset,
    wires: &[ComputedWireGeom],
    anims: &HashMap<String, WireAnimState>,
    zoom: f32,
) {
    if zoom < 0.48 {
        return;
    }
    let pill_mat = swarm_pill_glass_material(glass_mat, ui.ctx.theme.reduce_transparency);
    let font_sz = (9.5 * zoom.clamp(0.76, 1.12)).clamp(7.8, 11.5);
    let st = TextStyle::new(font_sz).weight(Weight::Semibold).mono();

    for w in wires {
        if w.alpha <= 0.12 || !w.pill_rect.is_positive() || !w.pill_rect.intersects(&clip) {
            continue;
        }
        let packet_in_flight = anims
            .get(&w.request_id)
            .and_then(|a| a.prompt_packet.as_ref())
            .is_some();
        let wire_still_deploying = anims
            .get(&w.request_id)
            .is_some_and(|a| a.travel_t < 0.92);
        if packet_in_flight || wire_still_deploying {
            continue;
        }
        let col = route_ink(
            w.brand, w.palette_seed, w.phase, w.node_color, phase_primary_color(w.phase, accent),
        );
        let lay = ui.layout_text(&w.pill_label, &st);
        let id = ui.make_id(("swarm_wire_pill", &w.wire_key));
        let mut g = Glass::new(w.pill_rect, Corner::Capsule, pill_mat).presence(w.alpha);
        if w.is_selected || w.is_hovered {
            g = g.glow(w.pill_rect.center(), 0.62);
        }
        ui.ctx.prepare_glass(id, &mut g, false);

        let mut p = ui.ctx.painter(ui.layer, clip);
        p.opacity = w.alpha;
        p.glass(&g);

        let stroke = if w.is_selected {
            col.lerp(TEXT_PRIMARY, 0.40).alpha(0.96)
        } else if w.is_hovered {
            BORDER_STRONG
        } else {
            col.alpha(0.56)
        };
        p.stroke(
            w.pill_rect,
            Corner::Capsule,
            if w.is_selected { 1.45 } else { 1.0 },
            stroke,
        );

        let dot_r = (2.8 * zoom.clamp(0.75, 1.15)).clamp(2.0, 3.6);
        let dot_x = w.pill_rect.min.x + 9.0 * zoom.clamp(0.78, 1.1);
        let cy = w.pill_rect.center().y;
        p.fill(
            Rect::from_center_size(vec2(dot_x, cy), Vec2::splat(dot_r * 2.0)),
            Corner::Capsule,
            col,
        );
        let tx = dot_x + dot_r + 4.5;
        let label_clip = Rect {
            min: vec2(tx, w.pill_rect.min.y),
            max: vec2(w.pill_rect.max.x - 5.0, w.pill_rect.max.y),
        }
        .intersect(clip);
        if label_clip.is_positive() {
            p.clip = label_clip;
            p.text(
                vec2(tx, cy - lay.size.y * 0.5),
                &lay,
                if w.is_selected || w.is_hovered {
                    TEXT_PRIMARY
                } else {
                    SWARM_OUTPUT_INK
                },
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Pass 5B: Traveling Mini Liquid Glass Prompt Capsules (Orchestrator -> Endpoint)
// ---------------------------------------------------------------------------

pub(super) fn draw_traveling_prompt_capsules(
    ui: &mut Ui,
    clip: Rect,
    glass_mat: Material,
    wires: &[ComputedWireGeom],
    anims: &HashMap<String, WireAnimState>,
    zoom: f32,
) {
    if zoom < 0.45 {
        return;
    }
    let font_sz = (9.2 * zoom.clamp(0.76, 1.12)).clamp(7.5, 11.2);
    let st = TextStyle::new(font_sz).weight(Weight::Semibold).mono();
    let reduce = ui.ctx.theme.reduce_transparency;

    for w in wires {
        if w.alpha <= 0.10 {
            continue;
        }
        let Some(pkt) = anims.get(&w.request_id).and_then(|a| a.prompt_packet.as_ref()) else {
            continue;
        };
        let raw_t = pkt.t.clamp(0.0, 1.0);
        // Keep the capsule centered cleanly along the wire interior so it launches outside
        // the Core rim and docks cleanly ahead of the Pod border without overlapping either frame.
        let t = 0.18 + raw_t * 0.60;
        let pos = cubic_bezier(w.p0_screen, w.p1_screen, w.p2_screen, w.p3_screen, t);
        let edge_fade = (raw_t.min(1.0 - raw_t) * 6.5).clamp(0.18, 1.0) * w.alpha;
        let text = format!("→ {}", pkt.snippet);
        let lay = ui.layout_text(&text, &st);
        let cap_w = (lay.size.x + 18.0 * zoom.clamp(0.8, 1.15)).clamp(58.0, 178.0);
        let cap_h = (22.0 * zoom.clamp(0.8, 1.12)).clamp(16.0, 26.0);
        let cap_rect = Rect::from_center_size(pos, vec2(cap_w, cap_h));
        if !cap_rect.expand(24.0).intersects(&clip) {
            continue;
        }

        let col = route_ink(w.brand, w.palette_seed, w.phase, w.node_color, SEMANTIC_TEAL);

        {
            let mut p = ui.ctx.painter(ui.layer, clip);
            p.opacity = edge_fade;
            const WAKE_SEGS: usize = 5;
            let wake_span = 0.11_f32;
            let mut prev = pos;
            for i in 1..=WAKE_SEGS {
                let frac = i as f32 / WAKE_SEGS as f32;
                let fade = (1.0 - frac).powf(1.5);
                let sample_t = (t - wake_span * frac).max(0.0);
                let next = cubic_bezier(w.p0_screen, w.p1_screen, w.p2_screen, w.p3_screen, sample_t);
                let wake = w.brand.action_ink(
                    col, w.palette_seed.wrapping_add(i as u64), if w.phase.is_terminal() { 0.06 } else { 0.58 },
                );
                p.line(
                    prev,
                    next,
                    (6.8 * zoom.clamp(0.6, 1.3)) * (0.35 + fade * 0.85),
                    wake.alpha(0.32 * fade),
                );
                p.line(
                    prev,
                    next,
                    (2.4 * zoom.clamp(0.6, 1.3)) * (0.25 + fade * 0.75),
                    wake.lerp(Color::WHITE, 0.36).alpha(0.82 * fade),
                );
                prev = next;
            }
            p.shadow(
                cap_rect.expand(2.0),
                Corner::Capsule,
                12.0 * zoom.clamp(0.6, 1.3),
                col.alpha(0.42),
            );
        }

        let mut cap_mat = swarm_pill_glass_material(glass_mat, reduce);
        if !reduce {
            cap_mat.tint = Some(BG_SURFACE.lerp(col, 0.22).alpha(0.84));
            cap_mat.rim = 0.66;
        }
        let id = ui.make_id(("swarm_prompt_capsule", &w.wire_key));
        let mut g = Glass::new(cap_rect, Corner::Capsule, cap_mat)
            .presence(edge_fade)
            .glow(pos, 0.78);
        ui.ctx.prepare_glass(id, &mut g, false);

        let mut p = ui.ctx.painter(ui.layer, clip);
        p.opacity = edge_fade;
        p.glass(&g);
        p.stroke(
            cap_rect,
            Corner::Capsule,
            1.25,
            col.lerp(Color::WHITE, 0.35).alpha(0.92),
        );

        let inner_clip = cap_rect.shrink2(vec2(7.0, 2.0)).intersect(clip);
        if inner_clip.is_positive() {
            p.clip = inner_clip;
            p.text_centered(cap_rect, &lay, TEXT_PRIMARY, 1.0);
        }
    }
}

// ---------------------------------------------------------------------------
// Pass 6: Floating Top Liquid Glass HUD Bar (`Live | Replay`)
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_floating_hud_bar(
    ctx: &mut Context,
    hud_rect: Rect,
    glass_mat: Material,
    accent: AccentPreset,
    state: &mut SwarmCanvasState,
    live: &LiveDataState,
    agg: FleetAggregate,
) -> SwarmAction {
    let mut action = SwarmAction::None;
    let mut switched_mode: Option<SwarmMode> = None;
    let mut trigger_connect = false;
    let mut toggle_auto_fit = false;
    let mut toggle_auto_focus = false;
    let mut trigger_arrange = false;
    let mut trigger_clear = false;
    let mut clear_focus_core = false;

    let peer_count = live.swarm_connected_peers.len();
    let active_pods_len = state.active_graph().pods.len();
    let active_runs_len = state.active_graph().runs.len();
    let focused_core_label: Option<String> = state.focused_core_key.as_deref().map(|fk| {
        state
            .active_graph()
            .active_cores()
            .into_iter()
            .find(|(k, _, _)| k == fk)
            .map(|(_, _, st)| {
                let (h, ws) = split_orchestrator_id(&st.name);
                ws.unwrap_or(h)
            })
            .unwrap_or_else(|| fk.to_string())
    });

    Panel::new("swarm_hud_glass", hud_rect)
        .corner(Corner::Radius(14.0))
        .material(glass_mat)
        .padding(0.0)
        .order(Order::Bar)
        .show(ctx, |ui| {
            let avail = ui.available();
            let side_pad = 12.0;
            let row_h = 30.0;
            let row_y = avail.center().y - row_h * 0.5;

            let conn_w = 78.0;
            let fit_w = 74.0;
            let af_w = 82.0;
            let arr_w = 90.0;
            let clr_w = 48.0;
            let gap = 6.0;
            let show_arrange = avail.width() >= 820.0;
            let show_autofocus = avail.width() >= 720.0;

            let mut right_w = conn_w + gap + fit_w + gap + clr_w;
            if show_autofocus {
                right_w += af_w + gap;
            }
            if show_arrange {
                right_w += arr_w + gap;
            }

            let right_x = (avail.max.x - side_pad - right_w).max(avail.min.x + side_pad);
            let right_rect = rect(right_x, row_y, right_w, row_h);
            let left_w = (right_x - (avail.min.x + side_pad) - 10.0).max(120.0);
            let left_rect = rect(avail.min.x + side_pad, row_y, left_w, row_h);

            // Left: `Live | Replay` segmented toggle + status/peer pills
            ui.row_in_rect("swarm_hud_left", left_rect, |ui| {
                ui.spacing = 0.0;
                if let Some(next) = draw_live_replay_toggle(ui, state.mode, accent) {
                    switched_mode = Some(next);
                }
                ui.space(10.0);

                if ui.available_width() > 96.0 {
                    if state.mode == SwarmMode::Replay {
                        let txt = if live.swarm_replay_loading {
                            "Loading spans…".to_string()
                        } else {
                            format!(
                                "{} spans · {}",
                                state.replay.schedule.items.len(),
                                REPLAY_WINDOW_LABELS[state.replay.window_idx]
                            )
                        };
                        draw_rfc_pill(ui, &txt, Some(SEMANTIC_TEAL), true);
                    } else if agg.active_routes > 0 {
                        let txt = format!(
                            "{} active · {}",
                            agg.active_routes,
                            format_compact_tps(agg.aggregate_tps)
                        );
                        draw_rfc_pill(ui, &txt, Some(DOT_OK), true);
                    } else if active_pods_len == 0 {
                        draw_rfc_pill(ui, "IDLE", Some(DOT_IDLE), false);
                    } else {
                        draw_rfc_pill(
                            ui,
                            &format!(
                                "{active_pods_len} node{}",
                                if active_pods_len == 1 { "" } else { "s" }
                            ),
                            Some(DOT_OK),
                            false,
                        );
                    }
                    ui.space(6.0);
                }

                // Live fleet-wide ECG throughput oscilloscope pill beside the status badge
                let fleet_hist = &state.active_graph().fleet_tps_history;
                if fleet_hist.len() >= 2
                    && fleet_hist.iter().any(|&v| v > 0.5)
                    && ui.available_width() > 68.0
                {
                    let spark_pill = ui.allocate(vec2(60.0, 22.0));
                    let sp_col = if state.mode == SwarmMode::Replay {
                        SEMANTIC_TEAL
                    } else if agg.active_routes > 0 {
                        DOT_OK
                    } else {
                        TEXT_MUTED
                    };
                    let mut p = ui.painter();
                    p.fill(spark_pill, Corner::Capsule, BG_BLACK.alpha(0.62));
                    p.stroke(
                        spark_pill,
                        Corner::Capsule,
                        1.0,
                        if agg.active_routes > 0 {
                            sp_col.alpha(0.36)
                        } else {
                            BORDER_SUBTLE
                        },
                    );
                    let wave_rect = spark_pill.shrink2(vec2(8.0, 4.5));
                    draw_tps_sparkline(
                        &mut p,
                        wave_rect,
                        fleet_hist,
                        sp_col,
                        agg.active_routes > 0,
                    );
                    ui.space(6.0);
                }

                if state.mode == SwarmMode::Live && peer_count > 0 && ui.available_width() > 74.0 {
                    draw_rfc_pill(
                        ui,
                        &format!("{peer_count} peer{}", if peer_count == 1 { "" } else { "s" }),
                        Some(SEMANTIC_TEAL),
                        false,
                    );
                    ui.space(6.0);
                }

                if let Some(ref f_lbl) = focused_core_label
                    && ui.available_width() > 96.0
                {
                    let txt = format!("Focus: {} ×", truncate_chars(f_lbl, 14));
                    let w = (ui
                        .layout_text(&txt, &TextStyle::new(10.5).weight(Weight::Semibold).mono())
                        .size
                        .x
                        + 24.0)
                        .clamp(84.0, 172.0);
                    if swarm_compact_pill_btn(ui, &txt, w, true, Some(SEMANTIC_AMBER)) {
                        clear_focus_core = true;
                    }
                }
            });

            // Right: Connect, Auto-Fit, Auto-Focus, Cooldown, Auto-Arrange, Clear
            ui.row_in_rect("swarm_hud_right", right_rect, |ui| {
                ui.spacing = 0.0;
                if swarm_hud_button(ui, "Connect", Some(SEMANTIC_TEAL), conn_w, true, false) {
                    trigger_connect = true;
                }
                ui.space(gap);

                if swarm_hud_button(
                    ui,
                    "Auto-Fit",
                    if state.auto_fit { Some(DOT_OK) } else { None },
                    fit_w,
                    true,
                    state.auto_fit,
                ) {
                    toggle_auto_fit = true;
                }
                ui.space(gap);

                if show_autofocus {
                    if swarm_hud_button(
                        ui,
                        "Auto-Focus",
                        if state.auto_focus { Some(DOT_OK) } else { None },
                        af_w,
                        true,
                        state.auto_focus,
                    ) {
                        toggle_auto_focus = true;
                    }
                    ui.space(gap);
                }

                if show_arrange {
                    if swarm_hud_button(
                        ui,
                        "Auto-Arrange",
                        None,
                        arr_w,
                        active_pods_len > 0,
                        false,
                    ) {
                        trigger_arrange = true;
                    }
                    ui.space(gap);
                }

                let can_clear = active_pods_len > 0 || active_runs_len > 0;
                if swarm_hud_button(ui, "Clear", None, clr_w, can_clear, false) {
                    trigger_clear = true;
                }
            });
        });

    if let Some(next_mode) = switched_mode {
        state.selection = None;
        state.mode = next_mode;
        if next_mode == SwarmMode::Replay {
            let since_ms = compute_replay_since_ms(state.replay.window_idx);
            action = SwarmAction::FetchReplayTraces { since_ms };
            if !live.swarm_replay_spans.is_empty() && state.replay.schedule.items.is_empty() {
                state.replay.schedule = ReplaySchedule::build(&live.swarm_replay_spans);
                state.seek_replay(0.0, live.snapshot.as_ref());
            }
            state.pending_fit_all = true;
        } else {
            state.pending_fit_all = true;
        }
        ctx.request_repaint();
    }
    if trigger_connect {
        action = SwarmAction::OpenWizard;
    }
    if toggle_auto_fit {
        state.auto_fit = !state.auto_fit;
        if state.auto_fit {
            state.fit_all(state.last_viewport_size);
        }
        ctx.request_repaint();
    }
    if toggle_auto_focus {
        state.auto_focus = !state.auto_focus;
        if state.auto_focus
            && let Some(ref sel) = state.selection.clone()
        {
            state.focus_entity(sel);
        }
        ctx.request_repaint();
    }
    if trigger_arrange {
        state.auto_arrange();
        ctx.request_repaint();
    }
    if trigger_clear {
        state.clear_active_topology();
        ctx.request_repaint();
    }
    if clear_focus_core {
        state.focused_core_key = None;
        state.pending_fit_all = true;
        ctx.request_repaint();
    }

    action
}

// ---------------------------------------------------------------------------
// Pass 6B-Live: Floating Color-Coded Fleet Legend & Quick-Jump Dock
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(super) struct FleetDockEntry {
    pub(super) node_key: String,
    pub(super) display_name: String,
    pub(super) color: Color,
    pub(super) active_threads: usize,
    pub(super) live_tps: f64,
    pub(super) online: bool,
    standby: &'static str,
    pub(super) primary_pod_id: Option<String>,
    pub(super) primary_pod_pos: Option<Vec2>,
    pub(super) is_selected: bool,
    pub(super) order_idx: u64,
    shared: Option<SharedMachine>,
}

#[derive(Debug, Clone)]
struct SharedMachine {
    name: String,
    /// Each model with whether it is ready now.
    models: std::collections::BTreeMap<String, bool>,
}

impl FleetDockEntry {
    fn meta_text(&self) -> String {
        match (self.active_threads, self.live_tps >= 1.0) {
            (0, _) => self.standby.to_ascii_lowercase(),
            (1, false) => "active".into(),
            (1, true) => format_compact_tps(self.live_tps),
            (n, false) => format!("{n}× live"),
            (n, true) => format!("{n}× {}", format_compact_tps(self.live_tps)),
        }
    }

    fn health_color(&self) -> Color {
        match self.standby {
            "Ready" => self.color,
            "Offline" => DOT_BAD,
            "Unconfirmed" | "No models" => DOT_WARN,
            _ => DOT_IDLE,
        }
    }
}

pub(super) fn collect_fleet_dock_entries(
    graph: &SwarmGraph,
    snapshot: Option<&DashboardSnapshot>,
    selection: Option<&SwarmSelection>,
) -> Vec<FleetDockEntry> {
    let mut by_key: HashMap<String, FleetDockEntry> = HashMap::new();
    let local_host = snapshot
        .map(|s| s.host.hostname.trim())
        .filter(|h| !h.is_empty());

    let node_key = |node: &str| {
        if snapshot.is_some_and(|snap| is_local_gpu_node(node.trim(), snap)) {
            "local".to_string()
        } else {
            node.trim().to_ascii_lowercase()
        }
    };
    let selected_node_key: Option<String> = match selection {
        Some(SwarmSelection::Pod(ep_id)) => graph
            .pods
            .get(ep_id)
            .map(|p| node_key(&p.node)),
        Some(SwarmSelection::Petal(req_id) | SwarmSelection::Wire(req_id)) => graph
            .runs
            .get(req_id)
            .map(|r| node_key(&r.node)),
        _ => None,
    };

    // 1. Aggregate every live/recent EndpointPod on the canvas with its exact assigned Swarm color
    for pod in graph.pods.values() {
        let key = node_key(&pod.node);
        // A nested child may use a different machine. Count its work on that machine only.
        let (threads, combined_tps) = pod.run_ids.iter()
            .filter_map(|id| graph.runs.get(id))
            .filter(|run| !run.phase.is_terminal() && run.endpoint_id == pod.id)
            .fold((0usize, 0.0), |(n, tps), run| (n + 1, tps + run.effective_tps()));
        let disp = if key == "local" {
            local_host
                .map(|h| truncate_chars(&h.to_ascii_uppercase(), 9))
                .unwrap_or_else(|| "LOCAL".to_string())
        } else {
            truncate_chars(&pod.node.trim().to_ascii_uppercase(), 9)
        };
        let entry = by_key.entry(key.clone()).or_insert_with(|| FleetDockEntry {
            node_key: key.clone(),
            display_name: disp,
            color: pod.color,
            active_threads: 0,
            live_tps: 0.0,
            // A pod is an activity record. Only a probe establishes availability.
            online: false,
            standby: "Unknown",
            primary_pod_id: Some(pod.id.clone()),
            primary_pod_pos: Some(pod.pos),
            is_selected: selected_node_key.as_deref() == Some(key.as_str()),
            order_idx: pod.order_idx,
            shared: None,
        });
        entry.active_threads = entry.active_threads.saturating_add(threads);
        entry.live_tps += combined_tps;
        if threads > 0 && combined_tps >= entry.live_tps * 0.5 {
            entry.primary_pod_id = Some(pod.id.clone());
            entry.primary_pod_pos = Some(pod.pos);
        }
        entry.order_idx = entry.order_idx.min(pod.order_idx);
    }

    // 2. Merge standby nodes from live telemetry snapshot (`local` + `remote_nodes`),
    //    assigning collision-free distinct signature colors even when all endpoints are idle.
    let mut used_hex: HashSet<u32> = by_key.values().map(|e| e.color.to_hex()).collect();
    let pick_distinct_standby = |key: &str, brand: EndpointBrand, used: &mut HashSet<u32>| -> Color {
        if let Some(vc) = brand.vendor_color() {
            used.insert(vc.to_hex());
            return vc;
        }
        if let Some(&mapped) = graph.node_color_map.get(key) {
            used.insert(mapped.to_hex());
            return mapped;
        }
        let start = fnv1a_index(key, DISTINCT_NODE_PALETTE.len());
        let chosen = (0..DISTINCT_NODE_PALETTE.len())
            .map(|off| DISTINCT_NODE_PALETTE[(start + off) % DISTINCT_NODE_PALETTE.len()])
            .find(|c| !used.contains(&c.to_hex()))
            .unwrap_or(DISTINCT_NODE_PALETTE[start]);
        used.insert(chosen.to_hex());
        chosen
    };

    // A child attached directly to a parent on another machine may have no pod of its own.
    for petal in graph.petals.values() {
        let Some(run) = graph.runs.get(&petal.request_id) else { continue };
        if run.phase.is_terminal() || graph.pods.get(&run.endpoint_id)
            .is_some_and(|pod| pod.run_ids.contains(&petal.request_id))
        {
            continue;
        }
        let key = node_key(&run.node);
        let entry = by_key.entry(key.clone()).or_insert_with(|| {
            let brand = infer_endpoint_brand(&run.node, "", run.backend, None, local_host);
            FleetDockEntry {
                color: pick_distinct_standby(&key, brand, &mut used_hex),
                display_name: truncate_chars(&run.node.trim().to_ascii_uppercase(), 9),
                active_threads: 0,
                live_tps: 0.0,
                online: false,
                standby: "Unknown",
                primary_pod_id: None,
                primary_pod_pos: None,
                is_selected: selected_node_key.as_deref() == Some(key.as_str()),
                order_idx: run.order_idx,
                shared: None,
                node_key: key,
            }
        });
        entry.active_threads += 1;
        entry.live_tps += run.effective_tps();
    }

    if let Some(snap) = snapshot {
        let local_key = "local".to_string();
        let local = by_key.entry(local_key.clone()).or_insert_with(|| {
            let disp = local_host
                .map(|h| truncate_chars(&h.to_ascii_uppercase(), 9))
                .unwrap_or_else(|| "LOCAL".to_string());
            let col = pick_distinct_standby(&local_key, EndpointBrand::LocalGpu, &mut used_hex);
            FleetDockEntry {
                node_key: local_key.clone(),
                display_name: disp,
                color: col,
                active_threads: 0,
                live_tps: 0.0,
                online: false,
                standby: "Unknown",
                primary_pod_id: None,
                primary_pod_pos: None,
                is_selected: false,
                order_idx: u64::MAX - 2,
                shared: None,
            }
        });

        (local.online, local.standby) = local_fleet_status(snap);

        for rn in &snap.remote_nodes {
            let key = rn.name.trim().to_ascii_lowercase();
            if key.is_empty() {
                continue;
            }
            let standby = if !rn.online {
                rn.health_label()
            } else if rn.models.is_empty() {
                "No models"
            } else {
                "Ready"
            };
            let entry = by_key.entry(key.clone()).or_insert_with(|| {
                let brand = infer_endpoint_brand(
                    &rn.name,
                    "",
                    BackendKind::Remote,
                    Some(&rn.url),
                    local_host,
                );
                let color = pick_distinct_standby(&key, brand, &mut used_hex);
                FleetDockEntry {
                    node_key: key,
                    display_name: truncate_chars(&rn.name.trim().to_ascii_uppercase(), 9),
                    color,
                    active_threads: 0,
                    live_tps: 0.0,
                    online: rn.online,
                    standby,
                    primary_pod_id: None,
                    primary_pod_pos: None,
                    is_selected: false,
                    order_idx: u64::MAX,
                    shared: None,
                }
            });
            entry.online = rn.online;
            entry.standby = standby;
            // A fresh dashboard can know about requests before their dispatch event arrives.
            if rn.online && rn.active_requests as usize > entry.active_threads {
                entry.active_threads = rn.active_requests as usize;
                entry.live_tps = rn.decode_tps;
            }
        }
    }

    let mut list: Vec<FleetDockEntry> = by_key.into_values().collect();
    list.sort_by(|a, b| {
        let rank = |e: &FleetDockEntry| -> u8 {
            if e.active_threads > 0 {
                0
            } else if e.primary_pod_id.is_some() {
                1
            } else if e.online && e.node_key == "local" {
                2
            } else if e.online {
                3
            } else {
                4
            }
        };
        rank(a)
            .cmp(&rank(b))
            .then_with(|| {
                b.live_tps
                    .partial_cmp(&a.live_tps)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| a.order_idx.cmp(&b.order_idx))
            .then_with(|| a.display_name.cmp(&b.display_name))
    });
    list
}

/// Short chip labels. Several computers of one person start with the same name, as in
/// `Alex (laptop)`, so equal labels show the computer instead, or else how the names end.
fn shared_labels(names: &[&str]) -> Vec<String> {
    let short = |text: &str| truncate_chars(&text.to_uppercase(), 9);
    let device = |name: &str| {
        name.strip_suffix(')').and_then(|name| name.rsplit_once('('))
            .map_or_else(|| short(name), |(_, device)| short(device.trim()))
    };
    let ending = |name: &str| {
        let name: Vec<char> = name.to_uppercase().chars().collect();
        format!("…{}", name[name.len().saturating_sub(8)..].iter().collect::<String>())
    };
    let first: Vec<String> = names.iter().map(|name| short(name)).collect();
    let taken = |labels: &[String], label: &String| labels.iter().filter(|other| *other == label).count() > 1;
    let second: Vec<String> = names.iter().zip(&first)
        .map(|(name, label)| if taken(&first, label) { device(name) } else { label.clone() })
        .collect();
    names.iter().zip(&second)
        .map(|(name, label)| if taken(&second, label) { ending(name) } else { label.clone() })
        .collect()
}

/// Computers lent to projects here, shown also while nobody uses them. They have no
/// pods or probes of their own, so they stay out of node counts and core lights.
pub(super) fn add_shared_machines(entries: &mut Vec<FleetDockEntry>, live: &LiveDataState) {
    // A request that Thisbe carries names its computer, so it belongs to that computer's entry.
    const VIA: &str = "thisbe · ";
    for entry in entries.iter_mut() {
        if let Some(name) = entry.node_key.strip_prefix(VIA) {
            entry.display_name = shared_labels(&[name]).remove(0);
        }
    }
    let Some(lending) = live.lending.as_deref() else {
        return;
    };
    let mut machines: std::collections::BTreeMap<&str, std::collections::BTreeMap<String, bool>> = Default::default();
    for offer in &lending.offers {
        *machines.entry(&offer.machine).or_default().entry(offer.model.clone()).or_default() |= offer.available;
    }
    let labels = shared_labels(&machines.keys().copied().collect::<Vec<_>>());
    for ((name, models), display_name) in machines.into_iter().zip(labels) {
        let known = live.connected && !live.lending_interrupted;
        let online = known && models.values().any(|ready| *ready);
        let standby = if !known { "Unconfirmed" } else if online { "Ready" } else { "Unavailable" };
        let shared = Some(SharedMachine { name: name.to_owned(), models });
        let in_use = format!("{VIA}{}", name.to_ascii_lowercase());
        if let Some(entry) = entries.iter_mut().find(|entry| entry.node_key == in_use) {
            entry.display_name = display_name;
            entry.online = online;
            entry.standby = standby;
            entry.shared = shared;
            continue;
        }
        entries.push(FleetDockEntry {
            // A direct machine may have the same name, and no node name contains a slash.
            node_key: format!("shared/{name}"),
            display_name,
            color: SEMANTIC_TEAL,
            active_threads: 0,
            live_tps: 0.0,
            online,
            standby,
            primary_pod_id: None,
            primary_pod_pos: None,
            is_selected: false,
            order_idx: u64::MAX,
            shared,
        });
    }
    // Ready computers go before direct machines that are offline. Everything else keeps its place.
    entries.sort_by_key(|e| e.active_threads == 0 && e.primary_pod_id.is_none() && !e.online);
}

/// Leaves out this computer if it only runs Murmur: no graphics memory, no model server that
/// answers and no work. A computer with a graphics card stays visible while its server is down.
pub(super) fn hide_modelless_host(entries: &mut Vec<FleetDockEntry>, snapshot: Option<&DashboardSnapshot>) {
    if entries.len() > 1 && snapshot.is_some_and(|snap| local_gpu_memory_gb(snap).1 <= 0.0) {
        entries.retain(|e| {
            e.node_key != "local" || e.standby != "Offline" || e.active_threads > 0 || e.primary_pod_id.is_some()
        });
    }
}

/// One smooth pulse per observed recovery. Repaints never restart it.
fn fleet_recovery_rim(age: Duration, reduce_motion: bool) -> Option<f32> {
    if reduce_motion || age >= Duration::from_millis(700) {
        return None;
    }
    Some((age.as_secs_f32() * std::f32::consts::PI / 0.7).sin())
}

pub(super) fn draw_live_fleet_dock(
    ctx: &mut Context,
    area: Rect,
    usable_w: f32,
    glass_mat: Material,
    brands: &BrandTextureAtlas,
    state: &mut SwarmCanvasState,
    live: &LiveDataState,
) -> Option<(FleetDockEntry, Rect)> {
    let mut entries = collect_fleet_dock_entries(
        &state.live_graph,
        live.snapshot.as_ref(),
        state.selection.as_ref(),
    );
    add_shared_machines(&mut entries, live);
    hide_modelless_host(&mut entries, live.snapshot.as_ref());
    if entries.is_empty() {
        return None;
    }

    let max_dock_w = (usable_w - 68.0).min(area.width() - 68.0);
    if max_dock_w < 150.0 {
        return None;
    }

    let name_st = TextStyle::new(9.2).weight(Weight::Semibold).mono();
    let meta_st = TextStyle::new(8.8).weight(Weight::Medium).mono();
    let chip_h = 22.0;
    let chip_gap = if entries.len() > 5 { 4.5 } else { 6.0 };
    let dock_pad_x = if entries.len() > 5 { 7.0 } else { 10.0 };

    // Pre-measure every pill so the dock hugs its exact content width without clipping
    struct MeasuredChip {
        entry: FleetDockEntry,
        brand_img: Option<ImageId>,
        meta_text: String,
        width: f32,
    }
    let total_entries = entries.len();
    let mut visible: Vec<MeasuredChip> = Vec::new();
    let mut total_chips_w = 0.0_f32;
    let avail_inner_w = (max_dock_w - dock_pad_x * 2.0).max(0.0);
    let overflow_badge_reserve = 38.0_f32;

    for (idx, mut entry) in entries.into_iter().enumerate() {
        // Loss of the dashboard stream cannot confirm a local engine outage.
        if entry.node_key == "local" && live.snapshot.is_some() && !live.connected {
            entry.online = false;
            entry.standby = "Unconfirmed";
        }
        let meta_text = entry.meta_text();
        let backend = entry
            .primary_pod_id
            .as_deref()
            .and_then(|pid| state.live_graph.pods.get(pid))
            .map(|p| p.backend);
        let brand_img = brands.image_for_provider(&entry.node_key, "", None, backend);
        let nw = ctx.text.layout(&entry.display_name, &name_st).size.x;
        let mw = ctx.text.layout(&meta_text, &meta_st).size.x;
        let logo_extra = if brand_img.is_some() { 15.0 } else { 0.0 };
        let w = (17.0 + logo_extra + nw + 5.0 + mw + 8.0).clamp(64.0, 200.0);
        let next_w = if visible.is_empty() {
            w
        } else {
            total_chips_w + chip_gap + w
        };
        let more_after = idx + 1 < total_entries;
        let needed_w = if more_after {
            next_w + chip_gap + overflow_badge_reserve
        } else {
            next_w
        };
        if !visible.is_empty() && needed_w > avail_inner_w {
            break;
        }
        total_chips_w = next_w;
        visible.push(MeasuredChip {
            entry,
            brand_img,
            meta_text,
            width: w,
        });
    }

    if visible.is_empty() {
        return None;
    }

    let hidden_count = total_entries.saturating_sub(visible.len());
    let overflow_label = (hidden_count > 0).then(|| format!("+{hidden_count}"));
    let overflow_w = overflow_label
        .as_deref()
        .map(|lbl| (ctx.text.layout(lbl, &meta_st).size.x + 14.0).max(28.0))
        .unwrap_or(0.0);
    let content_w = if overflow_w > 0.0 {
        total_chips_w + chip_gap + overflow_w
    } else {
        total_chips_w
    };

    let dock_w = (content_w + dock_pad_x * 2.0).min(max_dock_w);
    let dock_h = 32.0;
    let dock_x = (area.min.x + (usable_w - dock_w) * 0.5)
        .clamp(area.min.x + 28.0, (area.max.x - 28.0 - dock_w).max(area.min.x + 28.0));
    let dock_y = area.max.y - dock_h - 12.0;
    let dock_rect = Rect::from_min_size(vec2(dock_x, dock_y), vec2(dock_w, dock_h));

    let mut clicked_pod: Option<(String, Option<Vec2>)> = None;
    let mut hovered_chip: Option<(FleetDockEntry, Rect)> = None;
    let canvas_hovered_node: Option<String> = match &state.hovered {
        HitTarget::Pod(ep_id) => state
            .live_graph
            .pods
            .get(ep_id)
            .map(|p| p.node.trim().to_ascii_lowercase()),
        HitTarget::Petal(req_id) | HitTarget::Wire(req_id) => state
            .live_graph
            .runs
            .get(req_id)
            .map(|r| r.node.trim().to_ascii_lowercase()),
        _ => None,
    };

    Panel::new("swarm_live_fleet_dock", dock_rect)
        .corner(Corner::Capsule)
        .material(glass_mat)
        .padding(0.0)
        .order(Order::Bar)
        .show(ctx, |ui| {
            let avail = ui.available();
            let row_y = avail.center().y - chip_h * 0.5;
            let mut x = avail.min.x + dock_pad_x;

            for chip in &visible {
                let r = Rect::from_min_size(vec2(x, row_y), vec2(chip.width, chip_h));
                let id = ui.make_id(("swarm_dock_chip", &chip.entry.node_key));
                let clickable = chip.entry.primary_pod_id.is_some();
                let resp = ui.interact(
                    id,
                    r,
                    if clickable { Sense::Click } else { Sense::Hover },
                );
                if resp.hovered {
                    hovered_chip = Some((chip.entry.clone(), r));
                    if clickable {
                        ui.ctx.cursor = Cursor::Pointer;
                    }
                }
                if resp.clicked
                    && let Some(ref pid) = chip.entry.primary_pod_id
                {
                    clicked_pod = Some((pid.clone(), chip.entry.primary_pod_pos));
                }

                let col = chip.entry.color;
                let active = chip.entry.active_threads > 0;
                let sel = chip.entry.is_selected;
                let canvas_linked = canvas_hovered_node.as_deref()
                    == Some(chip.entry.node_key.as_str());
                let down = chip.entry.standby == "Offline";

                let fill_col = if sel || canvas_linked {
                    BG_BLACK.lerp(col, if sel { 0.24 } else { 0.20 }).alpha(0.90)
                } else if active {
                    BG_BLACK.lerp(col, 0.14).alpha(0.84)
                } else if down {
                    BG_BLACK.lerp(DOT_BAD, 0.10).alpha(0.76)
                } else if resp.hovered && clickable {
                    BG_ELEVATED.alpha(0.88)
                } else {
                    BG_BLACK.alpha(0.56)
                };
                let stroke_col = if sel {
                    col.alpha(0.92)
                } else if canvas_linked {
                    col.alpha(0.84)
                } else if active {
                    col.alpha(if resp.hovered { 0.80 } else { 0.52 })
                } else if down {
                    DOT_BAD.alpha(0.52)
                } else if chip.entry.primary_pod_id.is_some() {
                    col.alpha(if resp.hovered { 0.65 } else { 0.34 })
                } else if chip.entry.online {
                    BORDER
                } else {
                    BORDER_SUBTLE
                };

                let name_lay = ui.layout_text(&chip.entry.display_name, &name_st);
                let meta_lay = ui.layout_text(&chip.meta_text, &meta_st);

                let recovery = live.fleet_recovery.get(&chip.entry.node_key)
                    .filter(|_| live.connected && chip.entry.online)
                    .and_then(|started| fleet_recovery_rim(started.elapsed(), ui.ctx.theme.reduce_motion));
                if recovery.is_some() {
                    ui.ctx.request_repaint();
                }
                let mut p = ui.painter();
                p.fill(r, Corner::Capsule, fill_col);
                p.stroke(r, Corner::Capsule, if sel { 1.3 } else { 1.0 }, stroke_col);
                if let Some(pulse) = recovery {
                    p.stroke(
                        r.expand(0.8 * pulse),
                        Corner::Capsule,
                        1.0 + pulse,
                        DOT_OK.lerp(col, 0.26).alpha(0.90 * pulse),
                    );
                }

                let dot_c = vec2(r.min.x + 11.0, r.center().y);
                let dot_col = if chip.entry.standby == "Ready" {
                    col.alpha(if active { 1.0 } else { 0.72 })
                } else {
                    chip.entry.health_color()
                };
                if active {
                    p.fill(
                        Rect::from_center_size(dot_c, Vec2::splat(9.5)),
                        Corner::Capsule,
                        col.alpha(0.28),
                    );
                }
                p.fill(
                    Rect::from_center_size(dot_c, Vec2::splat(5.0)),
                    Corner::Capsule,
                    dot_col,
                );

                let mut name_x = r.min.x + 19.0;
                if let Some(img) = chip.brand_img {
                    let ir = Rect::from_center_size(vec2(name_x + 5.5, r.center().y), Vec2::splat(12.0));
                    p.image(ir, Corner::Radius(2.0), img, rect(0.0, 0.0, 1.0, 1.0), Color::WHITE);
                    name_x += 15.0;
                }
                let name_col = if active || sel {
                    glass_label(col)
                } else if down || chip.entry.online || chip.entry.primary_pod_id.is_some()
                {
                    TEXT_SECONDARY
                } else {
                    TEXT_MUTED
                };
                p.text(
                    vec2(name_x, r.center().y - name_lay.size.y * 0.5),
                    &name_lay,
                    name_col,
                );

                let meta_x = name_x + name_lay.size.x + 6.0;
                let meta_col = if active {
                    TEXT_PRIMARY
                } else if down || matches!(chip.entry.standby, "Unconfirmed" | "No models") {
                    glass_label(chip.entry.health_color())
                } else {
                    TEXT_MUTED
                };
                p.text(
                    vec2(meta_x, r.center().y - meta_lay.size.y * 0.5),
                    &meta_lay,
                    meta_col,
                );

                x += chip.width + chip_gap;
            }

            if let Some(ref lbl) = overflow_label {
                let r = Rect::from_min_size(vec2(x, row_y), vec2(overflow_w, chip_h));
                let lay = ui.layout_text(lbl, &meta_st);
                let mut p = ui.painter();
                p.fill(r, Corner::Capsule, BG_BLACK.alpha(0.62));
                p.stroke(r, Corner::Capsule, 1.0, BORDER);
                p.text_centered(r, &lay, TEXT_SECONDARY, 1.0);
            }
        });

    if let Some((pod_id, pod_pos)) = clicked_pod {
        let already_selected =
            matches!(&state.selection, Some(SwarmSelection::Pod(id)) if id == &pod_id);
        if already_selected {
            state.selection = None;
        } else {
            state.selection = Some(SwarmSelection::Pod(pod_id));
            if !state.auto_fit
                && let Some(pos) = pod_pos
            {
                state.camera.target_pan = pos;
            }
        }
        ctx.request_repaint();
    }
    hovered_chip
}

// ---------------------------------------------------------------------------
// Pass 7B: Floating Apple Dark Liquid Glass Hover Tooltip (Order::Tooltip)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(super) struct SwarmTooltipContent {
    pub(super) color: Color,
    pub(super) tag: String,
    pub(super) title: String,
    pub(super) subtitle: String,
    pub(super) detail: Option<String>,
    pub(super) hint: Option<&'static str>,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_swarm_hover_tooltip(
    graph: &SwarmGraph,
    hovered: &HitTarget,
    selection: Option<&SwarmSelection>,
    snapshot: Option<&DashboardSnapshot>,
    hovered_dock: Option<&FleetDockEntry>,
    accent: AccentPreset,
    mode: SwarmMode,
    replay_playing: bool,
    connected: bool,
) -> Option<SwarmTooltipContent> {
    if let Some(dock) = hovered_dock {
        let mut status_parts: Vec<String> = Vec::new();
        let mut model_detail: Option<String> = None;

        if dock.active_threads > 0 {
            status_parts.push(format!(
                "{} active thread{}", dock.active_threads, if dock.active_threads == 1 { "" } else { "s" }
            ));
            if dock.live_tps >= 1.0 {
                status_parts.push(format_compact_tps(dock.live_tps));
            }
        }
        if let Some(SharedMachine { models, .. }) = &dock.shared {
            let ready = models.values().filter(|ready| **ready).count();
            status_parts.push("SHARED WITH YOU".into());
            if dock.online {
                status_parts.push(format!("{ready} model{}", if ready == 1 { "" } else { "s" }));
                let names: Vec<String> = models.iter().filter(|(_, ready)| **ready)
                    .take(2).map(|(model, _)| truncate_chars(model, 34)).collect();
                let more = if ready > 2 { format!(" +{}", ready - 2) } else { String::new() };
                model_detail = Some(format!("{}{more}", names.join(", ")));
            }
        } else if dock.node_key == "local" {
            status_parts.push(format!("LOCAL · {}", dock.standby));
            if let Some(snap) = snapshot {
                let mut hw: Vec<String> = Vec::new();
                if let Some(t) = snap.hardware.gpu_temp_c {
                    hw.push(format!("{t:.0}°C"));
                }
                if let Some(w) = snap.hardware.gpu_power_w {
                    hw.push(format!("{w:.0}W"));
                }
                let (used, total) = local_gpu_memory_gb(snap);
                if total > 0.05 {
                    hw.push(format!("{used:.1}/{total:.0}G"));
                }
                if !hw.is_empty() {
                    model_detail = Some(hw.join(" · "));
                }
            }
        } else if let Some(rn) = snapshot
            .and_then(|s| s.remote_nodes.iter().find(|r| r.name.trim().eq_ignore_ascii_case(&dock.node_key)))
        {
            let kind = if rn.ephemeral { "EPHEMERAL" } else { "REMOTE" };
            status_parts.push(format!("{kind} · {}", rn.health_label()));
            if rn.online {
                if rn.latency_ms > 0.0 {
                    status_parts.push(format!("{:.0}ms", rn.latency_ms));
                }
                status_parts.push(format!(
                    "{} model{}", rn.models.len(), if rn.models.len() == 1 { "" } else { "s" }
                ));
            }
            status_parts.push(rn.last_success_label(chrono::Utc::now().timestamp_millis()));
            if rn.online && !rn.models.is_empty() {
                let preview: Vec<String> = rn
                    .models
                    .iter()
                    .take(2)
                    .map(|m| truncate_chars(m, 34))
                    .collect();
                let suffix = if rn.models.len() > 2 {
                    format!(" +{}", rn.models.len() - 2)
                } else {
                    String::new()
                };
                model_detail = Some(format!("{}{suffix}", preview.join(", ")));
            }
        } else {
            status_parts.push("Health unknown".into());
        }

        return Some(SwarmTooltipContent {
            color: dock.health_color(),
            tag: if dock.active_threads > 0 {
                "LIVE NODE".to_string()
            } else {
                dock.standby.to_ascii_uppercase()
            },
            title: dock.shared.as_ref()
                .map_or_else(|| dock.display_name.clone(), |shared| truncate_chars(&shared.name, 42)),
            subtitle: status_parts.join(" · "),
            detail: model_detail,
            hint: dock.primary_pod_id.is_some().then_some("Click to focus pod"),
        });
    }

    match hovered {
        HitTarget::Core(core_key) => {
            if matches!(selection, Some(SwarmSelection::Core(k)) if k == core_key) {
                return None;
            }
            let cores = graph.active_cores();
            let multi_core = cores.len() > 1;
            let peer = peer_capacity(graph, core_key);
            let selected = cores.iter().find(|(k, _, _)| k == core_key);
            if peer.is_some() && selected.is_none() {
                return None;
            }
            let orch = selected.map(|(_, _, st)| st).unwrap_or(&graph.orchestrator);
            let (core_active, core_total, core_tps) = if multi_core || peer.is_some() {
                let mut a = 0usize;
                let mut t = 0usize;
                let mut s = 0.0f64;
                for run in graph.runs.values() {
                    if SwarmGraph::normalize_orch_key(&run.orchestrator) == *core_key {
                        t += 1;
                        if !run.phase.is_terminal() {
                            a += 1;
                            s += run.effective_tps();
                        }
                    }
                }
                (a, t, s)
            } else {
                let agg = graph.aggregate_metrics();
                (agg.active_routes, agg.total_routes, agg.aggregate_tps)
            };
            let (status_tag, status_col, is_active) = graph.core_status(
                core_key, &orch.status,
                core_active,
                mode,
                replay_playing,
            );
            let capacity = if let Some(peer) = &peer {
                match graph.presence.incoming(core_key) {
                    Some(access) => format!("{} · {}", PeerCapacity::incoming_label(access), peer.outgoing_label()),
                    None => peer.outgoing_label(),
                }
            } else {
                let n = count_online_nodes(snapshot, connected);
                format!("{n} node{} online", if n == 1 { "" } else { "s" })
            };
            let chats_suffix = if orch.active_sessions.len() >= 2 {
                format!(" · {} chats", orch.active_sessions.len())
            } else {
                String::new()
            };
            let subtitle = if core_active > 0 {
                format!(
                    "{} active route{} · {} · {capacity}{chats_suffix}",
                    core_active,
                    if core_active == 1 { "" } else { "s" },
                    format_compact_tps(core_tps),
                )
            } else {
                format!(
                    "{capacity} · {} recent route{}{chats_suffix}",
                    core_total,
                    if core_total == 1 { "" } else { "s" },
                )
            };
            let detail = orch
                .hero_subtitle()
                .or(orch.active_task.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty() && (is_active || mode == SwarmMode::Replay))
                .map(|s| truncate_chars(s, 96));
            let hint = if peer.is_some() {
                Some("Click to inspect Thisbe activity · Drag to move")
            } else if mode == SwarmMode::Live && core_active == 0 {
                Some("Click for fleet stats & 6H replay · Drag to move")
            } else {
                Some("Click to inspect orchestrator · Drag to move")
            };
            Some(SwarmTooltipContent {
                color: status_col,
                tag: status_tag.to_string(),
                title: truncate_chars(orch.name.trim(), 42),
                subtitle,
                detail,
                hint,
            })
        }
        HitTarget::TaskOrb(tid) => {
            if matches!(selection, Some(SwarmSelection::TaskOrb(id)) if id == tid) {
                return None;
            }
            let orb = graph.task_orbs.get(tid)?;
            let now_ms = chrono::Utc::now().timestamp_millis();
            let col = match orb.task.state {
                TaskOrbState::Running => SEMANTIC_TEAL,
                TaskOrbState::Done => DOT_OK,
                TaskOrbState::Failed => DOT_BAD,
                TaskOrbState::Paused => SEMANTIC_AMBER,
                _ => TEXT_SECONDARY,
            };
            let countdown = orb
                .task
                .next_run_at_ms
                .map(|ms| format_countdown(ms, now_ms))
                .unwrap_or_else(|| orb.task.cadence_label());
            let detail = orb
                .task
                .command
                .as_deref()
                .or(orb.task.check_cmd.as_deref())
                .or(orb.task.prompt.as_deref())
                .map(|s| truncate_chars(s.trim(), 120));
            Some(SwarmTooltipContent {
                color: col,
                tag: format!("TASK · {}", orb.task.state.as_str().to_ascii_uppercase()),
                title: orb.task.name.clone(),
                subtitle: format!(
                    "{} · {} · {} runs",
                    orb.task.orchestrator, countdown, orb.task.run_count
                ),
                detail,
                hint: Some("Click to inspect & control"),
            })
        }
        HitTarget::Spark(sid) => {
            if matches!(selection, Some(SwarmSelection::Spark(id)) if id == sid) {
                return None;
            }
            let sp = graph.sparks.get(sid)?;
            let col = graph.spark_color(&sp.anchor, sp.kind);
            let tag = match sp.kind {
                SparkKind::VerifyPass => "VERIFY PASS",
                SparkKind::VerifyFail => "VERIFY FAIL",
                SparkKind::Tool => "TOOL EVENT",
                other => other.status_label(),
            };
            let detail = (!sp.detail.trim().is_empty())
                .then(|| truncate_chars(sp.detail.trim(), 160));
            let cores = graph.active_cores();
            Some(SwarmTooltipContent {
                color: col,
                tag: tag.to_string(),
                title: sp.label.clone(),
                subtitle: match &sp.anchor {
                    SparkAnchor::Core(ck) => {
                        let name = cores
                            .iter()
                            .find(|(k, _, _)| k == ck)
                            .map(|(_, _, st)| st.name.as_str())
                            .unwrap_or("Orchestrator Core");
                        format!("Anchored to {}", truncate_chars(name, 32))
                    }
                    SparkAnchor::Pod(ep) => format!("Anchored to {}", truncate_chars(ep, 32)),
                    SparkAnchor::Petal(rid) => format!("Anchored to {}", truncate_chars(rid, 32)),
                },
                detail,
                hint: Some("Click to inspect"),
            })
        }
        HitTarget::Petal(rid) => {
            if matches!(selection, Some(SwarmSelection::Petal(id)) if id == rid) {
                return None;
            }
            let run = graph.runs.get(rid)?;
            let col = graph.lookup_node_color(&run.node, &run.model, run.backend);
            let title = run
                .agent_name
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(&run.model);
            let tps = run.effective_tps();
            let toks = run.effective_completion_tokens().max(run.reasoning_tokens);
            let mut parts = vec![run.phase.label().to_string()];
            if tps >= 1.0 {
                parts.push(format_compact_tps(tps));
            }
            if let Some(ttft) = run.ttft_ms {
                parts.push(format!("TTFT {:.0}ms", ttft));
            }
            if toks > 0 {
                parts.push(format!("{toks} tok"));
            }
            if let Some(att) = run.attempt {
                parts.push(format!("try #{att}"));
            }
            let prompt_snip = {
                let c = collapse_whitespace(&run.prompt_preview);
                (!c.is_empty()).then(|| format!("→ {}", truncate_chars(&c, 92)))
            };
            Some(SwarmTooltipContent {
                color: col,
                tag: format!("[{}]", truncate_chars(&run.node.to_ascii_uppercase(), 10)),
                title: truncate_chars(title, 42),
                subtitle: format!("{} · {}", truncate_chars(&run.model, 28), parts.join(" · ")),
                detail: prompt_snip,
                hint: Some("Click to inspect thread"),
            })
        }
        HitTarget::Wire(rid) => {
            if matches!(selection, Some(SwarmSelection::Wire(id)) if id == rid) {
                return None;
            }
            let run = graph.runs.get(rid)?;
            let col = if run.phase == SwarmPhase::Error {
                DOT_BAD
            } else {
                graph.lookup_node_color(&run.node, &run.model, run.backend)
            };
            let tps = run.effective_tps();
            let mut stats = vec![run.phase.label().to_string()];
            if tps >= 1.0 {
                stats.push(format_compact_tps(tps));
            }
            if let Some(ttft) = run.ttft_ms {
                stats.push(format!("TTFT {:.0}ms", ttft));
            } else {
                stats.push(format!("{:.1}s", run.effective_latency_ms() / 1000.0));
            }
            let toks = run.effective_completion_tokens().max(run.reasoning_tokens);
            if toks > 0 {
                stats.push(format!("{toks} tok"));
            }
            let detail = run
                .route_reason
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .map(|r| format!("Route: {}", truncate_chars(r.trim(), 88)))
                .or_else(|| {
                    let c = collapse_whitespace(&run.prompt_preview);
                    (!c.is_empty()).then(|| format!("→ {}", truncate_chars(&c, 92)))
                });
            Some(SwarmTooltipContent {
                color: if col == Color::TRANSPARENT {
                    phase_primary_color(run.phase, accent)
                } else {
                    col
                },
                tag: "ROUTE".to_string(),
                title: format!(
                    "[{}] {}",
                    truncate_chars(&run.node.to_ascii_uppercase(), 9),
                    truncate_chars(&run.model, 28)
                ),
                subtitle: stats.join(" · "),
                detail,
                hint: Some("Click wire to inspect route"),
            })
        }
        _ => None,
    }
}

pub(super) fn draw_swarm_hover_tooltip(
    ctx: &mut Context,
    area: Rect,
    glass_mat: Material,
    accent: AccentPreset,
    state: &SwarmCanvasState,
    live: &LiveDataState,
    hovered_dock: Option<&(FleetDockEntry, Rect)>,
) {
    let Some(tip) = build_swarm_hover_tooltip(
        state.active_graph(),
        &state.hovered,
        state.selection.as_ref(),
        live.snapshot.as_ref(),
        hovered_dock.map(|(e, _)| e),
        accent,
        state.mode,
        state.replay.playing,
        live.connected,
    ) else {
        return;
    };

    let max_text_w = 276.0;
    let tag_st = TextStyle::new(8.2).weight(Weight::Semibold).mono();
    let title_st = TextStyle::new(11.0).weight(Weight::Semibold);
    let sub_st = TextStyle::new(9.2).weight(Weight::Medium).mono().wrap(max_text_w);
    let det_st = TextStyle::new(9.2).mono().wrap(max_text_w);
    let hint_st = TextStyle::new(8.2).mono();

    let tag_lay = ctx.text.layout(&tip.tag, &tag_st);
    let title_lay = ctx.text.layout(&tip.title, &title_st);
    let sub_lay = ctx.text.layout(&tip.subtitle, &sub_st);
    let det_lay = tip.detail.as_deref().map(|d| ctx.text.layout(d, &det_st));
    let hint_lay = tip.hint.map(|h| ctx.text.layout(h, &hint_st));

    let pad_x = 11.0;
    let pad_y = 8.0;
    let top_row_w = 10.0 + tag_lay.size.x + 8.0 + title_lay.size.x;
    let content_w = top_row_w
        .max(sub_lay.size.x)
        .max(det_lay.as_ref().map(|l| l.size.x).unwrap_or(0.0))
        .max(hint_lay.as_ref().map(|l| l.size.x).unwrap_or(0.0))
        .clamp(140.0, max_text_w);

    let mut content_h = title_lay.size.y.max(tag_lay.size.y) + 4.0 + sub_lay.size.y;
    if let Some(ref dl) = det_lay {
        content_h += 5.0 + dl.size.y.min(44.0);
    }
    if let Some(ref hl) = hint_lay {
        content_h += 5.0 + hl.size.y;
    }

    let tip_w = content_w + pad_x * 2.0;
    let tip_h = content_h + pad_y * 2.0;

    // Anchor cleanly above the hovered dock chip, or near the pointer (never off-screen)
    let raw_pos = if let Some((_, chip_rect)) = hovered_dock {
        vec2(
            chip_rect.center().x - tip_w * 0.5,
            chip_rect.min.y - tip_h - 10.0,
        )
    } else if let Some(ptr) = ctx.input.pointer {
        let prefer_right = ptr.x + 16.0 + tip_w <= area.max.x - 14.0;
        let x = if prefer_right {
            ptr.x + 16.0
        } else {
            ptr.x - tip_w - 14.0
        };
        let prefer_above = ptr.y - tip_h - 14.0 >= area.min.y + 60.0;
        let y = if prefer_above {
            ptr.y - tip_h - 14.0
        } else {
            ptr.y + 18.0
        };
        vec2(x, y)
    } else {
        return;
    };

    let clamped_x = raw_pos
        .x
        .clamp(area.min.x + 12.0, (area.max.x - 12.0 - tip_w).max(area.min.x + 12.0));
    let clamped_y = raw_pos
        .y
        .clamp(area.min.y + 12.0, (area.max.y - 12.0 - tip_h).max(area.min.y + 12.0));
    let tip_rect = Rect::from_min_size(vec2(clamped_x, clamped_y), vec2(tip_w, tip_h));

    let mut mat = swarm_pill_glass_material(glass_mat, ctx.theme.reduce_transparency);
    if !ctx.theme.reduce_transparency {
        mat.tint = Some(BG_BLACK.lerp(tip.color, 0.08).alpha(0.90));
        mat.rim = 0.52;
    }

    Panel::new("swarm_hover_tooltip", tip_rect)
        .corner(Corner::Radius(11.0))
        .material(mat)
        .padding(0.0)
        .order(Order::Tooltip)
        .show(ctx, |ui| {
            let r = ui.available();
            let mut p = ui.painter();
            p.stroke(r, Corner::Radius(11.0), 1.0, tip.color.alpha(0.55));

            let x = r.min.x + pad_x;
            let mut y = r.min.y + pad_y;
            let row_h = title_lay.size.y.max(tag_lay.size.y);

            let dot_c = vec2(x + 3.0, y + row_h * 0.5);
            p.fill(
                Rect::from_center_size(dot_c, Vec2::splat(6.0)),
                Corner::Capsule,
                tip.color,
            );
            p.text(
                vec2(x + 10.0, y + (row_h - tag_lay.size.y) * 0.5),
                &tag_lay,
                glass_label(tip.color),
            );
            let title_x = x + 10.0 + tag_lay.size.x + 8.0;
            let old_clip = p.clip;
            p.clip = Rect {
                min: vec2(title_x, y),
                max: vec2(r.max.x - pad_x, y + row_h + 2.0),
            }
            .intersect(old_clip);
            p.text(
                vec2(title_x, y + (row_h - title_lay.size.y) * 0.5),
                &title_lay,
                TEXT_PRIMARY,
            );
            p.clip = old_clip;
            y += row_h + 4.0;

            p.text(vec2(x, y), &sub_lay, TEXT_SECONDARY);
            y += sub_lay.size.y;

            if let Some(ref dl) = det_lay {
                y += 5.0;
                let det_clip = Rect {
                    min: vec2(x, y),
                    max: vec2(r.max.x - pad_x, (y + 44.0).min(r.max.y - pad_y)),
                }
                .intersect(old_clip);
                p.clip = det_clip;
                p.text(vec2(x, y), dl, TEXT_PRIMARY);
                p.clip = old_clip;
                y += dl.size.y.min(44.0);
            }
            if let Some(ref hl) = hint_lay {
                y += 5.0;
                p.text(vec2(x, y), hl, TEXT_MUTED);
            }
        });
}

pub(super) fn draw_manual_zoom_pill(
    ctx: &mut Context,
    area: Rect,
    usable_w: f32,
    top_y: f32,
    glass_mat: Material,
    state: &mut SwarmCanvasState,
) {
    let pct = (state.camera.zoom * 100.0).round().clamp(10.0, 400.0) as u32;
    let label = format!("{pct}% · Fit [0]");
    let st = TextStyle::new(9.2).weight(Weight::Semibold).mono();
    let lay = ctx.text.layout(&label, &st);
    let pill_w = (lay.size.x + 22.0).clamp(88.0, 146.0);
    let pill_h = 24.0;
    let pill_x = (area.min.x + usable_w - pill_w - 14.0).max(area.min.x + 14.0);
    let pill_rect = Rect::from_min_size(vec2(pill_x, top_y), vec2(pill_w, pill_h));

    let mut reenable_fit = false;
    Panel::new("swarm_manual_zoom_pill", pill_rect)
        .corner(Corner::Capsule)
        .material(swarm_pill_glass_material(
            glass_mat,
            ctx.theme.reduce_transparency,
        ))
        .padding(0.0)
        .order(Order::Bar)
        .show(ctx, |ui| {
            let r = ui.available();
            let resp = ui.interact(ui.make_id("swarm_zoom_fit_btn"), r, Sense::Click);
            if resp.hovered {
                ui.ctx.cursor = Cursor::Pointer;
            }
            if resp.clicked {
                reenable_fit = true;
            }
            let mut p = ui.painter();
            if resp.hovered {
                p.fill(r, Corner::Capsule, BG_ELEVATED.alpha(0.65));
            }
            p.stroke(
                r,
                Corner::Capsule,
                1.0,
                if resp.hovered {
                    DOT_OK.alpha(0.75)
                } else {
                    BORDER
                },
            );
            p.text_centered(
                r,
                &lay,
                if resp.hovered {
                    TEXT_PRIMARY
                } else {
                    TEXT_SECONDARY
                },
                1.0,
            );
        });

    if reenable_fit {
        state.auto_fit = true;
        state.fit_all(state.last_viewport_size);
        ctx.request_repaint();
    }
}

// ---------------------------------------------------------------------------
// Pass 6B: Slim 38pt Floating Liquid Glass Quick-Timelapse Scrubber (Replay Only)
// ---------------------------------------------------------------------------

pub(super) fn draw_replay_scrubber_bar(
    ctx: &mut Context,
    area: Rect,
    scrub_rect: Rect,
    glass_mat: Material,
    accent: AccentPreset,
    state: &mut SwarmCanvasState,
    live: &LiveDataState,
) -> SwarmAction {
    let mut action = SwarmAction::None;
    let mut switch_window: Option<usize> = None;
    let mut toggle_play = false;
    let mut cycle_speed = false;
    let mut jump_next_err = false;
    let mut seek_frac: Option<f32> = None;
    let mut exit_to_live = false;
    let mut hovered_scrub: Option<(f32, f32)> = None;

    let total = state.replay.schedule.total_compressed_s.max(0.001);
    let cur_frac = (state.replay.playhead_s / total).clamp(0.0, 1.0);
    let err_count = state.replay.schedule.error_count();
    let time_label = if live.swarm_replay_loading {
        "Loading…".to_string()
    } else if state.replay.schedule.items.is_empty() {
        "No spans".to_string()
    } else if let Some(ms) = state.replay.schedule.wall_ms_at(state.replay.playhead_s) {
        format_hh_mm_ss(ms)
    } else {
        "--:--:--".to_string()
    };

    let speed_lbl = REPLAY_SPEED_LABELS[state.replay.speed_idx];
    let ticks = state.replay.schedule.density_ticks.clone();
    let is_playing = state.replay.playing;
    let cur_win = state.replay.window_idx;

    Panel::new("swarm_replay_scrubber", scrub_rect)
        .corner(Corner::Capsule)
        .material(glass_mat)
        .padding(0.0)
        .order(Order::Bar)
        .show(ctx, |ui| {
            let avail = ui.available();
            let pad = 10.0;
            let row_h = 26.0;
            let row_y = avail.center().y - row_h * 0.5;
            let inner = rect(
                avail.min.x + pad,
                row_y,
                (avail.width() - pad * 2.0).max(200.0),
                row_h,
            );

            ui.row_in_rect("swarm_replay_row", inner, |ui| {
                ui.spacing = 0.0;

                // 1H | 6H | 24H window selector pills
                for (idx, lbl) in REPLAY_WINDOW_LABELS.iter().enumerate() {
                    let active = cur_win == idx;
                    if swarm_compact_pill_btn(ui, lbl, 30.0, active, None) && !active {
                        switch_window = Some(idx);
                    }
                    ui.space(3.0);
                }
                ui.space(5.0);

                // Play / Pause icon button
                if swarm_play_pause_btn(ui, is_playing) {
                    toggle_play = true;
                }
                ui.space(4.0);

                // Speed cycle pill (10× / 30× / 60× / 120×)
                if swarm_compact_pill_btn(ui, speed_lbl, 40.0, false, None) {
                    cycle_speed = true;
                }
                ui.space(4.0);

                // Conditional 1-click jump-to-next-error pill (0px chrome when error-free!)
                if err_count > 0 {
                    let err_lbl = if err_count > 99 {
                        "99+ err".to_string()
                    } else {
                        format!("{err_count} err")
                    };
                    if swarm_compact_pill_btn(ui, &err_lbl, 52.0, true, Some(DOT_BAD)) {
                        jump_next_err = true;
                    }
                    ui.space(6.0);
                } else {
                    ui.space(4.0);
                }

                // Right-side fixed reserve: clock readout (58pt) + gap (6) + Live exit pill (52pt)
                let right_reserve = 58.0 + 6.0 + 52.0;
                let track_w = (ui.available_width() - right_reserve - 8.0).max(72.0);
                let track_resp = ui.allocate_response(vec2(track_w, row_h), Sense::Drag);
                if track_resp.hovered || track_resp.held {
                    ui.ctx.cursor = Cursor::Pointer;
                }
                if (track_resp.pressed || track_resp.held)
                    && let Some(ptr) = track_resp.pointer
                {
                    let frac = ((ptr.x - track_resp.rect.min.x) / track_resp.rect.width().max(1.0))
                        .clamp(0.0, 1.0);
                    seek_frac = Some(frac);
                    state.replay.scrub_dragging = track_resp.held;
                } else if track_resp.released {
                    state.replay.scrub_dragging = false;
                }

                if track_resp.hovered
                    && let Some(ptr) = track_resp.pointer
                {
                    let tr = track_resp.rect;
                    let hf = ((ptr.x - tr.min.x) / tr.width().max(1.0)).clamp(0.0, 1.0);
                    let hx = tr.min.x + hf * tr.width();
                    hovered_scrub = Some((hf, hx));
                }

                // Paint slim scrub bar + vertical burst/error density ticks + hover guide + playhead
                {
                    let mut p = ui.painter();
                    let tr = track_resp.rect;
                    let cy = tr.center().y;
                    let rail = Rect::from_min_size(vec2(tr.min.x, cy - 2.0), vec2(tr.width(), 4.0));
                    p.fill(rail, Corner::Capsule, Color::white(0.12));

                    // Vertical burst density histogram ticks (coral-red for errors, teal/silver for OK)
                    for tick in &ticks {
                        let tx = tr.min.x + tick.pos_frac * tr.width();
                        let h = if tick.is_error {
                            (10.0 + tick.intensity * 6.0).clamp(11.0, 16.0)
                        } else {
                            (5.5 + tick.intensity * 8.5).clamp(6.0, 14.0)
                        };
                        let w = if tick.is_error { 2.2 } else { 1.8 };
                        let tick_r = Rect::from_center_size(vec2(tx, cy), vec2(w, h));
                        let col = if tick.is_error {
                            DOT_BAD.alpha(if tick.pos_frac <= cur_frac { 0.96 } else { 0.74 })
                        } else if tick.pos_frac <= cur_frac {
                            SEMANTIC_TEAL.alpha(0.55 + tick.intensity * 0.40)
                        } else {
                            Color::white(0.22 + tick.intensity * 0.24)
                        };
                        p.fill(tick_r, Corner::Capsule, col);
                    }

                    // Active elapsed accent rail
                    let fill_w = (tr.width() * cur_frac).max(0.0);
                    if fill_w > 1.0 {
                        let fill_col = if accent.is_monochrome() {
                            SEMANTIC_TEAL
                        } else {
                            accent.accent_color()
                        };
                        p.fill(
                            Rect::from_min_size(rail.min, vec2(fill_w, 4.0)),
                            Corner::Capsule,
                            fill_col.alpha(0.92),
                        );
                    }

                    // Subtle glowing ghost hairline at hovered scrub position
                    if let Some((_, hx)) = hovered_scrub {
                        let guide = Rect::from_center_size(vec2(hx, cy), vec2(1.6, 16.0));
                        p.fill(guide, Corner::Capsule, Color::white(0.65));
                    }

                    // Crisp playhead thumb
                    let thumb_x = tr.min.x + tr.width() * cur_frac;
                    let thumb_c = vec2(thumb_x, cy);
                    p.shadow(
                        Rect::from_center_size(thumb_c, Vec2::splat(13.0)),
                        Corner::Capsule,
                        8.0,
                        SEMANTIC_TEAL.alpha(0.55),
                    );
                    p.fill(
                        Rect::from_center_size(thumb_c, Vec2::splat(10.0)),
                        Corner::Capsule,
                        TEXT_PRIMARY,
                    );
                }

                ui.space(8.0);

                // Current replayed clock HH:MM:SS
                let clk_r = ui.allocate(vec2(58.0, row_h));
                let clk_lay = ui.layout_text(
                    &time_label,
                    &TextStyle::new(10.5).weight(Weight::Semibold).mono(),
                );
                ui.painter().text_centered(clk_r, &clk_lay, SWARM_OUTPUT_INK, 1.0);
                ui.space(6.0);

                // 1-click Live exit pill
                if swarm_compact_pill_btn(ui, "Live", 52.0, true, Some(DOT_OK)) {
                    exit_to_live = true;
                }
            });
        });

    // Floating Apple Dark Liquid Glass scrubber hover preview directly above the timeline track
    if let Some((hf, hx)) = hovered_scrub
        && !state.replay.schedule.items.is_empty()
    {
        let comp_s = hf * total;
        let hover_clock = state
            .replay
            .schedule
            .wall_ms_at(comp_s)
            .map(format_hh_mm_ss)
            .unwrap_or_else(|| "--:--:--".to_string());
        if let Some(item) = state.replay.schedule.nearest_item_at(comp_s) {
            let sp = &item.span;
            let is_err = !sp.status_ok;
            let dot_col = if is_err {
                DOT_BAD
            } else {
                state.replay_graph.lookup_node_color(
                    &sp.node,
                    &sp.model,
                    BackendKind::Remote,
                )
            };
            let head_str = format!(
                "{hover_clock}  [{}] {}",
                truncate_chars(&sp.node.to_ascii_uppercase(), 9),
                truncate_chars(&sp.model, 24)
            );
            let mut meta_parts: Vec<String> = Vec::new();
            if is_err {
                meta_parts.push(match sp.status_code {
                    Some(code) => format!("ERR {code}"),
                    None => "ERROR".to_string(),
                });
            } else if let Some(tps) = sp.decode_tps.filter(|&v| v >= 1.0) {
                meta_parts.push(format_compact_tps(tps));
            }
            meta_parts.push(format!("{:.1}s", (sp.latency_ms / 1000.0).max(0.0)));
            if sp.completion_tokens > 0 {
                meta_parts.push(format!("{} tok", sp.completion_tokens));
            }
            let sub_str = meta_parts.join(" · ");

            let head_st = TextStyle::new(9.6).weight(Weight::Semibold).mono();
            let sub_st = TextStyle::new(8.8).weight(Weight::Medium).mono();
            let head_lay = ctx.text.layout(&head_str, &head_st);
            let sub_lay = ctx.text.layout(&sub_str, &sub_st);

            let tip_w = (head_lay.size.x.max(sub_lay.size.x) + 28.0).clamp(150.0, 290.0);
            let tip_h = head_lay.size.y + sub_lay.size.y + 18.0;
            let tip_x = (hx - tip_w * 0.5).clamp(
                area.min.x + 14.0,
                (area.max.x - 14.0 - tip_w).max(area.min.x + 14.0),
            );
            let tip_y = (scrub_rect.min.y - tip_h - 10.0).max(area.min.y + 60.0);
            let tip_rect = Rect::from_min_size(vec2(tip_x, tip_y), vec2(tip_w, tip_h));

            let mut mat = swarm_pill_glass_material(glass_mat, ctx.theme.reduce_transparency);
            if !ctx.theme.reduce_transparency {
                mat.tint = Some(BG_BLACK.lerp(dot_col, 0.10).alpha(0.90));
                mat.rim = 0.54;
            }
            Panel::new("swarm_replay_scrub_tip", tip_rect)
                .corner(Corner::Radius(10.0))
                .material(mat)
                .padding(0.0)
                .order(Order::Tooltip)
                .show(ctx, |ui| {
                    let r = ui.available();
                    let mut p = ui.painter();
                    p.stroke(r, Corner::Radius(10.0), 1.0, dot_col.alpha(0.58));
                    let x = r.min.x + 10.0;
                    let y = r.min.y + 7.0;
                    p.fill(
                        Rect::from_center_size(vec2(x + 3.0, y + head_lay.size.y * 0.5), Vec2::splat(5.5)),
                        Corner::Capsule,
                        dot_col,
                    );
                    p.text(vec2(x + 10.0, y), &head_lay, TEXT_PRIMARY);
                    p.text(
                        vec2(x + 10.0, y + head_lay.size.y + 3.0),
                        &sub_lay,
                        if is_err {
                            DOT_BAD.lerp(TEXT_PRIMARY, 0.20)
                        } else {
                            TEXT_SECONDARY
                        },
                    );
                });
        }
    }

    if let Some(win_idx) = switch_window {
        state.replay.window_idx = win_idx;
        state.replay.demo_synthetic = false;
        let since_ms = compute_replay_since_ms(win_idx);
        action = SwarmAction::FetchReplayTraces { since_ms };
        ctx.request_repaint();
    }
    if toggle_play {
        if !state.replay.playing
            && state.replay.playhead_s >= state.replay.schedule.total_compressed_s - 0.05
        {
            state.seek_replay(0.0, live.snapshot.as_ref());
        }
        state.replay.playing = !state.replay.playing;
        ctx.request_repaint();
    }
    if cycle_speed {
        state.replay.speed_idx = (state.replay.speed_idx + 1) % REPLAY_SPEEDS.len();
        ctx.request_repaint();
    }
    if jump_next_err
        && let Some(err_item) = state
            .replay
            .schedule
            .next_error_after(state.replay.playhead_s)
            .cloned()
    {
        let target_s = err_item.comp_end_s.min(state.replay.schedule.total_compressed_s);
        state.replay.playing = false;
        state.seek_replay(target_s, live.snapshot.as_ref());
        let rid = err_item.span.span_id.clone();
        if state.replay_graph.runs.contains_key(&rid) {
            state.selection = Some(SwarmSelection::Wire(rid));
        }
        ctx.request_repaint();
    }
    if let Some(frac) = seek_frac {
        let target_s = frac * state.replay.schedule.total_compressed_s;
        state.seek_replay(target_s, live.snapshot.as_ref());
        ctx.request_repaint();
    }
    if exit_to_live {
        state.mode = SwarmMode::Live;
        state.selection = None;
        state.replay.scrub_dragging = false;
        state.pending_fit_all = true;
        ctx.request_repaint();
    }

    action
}

#[test]
fn running_shell_and_scheduled_tasks_use_their_owners_full_frame() {
    use murmur_core::TaskActionKind;
    for (owner, expected) in [
        ("Codex · test", EndpointBrand::OpenAi),
        ("Antigravity · work", EndpointBrand::Antigravity),
        ("Gemini", EndpointBrand::Gemini),
    ] {
        for (trigger_kind, action_kind) in [
            (TaskTriggerKind::OneShot, TaskActionKind::Shell),
            (TaskTriggerKind::Cron, TaskActionKind::ModelPrompt),
        ] {
            let mut graph = SwarmGraph::default();
            graph.upsert_task_orb(ScheduledTaskRecord {
                id: "test".into(), orchestrator: owner.into(), trigger_kind, action_kind,
                state: TaskOrbState::Running, updated_at_ms: 42, ..Default::default()
            }, true);
            let cores = graph.active_cores();
            let orb = &graph.task_orbs["test"];
            let (brand, _) = task_ink(&graph, orb, &cores, false);
            assert_eq!(brand, expected);
            let palette = brand_ink::task_palette(brand, orb.task.state).unwrap();
            if brand == EndpointBrand::OpenAi {
                assert!(palette[0].luma() - palette[1].luma() > 0.4);
            } else {
                assert_eq!(palette, GOOGLE_WAVE_COLORS);
            }
            for state in [
                TaskOrbState::Done, TaskOrbState::Failed, TaskOrbState::Killed,
                TaskOrbState::Paused, TaskOrbState::Armed, TaskOrbState::Waiting,
            ] {
                assert!(brand_ink::task_palette(brand, state).is_none());
            }
        }
    }
}

#[test]
fn branded_routes_and_tasks_preserve_terminal_status_across_all_palette_variants() {
    let mut graph = SwarmGraph::default();
    for (phase, state) in [
        (SwarmPhase::Done, TaskOrbState::Done),
        (SwarmPhase::Error, TaskOrbState::Failed),
    ] {
        graph.upsert_task_orb(ScheduledTaskRecord {
            id: "check".into(),
            orchestrator: "Antigravity".into(),
            state,
            updated_at_ms: 42,
            ..Default::default()
        }, false);
        let cores = graph.active_cores();
        let (_, task) = task_ink(&graph, &graph.task_orbs["check"], &cores, false);
        for seed in 0..4 {
            let route = route_ink(EndpointBrand::Antigravity, seed, phase, Color::WHITE, SEMANTIC_TEAL);
            for color in [route, task(seed, 0.84)] {
                if phase == SwarmPhase::Error {
                    assert!(color.r > color.g && color.r > color.b);
                } else {
                    assert!(color.g > color.r && color.g > color.b);
                }
            }
        }
    }
}

#[cfg(test)]
mod fleet_health_tests {
    use super::*;

    fn entry(graph: &SwarmGraph, snap: &DashboardSnapshot, key: &str) -> FleetDockEntry {
        collect_fleet_dock_entries(graph, Some(snap), None)
            .into_iter()
            .find(|e| e.node_key == key)
            .unwrap()
    }

    #[test]
    fn historical_pods_and_ephemeral_nodes_follow_the_latest_probe() {
        let mut state = SwarmCanvasState::default();
        state.seed_demo_burst();
        let graph = &state.live_graph;
        let mut snap = crate::app::build_demo_live_state().snapshot.unwrap();
        let remote = &mut snap.remote_nodes[0];
        remote.name = "Claude".into();
        remote.url = "https://example.invalid".into();
        remote.ephemeral = true;
        remote.online = false;
        remote.active_requests = 0;
        remote.last_success_ms = Some(chrono::Utc::now().timestamp_millis() - 5000);
        for (failures, expected) in [(0, "unknown"), (1, "unconfirmed"), (2, "offline")] {
            snap.remote_nodes[0].consecutive_failures = failures;
            let e = entry(graph, &snap, "claude");
            assert!(e.primary_pod_id.is_some());
            assert!(!e.online);
            assert_eq!(e.meta_text(), expected);
            let tip = build_swarm_hover_tooltip(
                graph, &HitTarget::Background, None, Some(&snap), Some(&e),
                AccentPreset::default(), SwarmMode::Live, false, true,
            ).unwrap();
            assert_eq!(tip.tag, expected.to_ascii_uppercase());
            assert!(tip.subtitle.contains("Last success"));
            assert!(tip.detail.is_none(), "no stale model list");
            let (health, _) = lookup_node_health_summary("claude", EndpointBrand::Anthropic, Some(&snap), true);
            assert_eq!(health, tip.tag);
        }
        let remote = &mut snap.remote_nodes[0];
        remote.online = true;
        remote.consecutive_failures = 0;
        remote.models.clear();
        assert_eq!(entry(graph, &snap, "claude").meta_text(), "no models");
        snap.remote_nodes[0].models.push("one".into());
        assert_eq!(entry(graph, &snap, "claude").meta_text(), "ready");
    }

    #[test]
    fn a_shared_computer_in_use_keeps_its_one_entry_and_name() {
        let mut live = crate::app::build_demo_live_state();
        live.connected = true;
        live.lending = None;
        let mut graph = SwarmGraph::default();
        graph.ingest_event(&serde_json::from_value(serde_json::json!({
            "kind": "dispatch", "ts_ms": 1, "request_id": "peer-1", "orchestrator": "Claude Code · app",
            "node": "Thisbe · Alex (laptop)", "backend": "remote", "model": "coder", "asked_model": "coder",
            "prompt_preview": "", "stream": true,
        })).unwrap(), None);
        let listed = |live: &LiveDataState| {
            let mut all = collect_fleet_dock_entries(&graph, live.snapshot.as_ref(), None);
            add_shared_machines(&mut all, live);
            all
        };
        // Without the list of offers the name still says who, not only "Thisbe".
        let all = listed(&live);
        let used: Vec<_> = all.iter().filter(|e| e.active_threads > 0 && e.node_key.starts_with("thisbe")).collect();
        assert_eq!((used.len(), used[0].display_name.as_str()), (1, "ALEX (LAP…"));

        let offer = |machine: &str| murmur_core::swarm::BorrowedModel {
            machine: machine.into(), model: "coder".into(), project: "app".into(), available: true,
        };
        live.lending = Some(std::sync::Arc::new(murmur_core::swarm::LendingSnapshot {
            offers: vec![offer("Alex (laptop)"), offer("Alex (desktop)")], ..Default::default()
        }));
        let all = listed(&live);
        let shared: Vec<_> = all.iter().filter(|e| e.shared.is_some())
            .map(|e| (e.display_name.as_str(), e.active_threads, e.online)).collect();
        assert_eq!(shared, [("ALEX (LAP…", 1, true), ("ALEX (DES…", 0, true)]);
        assert!(!all.iter().any(|e| e.display_name.contains("THISBE")));
    }

    #[test]
    fn a_host_without_models_is_left_out_of_the_bar() {
        let mut snap = crate::app::build_demo_live_state().snapshot.unwrap();
        snap.local_engines.clear();
        snap.backends.values_mut().for_each(|b| b.online = false);
        let has_host = |snap: &DashboardSnapshot| {
            let mut all = collect_fleet_dock_entries(&SwarmGraph::default(), Some(snap), None);
            hide_modelless_host(&mut all, Some(snap));
            all.iter().any(|e| e.node_key == "local")
        };
        assert!(has_host(&snap), "a graphics card is there, so the outage stays visible");
        snap.headroom.total_gpu_pool_gb = 0.0;
        snap.hardware.vram_total_bytes = 0;
        assert!(!has_host(&snap));
        snap.backends.values_mut().next().unwrap().online = true;
        assert!(has_host(&snap));
        snap.backends.values_mut().for_each(|b| b.online = false);
        snap.remote_nodes.clear();
        assert!(has_host(&snap), "the bar is never emptied");
    }

    #[test]
    fn computers_of_one_person_get_different_labels() {
        for (names, labels) in [
            (&["Alexandra (desktop)", "Alexandra (lab-mac)", "Sam"][..], &["DESKTOP", "LAB-MAC", "SAM"][..]),
            // Nothing to tell apart, so the person stays visible.
            (&["Alexandra (desktop)", "Sam (lab-mac)"], &["ALEXANDRA…", "SAM (LAB-…"]),
            (&["workstation-1", "workstation-2"], &["…TATION-1", "…TATION-2"]),
            (&["Alexandra (workstation-1)", "Alexandra (workstation-2)"], &["…ATION-1)", "…ATION-2)"]),
            (&["Alexandra", "Alexandra (desktop)"], &["ALEXANDRA", "ALEXANDRA…"]),
        ] {
            assert_eq!(shared_labels(names), labels, "{names:?}");
        }
    }

    #[test]
    fn shared_computers_are_listed_while_idle_and_never_counted_as_nodes() {
        let graph = SwarmGraph::default();
        let mut live = crate::app::build_demo_live_state();
        live.connected = true;
        let snap = live.snapshot.clone().unwrap();
        let direct = collect_fleet_dock_entries(&graph, Some(&snap), None);
        let nodes = count_online_nodes(Some(&snap), true);
        let mut same = direct.clone();
        live.lending = None;
        add_shared_machines(&mut same, &live);
        assert_eq!(same.len(), direct.len(), "nothing changes without a sharing service");

        // One computer has the name of a direct machine.
        let twin = snap.remote_nodes[0].name.clone();
        let mut lending = murmur_core::swarm::LendingSnapshot::default();
        for (machine, model, project, available) in [
            ("laptop", "coder", "app", true), ("laptop", "coder", "site", false),
            ("laptop", "writer", "site", true), ("Alex", "coder", "app", false), (&twin, "coder", "app", true),
        ] {
            lending.offers.push(murmur_core::swarm::BorrowedModel {
                machine: machine.into(), model: model.into(), project: project.into(), available,
            });
        }
        live.lending = Some(std::sync::Arc::new(lending));
        let listed = |live: &LiveDataState| {
            let mut all = collect_fleet_dock_entries(&graph, Some(&snap), None);
            add_shared_machines(&mut all, live);
            all
        };
        let all = listed(&live);
        assert_eq!(all.len(), direct.len() + 3);
        let find = |all: &[FleetDockEntry], key: &str| all.iter().find(|e| e.node_key == key).unwrap().clone();
        let laptop = find(&all, "shared/laptop");
        assert_eq!((laptop.meta_text().as_str(), laptop.online), ("ready", true));
        assert_eq!(find(&all, "shared/Alex").meta_text(), "unavailable");
        assert!(all.iter().skip_while(|e| e.online || e.active_threads > 0).all(|e| !e.online));
        assert_eq!(count_online_nodes(Some(&snap), true), nodes);
        let tip = build_swarm_hover_tooltip(
            &graph, &HitTarget::Background, None, Some(&snap), Some(&laptop),
            AccentPreset::default(), SwarmMode::Live, false, true,
        ).unwrap();
        assert_eq!((tip.tag.as_str(), tip.subtitle.as_str()), ("READY", "SHARED WITH YOU · 2 models"));
        assert_eq!(tip.title, "laptop");
        assert_eq!((tip.detail.as_deref(), tip.hint), (Some("coder, writer"), None));
        // Old information must not look current.
        live.lending_interrupted = true;
        let laptop = find(&listed(&live), "shared/laptop");
        assert_eq!((laptop.meta_text().as_str(), laptop.online), ("unconfirmed", false));
    }

    #[test]
    fn a_local_dashboard_connection_is_not_an_inference_probe() {
        let graph = SwarmGraph::default();
        let mut snap = crate::app::build_demo_live_state().snapshot.unwrap();
        snap.remote_nodes.clear();
        snap.local_engines.clear();
        snap.backends.values_mut().for_each(|b| b.online = false);
        assert_eq!(count_online_nodes(None, true), 0);
        assert_eq!(count_online_nodes(Some(&snap), true), 0);
        assert_eq!(entry(&graph, &snap, "local").meta_text(), "offline");
        let backend = snap.backends.values_mut().next().unwrap();
        backend.online = true;
        backend.models = 0;
        assert_eq!(entry(&graph, &snap, "local").meta_text(), "no models");
        assert_eq!(count_online_nodes(Some(&snap), true), 1);
        assert_eq!(count_online_nodes(Some(&snap), false), 0);
        snap.backends.clear();
        assert_eq!(entry(&graph, &snap, "local").meta_text(), "unknown");
    }

    #[test]
    fn active_work_is_visible_without_overriding_probe_health() {
        let mut state = SwarmCanvasState::default();
        state.seed_demo_burst();
        let mut snap = crate::app::build_demo_live_state().snapshot.unwrap();
        let rn = &mut snap.remote_nodes[0];
        rn.name = "gpu-rig".into();
        rn.online = false;
        rn.consecutive_failures = 1;
        let e = entry(&state.live_graph, &snap, "gpu-rig");
        assert!(e.active_threads > 0);
        assert!(!e.online);
        assert_eq!(e.health_color(), DOT_WARN);
        assert_ne!(e.meta_text(), "unconfirmed");
    }

    #[test]
    fn nested_work_counts_on_the_child_machine_without_a_standalone_pod() {
        let mut state = SwarmCanvasState::default();
        state.seed_demo_burst();
        let graph = &mut state.live_graph;
        let snap = crate::app::build_demo_live_state().snapshot.unwrap();
        let before = entry(graph, &snap, "local").active_threads;
        let id = graph.petals.keys()
            .find(|id| graph.runs[*id].node == "local" && !graph.runs[*id].phase.is_terminal())
            .unwrap().clone();
        let run = graph.runs.get_mut(&id).unwrap();
        run.node = "child-worker".into();
        run.endpoint_id = "child-worker-only".into();
        graph.petals.get_mut(&id).unwrap().endpoint_id = run.endpoint_id.clone();
        let child = entry(graph, &snap, "child-worker");
        assert_eq!(child.active_threads, 1);
        assert!(!child.online);
        assert_eq!(entry(graph, &snap, "local").active_threads, before - 1);
    }

    #[test]
    fn recovery_rim_pulses_once_and_respects_reduced_motion() {
        let rim = |ms| fleet_recovery_rim(Duration::from_millis(ms), false);
        assert_eq!(rim(0), Some(0.0));
        assert!(rim(350).unwrap() > 0.99);
        assert!(rim(699).unwrap() < 0.01);
        assert_eq!(rim(700), None);
        assert_eq!(rim(1050), None);
        assert_eq!(fleet_recovery_rim(Duration::from_millis(350), true), None);
    }
}
