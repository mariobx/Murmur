#![forbid(unsafe_code)]

use super::*;
use rust_glass::widgets::scroll::{scroll_offset, set_scroll_offset};

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_right_inspector_panel(
    ctx: &mut Context,
    rect_area: Rect,
    glass_mat: Material,
    accent: AccentPreset,
    brands: &BrandTextureAtlas,
    state: &mut SwarmCanvasState,
    live: &LiveDataState,
    agg: FleetAggregate,
) -> SwarmAction {
    let Some(active_sel) = state
        .selection
        .clone()
        .or_else(|| state.last_drawn_selection.clone())
    else {
        return SwarmAction::None;
    };

    let mut action = SwarmAction::None;
    let mut close_clicked = false;
    let mut focus_clicked = false;
    let mut next_selection: Option<SwarmSelection> = None;
    let mut toggle_focus_core: Option<Option<String>> = None;
    let mut copy_payload: Option<String> = None;
    let mut enter_replay_6h = false;
    let mut pod_run_override: Option<(String, String)> = None;
    let mut next_stream_filter: Option<InspectorStreamFilter> = None;

    let mut chat = std::mem::take(&mut state.chat);

    let mut panel_mat = glass_mat;
    panel_mat.tint = Some(BG_SURFACE.alpha(if ctx.theme.reduce_transparency {
        0.96
    } else {
        0.82
    }));

    Panel::new("swarm_inspector_glass", rect_area)
        .corner(Corner::Radius(16.0))
        .material(panel_mat)
        .padding(14.0)
        .order(Order::Bar)
        .show(ctx, |ui| {
            let (eyebrow, badge_col) = match &active_sel {
                SwarmSelection::Core(_) => ("ORCHESTRATOR", accent.accent_color()),
                SwarmSelection::Wire(_) => ("ROUTE CONDUIT", SEMANTIC_TEAL),
                SwarmSelection::Pod(_) => ("ENDPOINT NODE", DOT_OK),
                SwarmSelection::Petal(_) => ("SUBAGENT WORKER", SEMANTIC_PURPLE),
                SwarmSelection::Spark(_) => ("TOOL & VERIFY", SWARM_TOOL_INK),
                SwarmSelection::TaskOrb(_) => ("TASK / WATCHDOG", SEMANTIC_AMBER),
            };

            let hdr_w = ui.available_width();
            let hdr_rect = ui.allocate(vec2(hdr_w, 28.0));
            ui.row_in_rect("swarm_insp_hdr", hdr_rect, |ui| {
                ui.spacing = 0.0;
                draw_rfc_pill(ui, eyebrow, Some(badge_col), true);

                let btns_w = 60.0 + 6.0 + 28.0;
                let spacer = (ui.available_width() - btns_w).max(4.0);
                ui.space(spacer);

                if swarm_hud_button(ui, "Focus", None, 60.0, true, false) {
                    focus_clicked = true;
                }
                ui.space(6.0);
                if swarm_icon_close_button(ui) {
                    close_clicked = true;
                }
            });

            ui.space(8.0);
            ui.separator();
            ui.space(8.0);

            if let SwarmSelection::Core(core_key) = &active_sel
                && state.mode == SwarmMode::Live
                && !murmur_core::swarm::is_thisbe_peer(core_key)
            {
                draw_core_view_switch(ui, &mut chat);
                if chat.open {
                    if let Some(command) = draw_chat(ui, core_key, &mut chat, live) {
                        action = SwarmAction::Agent(command);
                    }
                    return;
                }
            }

            let last = ui.make_id("swarm_inspector_selection");
            if ui.ctx.try_get::<SwarmSelection>(last).as_ref() != Some(&active_sel) {
                set_scroll_offset(ui, "swarm_inspector_scroll", Vec2::ZERO);
                ui.ctx.set(last, active_sel.clone());
                state.inspector_stream_filter = InspectorStreamFilter::Split;
            }
            let graph = state.active_graph();

            ScrollArea::new()
                .id("swarm_inspector_scroll")
                .fade(10.0, 10.0)
                .show(ui, |ui| {
                    let content_w = (ui.available_width() - 12.0).max(160.0);
                    let start = ui.next_pos();
                    let inner_rect = Rect {
                        min: start,
                        max: vec2(start.x + content_w, ui.max_rect.max.y),
                    };
                    let (_, used) = ui.in_rect_sized("swarm_inspector_gutter", inner_rect, |ui| {
                        match &active_sel {
                            SwarmSelection::Core(core_key) => {
                                draw_core_inspector_body(
                                    ui,
                                    core_key,
                                    state.focused_core_key.as_deref(),
                                    brands,
                                    graph,
                                    live,
                                    agg,
                                    state.mode,
                                    state.replay.playing,
                                    &mut next_selection,
                                    &mut toggle_focus_core,
                                    &mut enter_replay_6h,
                                    &mut action,
                                );
                            }
                            SwarmSelection::Wire(req_id) => {
                                draw_wire_inspector_body(
                                    ui,
                                    req_id,
                                    accent,
                                    brands,
                                    graph,
                                    &mut next_selection,
                                    &mut copy_payload,
                                    &mut action,
                                );
                            }
                            SwarmSelection::Pod(ep_id) => {
                                draw_endpoint_inspector_body(
                                    ui,
                                    ep_id,
                                    None,
                                    accent,
                                    brands,
                                    state.inspector_stream_filter,
                                    graph,
                                    live,
                                    &mut next_selection,
                                    &mut pod_run_override,
                                    &mut next_stream_filter,
                                    &mut copy_payload,
                                    &mut action,
                                );
                            }
                            SwarmSelection::Petal(req_id) => {
                                let ep_id = graph
                                    .petals
                                    .get(req_id)
                                    .map(|p| p.endpoint_id.clone())
                                    .or_else(|| {
                                        graph.runs.get(req_id).map(|r| r.endpoint_id.clone())
                                    })
                                    .unwrap_or_default();
                                draw_endpoint_inspector_body(
                                    ui,
                                    &ep_id,
                                    Some(req_id.as_str()),
                                    accent,
                                    brands,
                                    state.inspector_stream_filter,
                                    graph,
                                    live,
                                    &mut next_selection,
                                    &mut pod_run_override,
                                    &mut next_stream_filter,
                                    &mut copy_payload,
                                    &mut action,
                                );
                            }
                            SwarmSelection::Spark(spark_id) => {
                                draw_spark_inspector_body(
                                    ui,
                                    spark_id,
                                    graph,
                                    &mut next_selection,
                                    &mut copy_payload,
                                );
                            }
                            SwarmSelection::TaskOrb(task_id) => {
                                draw_task_orb_inspector_body(
                                    ui,
                                    task_id,
                                    graph,
                                    live,
                                    &mut next_selection,
                                    &mut action,
                                );
                            }
                        }
                    });
                    ui.allocate(vec2(ui.available_width(), used.y));
                });
        });
    state.chat = chat;

    if let Some(next_focus) = toggle_focus_core {
        state.focused_core_key = next_focus;
        state.pending_fit_all = true;
        ctx.request_repaint();
    }
    if let Some((ep, rid)) = pod_run_override
        && let Some(pod) = state.active_graph_mut().pods.get_mut(&ep)
    {
        pod.selected_run_override = Some(rid);
    }
    if let Some(sf) = next_stream_filter {
        state.inspector_stream_filter = sf;
    }
    if let Some(text) = copy_payload {
        ctx.copy_text(text);
        ctx.toast(Some(Icon::Copy), "Copied to clipboard");
    }
    if let Some(sel) = next_selection {
        state.selection = Some(sel.clone());
        if state.auto_focus {
            state.focus_entity(&sel);
        }
        ctx.request_repaint();
    } else if focus_clicked {
        state.auto_fit = false;
        state.focus_entity(&active_sel);
        ctx.request_repaint();
    }
    if close_clicked {
        state.selection = None;
        ctx.request_repaint();
    }
    if enter_replay_6h {
        state.selection = None;
        state.mode = SwarmMode::Replay;
        state.replay.window_idx = 1; // 6H overnight window
        state.replay.demo_synthetic = false;
        let since_ms = compute_replay_since_ms(1);
        action = SwarmAction::FetchReplayTraces { since_ms };
        state.pending_fit_all = true;
        ctx.request_repaint();
    }

    action
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_core_inspector_body(
    ui: &mut Ui,
    core_key: &str,
    focused_core_key: Option<&str>,
    brands: &BrandTextureAtlas,
    graph: &SwarmGraph,
    live: &LiveDataState,
    agg: FleetAggregate,
    mode: SwarmMode,
    replay_playing: bool,
    next_selection: &mut Option<SwarmSelection>,
    toggle_focus_core: &mut Option<Option<String>>,
    enter_replay_6h: &mut bool,
    action: &mut SwarmAction,
) {
    let cores = graph.active_cores();
    let multi_core = cores.len() > 1;
    let selected = cores.iter().find(|(k, _, _)| k == core_key);
    // A peer can fade while its inspector is open. Never substitute another core's data.
    if selected.is_none() && murmur_core::swarm::is_thisbe_peer(core_key) {
        ui.styled_text("Thisbe activity has ended.", TextStyle::new(11.2), TEXT_MUTED);
        return;
    }
    let orch = selected
        .map(|(_, _, st)| st.clone())
        .or_else(|| cores.first().map(|(_, _, st)| st.clone()))
        .unwrap_or_else(|| graph.orchestrator.clone());
    let resolved_key = selected
        .map(|(k, _, _)| k.clone())
        .unwrap_or_else(|| SwarmGraph::normalize_orch_key(&orch.name));

    let peer = peer_capacity(graph, &resolved_key);
    // Completed host runs may still be in the graph when only a peer is visible.
    let per_core = multi_core || peer.is_some();
    let core_runs: Vec<&SwarmRun> = if per_core {
        graph
            .runs
            .values()
            .filter(|r| SwarmGraph::normalize_orch_key(&r.orchestrator) == resolved_key)
            .collect()
    } else {
        graph.runs.values().collect()
    };
    let core_agg = if per_core {
        let mut a = FleetAggregate {
            active_routes: 0,
            total_routes: core_runs.len(),
            aggregate_tps: 0.0,
            total_prompt_tokens: 0,
            total_completion_tokens: 0,
            total_reasoning_tokens: 0,
            error_count: 0,
            completed_count: 0,
        };
        for r in &core_runs {
            if !r.phase.is_terminal() {
                a.active_routes += 1;
                a.aggregate_tps += r.effective_tps();
            } else if r.phase == SwarmPhase::Error {
                a.error_count += 1;
            } else {
                a.completed_count += 1;
            }
            a.total_prompt_tokens = a.total_prompt_tokens.saturating_add(r.prompt_tokens);
            a.total_completion_tokens = a
                .total_completion_tokens
                .saturating_add(r.effective_completion_tokens());
            a.total_reasoning_tokens = a
                .total_reasoning_tokens
                .saturating_add(r.reasoning_tokens);
        }
        a
    } else {
        agg
    };

    let (status_lbl, status_col, is_active) = graph.core_status(
        &resolved_key, &orch.status,
        core_agg.active_routes,
        mode,
        replay_playing,
    );
    let (core_brand, _) = infer_orchestrator_brand(&orch.name);
    let core_rim_col = graph.core_rim_color(&resolved_key, &cores);
    let core_brand_tex = brands.image_for(&orch.name, "", None, None);

    // Core Hero Title with Full-Color Brand Medallion (shows ONLY the clicked Core — zero picker clutter)
    {
        let title_w = ui.available_width();
        let title_r = ui.allocate(vec2(title_w, 26.0));
        let title_lay = ui.layout_text(
            &truncate_chars(&orch.name, 28),
            &TextStyle::new(16.0).weight(Weight::Bold),
        );
        let mono_ch: String = orch
            .name
            .chars()
            .next()
            .unwrap_or('O')
            .to_ascii_uppercase()
            .to_string();
        let mono_lay = (core_brand == EndpointBrand::Generic && core_brand_tex.is_none())
            .then(|| ui.layout_text(&mono_ch, &TextStyle::new(10.0).weight(Weight::Bold)));
        let mut p = ui.painter();
        draw_brand_emblem(
            &mut p,
            vec2(title_r.min.x + 12.0, title_r.center().y),
            11.0,
            core_brand,
            core_brand_tex,
            core_rim_col,
            mono_lay.as_ref(),
        );
        let title_clip = Rect {
            min: vec2(title_r.min.x + 30.0, title_r.min.y),
            max: title_r.max,
        }
        .intersect(p.clip);
        if title_clip.is_positive() {
            p.clip = title_clip;
            p.text(
                vec2(
                    title_r.min.x + 30.0,
                    title_r.center().y - title_lay.size.y * 0.5,
                ),
                &title_lay,
                TEXT_PRIMARY,
            );
        }
    }
    ui.space(6.0);

    ui.horizontal(|ui| {
        ui.spacing = 6.0;
        draw_rfc_pill(ui, status_lbl, Some(status_col), is_active);
        if orch.active_sessions.len() >= 2 {
            draw_rfc_pill(
                ui,
                &format!("{} chats", orch.active_sessions.len()),
                Some(core_rim_col),
                true,
            );
        } else if let Some(ref sid) = orch.session_id {
            draw_rfc_pill(ui, &truncate_chars(sid, 14), None, false);
        }
        if multi_core || focused_core_key.is_some() {
            let is_focused = focused_core_key == Some(resolved_key.as_str());
            let focus_lbl = if is_focused { "All Cores" } else { "Focus" };
            let focus_w = if is_focused { 76.0 } else { 58.0 };
            if swarm_compact_pill_btn(
                ui,
                focus_lbl,
                focus_w,
                is_focused,
                Some(if is_focused {
                    SEMANTIC_AMBER
                } else {
                    SEMANTIC_TEAL
                }),
            ) {
                *toggle_focus_core = Some(if is_focused {
                    None
                } else {
                    Some(resolved_key.clone())
                });
            }
        }
    });

    if orch.goal.is_some() || orch.active_task.is_some() || orch.detail.is_some() {
        ui.space(10.0);
        draw_recessed_card(ui, |ui| {
            if let Some(ref goal) = orch.goal {
                ui.styled_text(
                    "CURRENT GOAL",
                    TextStyle::new(9.5).weight(Weight::Semibold).mono(),
                    TEXT_MUTED,
                );
                ui.space(3.0);
                ui.styled_text(goal, TextStyle::new(12.0), TEXT_PRIMARY);
            }
            if let Some(ref task) = orch.active_task {
                ui.space(6.0);
                ui.styled_text(
                    "ACTIVE TASK",
                    TextStyle::new(9.5).weight(Weight::Semibold).mono(),
                    TEXT_MUTED,
                );
                ui.space(2.0);
                ui.styled_text(task, TextStyle::new(11.5).mono(), SWARM_OUTPUT_INK);
            }
            if let Some(ref detail) = orch.detail {
                ui.space(4.0);
                ui.styled_text(detail, TextStyle::new(11.0), TEXT_SECONDARY);
            }
        });
    }

    // Orchestrator Mode strip with 1-click unlock overrides (Triage / Off)
    let (_, parsed_ws) = split_orchestrator_id(&orch.name);
    let ws_opt = orch.workspace.clone().or(parsed_ws);
    if peer.is_none()
        && let Some(pol) = match_orch_policy(&live.orch_policies, ws_opt.as_deref())
    {
        ui.space(10.0);
        draw_recessed_card(ui, |ui| {
            let mode_lbl = match pol.mode {
                murmur_core::OrchestratorMode::Off => "Off",
                murmur_core::OrchestratorMode::Orchestrate => "Orchestrate",
                murmur_core::OrchestratorMode::Triage => "Triage",
            };
            let mode_col = match pol.mode {
                murmur_core::OrchestratorMode::Off => DOT_IDLE,
                murmur_core::OrchestratorMode::Orchestrate => DOT_OK,
                murmur_core::OrchestratorMode::Triage => SEMANTIC_AMBER,
            };
            let scope_lbl = match pol.routing_scope {
                murmur_core::RoutingScope::LocalOnly => "Local only",
                murmur_core::RoutingScope::All => "All",
                murmur_core::RoutingScope::CloudOnly => "Cloud",
            };
            ui.horizontal(|ui| {
                ui.spacing = 6.0;
                ui.styled_text(
                    "ORCHESTRATOR MODE",
                    TextStyle::new(9.5).weight(Weight::Semibold).mono(),
                    TEXT_MUTED,
                );
                draw_rfc_pill(
                    ui,
                    mode_lbl,
                    Some(mode_col),
                    pol.mode != murmur_core::OrchestratorMode::Off,
                );
            });
            ui.space(4.0);
            let meta = if pol.silent {
                format!("Scope: {scope_lbl} · Silent")
            } else {
                format!("Scope: {scope_lbl}")
            };
            ui.styled_text(&meta, TextStyle::new(10.5), TEXT_SECONDARY);
            let target_ws = ws_opt
                .clone()
                .or_else(|| (pol.scope_key != "global").then(|| pol.scope_key.clone()));
            ui.space(6.0);
            ui.horizontal(|ui| {
                ui.spacing = 6.0;
                let (next_scope, scope_btn_lbl, scope_accent) = match pol.routing_scope {
                    murmur_core::RoutingScope::All => (
                        murmur_core::RoutingScope::LocalOnly,
                        "Local only",
                        TEXT_SECONDARY,
                    ),
                    _ => (
                        murmur_core::RoutingScope::All,
                        "Use all fleet",
                        SEMANTIC_TEAL,
                    ),
                };
                if swarm_compact_pill_btn(ui, scope_btn_lbl, 84.0, false, Some(scope_accent)) {
                    *action = SwarmAction::UpdateOrchMode(
                        murmur_core::OrchestratorModeUpdateRequest {
                            workspace: target_ws.clone(),
                            routing_scope: Some(next_scope),
                            ..Default::default()
                        },
                    );
                }
                if pol.mode != murmur_core::OrchestratorMode::Off {
                    if pol.mode != murmur_core::OrchestratorMode::Triage
                        && swarm_compact_pill_btn(ui, "Triage", 62.0, false, Some(SEMANTIC_AMBER))
                    {
                        *action = SwarmAction::UpdateOrchMode(
                            murmur_core::OrchestratorModeUpdateRequest {
                                workspace: target_ws.clone(),
                                mode: Some(murmur_core::OrchestratorMode::Triage),
                                ..Default::default()
                            },
                        );
                    }
                    if swarm_compact_pill_btn(ui, "Off", 48.0, false, Some(DOT_BAD)) {
                        *action = SwarmAction::UpdateOrchMode(
                            murmur_core::OrchestratorModeUpdateRequest {
                                workspace: target_ws,
                                mode: Some(murmur_core::OrchestratorMode::Off),
                                ..Default::default()
                            },
                        );
                    }
                }
            });
        });
    }

    ui.space(10.0);
    ui.horizontal(|ui| {
        ui.spacing = 6.0;
        if let Some(capacity) = &peer {
            let color = if capacity.nodes() > 0 { DOT_OK } else { DOT_IDLE };
            draw_rfc_pill(ui, &capacity.outgoing_label(), Some(color), false);
            return;
        }
        let online_nodes = count_online_nodes(live.snapshot.as_ref(), live.connected);
        draw_rfc_pill(
            ui,
            &format!(
                "{online_nodes} node{} online",
                if online_nodes == 1 { "" } else { "s" }
            ),
            Some(if online_nodes > 0 { DOT_OK } else { DOT_IDLE }),
            false,
        );
        for peer in live.swarm_connected_peers.iter().take(3) {
            draw_rfc_pill(
                ui,
                &format!("WS {}", truncate_chars(peer, 12)),
                Some(SEMANTIC_TEAL),
                false,
            );
        }
    });

    if let Some(contact) = graph.presence.peer(&resolved_key) {
        presence::draw_peer_access(ui, &graph.presence, contact, &core_runs);
    }

    // 4 Compact Liquid Glass KPI Tiles
    ui.space(12.0);
    let total_tok_str = format!(
        "{}/{}/{}",
        format_compact_count(core_agg.total_prompt_tokens),
        format_compact_count(core_agg.total_completion_tokens),
        format_compact_count(core_agg.total_reasoning_tokens),
    );
    let err_pct = core_agg.error_rate_pct();
    let err_str = format!("{err_pct:.1}%");

    ui.grid(2, 8.0, |ui, col| match col {
        0 => draw_inspector_kpi_tile(
            ui,
            "ACTIVE ROUTES",
            &format!("{} / {}", core_agg.active_routes, core_agg.total_routes),
            if core_agg.active_routes > 0 {
                DOT_OK
            } else {
                TEXT_PRIMARY
            },
        ),
        _ => draw_inspector_kpi_tile(
            ui,
            if per_core { "CORE SPEED" } else { "FLEET SPEED" },
            &format_tps(core_agg.aggregate_tps),
            if core_agg.aggregate_tps > 0.0 {
                DOT_OK
            } else {
                TEXT_SECONDARY
            },
        ),
    });
    ui.space(8.0);
    ui.grid(2, 8.0, |ui, col| match col {
        0 => draw_inspector_kpi_tile(ui, "TOKENS (IN/OUT/THK)", &total_tok_str, SWARM_OUTPUT_INK),
        _ => draw_inspector_kpi_tile(
            ui,
            "ERROR RATE",
            &err_str,
            if core_agg.error_count > 0 { DOT_BAD } else { DOT_OK },
        ),
    });

    // 24H Saved SQLite Telemetry & Cloud Spend Saved Scorecard
    if peer.is_none()
        && let Some(ref analytics) = live.trace_analytics
        && analytics.total_calls > 0
    {
        ui.space(10.0);
        draw_saved_analytics_card(ui, analytics);
    }

    // Live Fleet Throughput Oscilloscope Waveform (real sampled tok/s history)
    if peer.is_none()
        && graph.fleet_tps_history.len() >= 2
        && graph.fleet_tps_history.iter().any(|&v| v > 0.5)
    {
        let peak_tps = graph
            .fleet_tps_history
            .iter()
            .copied()
            .fold(0.0_f32, f32::max);
        let cur_tps = agg.aggregate_tps as f32;
        ui.space(10.0);
        draw_recessed_card(ui, |ui| {
            let hdr_w = ui.available_width();
            let hdr_r = ui.allocate(vec2(hdr_w, 14.0));
            let title_lay = ui.layout_text(
                "FLEET THROUGHPUT WAVEFORM",
                &TextStyle::new(9.2).weight(Weight::Semibold).mono(),
            );
            let stat_str = format!(
                "Now {} · Peak {}",
                format_compact_tps(cur_tps as f64),
                format_compact_tps(peak_tps as f64)
            );
            let stat_lay = ui.layout_text(
                &stat_str,
                &TextStyle::new(9.2).weight(Weight::Semibold).mono(),
            );
            {
                let mut p = ui.painter();
                p.text(hdr_r.min, &title_lay, TEXT_MUTED);
                p.text(
                    vec2(hdr_r.max.x - stat_lay.size.x, hdr_r.min.y),
                    &stat_lay,
                    if agg.active_routes > 0 { DOT_OK } else { TEXT_SECONDARY },
                );
            }
            ui.space(6.0);
            let wave_w = ui.available_width();
            let wave_r = ui.allocate(vec2(wave_w, 34.0));
            let mut p = ui.painter();
            p.fill(wave_r, 6.0, BG_BLACK.alpha(0.60));
            p.stroke(wave_r, 6.0, 1.0, BORDER_SUBTLE);
            draw_tps_sparkline(
                &mut p,
                wave_r.shrink2(vec2(6.0, 4.0)),
                &graph.fleet_tps_history,
                if agg.active_routes > 0 { DOT_OK } else { SEMANTIC_TEAL },
                agg.active_routes > 0,
            );
        });
    }

    // Fleet Threads & Speed Breakdown (collision-free per-node color bars; click to inspect pod)
    struct NodeFleetRow {
        node_name: String,
        active_n: usize,
        total_n: usize,
        node_tps: f64,
        sig_col: Color,
        pod_id: Option<String>,
    }
    let mut node_buckets: BTreeMap<String, NodeFleetRow> = BTreeMap::new();
    for run in &core_runs {
        let key = run.node.trim().to_ascii_lowercase();
        let pod_opt = graph.pods.get(&run.endpoint_id);
        let col = pod_opt
            .map(|p| p.color)
            .unwrap_or_else(|| graph.lookup_node_color(&run.node, &run.model, run.backend));
        let pod_id = pod_opt.map(|p| p.id.clone());
        let entry = node_buckets.entry(key).or_insert_with(|| NodeFleetRow {
            node_name: run.node.clone(),
            active_n: 0,
            total_n: 0,
            node_tps: 0.0,
            sig_col: col,
            pod_id: pod_id.clone(),
        });
        if entry.pod_id.is_none() && pod_id.is_some() {
            entry.pod_id = pod_id;
        }
        entry.total_n += 1;
        if !run.phase.is_terminal() {
            entry.active_n += 1;
            entry.node_tps += run.effective_tps();
        }
    }
    if !node_buckets.is_empty() {
        let mut rows: Vec<NodeFleetRow> = node_buckets.into_values().collect();
        rows.sort_by(|a, b| {
            b.node_tps
                .partial_cmp(&a.node_tps)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.active_n.cmp(&a.active_n))
                .then_with(|| a.node_name.cmp(&b.node_name))
        });
        let max_tps = rows.iter().map(|r| r.node_tps).fold(1.0_f64, f64::max);

        ui.space(12.0);
        draw_recessed_card(ui, |ui| {
            ui.styled_text(
                if peer.is_some() { "PEER THREADS & SPEED" } else { "FLEET THREADS & SPEED" },
                TextStyle::new(9.5).weight(Weight::Semibold).mono(),
                TEXT_MUTED,
            );
            ui.space(6.0);
            for (idx, row) in rows.iter().take(6).enumerate() {
                let NodeFleetRow {
                    node_name,
                    active_n,
                    total_n,
                    node_tps,
                    sig_col,
                    pod_id,
                } = row;
                if idx > 0 {
                    ui.space(6.0);
                }
                let row_w = ui.available_width();
                let r = ui.allocate(vec2(row_w, 28.0));
                let row_id = ui.make_id(("core_fleet_row", node_name));
                let clickable = pod_id.is_some();
                let resp = ui.interact(
                    row_id,
                    r.expand2(vec2(4.0, 2.0)),
                    if clickable { Sense::Click } else { Sense::Hover },
                );
                if resp.hovered && clickable {
                    ui.ctx.cursor = Cursor::Pointer;
                }
                if resp.clicked
                    && let Some(pid) = pod_id
                {
                    *next_selection = Some(SwarmSelection::Pod(pid.clone()));
                }

                let node_txt = format!("[{}]", truncate_chars(&node_name.to_ascii_uppercase(), 10));
                let threads_txt = if *active_n > 0 {
                    format!("{active_n} thread{}", if *active_n == 1 { "" } else { "s" })
                } else {
                    format!("{total_n} recent")
                };
                let tps_txt = if *node_tps > 0.0 {
                    format_compact_tps(*node_tps)
                } else {
                    "idle".to_string()
                };

                let n_lay =
                    ui.layout_text(&node_txt, &TextStyle::new(9.5).weight(Weight::Semibold).mono());
                let th_lay = ui.layout_text(
                    &threads_txt,
                    &TextStyle::new(10.0).weight(Weight::Medium).mono(),
                );
                let sp_lay =
                    ui.layout_text(&tps_txt, &TextStyle::new(10.5).weight(Weight::Bold).mono());

                let mut p = ui.painter();
                if resp.hovered && clickable {
                    p.fill(
                        r.expand2(vec2(4.0, 2.0)),
                        6.0,
                        sig_col.alpha(0.08),
                    );
                }
                let nb_w = n_lay.size.x + 10.0;
                let nb_rect = Rect::from_min_size(r.min, vec2(nb_w, 17.0));
                p.fill(nb_rect, 4.5, BG_BLACK.lerp(*sig_col, 0.16).alpha(0.85));
                p.stroke(
                    nb_rect,
                    4.5,
                    1.0,
                    sig_col.alpha(if resp.hovered && clickable { 0.95 } else { 0.72 }),
                );
                p.text_centered(nb_rect, &n_lay, sig_col.lerp(TEXT_PRIMARY, 0.35), 1.0);

                p.text(
                    vec2(nb_rect.max.x + 7.0, nb_rect.center().y - th_lay.size.y * 0.5),
                    &th_lay,
                    if *active_n > 0 { TEXT_PRIMARY } else { TEXT_MUTED },
                );
                p.text(
                    vec2(r.max.x - sp_lay.size.x, nb_rect.center().y - sp_lay.size.y * 0.5),
                    &sp_lay,
                    if *node_tps > 0.0 {
                        sig_col.lerp(TEXT_PRIMARY, 0.25)
                    } else {
                        TEXT_MUTED
                    },
                );

                let bar_rect =
                    Rect::from_min_size(vec2(r.min.x, r.min.y + 22.0), vec2(r.width(), 4.5));
                p.fill(bar_rect, Corner::Capsule, BG_BLACK.alpha(0.68));
                let frac = if *node_tps > 0.0 {
                    (*node_tps / max_tps).clamp(0.08, 1.0) as f32
                } else if *active_n > 0 {
                    0.18
                } else {
                    0.0
                };
                if frac > 0.0 {
                    let fill_rect = Rect::from_min_size(
                        bar_rect.min,
                        vec2((bar_rect.width() * frac).max(6.0), bar_rect.height()),
                    );
                    p.fill(fill_rect, Corner::Capsule, sig_col.alpha(0.92));
                }
            }
        });
    }

    // Live Dispatch Feed
    ui.space(12.0);
    ui.styled_text(
        "LIVE DISPATCH FEED",
        TextStyle::new(10.0).weight(Weight::Semibold).mono(),
        TEXT_MUTED,
    );
    ui.space(6.0);

    let mut recent: Vec<&SwarmRun> = core_runs;
    recent.sort_by_key(|r| std::cmp::Reverse(r.order_idx));

    let mut showed_replay_cta = false;
    if recent.is_empty() {
        draw_recessed_card(ui, |ui| {
            ui.styled_text(
                if peer.is_some() {
                    "No live Thisbe requests."
                } else {
                    "No live routes in flight. Stream requests, click Test Pulse, or inspect saved traces below."
                },
                TextStyle::new(11.2),
                TEXT_MUTED,
            );
            if peer.is_none() && mode == SwarmMode::Live {
                ui.space(8.0);
                let bw = ui.available_width();
                if swarm_hud_button(ui, "Replay Last 6H", Some(SEMANTIC_TEAL), bw, true, true) {
                    *enter_replay_6h = true;
                }
                showed_replay_cta = true;
            }
        });
    } else {
        for run in recent.into_iter().take(8) {
            let w = ui.available_width();
            let row_h = 54.0;
            let resp = ui.allocate_response(vec2(w, row_h), Sense::Click);
            if resp.hovered {
                ui.ctx.cursor = Cursor::Pointer;
            }
            let ph_col = phase_primary_color(run.phase, AccentPreset::ProMonochrome);
            let node_col = graph
                .pods
                .get(&run.endpoint_id)
                .map(|p| p.color)
                .unwrap_or_else(|| graph.lookup_node_color(&run.node, &run.model, run.backend));
            let head = format!(
                "[{}] {}",
                truncate_chars(&run.node, 10),
                truncate_chars(&run.model, 22)
            );
            let meta = format!(
                "{} · {}",
                run.phase.label(),
                if run.effective_tps() > 0.0 {
                    run_speed_label(run)
                } else {
                    format!("{:.0}ms", run.effective_latency_ms())
                }
            );
            let snippet = if !run.prompt_preview.trim().is_empty() {
                truncate_chars(&collapse_whitespace(&run.prompt_preview), 44)
            } else if let Some(ref task) = run.task_type {
                format!("task: {task}")
            } else {
                run.request_id.clone()
            };

            let head_lay = ui.layout_text(&head, &TextStyle::new(11.5).weight(Weight::Semibold));
            let meta_lay =
                ui.layout_text(&meta, &TextStyle::new(10.0).weight(Weight::Medium).mono());
            let snip_lay = ui.layout_text(&snippet, &TextStyle::new(10.5));

            {
                let mut p = ui.painter();
                draw_glass_card_frame(&mut p, resp.rect, 10.0, resp.hovered);
                let dot_c = vec2(resp.rect.min.x + 12.0, resp.rect.min.y + 15.0);
                p.fill(
                    Rect::from_center_size(dot_c, Vec2::splat(6.0)),
                    Corner::Capsule,
                    if run.phase == SwarmPhase::Error {
                        DOT_BAD
                    } else {
                        ph_col.lerp(node_col, 0.35)
                    },
                );
                let head_clip = Rect {
                    min: vec2(resp.rect.min.x + 21.0, resp.rect.min.y + 6.0),
                    max: vec2(
                        (resp.rect.max.x - 14.0 - meta_lay.size.x).max(resp.rect.min.x + 48.0),
                        resp.rect.min.y + 26.0,
                    ),
                }
                .intersect(p.clip);
                if head_clip.is_positive() {
                    let old_clip = p.clip;
                    p.clip = head_clip;
                    p.text(
                        vec2(resp.rect.min.x + 21.0, resp.rect.min.y + 8.0),
                        &head_lay,
                        TEXT_PRIMARY,
                    );
                    p.clip = old_clip;
                }
                p.text(
                    vec2(
                        resp.rect.max.x - 10.0 - meta_lay.size.x,
                        resp.rect.min.y + 9.0,
                    ),
                    &meta_lay,
                    if run.phase == SwarmPhase::Error {
                        DOT_BAD
                    } else {
                        TEXT_SECONDARY
                    },
                );
                let snip_clip = Rect {
                    min: vec2(resp.rect.min.x + 12.0, resp.rect.min.y + 28.0),
                    max: vec2(resp.rect.max.x - 10.0, resp.rect.max.y - 4.0),
                }
                .intersect(p.clip);
                if snip_clip.is_positive() {
                    let old_clip = p.clip;
                    p.clip = snip_clip;
                    p.text(
                        vec2(resp.rect.min.x + 12.0, resp.rect.min.y + 30.0),
                        &snip_lay,
                        TEXT_MUTED,
                    );
                    p.clip = old_clip;
                }
            }

            if resp.clicked() {
                let wire_exists = graph.petals.contains_key(&run.request_id)
                    || graph.pods.values().any(|p| p.primary_run_id == run.request_id);
                if wire_exists {
                    *next_selection = Some(SwarmSelection::Wire(run.request_id.clone()));
                } else if graph.pods.contains_key(&run.endpoint_id) {
                    *next_selection = Some(SwarmSelection::Pod(run.endpoint_id.clone()));
                }
            }
            ui.space(6.0);
        }
    }

    // Saved SQLite Traces (1-click jump straight into Traces Waterfall + Hardware Context)
    if peer.is_none()
        && let Some(ref tl) = live.traces_list
        && !tl.spans.is_empty()
    {
        let (_, parsed_ws) = split_orchestrator_id(&orch.name);
        let ws_filter = orch.workspace.clone().or(parsed_ws);
        let matched_ws: Vec<&LlmSpanSummary> = ws_filter
            .as_deref()
            .map(|ws| {
                let wsl = ws.trim().to_ascii_lowercase();
                if wsl.is_empty() {
                    Vec::new()
                } else {
                    tl.spans
                        .iter()
                        .filter(|sp| {
                            sp.project_name.to_ascii_lowercase().contains(&wsl)
                                || sp.span_name.to_ascii_lowercase().contains(&wsl)
                                || sp.input_preview.to_ascii_lowercase().contains(&wsl)
                        })
                        .collect()
                }
            })
            .unwrap_or_default();

        let (section_lbl, spans_to_show): (String, Vec<&LlmSpanSummary>) = if !matched_ws.is_empty()
        {
            let ws_name = ws_filter.as_deref().unwrap_or("PROJECT");
            (
                format!(
                    "SAVED TRACES · {} ({})",
                    truncate_chars(&ws_name.to_ascii_uppercase(), 14),
                    matched_ws.len()
                ),
                matched_ws,
            )
        } else {
            (
                format!("SAVED TRACES · SQLITE ({})", tl.total.max(tl.spans.len())),
                tl.spans.iter().collect(),
            )
        };

        ui.space(10.0);
        ui.styled_text(
            &section_lbl,
            TextStyle::new(10.0).weight(Weight::Semibold).mono(),
            TEXT_MUTED,
        );
        ui.space(6.0);

        for sp in spans_to_show.into_iter().take(8) {
            let n_col = graph.lookup_node_color(
                &sp.node,
                &sp.model,
                backend_from_provider_str(&sp.provider),
            );
            if draw_saved_trace_card(ui, sp, n_col) {
                *action = SwarmAction::JumpToTrace {
                    trace_id: sp.trace_id.clone(),
                };
            }
            ui.space(6.0);
        }

        if mode == SwarmMode::Live && !showed_replay_cta {
            ui.space(4.0);
            let bw = ui.available_width();
            if swarm_hud_button(ui, "Replay Last 6H", Some(SEMANTIC_TEAL), bw, true, false) {
                *enter_replay_6h = true;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_wire_inspector_body(
    ui: &mut Ui,
    req_id: &str,
    accent: AccentPreset,
    brands: &BrandTextureAtlas,
    graph: &SwarmGraph,
    next_selection: &mut Option<SwarmSelection>,
    copy_payload: &mut Option<String>,
    action: &mut SwarmAction,
) {
    let Some(run) = graph.runs.get(req_id) else {
        ui.styled_text("Route has expired.", TextStyle::new(12.0), TEXT_MUTED);
        return;
    };

    let ph_col = phase_primary_color(run.phase, accent);
    let pod_info = graph.pods.get(&run.endpoint_id);
    let brand = pod_info
        .map(|p| p.brand)
        .unwrap_or_else(|| infer_endpoint_brand(&run.node, &run.model, run.backend, None, None));
    let node_col = pod_info
        .map(|p| p.color)
        .unwrap_or_else(|| graph.lookup_node_color(&run.node, &run.model, run.backend));

    // Visual Breadcrumb with Brand Emblem
    let mut crumb = format!(
        "{}  →  [{}] {}",
        truncate_chars(&run.orchestrator, 14),
        run.node,
        truncate_chars(&run.model, 24)
    );
    if run.is_petal {
        let sub = run
            .agent_name
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or("subagent");
        crumb.push_str(&format!("  →  {sub}"));
    }
    draw_recessed_card(ui, |ui| {
        let row_w = ui.available_width();
        let hdr_r = ui.allocate(vec2(row_w, 20.0));
        let lbl_lay = ui.layout_text(
            "ROUTE BREADCRUMB",
            &TextStyle::new(9.5).weight(Weight::Semibold).mono(),
        );
        let br_lay = ui.layout_text(
            brand.display_label(),
            &TextStyle::new(9.5).weight(Weight::Semibold).mono(),
        );
        let mono_ch: String = run
            .node
            .chars()
            .next()
            .unwrap_or('E')
            .to_ascii_uppercase()
            .to_string();
        let mono_lay = (brand == EndpointBrand::Generic)
            .then(|| ui.layout_text(&mono_ch, &TextStyle::new(9.0).weight(Weight::Bold)));
        let wire_brand_tex = brands.image_for(&run.node, &run.model, None, Some(run.backend));
        {
            let mut p = ui.painter();
            let emb_c = vec2(hdr_r.min.x + 9.0, hdr_r.center().y);
            draw_brand_emblem(
                &mut p,
                emb_c,
                8.5,
                brand,
                wire_brand_tex,
                node_col,
                mono_lay.as_ref(),
            );
            p.text(
                vec2(hdr_r.min.x + 24.0, hdr_r.center().y - lbl_lay.size.y * 0.5),
                &lbl_lay,
                TEXT_MUTED,
            );
            p.text(
                vec2(
                    hdr_r.max.x - br_lay.size.x,
                    hdr_r.center().y - br_lay.size.y * 0.5,
                ),
                &br_lay,
                node_col.lerp(TEXT_PRIMARY, 0.35),
            );
        }
        ui.space(5.0);
        ui.styled_text(
            &crumb,
            TextStyle::new(12.0).weight(Weight::Semibold),
            TEXT_PRIMARY,
        );
        if !run.asked_model.is_empty() && run.asked_model != run.model {
            ui.space(3.0);
            ui.styled_text(
                &format!("Asked: {}", truncate_chars(&run.asked_model, 36)),
                TextStyle::new(10.0).mono(),
                TEXT_MUTED,
            );
        }
        if let Some(ref parent_id) = run.parent_request_id {
            ui.space(2.0);
            ui.styled_text(
                &format!("Parent: {}", truncate_chars(parent_id, 28)),
                TextStyle::new(10.0).mono(),
                SWARM_THINK_INK.alpha(0.85),
            );
        }
    });

    ui.space(8.0);
    ui.horizontal(|ui| {
        ui.spacing = 6.0;
        draw_rfc_pill(ui, run.phase.label(), Some(ph_col), true);
        if let Some(ref tt) = run.task_type {
            draw_rfc_pill(ui, tt, Some(SEMANTIC_PURPLE), false);
        }
        if let Some(att) = run.attempt {
            draw_rfc_pill(ui, &format!("try #{att}"), None, false);
        }
    });

    if let Some(ref reason) = run.route_reason {
        ui.space(8.0);
        draw_recessed_card(ui, |ui| {
            ui.styled_text(
                "ROUTING REASON",
                TextStyle::new(9.5).weight(Weight::Semibold).mono(),
                TEXT_MUTED,
            );
            ui.space(3.0);
            ui.styled_text(reason, TextStyle::new(11.5), SWARM_OUTPUT_INK);
        });
    }

    if presence::is_private_worker(run) {
        draw_private_activity(ui, run);
        return;
    }

    // Live Metrics 2x2 Grid
    ui.space(10.0);
    let ttft_str = run
        .ttft_ms
        .map(|v| format!("{v:.0} ms"))
        .unwrap_or_else(|| "—".to_string());
    let lat_str = format!("{:.0} ms", run.effective_latency_ms());
    let tok_str = format!(
        "{} in · {} out",
        run.prompt_tokens,
        run.effective_completion_tokens()
    );

    ui.grid(2, 8.0, |ui, col| match col {
        0 => draw_inspector_kpi_tile(
            ui,
            "DECODE SPEED",
            &run_speed_label(run),
            if run.effective_tps() > 0.0 {
                DOT_OK
            } else {
                TEXT_SECONDARY
            },
        ),
        _ => draw_inspector_kpi_tile(ui, "TTFT", &ttft_str, SWARM_TOOL_INK),
    });
    ui.space(8.0);
    ui.grid(2, 8.0, |ui, col| match col {
        0 => draw_inspector_kpi_tile(ui, "LATENCY", &lat_str, TEXT_PRIMARY),
        _ => draw_inspector_kpi_tile(ui, "TOKENS", &tok_str, SWARM_OUTPUT_INK),
    });

    ui.space(10.0);
    draw_recessed_card(ui, |ui| {
        ui.styled_text(
            "TIMING & FLOW BREAKDOWN",
            TextStyle::new(9.5).weight(Weight::Semibold).mono(),
            TEXT_MUTED,
        );
        ui.space(6.0);
        draw_stream_timing(ui, run, node_col);
    });

    if let Some(ref err) = run.error {
        ui.space(10.0);
        draw_tinted_card(ui, DOT_BAD, |ui| {
            ui.styled_text(
                &format!("ERROR (HTTP {})", run.status_code),
                TextStyle::new(10.0).weight(Weight::Bold).mono(),
                DOT_BAD,
            );
            ui.space(3.0);
            ui.styled_text(err, TextStyle::new(11.5).mono(), TEXT_PRIMARY);
        });
    }

    // Dispatched Prompt Card
    ui.space(12.0);
    let full_prompt_for_copy = match &run.system_preview {
        Some(sys) if !sys.is_empty() => {
            format!("[SYSTEM]\n{sys}\n\n[PROMPT]\n{}", run.prompt_preview)
        }
        _ => run.prompt_preview.clone(),
    };
    let is_truncated = run.prompt_preview.len() >= 8100;

    draw_recessed_card(ui, |ui| {
        let row_w = ui.available_width();
        let hdr_r = ui.allocate(vec2(row_w, 24.0));
        ui.row_in_rect("wire_prompt_hdr", hdr_r, |ui| {
            ui.spacing = 0.0;
            ui.styled_text(
                "DISPATCHED PROMPT",
                TextStyle::new(10.0).weight(Weight::Semibold).mono(),
                TEXT_MUTED,
            );
            let curl_w = 72.0;
            let copy_w = 50.0;
            let right_w = curl_w + 5.0 + copy_w;
            let sp = (ui.available_width() - right_w).max(4.0);
            ui.space(sp);
            if swarm_hud_button(ui, "Copy curl", Some(SEMANTIC_TEAL), curl_w, true, false) {
                *copy_payload = Some(build_replay_curl_command(run));
            }
            ui.space(5.0);
            if swarm_hud_button(
                ui,
                "Copy",
                None,
                copy_w,
                !full_prompt_for_copy.is_empty(),
                false,
            ) {
                *copy_payload = Some(full_prompt_for_copy.clone());
            }
        });

        if let Some(ref sys) = run.system_preview
            && !sys.trim().is_empty()
        {
            ui.space(6.0);
            ui.styled_text(
                "SYSTEM",
                TextStyle::new(9.0).weight(Weight::Semibold).mono(),
                SWARM_THINK_INK,
            );
            ui.space(2.0);
            ui.styled_text(
                &truncate_chars(sys.trim(), 900),
                TextStyle::new(11.0).mono(),
                TEXT_SECONDARY,
            );
            ui.space(6.0);
            ui.separator();
        }

        ui.space(6.0);
        if run.prompt_preview.trim().is_empty() {
            ui.styled_text(
                "(Prompt preview unavailable — joined mid-stream)",
                TextStyle::new(11.0),
                TEXT_MUTED,
            );
        } else {
            ui.styled_text(
                &truncate_chars(run.prompt_preview.trim(), 3200),
                TextStyle::new(11.5).mono(),
                SWARM_OUTPUT_INK,
            );
        }

        if is_truncated {
            ui.space(6.0);
            ui.styled_text(
                "Truncated at 8 KiB wire preview limit — open Trace for full payload.",
                TextStyle::new(10.0),
                DOT_WARN,
            );
        }
    });

    ui.space(12.0);
    let btn_w = ((ui.available_width() - 8.0) * 0.5).max(100.0);
    ui.horizontal(|ui| {
        ui.spacing = 8.0;
        let target_label = if run.is_petal {
            "Inspect Subagent"
        } else {
            "Inspect Endpoint"
        };
        if swarm_hud_button(ui, target_label, Some(DOT_OK), btn_w, true, false) {
            if run.is_petal && graph.petals.contains_key(req_id) {
                *next_selection = Some(SwarmSelection::Petal(req_id.to_string()));
            } else if graph.pods.contains_key(&run.endpoint_id) {
                *next_selection = Some(SwarmSelection::Pod(run.endpoint_id.clone()));
            }
        }
        let has_trace = run.trace_id.is_some();
        if swarm_hud_button(
            ui,
            "View in Traces",
            Some(SEMANTIC_BLUE),
            btn_w,
            has_trace,
            has_trace,
        ) && let Some(ref tid) = run.trace_id
        {
            *action = SwarmAction::JumpToTrace {
                trace_id: tid.clone(),
            };
        }
    });
}

pub(super) fn cycle_swarm_selection(
    graph: &SwarmGraph,
    current: Option<&SwarmSelection>,
    reverse: bool,
) -> Option<SwarmSelection> {
    let cores = graph.active_cores();
    let mut order: Vec<SwarmSelection> = Vec::with_capacity(cores.len() + graph.pods.len());
    for (ck, _, _) in cores {
        order.push(SwarmSelection::Core(ck));
    }
    for pod in graph.ordered_pods() {
        order.push(SwarmSelection::Pod(pod.id.clone()));
    }
    if order.len() <= 1 && current == order.first() {
        return None;
    }
    let idx = current
        .and_then(|c| order.iter().position(|o| o == c))
        .unwrap_or(if reverse { 0 } else { order.len() - 1 });
    let next = if reverse {
        (idx + order.len() - 1) % order.len()
    } else {
        (idx + 1) % order.len()
    };
    Some(order[next].clone())
}

pub(super) fn endpoint_inspector_copy_text(run: &SwarmRun, filter: InspectorStreamFilter) -> Option<String> {
    if presence::is_private_worker(run) { return None; }
    let text = match filter {
        InspectorStreamFilter::Prompt => run.prompt_preview.trim().to_owned(),
        InspectorStreamFilter::Thinking => run.thinking_buf.trim().to_string(),
        InspectorStreamFilter::Output => run.output_buf.trim().to_string(),
        InspectorStreamFilter::Split => {
            let th = run.thinking_buf.trim();
            let out = run.output_buf.trim();
            match (th.is_empty(), out.is_empty()) {
                (false, false) => format!("<think>\n{th}\n</think>\n\n{out}"),
                (false, true) => th.to_string(),
                (true, false) => out.to_string(),
                (true, true) => String::new(),
            }
        }
    };
    (!text.is_empty()).then_some(text)
}

fn draw_stream_timing(ui: &mut Ui, run: &SwarmRun, node_col: Color) {
    let total = run.effective_latency_ms().max(0.0);
    let style = TextStyle::new(10.0).mono();
    let Some(first) = run.ttft_ms.filter(|v| v.is_finite() && *v >= 0.0) else {
        ui.styled_text(&format!("TTFT —  ·  Total {total:.0}ms"), style, TEXT_MUTED);
        return;
    };
    let total = total.max(first);
    let width = ui.available_width();
    let bar = ui.allocate(vec2(width, 7.0));
    let before = width * (first / total.max(1.0)) as f32;
    {
        let mut p = ui.painter();
        p.fill(bar, Corner::Capsule, BG_BLACK.alpha(0.76));
        if before > 0.0 {
            p.fill(Rect::from_min_size(bar.min, vec2(before, bar.height())), Corner::Capsule, SEMANTIC_TEAL);
        }
        let after = width - before - 2.0;
        if after > 0.0 {
            p.fill(
                Rect::from_min_size(bar.min + vec2(before + 2.0, 0.0), vec2(after, bar.height())),
                Corner::Capsule,
                node_col.lerp(DOT_OK, 0.35).alpha(0.92),
            );
        }
    }
    ui.space(4.0);
    // The time after the first text can include tool calls and pauses.
    ui.styled_text(&format!("TTFT {first:.0}ms  ·  Total {total:.0}ms"), style, TEXT_MUTED);
}

#[derive(Clone)]
struct StreamReader {
    request: String,
    started_at_ms: i64,
    end: f32,
    /// Keep the reader's place even as the bounded stream drops its oldest bytes.
    paused: Option<Rc<str>>,
}

impl StreamReader {
    fn follow(&mut self, offset: f32, end: f32, text: &str) -> bool {
        let near_tail = offset >= self.end.min(end) - 8.0;
        self.end = end;
        if near_tail {
            self.paused = None;
        } else if self.paused.is_none() {
            self.paused = Some(Rc::from(text));
        }
        near_tail
    }
}

#[test]
fn worker_reader_follows_growth_until_the_reader_scrolls_up() {
    let mut reader = StreamReader {
        request: "worker".into(), started_at_ms: 42, end: 0.0, paused: None,
    };
    assert!(reader.follow(0.0, 250.0, "first"));
    assert!(reader.follow(250.0, 400.0, "second"));
    assert!(!reader.follow(100.0, 400.0, "second"));
    assert!(!reader.follow(100.0, 400.0, "third"));
    assert_eq!(reader.paused.as_deref(), Some("second"));
    assert!(reader.follow(399.0, 400.0, "third"));
    assert!(reader.paused.is_none());
}

fn draw_stream_text(
    ui: &mut Ui, run: &SwarmRun, id: &'static str, text: &str, color: Color, max_height: f32,
) {
    let key = ui.make_id((id, "tail"));
    let mut reader = ui.ctx.try_get::<StreamReader>(key)
        .filter(|r| r.request == run.request_id && r.started_at_ms == run.started_at_ms)
        .unwrap_or_else(|| StreamReader {
            request: run.request_id.clone(), started_at_ms: run.started_at_ms, end: 0.0, paused: None,
        });
    let visible = reader.paused.as_deref().unwrap_or(text);
    let style = TextStyle::new(11.6).mono().wrap((ui.available_width() - 12.0).max(10.0));
    let content = ui.layout_text(visible, &style).size.y;
    let end = (content - max_height).max(0.0);
    if end > 0.0 {
        ScrollArea::new().id(id).height(max_height).fade(6.0, 6.0).show(ui, |ui| {
            ui.styled_text(visible, style, color);
        });
    } else {
        ui.styled_text(visible, style, color);
    }
    let offset = scroll_offset(ui, id).y;
    let paused = reader.paused.is_some();
    if reader.follow(offset, end, text) && (paused || (end - offset).abs() > 0.5) {
        set_scroll_offset(ui, id, vec2(0.0, end));
        ui.ctx.request_repaint();
    }
    ui.ctx.set(key, reader);
}

fn draw_private_activity(ui: &mut Ui, run: &SwarmRun) {
    ui.space(8.0);
    draw_tinted_card(ui, SEMANTIC_TEAL, |ui| {
        let width = ui.available_width();
        ui.styled_text("PRIVATE INFERENCE", TextStyle::new(10.0).mono(), SEMANTIC_TEAL);
        ui.styled_text(&run.orchestrator, TextStyle::new(13.0).weight(Weight::Semibold).wrap(width), TEXT_PRIMARY);
        ui.space(4.0);
        ui.styled_text(&format!("{} · {}", private_status(run), private_elapsed(run)),
            TextStyle::new(12.0).wrap(width), if run.phase == SwarmPhase::Error { DOT_BAD } else { TEXT_PRIMARY });
        ui.space(6.0);
        ui.styled_text("The prompt and response stay private. Chunks count network deliveries, not tokens.",
            TextStyle::new(11.5).wrap(width), TEXT_SECONDARY);
    });
}

fn draw_worker_stream(
    ui: &mut Ui, run: &SwarmRun, stream_filter: InspectorStreamFilter,
    next_stream_filter: &mut Option<InspectorStreamFilter>, copy_payload: &mut Option<String>,
) {
    let prompt = run.prompt_preview.trim();
    let has_text = match stream_filter {
        InspectorStreamFilter::Prompt => !prompt.is_empty(),
        InspectorStreamFilter::Thinking => !run.thinking_buf.trim().is_empty(),
        InspectorStreamFilter::Output => !run.output_buf.trim().is_empty(),
        InspectorStreamFilter::Split => !run.output_buf.trim().is_empty() || !run.thinking_buf.trim().is_empty(),
    };
    ui.space(10.0);
    let filt_w = ui.available_width();
    let compact = filt_w < 308.0;
    let filt_rect = ui.allocate(vec2(filt_w, 28.0));
    ui.row_in_rect("pod_stream_filter_row", filt_rect, |ui| {
        ui.spacing = 4.0;
        for (mode, label, tint, width) in [
            (InspectorStreamFilter::Split, "Split", None, 44.0),
            (InspectorStreamFilter::Prompt, "Prompt", Some(SEMANTIC_TEAL), 68.0),
            (InspectorStreamFilter::Thinking, "Think", Some(SEMANTIC_PURPLE), 58.0),
            (InspectorStreamFilter::Output, "Output", Some(DOT_OK), 66.0),
        ] {
            let dot = if compact { None } else { tint };
            let width = if compact { (filt_w - 12.0) / 4.0 } else { width };
            if swarm_hud_button(ui, label, dot, width, true, stream_filter == mode) {
                *next_stream_filter = Some(mode);
            }
        }
        if !compact {
            ui.space((ui.available_width() - 54.0).max(0.0));
            if swarm_hud_button(ui, "Copy", None, 48.0, has_text, false) {
                *copy_payload = endpoint_inspector_copy_text(run, stream_filter);
            }
        }
    });
    if compact && swarm_hud_button(ui, "Copy", None, filt_w, has_text, false) {
        *copy_payload = endpoint_inspector_copy_text(run, stream_filter);
    }

    let prompt_only = stream_filter == InspectorStreamFilter::Prompt;
    if prompt_only || (stream_filter == InspectorStreamFilter::Split && !prompt.is_empty()) {
        ui.space(8.0);
        draw_tinted_card(ui, SEMANTIC_TEAL, |ui| {
            ui.styled_text("INITIAL PROMPT", TextStyle::new(9.5).weight(Weight::Semibold).mono(), SEMANTIC_TEAL);
            ui.space(4.0);
            let width = (ui.available_width() - 12.0).max(10.0);
            if prompt.is_empty() {
                ui.styled_text("No prompt was shared for this run.", TextStyle::new(11.5).wrap(width), TEXT_MUTED);
            } else if prompt_only {
                // A prompt starts at the top. Streaming panes follow the newest text instead.
                let style = TextStyle::new(12.5).wrap(width);
                let key = ui.make_id("prompt_reader");
                let current = (run.request_id.clone(), run.started_at_ms);
                if ui.ctx.try_get::<(String, i64)>(key).as_ref() != Some(&current) {
                    set_scroll_offset(ui, "worker_prompt", Vec2::ZERO);
                    ui.ctx.set(key, current);
                }
                let height = ui.layout_text(prompt, &style).size.y;
                if height > 340.0 {
                    ScrollArea::new().id("worker_prompt").height(340.0).fade(4.0, 6.0).show(ui, |ui| {
                        ui.styled_text(prompt, style, TEXT_PRIMARY);
                    });
                } else {
                    ui.styled_text(prompt, style, TEXT_PRIMARY);
                }
            } else {
                let preview = truncate_chars(&collapse_whitespace(prompt), (width / 6.5) as usize * 2);
                ui.styled_text(&preview, TextStyle::new(11.5).wrap(width), TEXT_PRIMARY);
            }
        });
    }

    let show_think = matches!(
        stream_filter,
        InspectorStreamFilter::Split | InspectorStreamFilter::Thinking
    );
    let show_out = matches!(
        stream_filter,
        InspectorStreamFilter::Split | InspectorStreamFilter::Output
    );

    if show_out {
        ui.space(8.0);
        draw_recessed_card(ui, |ui| {
            ui.styled_text(
                if run.phase.is_terminal() || !run.streaming { "OUTPUT" } else { "LIVE OUTPUT" },
                TextStyle::new(9.5).weight(Weight::Semibold).mono(),
                DOT_OK,
            );
            ui.space(5.0);
            if run.output_buf.trim().is_empty() {
                ui.styled_text(output_placeholder(run), TextStyle::new(11.5), TEXT_MUTED);
            } else {
                draw_stream_text(ui, run, "worker_output", &run.output_buf, SWARM_OUTPUT_INK, 210.0);
            }
        });
    }
    if show_think && (!run.thinking_buf.is_empty() || stream_filter == InspectorStreamFilter::Thinking) {
        ui.space(8.0);
        draw_tinted_card(ui, SEMANTIC_PURPLE, |ui| {
            ui.styled_text("REASONING", TextStyle::new(9.5).weight(Weight::Semibold).mono(), SWARM_THINK_INK);
            ui.space(5.0);
            if run.thinking_buf.trim().is_empty() {
                ui.styled_text("No reasoning text shared.", TextStyle::new(11.0), TEXT_MUTED);
            } else {
                draw_stream_text(ui, run, "worker_reasoning", &run.thinking_buf,
                    SWARM_THINK_INK.lerp(TEXT_PRIMARY, 0.28), 150.0);
            }
        });
    }
    if stream_filter == InspectorStreamFilter::Split && !run.tool_buf.trim().is_empty() {
        ui.space(8.0);
        draw_tinted_card(ui, SEMANTIC_TEAL, |ui| {
            ui.styled_text("TOOL CALLS", TextStyle::new(9.5).weight(Weight::Semibold).mono(), SWARM_TOOL_INK);
            ui.space(4.0);
            draw_stream_text(ui, run, "worker_tools", &run.tool_buf, SWARM_TOOL_INK, 100.0);
        });
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_endpoint_inspector_body(
    ui: &mut Ui,
    ep_id: &str,
    forced_run_id: Option<&str>,
    accent: AccentPreset,
    brands: &BrandTextureAtlas,
    stream_filter: InspectorStreamFilter,
    graph: &SwarmGraph,
    live: &LiveDataState,
    next_selection: &mut Option<SwarmSelection>,
    pod_run_override: &mut Option<(String, String)>,
    next_stream_filter: &mut Option<InspectorStreamFilter>,
    copy_payload: &mut Option<String>,
    action: &mut SwarmAction,
) {
    let pod = graph.pods.get(ep_id);
    let active_req_id = if let Some(forced) = forced_run_id {
        forced.to_string()
    } else if let Some(p) = pod {
        p.selected_run_override
            .as_ref()
            .filter(|rid| graph.runs.contains_key(*rid))
            .cloned()
            .unwrap_or_else(|| p.primary_run_id.clone())
    } else {
        String::new()
    };

    let Some(run) = graph.runs.get(&active_req_id) else {
        ui.styled_text(
            "No active run on this endpoint.",
            TextStyle::new(12.0),
            TEXT_MUTED,
        );
        return;
    };

    let ph_col = phase_primary_color(run.phase, accent);
    let brand = pod
        .map(|p| p.brand)
        .unwrap_or_else(|| infer_endpoint_brand(&run.node, &run.model, run.backend, None, None));
    let node_col = pod
        .map(|p| p.color)
        .unwrap_or_else(|| graph.lookup_node_color(&run.node, &run.model, run.backend));
    let node_ping = lookup_node_health_summary(&run.node, brand, live.snapshot.as_ref(), live.connected);

    // Header: Brand Medallion + [node] + backend + live status
    ui.horizontal(|ui| {
        ui.spacing = 6.0;
        draw_rfc_pill(ui, &format!("[{}]", run.node), Some(node_col), true);
        draw_rfc_pill(
            ui,
            backend_short_label(run.backend),
            Some(backend_badge_color(run.backend)),
            false,
        );
        draw_rfc_pill(ui, &node_ping.0, Some(node_ping.1), false);
    });

    ui.space(8.0);
    // Model title row with crisp vector Brand Emblem medallion
    {
        let title_w = ui.available_width();
        let title_r = ui.allocate(vec2(title_w, 24.0));
        let title_lay = ui.layout_text(
            &truncate_chars(&run.model, 30),
            &TextStyle::new(15.0).weight(Weight::Bold),
        );
        let mono_ch: String = run
            .node
            .chars()
            .next()
            .unwrap_or('E')
            .to_ascii_uppercase()
            .to_string();
        let mono_lay = (brand == EndpointBrand::Generic)
            .then(|| ui.layout_text(&mono_ch, &TextStyle::new(10.0).weight(Weight::Bold)));
        let ep_brand_tex = brands.image_for(&run.node, &run.model, None, Some(run.backend));
        let mut p = ui.painter();
        let emb_c = vec2(title_r.min.x + 11.0, title_r.center().y);
        draw_brand_emblem(
            &mut p,
            emb_c,
            10.5,
            brand,
            ep_brand_tex,
            node_col,
            mono_lay.as_ref(),
        );
        p.text(
            vec2(
                title_r.min.x + 28.0,
                title_r.center().y - title_lay.size.y * 0.5,
            ),
            &title_lay,
            TEXT_PRIMARY,
        );
    }

    if let Some(ref ag) = run.agent_name {
        ui.space(2.0);
        ui.styled_text(
            &format!("Agent: {ag}"),
            TextStyle::new(11.0).mono(),
            node_col.lerp(TEXT_PRIMARY, 0.35),
        );
    }

    if presence::is_private_worker(run) {
        draw_private_activity(ui, run);
    } else {
        draw_worker_stream(ui, run, stream_filter, next_stream_filter, copy_payload);
    }

    // Live Local GPU Thermal / Power / VRAM Card when inspecting a local GPU pod
    if let Some(snap) = live.snapshot.as_ref()
        && is_local_gpu_node(&run.node, snap)
    {
        ui.space(8.0);
        let hw = &snap.hardware;
        let hr = &snap.headroom;
        let temp_txt = hw
            .gpu_temp_c
            .map(|t| format!("{t:.0}°C"))
            .unwrap_or_else(|| "—".to_string());
        let pwr_txt = hw
            .gpu_power_w
            .map(|w| format!("{w:.0}W"))
            .unwrap_or_else(|| "—".to_string());
        let busy_txt = hw
            .gpu_busy_pct
            .map(|b| format!("{b:.0}%"))
            .unwrap_or_else(|| "—".to_string());
        let (v_used, v_tot) = local_gpu_memory_gb(snap);
        let mem_txt = if v_tot > 0.0 {
            format!("{v_used:.1}/{v_tot:.0}G")
        } else {
            "—".to_string()
        };
        let hot = hw.gpu_temp_c.is_some_and(|t| t >= 85.0)
            || (hr.total_gpu_pool_gb > 0.0
                && (hr.total_gpu_pool_gb - hr.available_gpu_pool_gb) / hr.total_gpu_pool_gb
                    >= 0.90);

        let card_tint = if hot { DOT_WARN } else { node_col };
        draw_tinted_card(ui, card_tint, |ui| {
            ui.styled_text(
                if hot {
                    "LOCAL GPU TELEMETRY · THERMAL/MEM HIGH"
                } else {
                    "LOCAL GPU TELEMETRY"
                },
                TextStyle::new(9.0).weight(Weight::Semibold).mono(),
                if hot { DOT_WARN } else { TEXT_MUTED },
            );
            ui.space(4.0);
            let line = format!("Temp {temp_txt}  ·  Power {pwr_txt}  ·  GPU {busy_txt}  ·  Mem {mem_txt}");
            ui.styled_text(
                &line,
                TextStyle::new(10.8).weight(Weight::Semibold).mono(),
                if hot { DOT_WARN } else { SWARM_OUTPUT_INK },
            );
        });
    }

    if presence::is_private_worker(run) { return; }

    // Combined Endpoint Speed Banner, Live Waveform & 2-Column Concurrent Thread Selector
    if let Some(p) = pod.filter(|_| forced_run_id.is_none()) {
        let (active_threads, combined_tps, _) = graph.pod_endpoint_stats(p);
        let has_wave = p.tps_history.len() >= 2 && p.tps_history.iter().any(|&v| v > 0.5);
        if p.run_ids.len() > 1 || active_threads > 1 || has_wave {
            ui.space(8.0);
            let banner_txt = if p.run_ids.len() > 1 || active_threads > 1 {
                format!(
                    "{} active thread{} · {} combined",
                    active_threads,
                    if active_threads == 1 { "" } else { "s" },
                    format_compact_tps(combined_tps)
                )
            } else {
                run_speed_label(run)
            };
            let title_lbl = if p.run_ids.len() > 1 || active_threads > 1 {
                "COMBINED ENDPOINT THROUGHPUT"
            } else {
                "ENDPOINT THROUGHPUT"
            };
            let peak_tps = p.tps_history.iter().copied().fold(0.0_f32, f32::max);
            draw_tinted_card(ui, node_col, |ui| {
                let hdr_w = ui.available_width();
                let hdr_r = ui.allocate(vec2(hdr_w, 13.0));
                let t_lay = ui.layout_text(
                    title_lbl,
                    &TextStyle::new(9.0).weight(Weight::Semibold).mono(),
                );
                let pk_lay = (peak_tps > 1.0).then(|| {
                    ui.layout_text(
                        &format!("Peak {}", format_compact_tps(peak_tps as f64)),
                        &TextStyle::new(9.0).weight(Weight::Semibold).mono(),
                    )
                });
                {
                    let mut painter = ui.painter();
                    painter.text(hdr_r.min, &t_lay, TEXT_MUTED);
                    if let Some(ref pl) = pk_lay {
                        painter.text(
                            vec2(hdr_r.max.x - pl.size.x, hdr_r.min.y),
                            pl,
                            node_col.lerp(TEXT_PRIMARY, 0.35),
                        );
                    }
                }
                ui.space(3.0);
                ui.styled_text(
                    &banner_txt,
                    TextStyle::new(12.5).weight(Weight::Bold).mono(),
                    node_col.lerp(TEXT_PRIMARY, 0.30),
                );
                if has_wave {
                    ui.space(6.0);
                    let w = ui.available_width();
                    let wr = ui.allocate(vec2(w, 28.0));
                    let mut painter = ui.painter();
                    painter.fill(wr, 5.5, BG_BLACK.alpha(0.56));
                    painter.stroke(wr, 5.5, 1.0, node_col.alpha(0.24));
                    draw_tps_sparkline(
                        &mut painter,
                        wr.shrink2(vec2(5.0, 3.5)),
                        &p.tps_history,
                        node_col,
                        active_threads > 0,
                    );
                }
            });
        }

        if p.run_ids.len() > 1 && forced_run_id.is_none() {
            ui.space(8.0);
            ui.styled_text(
                "CONCURRENT THREADS ON ENDPOINT",
                TextStyle::new(9.5).weight(Weight::Semibold).mono(),
                TEXT_MUTED,
            );
            ui.space(5.0);
            let thread_ids: Vec<&String> = p.run_ids.iter().take(6).collect();
            for chunk in thread_ids.chunks(2) {
                let row_idx_base = p
                    .run_ids
                    .iter()
                    .position(|id| id == chunk[0])
                    .unwrap_or(0);
                ui.grid(2, 6.0, |ui, col| {
                    if let Some(&rid) = chunk.get(col) {
                        let num = row_idx_base + col + 1;
                        let name = graph
                            .runs
                            .get(rid)
                            .and_then(|r| r.agent_name.as_deref())
                            .filter(|s| !s.is_empty())
                            .map(|s| short_agent_badge(s, 12))
                            .unwrap_or_else(|| "worker".to_string());
                        let lbl = format!("#{num} {name}");
                        let is_cur = *rid == active_req_id;
                        let r_dot = graph
                            .runs
                            .get(rid)
                            .map(|r| phase_primary_color(r.phase, accent));
                        let pw = ui.available_width();
                        if swarm_hud_button(ui, &lbl, r_dot, pw, true, is_cur) {
                            *pod_run_override = Some((ep_id.to_string(), rid.clone()));
                        }
                    }
                });
                ui.space(6.0);
            }
        }
    }

    ui.space(8.0);
    ui.grid(2, 8.0, |ui, col| match col {
        0 => draw_inspector_kpi_tile(
            ui,
            "THREAD PHASE & SPEED",
            &format!(
                "{} · {}",
                run.phase.label(),
                run_speed_label(run)
            ),
            ph_col,
        ),
        _ => draw_inspector_kpi_tile(
            ui,
            "TOKENS (OUT / THK)",
            &format!(
                "{} / {}",
                run.effective_completion_tokens(),
                run.reasoning_tokens
            ),
            SWARM_OUTPUT_INK,
        ),
    });

    if run.phase == SwarmPhase::Error {
        ui.space(8.0);
        draw_tinted_card(ui, DOT_BAD, |ui| {
            let hdr = if run.status_code > 0 {
                format!("ERROR DIAGNOSTIC · HTTP {}", run.status_code)
            } else {
                "ERROR DIAGNOSTIC".to_string()
            };
            ui.styled_text(
                &hdr,
                TextStyle::new(9.5).weight(Weight::Semibold).mono(),
                DOT_BAD.lerp(TEXT_PRIMARY, 0.25),
            );
            ui.space(4.0);
            ui.styled_text(
                run.error
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("Upstream request failed."),
                TextStyle::new(11.2).mono(),
                TEXT_PRIMARY,
            );
        });
    }

    ui.space(8.0);
    {
        draw_recessed_card(ui, |ui| {
            let lineage = if let Some(ref parent_id) = run.parent_request_id {
                format!(
                    "{} → {} → {}",
                    truncate_chars(&run.orchestrator, 14),
                    truncate_chars(parent_id, 14),
                    truncate_chars(&run.model, 18)
                )
            } else {
                format!(
                    "{} → [{}] {}",
                    truncate_chars(&run.orchestrator, 14),
                    run.node,
                    truncate_chars(&run.model, 18)
                )
            };
            ui.styled_text(
                &lineage,
                TextStyle::new(9.8).weight(Weight::Semibold).mono(),
                TEXT_SECONDARY,
            );
            ui.space(5.0);
            draw_stream_timing(ui, run, node_col);
        });
    }

    // Real-World Coding Reliability & Speed Benchmark Scorecard for this Endpoint's Model
    if let Some((eval_opt, bench_opt)) =
        match_model_eval_and_bench(run, &live.coding_evals, &live.benchmarks)
    {
        ui.space(8.0);
        draw_endpoint_reliability_scorecard(ui, eval_opt, bench_opt, node_col);
    }

    // Saved SQLite Traces on this Endpoint (1-click jump straight into Traces Waterfall)
    if let Some(ref tl) = live.traces_list
        && !tl.spans.is_empty()
    {
        let model_tail = normalize_model_tail(&run.model);
        let mut endpoint_spans: Vec<&LlmSpanSummary> = tl
            .spans
            .iter()
            .filter(|sp| {
                let sp_tail = normalize_model_tail(&sp.model);
                let node_match = sp.node.eq_ignore_ascii_case(&run.node);
                let model_match = !model_tail.is_empty()
                    && (sp_tail == model_tail
                        || (model_tail.len() >= 5 && sp_tail.contains(&model_tail))
                        || (sp_tail.len() >= 5 && model_tail.contains(&sp_tail)));
                node_match || model_match
            })
            .collect();
        endpoint_spans.sort_by(|a, b| {
            let a_exact = a.node.eq_ignore_ascii_case(&run.node)
                && normalize_model_tail(&a.model) == model_tail;
            let b_exact = b.node.eq_ignore_ascii_case(&run.node)
                && normalize_model_tail(&b.model) == model_tail;
            b_exact
                .cmp(&a_exact)
                .then_with(|| b.started_at_ms.cmp(&a.started_at_ms))
        });

        if !endpoint_spans.is_empty() {
            ui.space(10.0);
            ui.styled_text(
                &format!("SAVED TRACES ON ENDPOINT ({})", endpoint_spans.len()),
                TextStyle::new(9.5).weight(Weight::Semibold).mono(),
                TEXT_MUTED,
            );
            ui.space(6.0);
            for sp in endpoint_spans.into_iter().take(5) {
                if draw_saved_trace_card(ui, sp, node_col) {
                    *action = SwarmAction::JumpToTrace {
                        trace_id: sp.trace_id.clone(),
                    };
                }
                ui.space(6.0);
            }
        }
    }

    ui.space(10.0);
    let full_w = ui.available_width();
    let half_w = ((full_w - 6.0) * 0.5).max(80.0);
    ui.horizontal(|ui| {
        ui.spacing = 6.0;
        if swarm_hud_button(ui, "Inspect Wire", Some(SEMANTIC_TEAL), half_w, true, false) {
            *next_selection = Some(SwarmSelection::Wire(run.request_id.clone()));
        }
        let has_trace = run.trace_id.is_some();
        if swarm_hud_button(
            ui,
            "View in Traces",
            Some(SEMANTIC_BLUE),
            half_w,
            has_trace,
            has_trace,
        ) && let Some(ref tid) = run.trace_id
        {
            *action = SwarmAction::JumpToTrace {
                trace_id: tid.clone(),
            };
        }
    });
}

pub(super) fn draw_spark_inspector_body(
    ui: &mut Ui,
    spark_id: &str,
    graph: &SwarmGraph,
    next_selection: &mut Option<SwarmSelection>,
    copy_payload: &mut Option<String>,
) {
    let Some(sp) = graph.sparks.get(spark_id) else {
        ui.styled_text("Spark has faded out.", TextStyle::new(12.0), TEXT_MUTED);
        return;
    };

    let col = graph.spark_color(&sp.anchor, sp.kind);
    ui.styled_text(
        &sp.label,
        TextStyle::new(17.0).weight(Weight::Bold),
        TEXT_PRIMARY,
    );
    ui.space(6.0);

    let cores = graph.active_cores();
    let anchor_desc = match &sp.anchor {
        SparkAnchor::Core(ck) => cores
            .iter()
            .find(|(k, _, _)| k == ck)
            .map(|(_, _, st)| st.name.clone())
            .unwrap_or_else(|| graph.orchestrator.name.clone()),
        SparkAnchor::Pod(ep_id) => graph
            .pods
            .get(ep_id)
            .map(|p| format!("[{}] {}", p.node, p.model))
            .unwrap_or_else(|| ep_id.clone()),
        SparkAnchor::Petal(rid) => graph
            .petals
            .get(rid)
            .map(|pt| format!("Subagent {}", pt.badge_label))
            .unwrap_or_else(|| rid.clone()),
    };

    ui.horizontal(|ui| {
        ui.spacing = 6.0;
        draw_rfc_pill(ui, sp.kind.status_label(), Some(col), true);
        if sp.ts_ms > 0 {
            draw_rfc_pill(ui, &format_hh_mm_ss(sp.ts_ms), None, false);
        }
    });

    ui.space(10.0);
    draw_recessed_card(ui, |ui| {
        ui.styled_text(
            "ANCHOR NODE",
            TextStyle::new(9.5).weight(Weight::Semibold).mono(),
            TEXT_MUTED,
        );
        ui.space(3.0);
        ui.styled_text(
            &anchor_desc,
            TextStyle::new(12.0).weight(Weight::Semibold),
            TEXT_PRIMARY,
        );
    });

    ui.space(10.0);
    draw_tinted_card(ui, col, |ui| {
        ui.styled_text(
            "COMMAND & VERIFY DETAIL",
            TextStyle::new(9.5).weight(Weight::Semibold).mono(),
            col.lerp(TEXT_PRIMARY, 0.30),
        );
        ui.space(5.0);
        ui.styled_text(
            if sp.detail.trim().is_empty() {
                sp.label.as_str()
            } else {
                sp.detail.as_str()
            },
            TextStyle::new(11.5).mono(),
            SWARM_OUTPUT_INK,
        );
    });

    ui.space(12.0);
    let full_w = ui.available_width();
    let copy_w = 88.0;
    let anchor_w = (full_w - copy_w - 6.0).max(100.0);
    let detail_text = if sp.detail.trim().is_empty() {
        sp.label.clone()
    } else {
        sp.detail.clone()
    };
    ui.horizontal(|ui| {
        ui.spacing = 6.0;
        if swarm_hud_button(ui, "Inspect Anchor Node", Some(col), anchor_w, true, false) {
            *next_selection = Some(match &sp.anchor {
                SparkAnchor::Core(ck) => SwarmSelection::Core(ck.clone()),
                SparkAnchor::Pod(ep) => SwarmSelection::Pod(ep.clone()),
                SparkAnchor::Petal(rid) => SwarmSelection::Petal(rid.clone()),
            });
        }
        if swarm_hud_button(ui, "Copy Detail", None, copy_w, true, false) {
            *copy_payload = Some(detail_text.clone());
        }
    });
}

// ---------------------------------------------------------------------------
// Custom Vector Brand Emblems (`draw_brand_emblem`)
// ---------------------------------------------------------------------------

pub(super) fn draw_brand_emblem(
    p: &mut Painter<'_>,
    center: Vec2,
    radius: f32,
    brand: EndpointBrand,
    texture: Option<ImageId>,
    color: Color,
    monogram: Option<&Rc<TextLayout>>,
) {
    if let Some(img) = texture {
        draw_brand_texture_medallion(p, center, radius, img, color);
        return;
    }
    let r = radius.max(5.0);
    let med_rect = Rect::from_center_size(center, Vec2::splat(r * 2.0));
    p.fill(med_rect, Corner::Capsule, BG_BLACK.lerp(color, 0.18).alpha(0.88));
    p.stroke(med_rect, Corner::Capsule, 1.0, color.alpha(0.76));

    let fg = color.lerp(Color::WHITE, 0.28);
    let stroke = (r * 0.17).clamp(1.0, 2.0);

    match brand {
        EndpointBrand::Antigravity => {
            // Sharp twin upward prism chevrons + apex dot
            let apex = center + vec2(0.0, -r * 0.56);
            let bl = center + vec2(-r * 0.50, r * 0.40);
            let br = center + vec2(r * 0.50, r * 0.40);
            p.line(bl, apex, stroke * 1.15, fg);
            p.line(apex, br, stroke * 1.15, fg);
            let mid = center + vec2(0.0, -r * 0.08);
            p.line(center + vec2(-r * 0.28, r * 0.42), mid, stroke * 0.9, color);
            p.line(mid, center + vec2(r * 0.28, r * 0.42), stroke * 0.9, color);
            p.fill(
                Rect::from_center_size(apex, Vec2::splat((r * 0.24).max(1.8))),
                Corner::Capsule,
                Color::WHITE,
            );
        }
        EndpointBrand::Nous => {
            // Golden orbital ring + radiant center nucleus
            p.arc(center, r * 0.52, stroke, 0.25, PI * 1.55, fg, color);
            p.arc(center, r * 0.30, stroke * 0.9, PI * 0.9, PI * 1.3, color, fg);
            p.fill(
                Rect::from_center_size(center, Vec2::splat((r * 0.28).max(2.0))),
                Corner::Capsule,
                Color::WHITE,
            );
        }
        EndpointBrand::OpenRouter => {
            // Forked routing branches splitting from origin to twin endpoints
            let left = center + vec2(-r * 0.50, 0.0);
            let top_r = center + vec2(r * 0.44, -r * 0.36);
            let bot_r = center + vec2(r * 0.44, r * 0.36);
            p.line(left, top_r, stroke * 1.05, fg);
            p.line(left, bot_r, stroke * 1.05, color);
            for pt in [left, top_r, bot_r] {
                p.fill(
                    Rect::from_center_size(pt, Vec2::splat((r * 0.24).max(1.8))),
                    Corner::Capsule,
                    Color::WHITE,
                );
            }
        }
        EndpointBrand::Kimi => {
            // Crescent moon arc + crisp star dot
            p.arc(center, r * 0.50, stroke * 1.15, 0.65, 4.35, fg, color);
            let star = center + vec2(r * 0.34, -r * 0.30);
            p.fill(
                Rect::from_center_size(star, Vec2::splat((r * 0.28).max(2.0))),
                Corner::Capsule,
                Color::WHITE,
            );
        }
        EndpointBrand::Anthropic => {
            // 8-ray geometric starburst
            let d1 = r * 0.54;
            let d2 = r * 0.42;
            p.line(center - vec2(d1, 0.0), center + vec2(d1, 0.0), stroke, fg);
            p.line(center - vec2(0.0, d1), center + vec2(0.0, d1), stroke, fg);
            p.line(center - vec2(d2, d2), center + vec2(d2, d2), stroke * 0.9, fg);
            p.line(center + vec2(-d2, d2), center + vec2(d2, -d2), stroke * 0.9, fg);
            p.fill(
                Rect::from_center_size(center, Vec2::splat((r * 0.24).max(1.8))),
                Corner::Capsule,
                Color::WHITE,
            );
        }
        EndpointBrand::Gemini => {
            // 4-point diamond star + bright center flare
            let tip = r * 0.58;
            let shoulder = r * 0.18;
            let pts = [
                center + vec2(0.0, -tip),
                center + vec2(shoulder, -shoulder),
                center + vec2(tip, 0.0),
                center + vec2(shoulder, shoulder),
                center + vec2(0.0, tip),
                center + vec2(-shoulder, shoulder),
                center + vec2(-tip, 0.0),
                center + vec2(-shoulder, -shoulder),
            ];
            for i in 0..pts.len() {
                p.line(pts[i], pts[(i + 1) % pts.len()], stroke * 0.95, fg);
            }
            p.fill(
                Rect::from_center_size(center, Vec2::splat((r * 0.30).max(2.0))),
                Corner::Capsule,
                Color::WHITE,
            );
        }
        EndpointBrand::OpenAi => {
            // Hexagonal geometric ring + inner knot
            let hr = r * 0.54;
            let mut hex = [Vec2::ZERO; 6];
            for (i, slot) in hex.iter_mut().enumerate() {
                let ang = -FRAC_PI_2 + i as f32 * (TAU / 6.0);
                *slot = center + vec2(ang.cos() * hr, ang.sin() * hr);
            }
            for i in 0..6 {
                p.line(hex[i], hex[(i + 1) % 6], stroke, fg);
            }
            for i in 0..3 {
                p.line(hex[i * 2], hex[(i * 2 + 2) % 6], stroke * 0.72, color.alpha(0.85));
            }
        }
        EndpointBrand::Copilot => {
            // Sleek twin-wing visor mark
            let lens_w = r * 0.48;
            let lens_h = r * 0.36;
            let l_rect = Rect::from_center_size(center + vec2(-r * 0.27, 0.0), vec2(lens_w, lens_h));
            let r_rect = Rect::from_center_size(center + vec2(r * 0.27, 0.0), vec2(lens_w, lens_h));
            p.stroke(l_rect, Corner::Capsule, stroke, fg);
            p.stroke(r_rect, Corner::Capsule, stroke, fg);
            p.line(
                center + vec2(-r * 0.06, -r * 0.08),
                center + vec2(r * 0.06, -r * 0.08),
                stroke,
                Color::WHITE,
            );
        }
        EndpointBrand::DeepSeek => {
            // Twin ocean-wave arcs
            p.arc(center + vec2(0.0, r * 0.10), r * 0.46, stroke, PI * 1.12, PI * 0.76, fg, color);
            p.arc(center + vec2(0.0, r * 0.36), r * 0.36, stroke, PI * 1.15, PI * 0.70, color, fg);
        }
        EndpointBrand::Xai => {
            // Sharp diagonal slash + counter-tick
            let d = r * 0.48;
            p.line(
                center + vec2(-d, d),
                center + vec2(d, -d),
                stroke * 1.35,
                Color::WHITE,
            );
            p.line(
                center + vec2(-d * 0.65, -d * 0.65),
                center + vec2(-d * 0.12, -d * 0.12),
                stroke,
                fg,
            );
            p.line(
                center + vec2(d * 0.12, d * 0.12),
                center + vec2(d * 0.65, d * 0.65),
                stroke,
                fg,
            );
        }
        EndpointBrand::Mistral => {
            // 3 crisp stepped bars
            let bh = (r * 0.20).max(1.5);
            let bw = r * 0.76;
            for (row, (x_off, w_mul)) in [(-0.18, 0.78), (0.0, 0.96), (0.18, 0.78)]
                .into_iter()
                .enumerate()
            {
                let y = center.y + (row as f32 - 1.0) * (bh * 1.65);
                let rect_b = Rect::from_center_size(
                    vec2(center.x + x_off * r * 0.45, y),
                    vec2(bw * w_mul, bh),
                );
                p.fill(rect_b, Corner::Radius(1.2), if row == 1 { Color::WHITE } else { fg });
            }
        }
        EndpointBrand::LocalGpu => {
            // Sleek chip square with subtle pins
            let body = Rect::from_center_size(center, Vec2::splat(r * 0.86));
            p.stroke(body, Corner::Radius(r * 0.18), stroke, fg);
            p.fill(
                Rect::from_center_size(center, Vec2::splat(r * 0.38)),
                Corner::Radius(r * 0.08),
                color.lerp(Color::WHITE, 0.35),
            );
            let pin_in = r * 0.44;
            let pin_out = r * 0.68;
            for off in [-r * 0.18, r * 0.18] {
                p.line(center + vec2(off, -pin_in), center + vec2(off, -pin_out), stroke * 0.8, fg);
                p.line(center + vec2(off, pin_in), center + vec2(off, pin_out), stroke * 0.8, fg);
                p.line(center + vec2(-pin_in, off), center + vec2(-pin_out, off), stroke * 0.8, fg);
                p.line(center + vec2(pin_in, off), center + vec2(pin_out, off), stroke * 0.8, fg);
            }
        }
        EndpointBrand::CloudTunnel => {
            // Subtle dual uplink arcs + base node dot
            let base = center + vec2(0.0, r * 0.34);
            p.arc(base, r * 0.36, stroke, PI * 1.18, PI * 0.64, fg, fg);
            p.arc(base, r * 0.62, stroke * 0.9, PI * 1.22, PI * 0.56, color, color);
            p.fill(
                Rect::from_center_size(base, Vec2::splat((r * 0.24).max(1.8))),
                Corner::Capsule,
                Color::WHITE,
            );
        }
        EndpointBrand::Generic | EndpointBrand::Model(_) => {
            if let Some(lay) = monogram {
                p.text_centered(med_rect, lay, fg, 1.0);
            } else {
                p.fill(
                    Rect::from_center_size(center, Vec2::splat(r * 0.45)),
                    Corner::Capsule,
                    fg,
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Reusable Glass & HUD Primitives
// ---------------------------------------------------------------------------

pub(super) fn draw_live_replay_toggle(
    ui: &mut Ui,
    current: SwarmMode,
    accent: AccentPreset,
) -> Option<SwarmMode> {
    let w = 128.0;
    let h = 28.0;
    let container = ui.allocate(vec2(w, h));
    let pad = 3.0;
    let half_w = (w - pad * 2.0 - 2.0) * 0.5;
    let live_rect = rect(container.min.x + pad, container.min.y + pad, half_w, h - pad * 2.0);
    let replay_rect = rect(
        live_rect.max.x + 2.0,
        container.min.y + pad,
        half_w,
        h - pad * 2.0,
    );

    let live_resp = ui.interact(ui.make_id("swarm_toggle_live"), live_rect, Sense::Click);
    let replay_resp = ui.interact(ui.make_id("swarm_toggle_replay"), replay_rect, Sense::Click);
    if live_resp.hovered || replay_resp.hovered {
        ui.ctx.cursor = Cursor::Pointer;
    }

    let live_active = current == SwarmMode::Live;
    let live_lay = ui.layout_text(
        "Live",
        &TextStyle::new(11.5).weight(if live_active {
            Weight::Semibold
        } else {
            Weight::Medium
        }),
    );
    let replay_lay = ui.layout_text(
        "Replay",
        &TextStyle::new(11.5).weight(if !live_active {
            Weight::Semibold
        } else {
            Weight::Medium
        }),
    );

    let mut p = ui.painter();
    p.fill(container, 8.0, BG_BLACK);
    p.stroke(container, 8.0, 1.0, BORDER);

    let active_fill = if accent.is_monochrome() {
        BG_ACTIVE
    } else {
        BG_ACTIVE.lerp(accent.accent_color(), 0.16)
    };
    let active_stroke = if accent.is_monochrome() {
        BORDER_STRONG
    } else {
        accent.accent_color().alpha(0.65)
    };

    if live_active {
        p.fill(live_rect, 6.0, active_fill);
        p.stroke(live_rect, 6.0, 1.0, active_stroke);
        if replay_resp.hovered {
            p.fill(replay_rect, 6.0, Color::white(0.06));
        }
    } else {
        p.fill(replay_rect, 6.0, active_fill);
        p.stroke(replay_rect, 6.0, 1.0, active_stroke);
        if live_resp.hovered {
            p.fill(live_rect, 6.0, Color::white(0.06));
        }
    }

    p.text_centered(
        live_rect,
        &live_lay,
        if live_active || live_resp.hovered {
            TEXT_PRIMARY
        } else {
            TEXT_SECONDARY
        },
        1.0,
    );
    p.text_centered(
        replay_rect,
        &replay_lay,
        if !live_active || replay_resp.hovered {
            TEXT_PRIMARY
        } else {
            TEXT_SECONDARY
        },
        1.0,
    );

    if live_resp.clicked() && current != SwarmMode::Live {
        Some(SwarmMode::Live)
    } else if replay_resp.clicked() && current != SwarmMode::Replay {
        Some(SwarmMode::Replay)
    } else {
        None
    }
}

pub(super) fn swarm_compact_pill_btn(
    ui: &mut Ui,
    label: &str,
    width: f32,
    active: bool,
    dot: Option<Color>,
) -> bool {
    let resp = ui.allocate_response(vec2(width, 24.0), Sense::Click);
    if resp.hovered {
        ui.ctx.cursor = Cursor::Pointer;
    }
    let st = TextStyle::new(10.5)
        .weight(if active { Weight::Semibold } else { Weight::Medium })
        .mono();
    let lay = ui.layout_text(label, &st);
    let mut p = ui.painter();
    let bg = if active {
        BG_ACTIVE
    } else if resp.hovered {
        BG_ELEVATED
    } else {
        BG_BLACK.alpha(0.72)
    };
    let border = if active || resp.hovered {
        BORDER_STRONG
    } else {
        BORDER
    };
    p.fill(resp.rect, Corner::Capsule, bg);
    p.stroke(resp.rect, Corner::Capsule, 1.0, border);
    let dot_w = if dot.is_some() { 9.0 } else { 0.0 };
    let mut tx = resp.rect.center().x - (dot_w + lay.size.x) * 0.5;
    let cy = resp.rect.center().y;
    if let Some(dc) = dot {
        p.fill(
            Rect::from_center_size(vec2(tx + 3.0, cy), Vec2::splat(5.0)),
            Corner::Capsule,
            dc,
        );
        tx += 9.0;
    }
    p.text(
        vec2(tx, cy - lay.size.y * 0.5),
        &lay,
        if active || resp.hovered {
            TEXT_PRIMARY
        } else {
            TEXT_SECONDARY
        },
    );
    resp.clicked()
}

pub(super) fn swarm_play_pause_btn(ui: &mut Ui, playing: bool) -> bool {
    let resp = ui.allocate_response(vec2(26.0, 24.0), Sense::Click);
    if resp.hovered {
        ui.ctx.cursor = Cursor::Pointer;
    }
    let mut p = ui.painter();
    p.fill(
        resp.rect,
        Corner::Capsule,
        if resp.hovered { BG_ACTIVE } else { BG_ELEVATED },
    );
    p.stroke(
        resp.rect,
        Corner::Capsule,
        1.0,
        if resp.hovered { BORDER_STRONG } else { BORDER },
    );
    p.icon(
        resp.rect.center(),
        11.0,
        if playing { Icon::Pause } else { Icon::Play },
        TEXT_PRIMARY,
    );
    resp.clicked()
}

pub(super) fn swarm_hud_button(
    ui: &mut Ui,
    label: &str,
    dot: Option<Color>,
    width: f32,
    enabled: bool,
    primary: bool,
) -> bool {
    let sense = if enabled { Sense::Click } else { Sense::Hover };
    let resp = ui.allocate_response(vec2(width, 28.0), sense);
    if enabled && resp.hovered {
        ui.ctx.cursor = Cursor::Pointer;
    }
    let hov = if enabled {
        ui.ctx
            .animate_bool(resp.id.with("hov"), resp.hovered, Tuning::SNAP)
    } else {
        0.0
    };
    let st = TextStyle::new(11.0).weight(if primary {
        Weight::Semibold
    } else {
        Weight::Medium
    });
    let lay = ui.layout_text(label, &st);
    let dot_w = if dot.is_some() { 10.0 } else { 0.0 };
    let total_cw = dot_w + lay.size.x;
    let start_x = resp.rect.center().x - total_cw * 0.5;
    let cy = resp.rect.center().y;

    let bg = if !enabled {
        BG_SURFACE
    } else if primary {
        BG_ACTIVE
    } else {
        BG_ELEVATED.lerp(BG_ACTIVE, hov)
    };
    let border = if !enabled {
        BORDER_SUBTLE
    } else if primary || hov > 0.3 {
        BORDER_STRONG
    } else {
        BORDER
    };
    let fg = if !enabled {
        TEXT_MUTED.alpha(0.55)
    } else if primary || hov > 0.3 {
        TEXT_PRIMARY
    } else {
        TEXT_SECONDARY
    };

    let mut p = ui.painter();
    p.fill(resp.rect, 6.0, bg);
    p.stroke(resp.rect, 6.0, 1.0, border);
    let mut tx = start_x;
    if let Some(dc) = dot {
        let dot_col = if enabled { dc } else { dc.alpha(0.4) };
        p.fill(
            Rect::from_center_size(vec2(tx + 3.0, cy), Vec2::splat(5.5)),
            Corner::Capsule,
            dot_col,
        );
        tx += 10.0;
    }
    p.text(vec2(tx, cy - lay.size.y * 0.5), &lay, fg);
    enabled && resp.clicked()
}

pub(super) fn swarm_icon_close_button(ui: &mut Ui) -> bool {
    let resp = ui.allocate_response(vec2(28.0, 28.0), Sense::Click);
    if resp.hovered {
        ui.ctx.cursor = Cursor::Pointer;
    }
    let mut p = ui.painter();
    let bg = if resp.hovered { BG_ACTIVE } else { BG_ELEVATED };
    p.fill(resp.rect, 6.0, bg);
    p.stroke(
        resp.rect,
        6.0,
        1.0,
        if resp.hovered { BORDER_STRONG } else { BORDER },
    );
    p.icon(
        resp.rect.center(),
        12.0,
        Icon::Close,
        if resp.hovered { TEXT_PRIMARY } else { TEXT_SECONDARY },
    );
    resp.clicked()
}

pub(super) fn draw_inspector_kpi_tile(ui: &mut Ui, label: &str, value: &str, value_color: Color) {
    let w = ui.available_width();
    let r = ui.allocate(vec2(w, 48.0));
    let l_lay = ui.layout_text(label, &TextStyle::new(9.0).weight(Weight::Semibold).mono());
    let v_lay = ui.layout_text(value, &TextStyle::new(13.0).weight(Weight::Bold).mono());

    let mut p = ui.painter();
    draw_glass_card_frame(&mut p, r, 10.0, false);
    let lx = r.min.x + 10.0;
    p.text(vec2(lx, r.min.y + 8.0), &l_lay, TEXT_MUTED);
    p.text(vec2(lx, r.min.y + 24.0), &v_lay, value_color);
}

pub(super) fn draw_recessed_card(ui: &mut Ui, f: impl FnOnce(&mut Ui)) {
    let id = ui.next_id();
    let w = ui.available_width();
    let prev_h = ui.ctx.try_get::<f32>(id.with("h")).unwrap_or(52.0);
    let start = ui.next_pos();
    let bg_rect = Rect::from_min_size(start, vec2(w, prev_h));
    {
        let mut p = ui.painter();
        draw_glass_card_frame(&mut p, bg_rect, 11.0, false);
    }
    ui.padded(vec2(10.0, 9.0), |ui| {
        f(ui);
    });
    let actual_h = (ui.used().max.y - start.y).max(32.0);
    if (actual_h - prev_h).abs() > 0.5 {
        ui.ctx.set(id.with("h"), actual_h);
        ui.ctx.request_repaint();
    }
}

pub(super) fn draw_tinted_card(ui: &mut Ui, tint: Color, f: impl FnOnce(&mut Ui)) {
    let id = ui.next_id();
    let w = ui.available_width();
    let prev_h = ui.ctx.try_get::<f32>(id.with("h")).unwrap_or(52.0);
    let start = ui.next_pos();
    let bg_rect = Rect::from_min_size(start, vec2(w, prev_h));
    {
        let mut m = card_glass_material(false);
        m.tint = Some(BG_SURFACE.lerp(tint, 0.14).alpha(0.78));
        m.rim = 0.48;
        let corner = Corner::Radius(11.0);
        let glass = Glass::new(bg_rect, corner, m).darkness(1.0);
        let mut p = ui.painter();
        p.glass(&glass);
        p.stroke(bg_rect, corner, 1.0, tint.alpha(0.46));
    }
    ui.padded(vec2(10.0, 9.0), |ui| {
        f(ui);
    });
    let actual_h = (ui.used().max.y - start.y).max(32.0);
    if (actual_h - prev_h).abs() > 0.5 {
        ui.ctx.set(id.with("h"), actual_h);
        ui.ctx.request_repaint();
    }
}

pub(super) fn format_usd_saved(usd: f64) -> String {
    if !usd.is_finite() || usd <= 0.0 {
        "$0.00".to_string()
    } else if usd >= 100.0 {
        format!("${usd:.0}")
    } else if usd >= 1.0 {
        format!("${usd:.2}")
    } else {
        format!("${usd:.3}")
    }
}

pub(super) fn normalize_model_tail(raw: &str) -> String {
    let trimmed = raw.trim().to_ascii_lowercase();
    let tail = trimmed.rsplit('/').next().unwrap_or(&trimmed);
    tail.split(':').next().unwrap_or(tail).trim().to_string()
}

pub(super) fn match_model_eval_and_bench<'a>(
    run: &SwarmRun,
    evals: &'a [CodingEvalSummary],
    benchmarks: &'a [BenchmarkRecord],
) -> Option<(Option<&'a CodingEvalSummary>, Option<&'a BenchmarkRecord>)> {
    let model = run.model.trim();
    if model.is_empty() { return None; }
    // Reliability pools model aliases. Hardware speed belongs to one exact endpoint.
    let target = murmur_core::normalize_eval_model_key(model);
    let matched_eval = evals.iter().find(|e| {
        e.runs > 0 && (e.model_id.eq_ignore_ascii_case(&target)
            || e.model_id.eq_ignore_ascii_case(model)
            || e.aliases.iter().any(|alias| alias.eq_ignore_ascii_case(model)))
    });
    let engine = if run.backend == BackendKind::Remote {
        format!("remote:{}", run.node)
    } else { run.backend.to_string() };
    let matched_bench = benchmarks.iter().filter(|b| {
        b.engine.eq_ignore_ascii_case(&engine) && b.model_id.eq_ignore_ascii_case(model)
    }).max_by_key(|b| murmur_core::store::observation_time(&b.last_tested))
      .filter(|b| b.status.eq_ignore_ascii_case("PASSED") && b.decode_tok_s.is_finite() && b.decode_tok_s > 0.0);

    if matched_eval.is_some() || matched_bench.is_some() {
        Some((matched_eval, matched_bench))
    } else {
        None
    }
}

pub(super) fn draw_saved_analytics_card(ui: &mut Ui, analytics: &TraceAnalyticsResponse) {
    let saved_est = analytics
        .cloud_savings
        .iter()
        .find(|s| s.tier_id.eq_ignore_ascii_case("sonnet"))
        .or_else(|| analytics.cloud_savings.iter().find(|s| s.estimated_usd > 0.0));

    draw_tinted_card(ui, SEMANTIC_TEAL, |ui| {
        let hdr_w = ui.available_width();
        let hdr_r = ui.allocate(vec2(hdr_w, 18.0));
        let title_lay = ui.layout_text(
            "24H SAVED ANALYTICS · SQLITE",
            &TextStyle::new(9.0).weight(Weight::Semibold).mono(),
        );
        let saved_str = saved_est
            .filter(|s| s.estimated_usd > 0.0)
            .map(|s| format!("Saved {}", format_usd_saved(s.estimated_usd)));
        let saved_lay = saved_str.as_deref().map(|s| {
            ui.layout_text(s, &TextStyle::new(9.2).weight(Weight::Bold).mono())
        });
        {
            let mut p = ui.painter();
            p.text(
                vec2(hdr_r.min.x, hdr_r.center().y - title_lay.size.y * 0.5),
                &title_lay,
                TEXT_MUTED,
            );
            if let Some(ref sl) = saved_lay {
                let pw = sl.size.x + 12.0;
                let pr = Rect::from_min_size(
                    vec2(hdr_r.max.x - pw, hdr_r.min.y),
                    vec2(pw, 18.0),
                );
                p.fill(pr, Corner::Capsule, BG_BLACK.lerp(DOT_OK, 0.22).alpha(0.88));
                p.stroke(pr, Corner::Capsule, 1.0, DOT_OK.alpha(0.68));
                p.text_centered(pr, sl, DOT_OK.lerp(TEXT_PRIMARY, 0.28), 1.0);
            }
        }

        ui.space(6.0);
        let calls_val = if analytics.error_calls > 0 {
            format!("{} ({}e)", analytics.total_calls, analytics.error_calls)
        } else {
            analytics.total_calls.to_string()
        };
        let ttft_val = if analytics.p50_ttft_ms > 0.0 {
            format!("{:.0}ms", analytics.p50_ttft_ms)
        } else {
            "—".to_string()
        };
        let speed_val = if analytics.avg_decode_tps > 0.0 {
            format_compact_tps(analytics.avg_decode_tps)
        } else {
            "—".to_string()
        };

        let row_w = ui.available_width();
        let metrics_r = ui.allocate(vec2(row_w, 28.0));
        let col_w = (metrics_r.width() / 3.0).max(52.0);
        let cols = [
            ("CALLS", calls_val.as_str(), TEXT_PRIMARY),
            ("P50 TTFT", ttft_val.as_str(), SWARM_TOOL_INK),
            (
                "AVG SPEED",
                speed_val.as_str(),
                if analytics.avg_decode_tps > 0.0 {
                    DOT_OK
                } else {
                    TEXT_SECONDARY
                },
            ),
        ];
        let lbl_st = TextStyle::new(8.2).weight(Weight::Semibold).mono();
        let val_st = TextStyle::new(11.4).weight(Weight::Bold).mono();
        let laid: Vec<_> = cols
            .iter()
            .map(|(l, v, c)| (ui.layout_text(l, &lbl_st), ui.layout_text(v, &val_st), *c))
            .collect();
        {
            let mut p = ui.painter();
            for (idx, (ll, vl, vc)) in laid.iter().enumerate() {
                let x = metrics_r.min.x + idx as f32 * col_w;
                p.text(vec2(x, metrics_r.min.y), ll, TEXT_MUTED);
                p.text(vec2(x, metrics_r.min.y + 13.0), vl, *vc);
            }
        }

        ui.space(4.0);
        let tok_line = format!(
            "{} in · {} out · {} thk · P95 {:.1}s",
            format_compact_count(analytics.prompt_tokens),
            format_compact_count(analytics.completion_tokens),
            format_compact_count(analytics.reasoning_tokens),
            (analytics.p95_latency_ms / 1000.0).max(0.0),
        );
        ui.styled_text(&tok_line, TextStyle::new(9.6).mono(), TEXT_SECONDARY);
    });
}

pub(super) fn draw_endpoint_reliability_scorecard(
    ui: &mut Ui,
    eval_opt: Option<&CodingEvalSummary>,
    bench_opt: Option<&BenchmarkRecord>,
    node_col: Color,
) {
    draw_tinted_card(ui, node_col.lerp(SEMANTIC_BLUE, 0.35), |ui| {
        let hdr_w = ui.available_width();
        let hdr_r = ui.allocate(vec2(hdr_w, 16.0));
        let title_lay = ui.layout_text(
            "RELIABILITY & BENCHMARK",
            &TextStyle::new(9.0).weight(Weight::Semibold).mono(),
        );
        let badge_txt = match (eval_opt, bench_opt) {
            (Some(ev), _) if ev.runs > 0 => format!("{} runs", ev.runs),
            (_, Some(_)) => "BENCHMARKED".to_string(),
            _ => "PROFILE".to_string(),
        };
        let badge_lay = ui.layout_text(
            &badge_txt,
            &TextStyle::new(8.8).weight(Weight::Semibold).mono(),
        );
        {
            let mut p = ui.painter();
            p.text(hdr_r.min, &title_lay, TEXT_MUTED);
            p.text(
                vec2(hdr_r.max.x - badge_lay.size.x, hdr_r.min.y),
                &badge_lay,
                node_col.lerp(TEXT_PRIMARY, 0.35),
            );
        }

        if let Some(ev) = eval_opt {
            if ev.runs > 0 {
                ui.space(5.0);
                let p1 = (ev.attempt_1_pass_rate * 100.0).round();
                let pf = (ev.final_pass_rate * 100.0).round();
                let rel_col = if p1 >= 75.0 {
                    DOT_OK
                } else if p1 >= 50.0 {
                    SEMANTIC_AMBER
                } else {
                    DOT_BAD
                };
                let line = format!(
                    "Pass@1 {p1:.0}%  ·  Final {pf:.0}%  ·  Avg {:.1} tries",
                    ev.avg_attempts.max(1.0)
                );
                ui.styled_text(
                    &line,
                    TextStyle::new(11.0).weight(Weight::Bold).mono(),
                    rel_col,
                );
            }
            if let Some(last) = ev.last_run.as_deref() {
                let at = murmur_core::store::observation_time(last);
                if let Some(at) = at {
                    ui.styled_text(&format!("Model history through {}", at.format("%Y-%m-%d")), TextStyle::new(10.0), TEXT_MUTED);
                }
            }
            if !ev.best_tasks.is_empty() {
                ui.space(4.0);
                ui.styled_text(
                    &format!("Best at: {}", ev.best_tasks.join(", ")),
                    TextStyle::new(10.0).mono(),
                    SWARM_OUTPUT_INK,
                );
            }
        }

        if let Some(b) = bench_opt {
            ui.space(4.0);
            let rate = if b.tags.iter().any(|tag| tag == "CHUNK_RATE") {
                format!("{:.1} chunks/s", b.decode_tok_s)
            } else { format_compact_tps(b.decode_tok_s) };
            let mut parts = vec![format!("Bench {rate}")];
            if b.ttft_ms > 0.0 {
                parts.push(format!("TTFT {:.0}ms", b.ttft_ms));
            }
            if b.tok_per_w > 0.0 && !b.engine.starts_with("remote:")
                && !b.tags.iter().any(|tag| tag == "CHUNK_COUNT")
            {
                parts.push(format!("{:.2} t/W", b.tok_per_w));
            }
            ui.styled_text(&parts.join(" · "), TextStyle::new(10.0).mono(), TEXT_SECONDARY);
            if let Some(at) = murmur_core::store::observation_time(&b.last_tested) {
                ui.styled_text(&format!("{} · {}", b.engine, at.format("%Y-%m-%d")), TextStyle::new(10.0), TEXT_MUTED);
            }
        }
    });
}

/// Clickable Liquid Glass Saved Trace row card (returns `true` when clicked to open Traces tab).
pub(super) fn draw_saved_trace_card(ui: &mut Ui, sp: &LlmSpanSummary, node_col: Color) -> bool {
    let w = ui.available_width();
    let row_h = 56.0;
    let resp = ui.allocate_response(vec2(w, row_h), Sense::Click);
    if resp.hovered {
        ui.ctx.cursor = Cursor::Pointer;
    }

    let dot_col = if sp.status_ok {
        DOT_OK.lerp(node_col, 0.30)
    } else {
        DOT_BAD
    };
    let head = if sp.span_kind.eq_ignore_ascii_case("TOOL") {
        format!(
            "[{}] TOOL · {}",
            truncate_chars(&sp.node, 10),
            truncate_chars(&sp.span_name, 18)
        )
    } else if sp.span_kind.eq_ignore_ascii_case("AGENT")
        || sp.span_kind.eq_ignore_ascii_case("CHAIN")
    {
        format!(
            "[{}] AGENT · {}",
            truncate_chars(&sp.node, 10),
            truncate_chars(&sp.span_name, 16)
        )
    } else {
        format!(
            "[{}] {}",
            truncate_chars(&sp.node, 10),
            truncate_chars(&sp.model, 22)
        )
    };
    let clock = format_hh_mm_ss(sp.started_at_ms);
    let short_clock = clock.get(..5).unwrap_or(&clock);
    let metric = if !sp.status_ok {
        match sp.status_code {
            Some(c) => format!("ERR {c}"),
            None => "ERR".to_string(),
        }
    } else if let Some(tps) = sp.decode_tps.filter(|&v| v >= 1.0) {
        format_compact_tps(tps)
    } else {
        format!("{:.1}s", (sp.latency_ms / 1000.0).max(0.0))
    };
    let meta = format!("{short_clock} · {metric}");
    let tok_str = if sp.total_tokens > 0 {
        format!("{}t", format_compact_count(sp.total_tokens))
    } else if sp.completion_tokens > 0 {
        format!("{}t", format_compact_count(sp.completion_tokens))
    } else {
        String::new()
    };
    let raw_snip = if !sp.input_preview.trim().is_empty() {
        collapse_whitespace(&sp.input_preview)
    } else if !sp.output_preview.trim().is_empty() {
        collapse_whitespace(&sp.output_preview)
    } else {
        sp.span_name.clone()
    };
    let snippet = truncate_chars(&raw_snip, 52);

    let head_lay = ui.layout_text(&head, &TextStyle::new(11.2).weight(Weight::Semibold));
    let meta_lay = ui.layout_text(&meta, &TextStyle::new(9.6).weight(Weight::Medium).mono());
    let snip_lay = ui.layout_text(&snippet, &TextStyle::new(10.2));
    let tok_lay = (!tok_str.is_empty())
        .then(|| ui.layout_text(&tok_str, &TextStyle::new(9.4).weight(Weight::Medium).mono()));

    {
        let mut p = ui.painter();
        draw_glass_card_frame(&mut p, resp.rect, 10.0, resp.hovered);
        if resp.hovered {
            p.stroke(resp.rect, 10.0, 1.0, node_col.alpha(0.55));
        }

        let dot_c = vec2(resp.rect.min.x + 12.0, resp.rect.min.y + 15.0);
        p.fill(
            Rect::from_center_size(dot_c, Vec2::splat(6.0)),
            Corner::Capsule,
            dot_col,
        );

        let head_max_x = (resp.rect.max.x - 14.0 - meta_lay.size.x).max(resp.rect.min.x + 48.0);
        let head_clip = Rect {
            min: vec2(resp.rect.min.x + 21.0, resp.rect.min.y + 6.0),
            max: vec2(head_max_x, resp.rect.min.y + 26.0),
        }
        .intersect(p.clip);
        if head_clip.is_positive() {
            let old = p.clip;
            p.clip = head_clip;
            p.text(
                vec2(resp.rect.min.x + 21.0, resp.rect.min.y + 8.0),
                &head_lay,
                TEXT_PRIMARY,
            );
            p.clip = old;
        }
        p.text(
            vec2(
                resp.rect.max.x - 10.0 - meta_lay.size.x,
                resp.rect.min.y + 9.0,
            ),
            &meta_lay,
            if sp.status_ok { TEXT_SECONDARY } else { DOT_BAD },
        );

        let tok_w = tok_lay.as_ref().map(|t| t.size.x + 8.0).unwrap_or(0.0);
        let snip_max_x = (resp.rect.max.x - 10.0 - tok_w).max(resp.rect.min.x + 40.0);
        let snip_clip = Rect {
            min: vec2(resp.rect.min.x + 12.0, resp.rect.min.y + 29.0),
            max: vec2(snip_max_x, resp.rect.max.y - 4.0),
        }
        .intersect(p.clip);
        if snip_clip.is_positive() {
            let old = p.clip;
            p.clip = snip_clip;
            p.text(
                vec2(resp.rect.min.x + 12.0, resp.rect.min.y + 31.0),
                &snip_lay,
                if resp.hovered { TEXT_SECONDARY } else { TEXT_MUTED },
            );
            p.clip = old;
        }
        if let Some(ref tl) = tok_lay {
            p.text(
                vec2(
                    resp.rect.max.x - 10.0 - tl.size.x,
                    resp.rect.min.y + 32.0,
                ),
                tl,
                if resp.hovered {
                    SEMANTIC_TEAL
                } else {
                    TEXT_MUTED
                },
            );
        }
    }

    resp.clicked()
}

/// Honest, data-driven circular gauge anchored cleanly at 12 o'clock (`-FRAC_PI_2`) — zero fake spinning!
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_tps_phase_arc(
    p: &mut Painter<'_>,
    center: Vec2,
    radius: f32,
    width: f32,
    phase: SwarmPhase,
    tps: f64,
    elapsed_s: f32,
    think_ratio: f32,
    cooldown_remaining: f32,
    color: Color,
    center_text: Option<&Rc<TextLayout>>,
) {
    p.arc(
        center,
        radius,
        width,
        0.0,
        TAU,
        Color::white(0.09),
        Color::white(0.09),
    );

    match phase {
        SwarmPhase::Prompting => {
            let fill = (elapsed_s / 5.0).clamp(0.08, 0.96);
            p.arc(
                center,
                radius,
                width,
                -FRAC_PI_2,
                fill * TAU,
                color.lerp(Color::WHITE, 0.25),
                color,
            );
        }
        SwarmPhase::Thinking | SwarmPhase::Streaming | SwarmPhase::ToolCalling => {
            let total_frac = (tps as f32 / 180.0).clamp(0.10, 1.0);
            let total_sweep = total_frac * TAU;
            let tr = think_ratio.clamp(0.0, 1.0);
            let think_sweep = total_sweep * tr;
            let out_sweep = total_sweep - think_sweep;

            if think_sweep > 0.04 {
                p.arc(
                    center,
                    radius,
                    width,
                    -FRAC_PI_2,
                    think_sweep,
                    SEMANTIC_PURPLE.lerp(Color::WHITE, 0.18),
                    SEMANTIC_PURPLE,
                );
            }
            if out_sweep > 0.04 {
                let start = -FRAC_PI_2 + think_sweep;
                p.arc(
                    center,
                    radius,
                    width,
                    start,
                    out_sweep,
                    color.lerp(Color::WHITE, 0.18),
                    color,
                );
            }
        }
        SwarmPhase::Done => {
            let rem = cooldown_remaining.clamp(0.0, 1.0);
            if rem > 0.01 {
                p.arc(
                    center,
                    radius,
                    width,
                    -FRAC_PI_2,
                    rem * TAU,
                    DOT_OK.alpha(0.75),
                    color.lerp(DOT_OK, 0.55).alpha(0.72),
                );
            }
        }
        SwarmPhase::Error => {
            p.arc(
                center,
                radius,
                width,
                -FRAC_PI_2,
                TAU,
                DOT_BAD.alpha(0.92),
                DOT_BAD.alpha(0.92),
            );
        }
    }

    if let Some(lay) = center_text {
        p.text(
            vec2(center.x - lay.size.x * 0.5, center.y - lay.size.y * 0.5),
            lay,
            TEXT_PRIMARY,
        );
    } else if !phase.is_terminal() {
        p.fill(
            Rect::from_center_size(center, Vec2::splat((radius * 0.34).max(2.2))),
            Corner::Capsule,
            color,
        );
    }
}

// ---------------------------------------------------------------------------
// Brand Inference, Telemetry, Replay Conversion & Geometry Helpers
// ---------------------------------------------------------------------------


fn draw_task_orb_inspector_body(
    ui: &mut Ui,
    task_id: &str,
    graph: &SwarmGraph,
    live: &LiveDataState,
    next_selection: &mut Option<SwarmSelection>,
    action: &mut SwarmAction,
) {
    let Some(orb) = graph.task_orbs.get(task_id) else {
        ui.styled_text(
            "Task orb dissolved or stopped.",
            TextStyle::new(12.0),
            TEXT_MUTED,
        );
        return;
    };
    let task = &orb.task;
    let now_ms = chrono::Utc::now().timestamp_millis();

    let (state_label, state_col) = match task.state {
        TaskOrbState::Armed => ("ARMED", TEXT_SECONDARY),
        TaskOrbState::Waiting => ("WAITING", TEXT_SECONDARY),
        TaskOrbState::Running => ("RUNNING", SEMANTIC_TEAL),
        TaskOrbState::Paused => ("PAUSED", SEMANTIC_AMBER),
        TaskOrbState::Done => ("DONE", DOT_OK),
        TaskOrbState::Failed => ("FAILED", DOT_BAD),
        TaskOrbState::Killed => ("KILLED", DOT_IDLE),
    };

    ui.styled_text(
        &task.name,
        TextStyle::new(16.0).weight(Weight::Semibold),
        TEXT_PRIMARY,
    );
    ui.space(6.0);
    draw_rfc_pill(ui, state_label, Some(state_col), true);
    ui.space(10.0);

    // Originating anchor link
    let anchor_label = match &orb.anchor {
        TaskOrbAnchor::Core(k) => format!("Core: {k}"),
        TaskOrbAnchor::Pod(id) => format!("Pod: {id}"),
        TaskOrbAnchor::Petal(id) => format!("Subagent: {id}"),
    };
    if swarm_hud_button(ui, &anchor_label, None, ui.available_width().min(220.0), false, false) {
        *next_selection = Some(match &orb.anchor {
            TaskOrbAnchor::Core(k) => SwarmSelection::Core(k.clone()),
            TaskOrbAnchor::Pod(id) => SwarmSelection::Pod(id.clone()),
            TaskOrbAnchor::Petal(id) => SwarmSelection::Petal(id.clone()),
        });
    }
    ui.space(10.0);

    let countdown = task
        .next_run_at_ms
        .map(|ms| format_countdown(ms, now_ms))
        .unwrap_or_else(|| "—".to_string());
    ui.styled_text(
        &format!(
            "Cadence: {}   ·   Next: {}   ·   Runs: {}",
            task.cadence_label(),
            countdown,
            task.run_count
        ),
        TextStyle::new(11.5).mono(),
        TEXT_SECONDARY,
    );
    ui.space(4.0);
    ui.styled_text(
        &format!(
            "Trigger: {}   ·   Action: {}",
            task.trigger_kind.as_str(),
            task.action_kind.as_str()
        ),
        TextStyle::new(11.5).mono(),
        TEXT_MUTED,
    );
    ui.space(10.0);

    let preview = task
        .command
        .as_deref()
        .or(task.check_cmd.as_deref())
        .or(task.prompt.as_deref())
        .or(task.target_file.as_deref())
        .unwrap_or("");
    if !preview.trim().is_empty() {
        ui.styled_text(
            "TASK PAYLOAD",
            TextStyle::new(10.0).weight(Weight::Semibold).mono(),
            TEXT_MUTED,
        );
        ui.space(4.0);
        ui.styled_text(
            &truncate_chars(preview.trim(), 280),
            TextStyle::new(11.5).mono(),
            TEXT_PRIMARY,
        );
        ui.space(10.0);
    }

    if !task.last_output.trim().is_empty() {
        ui.styled_text(
            "LAST OUTPUT",
            TextStyle::new(10.0).weight(Weight::Semibold).mono(),
            TEXT_MUTED,
        );
        ui.space(4.0);
        ui.styled_text(
            &truncate_chars(task.last_output.trim(), 400),
            TextStyle::new(11.0).mono(),
            TEXT_SECONDARY,
        );
        ui.space(10.0);
    }

    if task.is_external {
        ui.styled_text(
            "Managed by the originating model — stays tethered until stopped.",
            TextStyle::new(11.5),
            TEXT_SECONDARY,
        );
        ui.space(8.0);
        if swarm_hud_button(ui, "Dismiss", Some(DOT_BAD), 110.0, false, false) {
            *action = SwarmAction::TaskAction {
                task_id: task.id.clone(),
                action: "kill".to_string(),
            };
        }
    } else {
        if swarm_hud_button(ui, "Run Now", Some(SEMANTIC_TEAL), 92.0, true, false) {
            *action = SwarmAction::TaskAction {
                task_id: task.id.clone(),
                action: "run_now".to_string(),
            };
        }
        ui.space(6.0);
        let is_paused = task.state == TaskOrbState::Paused;
        let toggle_lbl = if is_paused { "Resume" } else { "Pause" };
        let toggle_act = if is_paused { "resume" } else { "pause" };
        if swarm_hud_button(ui, toggle_lbl, Some(SEMANTIC_AMBER), 92.0, false, false) {
            *action = SwarmAction::TaskAction {
                task_id: task.id.clone(),
                action: toggle_act.to_string(),
            };
        }
        ui.space(6.0);
        if swarm_hud_button(ui, "Stop / Kill", Some(DOT_BAD), 100.0, false, false) {
            *action = SwarmAction::TaskAction {
                task_id: task.id.clone(),
                action: "kill".to_string(),
            };
        }
        if live.tasks_global_paused {
            ui.space(10.0);
            if swarm_hud_button(ui, "Resume All Tasks", Some(DOT_OK), 140.0, true, false) {
                *action = SwarmAction::SetTasksGlobalPaused(false);
            }
        }
    }
}
