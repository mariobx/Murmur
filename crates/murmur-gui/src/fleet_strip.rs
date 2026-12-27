#![forbid(unsafe_code)]

use murmur_core::{BackendKind, DashboardSnapshot};
use rust_glass::context::Cursor;
use rust_glass::prelude::*;

use crate::client::LiveDataState;
use crate::theme::{
    BG_ACTIVE, BG_ELEVATED, BORDER_STRONG, BORDER_SUBTLE, DOT_BAD, DOT_IDLE, DOT_OK,
    SEMANTIC_TEAL, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, draw_glass_card_frame,
    remote_health_color, remote_probe_tip, truncate_chars,
};

struct FleetNodePill {
    filter_key: String,
    name: String,
    kind_badge: &'static str,
    badge_accent: bool,
    dot_color: Color,
    metrics: String,
    active_streams: u32,
}

/// Renders a compact, high-density Fleet Strip listing the local host plus every configured
/// and dynamic (`nodes.json`) remote/ephemeral GPU node with live latency, model count,
/// active stream count, and live tok/s.
///
/// When `selected_node_filter` is `Some`, pills become clickable filters (used in Token Peek).
/// Returns `true` if the active filter changed.
pub fn draw_fleet_strip(
    ui: &mut Ui,
    snapshot: Option<&DashboardSnapshot>,
    live: &LiveDataState,
    mut selected_node_filter: Option<&mut Option<String>>,
) -> bool {
    let mut pills: Vec<FleetNodePill> = Vec::new();

    // 1. Local node entry
    let local_name = snapshot
        .map(|s| s.host.hostname.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("local");
    let local_loaded = snapshot
        .map(|s| {
            s.slots
                .iter()
                .filter(|sl| sl.backend != BackendKind::Remote)
                .count()
        })
        .unwrap_or(0);
    let local_active: u32 = snapshot
        .map(|s| {
            s.slots
                .iter()
                .filter(|sl| sl.backend != BackendKind::Remote)
                .map(|sl| sl.active_requests)
                .sum()
        })
        .unwrap_or(0);
    let local_tps: f64 = snapshot
        .map(|s| {
            let slot_sum: f64 = s
                .slots
                .iter()
                .filter(|sl| sl.backend != BackendKind::Remote)
                .map(|sl| sl.decode_tps)
                .filter(|&v| v > 0.0)
                .sum();
            if slot_sum > 0.0 {
                slot_sum
            } else {
                let remote_sum: f64 = s.remote_nodes.iter().map(|r| r.decode_tps).sum();
                (s.inference.decode_tps - remote_sum).max(0.0)
            }
        })
        .unwrap_or(0.0);
    let local_ping = snapshot
        .map(|s| s.inference.unsloth_latency_ms)
        .filter(|&ms| ms > 0.0 && ms.is_finite());

    let mut local_parts = Vec::new();
    if let Some(ms) = local_ping {
        local_parts.push(format!("{ms:.0}ms"));
    }
    local_parts.push(format!("{local_loaded}m"));
    if local_active > 0 {
        local_parts.push(format!("{local_active} live"));
    }
    if local_tps > 0.0 {
        local_parts.push(format!("{local_tps:.1} t/s"));
    }
    pills.push(FleetNodePill {
        filter_key: "local".to_string(),
        name: truncate_chars(local_name, 14),
        kind_badge: "LOCAL",
        badge_accent: false,
        dot_color: if live.connected { DOT_OK } else { DOT_BAD },
        metrics: local_parts.join(" · "),
        active_streams: local_active,
    });

    // 2. Remote, cloud BYOK & ephemeral nodes (config.toml + optional dynamic nodes.json)
    if let Some(snap) = snapshot {
        for rn in &snap.remote_nodes {
            let dot_color = remote_health_color(rn);
            let kind_badge = if rn.ephemeral { "EPHEMERAL" } else { "REMOTE" };
            let metrics = if rn.online {
                let mut parts = Vec::new();
                if rn.latency_ms > 0.0 {
                    parts.push(format!("{:.0}ms", rn.latency_ms));
                }
                if rn.models.is_empty() {
                    parts.push("0 models".to_owned());
                } else {
                    parts.push(format!("{}m", rn.models.len()));
                }
                if rn.active_requests > 0 {
                    parts.push(format!("{} live", rn.active_requests));
                }
                if rn.decode_tps > 0.0 {
                    parts.push(format!("{:.1} t/s", rn.decode_tps));
                }
                parts.join(" · ")
            } else {
                rn.health_label().to_owned()
            };
            pills.push(FleetNodePill {
                filter_key: rn.name.clone(),
                name: truncate_chars(&rn.name, 14),
                kind_badge,
                badge_accent: rn.ephemeral,
                dot_color,
                metrics,
                active_streams: rn.active_requests,
            });
        }
    }

    let interactive = selected_node_filter.is_some();
    let active_filter_key: Option<String> = selected_node_filter
        .as_deref()
        .and_then(|opt| opt.as_ref().cloned());

    let avail_w = ui.available_width().max(200.0);
    let hdr_st = TextStyle::new(10.0).weight(Weight::Semibold).mono();
    let name_st = TextStyle::new(11.5).weight(Weight::Semibold);
    let badge_st = TextStyle::new(9.0).weight(Weight::Semibold).mono();
    let metric_st = TextStyle::new(10.5).weight(Weight::Medium).mono();

    let fleet_lbl = ui.layout_text("FLEET", &hdr_st);
    let pill_h = 26.0;
    let gap = 6.0;

    // Pre-measure every pill so we can lay them out cleanly across 1 or 2 rows with zero clipping.
    struct MeasuredPill {
        pill: FleetNodePill,
        name_lay: std::rc::Rc<rust_glass::text::TextLayout>,
        badge_lay: std::rc::Rc<rust_glass::text::TextLayout>,
        metric_lay: std::rc::Rc<rust_glass::text::TextLayout>,
        width: f32,
    }
    let mut measured: Vec<MeasuredPill> = Vec::with_capacity(pills.len());
    for pill in pills {
        let name_lay = ui.layout_text(&pill.name, &name_st);
        let badge_lay = ui.layout_text(pill.kind_badge, &badge_st);
        let metric_lay = ui.layout_text(&pill.metrics, &metric_st);
        let w = 10.0
            + 6.0
            + 6.0
            + name_lay.size.x
            + 6.0
            + (badge_lay.size.x + 10.0)
            + 7.0
            + metric_lay.size.x
            + 10.0;
        measured.push(MeasuredPill {
            pill,
            name_lay,
            badge_lay,
            metric_lay,
            width: w.min(avail_w - 20.0),
        });
    }

    // Compute row placement for wrapping.
    let start_x_offset = fleet_lbl.size.x + 10.0;
    let mut positions: Vec<(f32, f32, f32)> = Vec::with_capacity(measured.len());
    let mut cur_x = start_x_offset;
    let mut cur_y = 0.0f32;
    for mp in &measured {
        if cur_x > start_x_offset && cur_x + mp.width > avail_w - 12.0 {
            cur_x = start_x_offset;
            cur_y += pill_h + 6.0;
        }
        positions.push((cur_x, cur_y, mp.width));
        cur_x += mp.width + gap;
    }
    let inner_h = cur_y + pill_h;
    let strip_h = inner_h + 10.0;
    let strip_rect = ui.allocate(vec2(avail_w, strip_h));

    {
        let mut p = ui.painter();
        draw_glass_card_frame(&mut p, strip_rect, 10.0, false);
        p.text(
            vec2(
                strip_rect.min.x + 10.0,
                strip_rect.min.y + 5.0 + pill_h * 0.5 - fleet_lbl.size.y * 0.5,
            ),
            &fleet_lbl,
            TEXT_MUTED,
        );
    }

    let mut changed = false;
    for (idx, (mp, (ox, oy, pw))) in measured.iter().zip(positions.iter()).enumerate() {
        let r = Rect::from_min_size(
            vec2(strip_rect.min.x + 8.0 + *ox, strip_rect.min.y + 5.0 + *oy),
            vec2(*pw, pill_h),
        );
        let is_selected = active_filter_key
            .as_deref()
            .is_some_and(|k| k.eq_ignore_ascii_case(&mp.pill.filter_key));
        let sense = if interactive {
            Sense::Click
        } else {
            Sense::Hover
        };
        let id = ui.make_id(("fleet_pill", idx, mp.pill.filter_key.as_str()));
        let resp = ui.interact(id, r, sense);
        if interactive && resp.hovered {
            ui.ctx.cursor = Cursor::Pointer;
        }
        if interactive && resp.clicked()
            && let Some(ref mut filter_slot) = selected_node_filter
        {
            if is_selected {
                **filter_slot = None;
            } else {
                **filter_slot = Some(mp.pill.filter_key.clone());
            }
            changed = true;
        }

        if resp.hovered && idx > 0
            && let Some(node) = snapshot.and_then(|s| s.remote_nodes.get(idx - 1))
        {
            let _ = resp.on_hover_text(ui, &remote_probe_tip(node));
        }

        let is_active = mp.pill.active_streams > 0;
        let bg = if is_selected {
            BG_ACTIVE
        } else if interactive && resp.hovered {
            BG_ACTIVE.lerp(BG_ELEVATED, 0.35)
        } else {
            BG_ELEVATED
        };
        let border = if is_selected {
            SEMANTIC_TEAL.alpha(0.75)
        } else if is_active || (interactive && resp.hovered) {
            BORDER_STRONG
        } else {
            BORDER_SUBTLE
        };

        let mut p = ui.painter();
        p.fill(r, 7.0, bg);
        p.stroke(r, 7.0, 1.0, border);

        let cy = r.center().y;
        let mut x = r.min.x + 10.0;
        p.fill(
            Rect::from_center_size(vec2(x + 3.0, cy), Vec2::splat(6.0)),
            Corner::Capsule,
            mp.pill.dot_color,
        );
        x += 12.0;

        let name_fg = if mp.pill.dot_color == DOT_IDLE && !is_selected {
            TEXT_SECONDARY
        } else {
            TEXT_PRIMARY
        };
        p.text(vec2(x, cy - mp.name_lay.size.y * 0.5), &mp.name_lay, name_fg);
        x += mp.name_lay.size.x + 6.0;

        let b_w = mp.badge_lay.size.x + 10.0;
        let b_rect = Rect::from_min_size(vec2(x, cy - 8.0), vec2(b_w, 16.0));
        p.fill(b_rect, 4.0, Color::white(0.05));
        p.stroke(
            b_rect,
            4.0,
            1.0,
            if mp.pill.badge_accent {
                SEMANTIC_TEAL.alpha(0.35)
            } else {
                BORDER_SUBTLE
            },
        );
        p.text_centered(
            b_rect,
            &mp.badge_lay,
            if mp.pill.badge_accent {
                SEMANTIC_TEAL
            } else {
                TEXT_MUTED
            },
            1.0,
        );
        x += b_w + 7.0;

        p.text(
            vec2(x, cy - mp.metric_lay.size.y * 0.5),
            &mp.metric_lay,
            if is_active {
                TEXT_PRIMARY
            } else {
                TEXT_SECONDARY
            },
        );
    }

    changed
}
