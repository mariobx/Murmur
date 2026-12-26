#![forbid(unsafe_code)]

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::{DateTime, Local, Utc};
use murmur_core::{
    LlmSpanRecord, LlmSpanSummary, TraceAnalyticsResponse, TraceBreakdownRow, TraceDetailResponse,
    TraceFilter, TraceHardwareContext, default_cloud_price_tiers, estimate_cloud_cost_usd,
};
use rust_glass::context::Cursor;
use rust_glass::prelude::*;
use serde_json::Value as JsonValue;

use crate::client::{ClientCommand, LiveDataState};
use crate::theme::{
    BG_ACTIVE, BG_CODE, BG_ELEVATED, BG_SURFACE, BORDER, BORDER_STRONG, BORDER_SUBTLE, DOT_BAD,
    DOT_IDLE, DOT_OK, DOT_WARN, SEMANTIC_AMBER, SEMANTIC_BLUE, SEMANTIC_PURPLE, SEMANTIC_TEAL,
    TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, draw_glass_card_frame, draw_rfc_pill,
    draw_rfc_pill_at, format_tps, truncate_chars,
};

const WINDOW_LABELS: [&str; 4] = ["1H", "24H", "7D", "ALL"];
const WINDOW_VALUES: [&str; 4] = ["1h", "24h", "7d", "all"];
const VIEW_LABELS: [&str; 2] = ["Inspector", "Rollup"];
const STATUS_LABELS: [&str; 3] = ["All", "OK", "Errors"];
const INSPECTOR_TABS: [&str; 5] = ["Messages", "Reasoning", "Tools", "Attributes", "Hardware"];
const PAGE_SIZE: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TraceSortCol {
    #[default]
    Timestamp,
    Latency,
    Ttft,
    Tps,
    Tokens,
}

#[derive(Debug, Clone)]
pub struct TracesTabState {
    pub window_idx: usize,
    pub tier_idx: usize,
    pub view_mode_idx: usize,
    pub node_filter_idx: usize,
    pub model_filter_idx: usize,
    pub project_filter_idx: usize,
    pub status_filter_idx: usize,
    pub search_query: String,
    pub sort_col: TraceSortCol,
    pub sort_asc: bool,
    pub page_offset: usize,
    pub selected_trace_id: Option<String>,
    pub selected_span_id: Option<String>,
    pub inspector_tab_idx: usize,
    last_dispatched_filter: TraceFilter,
    last_dispatched_window: String,
}

impl Default for TracesTabState {
    fn default() -> Self {
        Self {
            window_idx: 1, // 24h default
            tier_idx: 2,   // Sonnet ($3/$15) default comparison tier
            view_mode_idx: 0,
            node_filter_idx: 0,
            model_filter_idx: 0,
            project_filter_idx: 0,
            status_filter_idx: 0,
            search_query: String::new(),
            sort_col: TraceSortCol::Timestamp,
            sort_asc: false,
            page_offset: 0,
            selected_trace_id: None,
            selected_span_id: None,
            inspector_tab_idx: 0,
            last_dispatched_filter: TraceFilter::default(),
            last_dispatched_window: "24h".to_string(),
        }
    }
}

pub fn show_traces_tab(
    ui: &mut Ui,
    state: &mut TracesTabState,
    live: &LiveDataState,
    pending_cmds: &mut Vec<ClientCommand>,
) {
    let tiers = default_cloud_price_tiers();
    state.window_idx = state.window_idx.min(WINDOW_LABELS.len() - 1);
    state.tier_idx = state.tier_idx.min(tiers.len().saturating_sub(1));
    state.view_mode_idx = state.view_mode_idx.min(VIEW_LABELS.len() - 1);
    state.status_filter_idx = state.status_filter_idx.min(STATUS_LABELS.len() - 1);
    state.inspector_tab_idx = state.inspector_tab_idx.min(INSPECTOR_TABS.len() - 1);

    let active_tier = &tiers[state.tier_idx];
    let analytics = live.trace_analytics.as_ref();
    let traces_list = live.traces_list.as_ref();

    // Build facet dropdown options.
    let mut node_opts: Vec<String> = vec!["All Nodes".to_string()];
    let mut model_opts: Vec<String> = vec!["All Models".to_string()];
    let mut project_opts: Vec<String> = vec!["All Projects".to_string()];
    if let Some(list) = traces_list {
        for n in &list.facets.nodes {
            if !node_opts.iter().any(|x| x.eq_ignore_ascii_case(n)) {
                node_opts.push(n.clone());
            }
        }
        for m in &list.facets.models {
            if !model_opts.iter().any(|x| x.eq_ignore_ascii_case(m)) {
                model_opts.push(m.clone());
            }
        }
        for p in &list.facets.projects {
            if !project_opts.iter().any(|x| x.eq_ignore_ascii_case(p)) {
                project_opts.push(p.clone());
            }
        }
    }
    if state.node_filter_idx >= node_opts.len() {
        state.node_filter_idx = 0;
    }
    if state.model_filter_idx >= model_opts.len() {
        state.model_filter_idx = 0;
    }
    if state.project_filter_idx >= project_opts.len() {
        state.project_filter_idx = 0;
    }

    let current_filter = TraceFilter {
        node: (state.node_filter_idx > 0).then(|| node_opts[state.node_filter_idx].clone()),
        model: (state.model_filter_idx > 0).then(|| model_opts[state.model_filter_idx].clone()),
        project: (state.project_filter_idx > 0)
            .then(|| project_opts[state.project_filter_idx].clone()),
        status: match state.status_filter_idx {
            1 => Some("ok".to_string()),
            2 => Some("err".to_string()),
            _ => None,
        },
        q: {
            let trimmed = state.search_query.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        },
        since_ms: None,
        min_latency_ms: None,
        limit: Some(100),
        offset: Some(0),
    };

    // 1. Top Telemetry & Cloud Spend Savings Card
    rfc_card(ui, |ui| {
        let tier_labels: Vec<&str> = tiers.iter().map(|t| t.label.as_str()).collect();
        let wide_hdr = ui.available_width() >= 1040.0;
        if wide_hdr {
            ui.horizontal(|ui| {
                ui.styled_text(
                    "LLM Traces & Analytics",
                    TextStyle::new(13.5).weight(Weight::Semibold),
                    TEXT_PRIMARY,
                );
                ui.space(8.0);
                ui.add(Segmented::new(&mut state.window_idx, &WINDOW_LABELS).fit());
                ui.space(6.0);
                ui.add(Segmented::new(&mut state.view_mode_idx, &VIEW_LABELS).fit());
                ui.space(8.0);
                ComboBox::new(&mut state.tier_idx, &tier_labels)
                    .width(172.0)
                    .show(ui);
                ui.space(6.0);
                if rfc_action_button(ui, "JSONL", None, 56.0, true, false) {
                    pending_cmds.push(ClientCommand::ExportTraces {
                        filter: current_filter.clone(),
                        format: "jsonl".to_string(),
                    });
                }
                if rfc_action_button(ui, "CSV", None, 48.0, true, false) {
                    pending_cmds.push(ClientCommand::ExportTraces {
                        filter: current_filter.clone(),
                        format: "csv".to_string(),
                    });
                }
                if rfc_action_button(ui, "Prune", Some(DOT_WARN), 64.0, true, false) {
                    pending_cmds.push(ClientCommand::PruneTraces {
                        retention_days: None,
                        max_rows: None,
                    });
                }
            });
        } else {
            ui.horizontal(|ui| {
                ui.styled_text(
                    "LLM Traces & Analytics",
                    TextStyle::new(13.5).weight(Weight::Semibold),
                    TEXT_PRIMARY,
                );
                ui.space(8.0);
                ui.add(Segmented::new(&mut state.window_idx, &WINDOW_LABELS).fit());
                ui.space(6.0);
                ui.add(Segmented::new(&mut state.view_mode_idx, &VIEW_LABELS).fit());
            });
            ui.space(4.0);
            ui.horizontal(|ui| {
                ComboBox::new(&mut state.tier_idx, &tier_labels)
                    .width(172.0)
                    .show(ui);
                ui.space(6.0);
                if rfc_action_button(ui, "JSONL", None, 56.0, true, false) {
                    pending_cmds.push(ClientCommand::ExportTraces {
                        filter: current_filter.clone(),
                        format: "jsonl".to_string(),
                    });
                }
                if rfc_action_button(ui, "CSV", None, 48.0, true, false) {
                    pending_cmds.push(ClientCommand::ExportTraces {
                        filter: current_filter.clone(),
                        format: "csv".to_string(),
                    });
                }
                if rfc_action_button(ui, "Prune", Some(DOT_WARN), 64.0, true, false) {
                    pending_cmds.push(ClientCommand::PruneTraces {
                        retention_days: None,
                        max_rows: None,
                    });
                }
            });
        }

        ui.space(8.0);

        let total_calls = analytics
            .map(|a| a.total_calls)
            .or_else(|| traces_list.map(|l| l.total))
            .unwrap_or(0);
        let err_pct = analytics.map(|a| a.error_rate_pct).unwrap_or(0.0);
        let prompt_tok = analytics.map(|a| a.prompt_tokens).unwrap_or(0);
        let comp_tok = analytics.map(|a| a.completion_tokens).unwrap_or(0);
        let reason_tok = analytics.map(|a| a.reasoning_tokens).unwrap_or(0);
        let total_tok = analytics
            .map(|a| a.total_tokens)
            .unwrap_or_else(|| prompt_tok.saturating_add(comp_tok));
        let p50_lat = analytics.map(|a| a.p50_latency_ms).unwrap_or(0.0);
        let p95_lat = analytics.map(|a| a.p95_latency_ms).unwrap_or(0.0);
        let p50_ttft = analytics.map(|a| a.p50_ttft_ms).unwrap_or(0.0);
        let avg_tps = analytics.map(|a| a.avg_decode_tps).unwrap_or(0.0);
        let saved_usd = analytics
            .and_then(|a| {
                a.cloud_savings
                    .iter()
                    .find(|c| c.tier_id == active_tier.id)
                    .map(|c| c.estimated_usd)
            })
            .unwrap_or_else(|| {
                estimate_cloud_cost_usd(
                    prompt_tok,
                    comp_tok,
                    active_tier.input_per_1m_usd,
                    active_tier.output_per_1m_usd,
                )
            });

        let err_dot = if total_calls == 0 {
            DOT_IDLE
        } else if err_pct <= 0.01 {
            DOT_OK
        } else if err_pct < 10.0 {
            DOT_WARN
        } else {
            DOT_BAD
        };

        let kpi_w = ui.available_width();
        let cols = 7usize;
        let gap = 8.0;
        let cell_w = ((kpi_w - gap * (cols as f32 - 1.0)) / cols as f32).max(108.0);
        let kpi_r = ui.allocate(vec2(kpi_w, 50.0));
        let token_sub = format!(
            "{} in · {} out{}",
            format_compact_tokens(prompt_tok),
            format_compact_tokens(comp_tok),
            if reason_tok > 0 {
                format!(" · {} rsn", format_compact_tokens(reason_tok))
            } else {
                String::new()
            }
        );

        let cards: [(&str, String, String, Color, bool); 7] = [
            (
                "CALLS",
                total_calls.to_string(),
                format!("window {}", WINDOW_LABELS[state.window_idx]),
                if total_calls > 0 { DOT_OK } else { DOT_IDLE },
                false,
            ),
            (
                "TOTAL TOKENS",
                format_compact_tokens(total_tok),
                token_sub,
                SEMANTIC_TEAL,
                false,
            ),
            (
                "ERROR RATE",
                format!("{err_pct:.1}%"),
                format!("{} err", analytics.map(|a| a.error_calls).unwrap_or(0)),
                err_dot,
                false,
            ),
            (
                "P50 / P95 LAT",
                format_duration_ms(p50_lat),
                format!("P95 {}", format_duration_ms(p95_lat)),
                TEXT_SECONDARY,
                false,
            ),
            (
                "P50 TTFT",
                if p50_ttft > 0.0 {
                    format!("{p50_ttft:.0} ms")
                } else {
                    "—".to_string()
                },
                "first token".to_string(),
                TEXT_SECONDARY,
                false,
            ),
            (
                "AVG DECODE",
                format_tps(avg_tps),
                "mean stream".to_string(),
                if avg_tps > 0.0 { DOT_OK } else { DOT_IDLE },
                false,
            ),
            (
                "CLOUD SAVED",
                format_usd(saved_usd),
                truncate_chars(&active_tier.label, 20),
                DOT_OK,
                true,
            ),
        ];

        let sub_max_chars = ((cell_w - 20.0) / 6.2).max(12.0) as usize;
        let lbl_st = TextStyle::new(9.5).weight(Weight::Semibold).mono();
        let val_st = TextStyle::new(14.0).weight(Weight::Bold).mono();
        let sub_st = TextStyle::new(9.5).mono();
        let layouts: Vec<_> = cards
            .iter()
            .map(|(l, v, s, _, _)| {
                (
                    ui.layout_text(l, &lbl_st),
                    ui.layout_text(v, &val_st),
                    ui.layout_text(&truncate_chars(s, sub_max_chars), &sub_st),
                )
            })
            .collect();

        let mut p = ui.painter();
        for (i, ((_, _, _, dot, highlight), (l_lay, v_lay, s_lay))) in
            cards.iter().zip(layouts.iter()).enumerate()
        {
            let x = kpi_r.min.x + (i as f32) * (cell_w + gap);
            let r = Rect::from_min_size(vec2(x, kpi_r.min.y), vec2(cell_w, 50.0));
            p.fill(r, 8.0, if *highlight { BG_ACTIVE } else { BG_ELEVATED });
            p.stroke(
                r,
                8.0,
                1.0,
                if *highlight {
                    DOT_OK.alpha(0.42)
                } else {
                    BORDER_SUBTLE
                },
            );
            p.fill(
                Rect::from_center_size(vec2(r.min.x + 10.0, r.min.y + 11.0), Vec2::splat(5.5)),
                Corner::Capsule,
                *dot,
            );
            p.text(vec2(r.min.x + 17.0, r.min.y + 6.0), l_lay, TEXT_MUTED);
            p.text(
                vec2(r.min.x + 10.0, r.min.y + 18.0),
                v_lay,
                if *highlight { DOT_OK } else { TEXT_PRIMARY },
            );
            p.text(vec2(r.min.x + 10.0, r.min.y + 35.5), s_lay, TEXT_MUTED);
        }
    });

    // Dispatch window change if needed.
    let desired_window = WINDOW_VALUES[state.window_idx];
    if desired_window != state.last_dispatched_window {
        state.last_dispatched_window = desired_window.to_string();
        pending_cmds.push(ClientCommand::FetchTraceAnalytics(
            desired_window.to_string(),
        ));
    }

    ui.space(6.0);

    if state.view_mode_idx == 1 {
        draw_rollup_subview(ui, analytics, active_tier);
        return;
    }

    // 2. Filter Bar + Sortable Span Table Card
    let mut newly_selected_trace: Option<String> = None;
    rfc_card(ui, |ui| {
        let node_refs: Vec<&str> = node_opts.iter().map(String::as_str).collect();
        let model_refs: Vec<&str> = model_opts.iter().map(String::as_str).collect();
        let proj_refs: Vec<&str> = project_opts.iter().map(String::as_str).collect();

        ui.horizontal(|ui| {
            ComboBox::new(&mut state.node_filter_idx, &node_refs)
                .width(126.0)
                .show(ui);
            ui.space(4.0);
            ComboBox::new(&mut state.model_filter_idx, &model_refs)
                .width(164.0)
                .show(ui);
            ui.space(4.0);
            ComboBox::new(&mut state.project_filter_idx, &proj_refs)
                .width(136.0)
                .show(ui);
            ui.space(4.0);
            ui.add(Segmented::new(&mut state.status_filter_idx, &STATUS_LABELS).fit());
            ui.space(6.0);
            let search_w = ui.available_width().clamp(150.0, 380.0);
            ui.add(
                TextEdit::new(&mut state.search_query)
                    .hint("FTS search prompts, reasoning, output, errors…")
                    .search()
                    .width(search_w),
            );
        });

        ui.space(6.0);

        // Apply local client-side filter too so Demo mode & instant typing feel immediate.
        let raw_spans: &[LlmSpanSummary] = traces_list.map(|l| l.spans.as_slice()).unwrap_or(&[]);
        let q_lower = state.search_query.trim().to_ascii_lowercase();
        let mut filtered: Vec<&LlmSpanSummary> = raw_spans
            .iter()
            .filter(|s| {
                if let Some(ref nf) = current_filter.node
                    && !s.node.eq_ignore_ascii_case(nf)
                {
                    return false;
                }
                if let Some(ref mf) = current_filter.model
                    && !s.model.eq_ignore_ascii_case(mf)
                    && !s.asked_model.eq_ignore_ascii_case(mf)
                {
                    return false;
                }
                if let Some(ref pf) = current_filter.project
                    && !s.project_name.eq_ignore_ascii_case(pf)
                {
                    return false;
                }
                match state.status_filter_idx {
                    1 if !s.status_ok => return false,
                    2 if s.status_ok => return false,
                    _ => {}
                }
                if !q_lower.is_empty() {
                    let hay = format!(
                        "{} {} {} {} {} {}",
                        s.model,
                        s.node,
                        s.project_name,
                        s.input_preview,
                        s.output_preview,
                        s.error_message.as_deref().unwrap_or("")
                    )
                    .to_ascii_lowercase();
                    if !hay.contains(&q_lower) {
                        return false;
                    }
                }
                true
            })
            .collect();

        filtered.sort_by(|a, b| {
            let ord = match state.sort_col {
                TraceSortCol::Timestamp => a.started_at_ms.cmp(&b.started_at_ms),
                TraceSortCol::Latency => cmp_f64(a.latency_ms, b.latency_ms),
                TraceSortCol::Ttft => cmp_f64(a.ttft_ms.unwrap_or(0.0), b.ttft_ms.unwrap_or(0.0)),
                TraceSortCol::Tps => {
                    cmp_f64(a.decode_tps.unwrap_or(0.0), b.decode_tps.unwrap_or(0.0))
                }
                TraceSortCol::Tokens => a.total_tokens.cmp(&b.total_tokens),
            };
            if state.sort_asc { ord } else { ord.reverse() }
        });

        // Auto-select first trace if nothing is selected yet.
        if state.selected_trace_id.is_none()
            && let Some(first) = filtered.first()
        {
            state.selected_trace_id = Some(first.trace_id.clone());
            state.selected_span_id = Some(first.span_id.clone());
            newly_selected_trace = Some(first.trace_id.clone());
        }

        let total_w = ui.available_width();
        let col_time = total_w * 0.11;
        let col_node = total_w * 0.10;
        let col_model = total_w * 0.25;
        let col_lat = total_w * 0.095;
        let col_ttft = total_w * 0.085;
        let col_tps = total_w * 0.095;
        let col_toks = total_w * 0.155;
        let col_status =
            (total_w - col_time - col_node - col_model - col_lat - col_ttft - col_tps - col_toks)
                .max(76.0);

        let hdr_rect = ui.allocate(vec2(total_w, 24.0));
        let cols: [(&str, f32, f32, Option<TraceSortCol>); 8] = [
            ("TIME", 0.0, col_time, Some(TraceSortCol::Timestamp)),
            ("NODE", col_time, col_node, None),
            ("MODEL / PREVIEW", col_time + col_node, col_model, None),
            (
                "LATENCY",
                col_time + col_node + col_model,
                col_lat,
                Some(TraceSortCol::Latency),
            ),
            (
                "TTFT",
                col_time + col_node + col_model + col_lat,
                col_ttft,
                Some(TraceSortCol::Ttft),
            ),
            (
                "TPS",
                col_time + col_node + col_model + col_lat + col_ttft,
                col_tps,
                Some(TraceSortCol::Tps),
            ),
            (
                "IN / OUT TOK",
                col_time + col_node + col_model + col_lat + col_ttft + col_tps,
                col_toks,
                Some(TraceSortCol::Tokens),
            ),
            (
                "STATUS",
                col_time + col_node + col_model + col_lat + col_ttft + col_tps + col_toks,
                col_status,
                None,
            ),
        ];

        for (label, off, w, sort_opt) in cols {
            let r = Rect::from_min_size(vec2(hdr_rect.min.x + off, hdr_rect.min.y), vec2(w, 24.0));
            let active = sort_opt.is_some() && sort_opt == Some(state.sort_col);
            let txt = if active {
                format!("{} {}", label, if state.sort_asc { "▲" } else { "▼" })
            } else {
                label.to_string()
            };
            let mut hovered = false;
            if let Some(kind) = sort_opt {
                let id = ui.make_id(("trace_sort", label));
                let resp = ui.interact(id, r, Sense::Click);
                hovered = resp.hovered;
                if hovered {
                    ui.ctx.cursor = Cursor::Pointer;
                }
                if resp.clicked() {
                    if active {
                        state.sort_asc = !state.sort_asc;
                    } else {
                        state.sort_col = kind;
                        state.sort_asc = false;
                    }
                }
            }
            let st = TextStyle::new(10.0).weight(Weight::Semibold);
            let lay = ui.layout_text(&txt, &st);
            let fg = if active {
                TEXT_PRIMARY
            } else if hovered {
                TEXT_SECONDARY
            } else {
                TEXT_MUTED
            };
            ui.painter()
                .text(vec2(r.min.x, r.center().y - lay.size.y * 0.5), &lay, fg);
        }
        draw_rfc_divider(ui);

        if filtered.is_empty() {
            ui.space(10.0);
            ui.styled_text(
                "No LLM trace spans match the current filters yet. Send a chat completion via :11435 or point PHOENIX_COLLECTOR_ENDPOINT=http://127.0.0.1:11435.",
                TextStyle::new(12.0),
                TEXT_SECONDARY,
            );
            ui.space(4.0);
        } else {
            if state.page_offset >= filtered.len() {
                state.page_offset = 0;
            }
            let end_idx = (state.page_offset + PAGE_SIZE).min(filtered.len());
            let page_rows = &filtered[state.page_offset..end_idx];

            let old_spacing = ui.spacing;
            ui.spacing = 0.0;
            for (idx, span) in page_rows.iter().enumerate() {
                let is_selected = state.selected_span_id.as_deref() == Some(span.span_id.as_str())
                    || (state.selected_span_id.is_none()
                        && state.selected_trace_id.as_deref() == Some(span.trace_id.as_str()));
                let row_h = 40.0;
                let row_rect = ui.allocate(vec2(total_w, row_h));
                let row_id = ui.make_id(("trace_row", idx, span.span_id.as_str()));
                let resp = ui.interact(row_id, row_rect, Sense::Click);
                if resp.hovered {
                    ui.ctx.cursor = Cursor::Pointer;
                }
                if resp.clicked() {
                    let changed_trace =
                        state.selected_trace_id.as_deref() != Some(span.trace_id.as_str());
                    state.selected_trace_id = Some(span.trace_id.clone());
                    state.selected_span_id = Some(span.span_id.clone());
                    if changed_trace {
                        newly_selected_trace = Some(span.trace_id.clone());
                    }
                }
                let hov = ui.ctx.animate_bool(row_id.with("h"), resp.hovered, Tuning::SNAP);

                let mono_st = TextStyle::new(11.0).weight(Weight::Medium).mono();
                let name_st = TextStyle::new(12.0).weight(Weight::Semibold);
                let sub_st = TextStyle::new(9.5).mono();
                let badge_st = TextStyle::new(10.0).weight(Weight::Medium).mono();

                let time_txt = format_short_time(span.started_at_ms);
                let is_remote = !span.node.eq_ignore_ascii_case("local");
                let is_tool = span.span_kind.eq_ignore_ascii_case("TOOL");
                let is_agent = span.span_kind.eq_ignore_ascii_case("AGENT")
                    || span.span_kind.eq_ignore_ascii_case("CHAIN");
                let is_hook_flow = span.source.eq_ignore_ascii_case("hook")
                    && span.prompt_tokens == 0
                    && span.completion_tokens == 0;
                let node_txt = truncate_chars(&span.node, 11);
                let raw_title = if is_tool {
                    format!("TOOL · {}", span.span_name)
                } else if is_agent {
                    if span.model.trim().is_empty()
                        || span.model.eq_ignore_ascii_case(&span.span_name)
                    {
                        format!("AGENT · {}", span.span_name)
                    } else {
                        format!("{} · {}", span.span_name, span.model)
                    }
                } else {
                    span.model.clone()
                };
                let model_txt = truncate_chars(&raw_title, 28);
                let preview = if !span.input_preview.is_empty() {
                    truncate_chars(&span.input_preview, 36)
                } else {
                    truncate_chars(&span.output_preview, 36)
                };
                let lat_txt = format_duration_ms(span.latency_ms);
                let ttft_txt = span
                    .ttft_ms
                    .filter(|&v| v > 0.0)
                    .map(|v| format!("{v:.0} ms"))
                    .unwrap_or_else(|| "—".to_string());
                let tps_txt = span
                    .decode_tps
                    .filter(|&v| v > 0.0)
                    .map(format_tps)
                    .unwrap_or_else(|| "—".to_string());
                let tok_txt = if is_hook_flow {
                    if is_tool {
                        "tool".to_string()
                    } else {
                        "flow".to_string()
                    }
                } else {
                    format!(
                        "{} / {}{}",
                        format_compact_tokens(span.prompt_tokens),
                        format_compact_tokens(span.completion_tokens),
                        if span.reasoning_tokens > 0 {
                            format!(" ({}r)", format_compact_tokens(span.reasoning_tokens))
                        } else {
                            String::new()
                        }
                    )
                };
                let status_txt = if span.status_ok {
                    span.status_code
                        .map(|c| format!("OK {c}"))
                        .unwrap_or_else(|| "OK".to_string())
                } else {
                    span.status_code
                        .map(|c| format!("ERR {c}"))
                        .unwrap_or_else(|| "ERROR".to_string())
                };

                let time_lay = ui.layout_text(&time_txt, &mono_st);
                let node_lay = ui.layout_text(&node_txt, &badge_st);
                let model_lay = ui.layout_text(&model_txt, &name_st);
                let prev_lay = ui.layout_text(&preview, &sub_st);
                let lat_lay = ui.layout_text(&lat_txt, &mono_st);
                let ttft_lay = ui.layout_text(&ttft_txt, &mono_st);
                let tps_lay = ui.layout_text(&tps_txt, &mono_st);
                let tok_lay = ui.layout_text(&tok_txt, &mono_st);
                let st_lay = ui.layout_text(&status_txt, &badge_st);

                {
                    let mut p = ui.painter();
                    if is_selected {
                        p.fill(row_rect.expand2(vec2(6.0, -1.0)), 6.0, BG_ACTIVE);
                        p.stroke(
                            row_rect.expand2(vec2(6.0, -1.0)),
                            6.0,
                            1.0,
                            SEMANTIC_TEAL.alpha(0.45),
                        );
                    } else if hov > 0.01 {
                        p.fill(
                            row_rect.expand2(vec2(6.0, -1.0)),
                            6.0,
                            Color::white(0.035 * hov),
                        );
                    }
                    let x0 = row_rect.min.x;
                    let cy = row_rect.center().y;
                    p.text(
                        vec2(x0, cy - time_lay.size.y * 0.5),
                        &time_lay,
                        TEXT_SECONDARY,
                    );

                    let n_rect = Rect::from_min_size(
                        vec2(x0 + col_time, cy - 10.0),
                        vec2((node_lay.size.x + 22.0).min(col_node - 8.0), 20.0),
                    );
                    let node_dot = if is_tool {
                        SEMANTIC_AMBER
                    } else if is_agent {
                        SEMANTIC_PURPLE
                    } else if is_remote {
                        SEMANTIC_TEAL
                    } else {
                        DOT_OK
                    };
                    draw_rfc_pill_at(&mut p, n_rect, &node_lay, Some(node_dot), is_selected);

                    let mx = x0 + col_time + col_node;
                    p.text(vec2(mx, row_rect.min.y + 5.0), &model_lay, TEXT_PRIMARY);
                    p.text(vec2(mx, row_rect.min.y + 22.0), &prev_lay, TEXT_MUTED);

                    let mut cx = mx + col_model;
                    p.text(vec2(cx, cy - lat_lay.size.y * 0.5), &lat_lay, TEXT_PRIMARY);
                    cx += col_lat;
                    p.text(
                        vec2(cx, cy - ttft_lay.size.y * 0.5),
                        &ttft_lay,
                        TEXT_SECONDARY,
                    );
                    cx += col_ttft;
                    p.text(
                        vec2(cx, cy - tps_lay.size.y * 0.5),
                        &tps_lay,
                        if span.decode_tps.is_some_and(|v| v > 0.0) {
                            TEXT_PRIMARY
                        } else {
                            TEXT_MUTED
                        },
                    );
                    cx += col_tps;
                    p.text(
                        vec2(cx, cy - tok_lay.size.y * 0.5),
                        &tok_lay,
                        TEXT_SECONDARY,
                    );
                    cx += col_toks;

                    let s_rect = Rect::from_min_size(
                        vec2(cx, cy - 10.0),
                        vec2((st_lay.size.x + 24.0).min(total_w - (cx - x0)), 20.0),
                    );
                    draw_rfc_pill_at(
                        &mut p,
                        s_rect,
                        &st_lay,
                        Some(if span.status_ok { DOT_OK } else { DOT_BAD }),
                        !span.status_ok,
                    );
                }

                if idx + 1 < page_rows.len() {
                    draw_rfc_divider(ui);
                }
            }
            ui.spacing = old_spacing;

            if filtered.len() > PAGE_SIZE {
                ui.space(6.0);
                ui.horizontal(|ui| {
                    let page_str = format!(
                        "Showing {}-{} of {} spans",
                        state.page_offset + 1,
                        end_idx,
                        filtered.len()
                    );
                    ui.styled_text(&page_str, TextStyle::new(11.0).mono(), TEXT_MUTED);
                    ui.space(8.0);
                    let can_prev = state.page_offset > 0;
                    if rfc_action_button(ui, "Prev", None, 54.0, can_prev, false) {
                        state.page_offset = state.page_offset.saturating_sub(PAGE_SIZE);
                    }
                    let can_next = end_idx < filtered.len();
                    if rfc_action_button(ui, "Next", None, 54.0, can_next, false) {
                        state.page_offset += PAGE_SIZE;
                    }
                });
            }
        }
    });

    // Dispatch filter refresh if user modified any query control.
    if current_filter != state.last_dispatched_filter {
        state.last_dispatched_filter = current_filter.clone();
        state.page_offset = 0;
        pending_cmds.push(ClientCommand::FetchTraces(current_filter));
    }
    if let Some(tid) = newly_selected_trace {
        let already_loaded = live
            .selected_trace_detail
            .as_ref()
            .is_some_and(|d| d.trace_id == tid);
        if !already_loaded {
            pending_cmds.push(ClientCommand::FetchTraceDetail(tid));
        }
    }

    ui.space(6.0);

    // 3. Trace Waterfall & Forensic Inspector Card
    draw_trace_inspector_card(ui, state, live.selected_trace_detail.as_ref());
}

fn draw_trace_inspector_card(
    ui: &mut Ui,
    state: &mut TracesTabState,
    detail: Option<&TraceDetailResponse>,
) {
    rfc_card(ui, |ui| {
        let Some(det) = detail else {
            ui.styled_text(
                "Trace Waterfall & Forensic Inspector",
                TextStyle::new(13.5).weight(Weight::Semibold),
                TEXT_PRIMARY,
            );
            ui.space(4.0);
            ui.styled_text(
                "Select any span above to inspect its parent/child waterfall, full messages, reasoning trace, tool calls, attributes, and correlated GPU/host hardware context.",
                TextStyle::new(12.0),
                TEXT_SECONDARY,
            );
            return;
        };

        let selected_span = det
            .spans
            .iter()
            .find(|s| state.selected_span_id.as_deref() == Some(s.span_id.as_str()))
            .or_else(|| det.spans.first());
        let Some(active_span) = selected_span else {
            return;
        };

        ui.horizontal(|ui| {
            ui.styled_text(
                "Trace Waterfall & Forensic Inspector",
                TextStyle::new(13.5).weight(Weight::Semibold),
                TEXT_PRIMARY,
            );
            ui.space(6.0);
            draw_rfc_pill(
                ui,
                &format!("trace {}", truncate_chars(&det.trace_id, 12)),
                Some(SEMANTIC_TEAL),
                false,
            );
            ui.space(4.0);
            draw_rfc_pill(
                ui,
                &format!(
                    "{} span{}",
                    det.spans.len(),
                    if det.spans.len() == 1 { "" } else { "s" }
                ),
                None,
                false,
            );
            if det.hardware.is_some() {
                ui.space(4.0);
                draw_rfc_pill(ui, "HW correlated", Some(DOT_OK), false);
            }
        });
        ui.space(8.0);

        let total_w = ui.available_width().max(260.0);
        if total_w >= 860.0 {
            let wf_w = (total_w * 0.36).clamp(280.0, 440.0);
            let gap = 14.0;
            let pane_w = (total_w - wf_w - gap).max(320.0);
            let origin = ui.next_pos();
            let max_h = ui.available_height().max(520.0);

            let (_, wf_size) = ui.in_rect_sized(
                "trace_waterfall_col",
                Rect::from_min_size(origin, vec2(wf_w, max_h)),
                |ui| {
                    draw_waterfall_tree(ui, &det.spans, &mut state.selected_span_id);
                },
            );

            let (_, pane_size) = ui.in_rect_sized(
                "trace_forensic_col",
                Rect::from_min_size(origin + vec2(wf_w + gap, 0.0), vec2(pane_w, max_h)),
                |ui| {
                    draw_forensic_pane(
                        ui,
                        state,
                        active_span,
                        det.hardware.as_ref(),
                    );
                },
            );

            ui.allocate(vec2(total_w, wf_size.y.max(pane_size.y)));
        } else {
            draw_waterfall_tree(ui, &det.spans, &mut state.selected_span_id);
            ui.space(10.0);
            draw_rfc_divider(ui);
            ui.space(8.0);
            draw_forensic_pane(ui, state, active_span, det.hardware.as_ref());
        }
    });
}

fn order_waterfall_spans(spans: &[LlmSpanRecord]) -> Vec<(&LlmSpanRecord, usize)> {
    let id_set: HashSet<&str> = spans.iter().map(|s| s.span_id.as_str()).collect();
    let mut children: HashMap<Option<&str>, Vec<&LlmSpanRecord>> = HashMap::new();
    for sp in spans {
        let parent_key = sp
            .parent_span_id
            .as_deref()
            .filter(|pid| id_set.contains(*pid));
        children.entry(parent_key).or_default().push(sp);
    }
    for list in children.values_mut() {
        list.sort_by_key(|s| s.started_at_ms);
    }

    fn walk<'a>(
        parent: Option<&'a str>,
        depth: usize,
        children: &HashMap<Option<&'a str>, Vec<&'a LlmSpanRecord>>,
        visited: &mut HashSet<&'a str>,
        out: &mut Vec<(&'a LlmSpanRecord, usize)>,
    ) {
        if let Some(list) = children.get(&parent) {
            for &sp in list {
                if visited.insert(sp.span_id.as_str()) {
                    out.push((sp, depth));
                    walk(Some(sp.span_id.as_str()), depth + 1, children, visited, out);
                }
            }
        }
    }

    let mut visited = HashSet::new();
    let mut out = Vec::with_capacity(spans.len());
    walk(None, 0, &children, &mut visited, &mut out);
    // Append any orphaned/cyclic spans so nothing is ever dropped.
    for sp in spans {
        if visited.insert(sp.span_id.as_str()) {
            out.push((sp, 0));
        }
    }
    out
}

fn draw_waterfall_tree(
    ui: &mut Ui,
    spans: &[LlmSpanRecord],
    selected_span_id: &mut Option<String>,
) {
    ui.styled_text(
        "SPAN WATERFALL",
        TextStyle::new(10.0).weight(Weight::Semibold).mono(),
        TEXT_MUTED,
    );
    ui.space(4.0);

    let ordered = order_waterfall_spans(spans);
    let trace_start = spans.iter().map(|s| s.started_at_ms).min().unwrap_or(0);
    let trace_end = spans
        .iter()
        .map(|s| s.ended_at_ms.max(s.started_at_ms + s.latency_ms.round() as i64))
        .max()
        .unwrap_or(trace_start + 1);
    let total_span_ms = (trace_end - trace_start).max(1) as f64;

    let w = ui.available_width();
    let old_spacing = ui.spacing;
    ui.spacing = 4.0;
    for (idx, (sp, depth)) in ordered.iter().enumerate() {
        let is_selected = selected_span_id.as_deref() == Some(sp.span_id.as_str())
            || (selected_span_id.is_none() && idx == 0);
        let row_h = 46.0;
        let r = ui.allocate(vec2(w, row_h));
        let id = ui.make_id(("wf_span", idx, sp.span_id.as_str()));
        let resp = ui.interact(id, r, Sense::Click);
        if resp.hovered {
            ui.ctx.cursor = Cursor::Pointer;
        }
        if resp.clicked() {
            *selected_span_id = Some(sp.span_id.clone());
        }

        let indent = (*depth as f32 * 14.0).min(56.0);
        let title = format!(
            "{} · {}",
            truncate_chars(&sp.span_name, 14),
            truncate_chars(&sp.model, 18)
        );
        let meta = format!(
            "[{}] {} · {}",
            sp.node,
            sp.span_kind,
            format_duration_ms(sp.latency_ms)
        );

        let title_lay = ui.layout_text(&title, &TextStyle::new(11.0).weight(Weight::Semibold));
        let meta_lay = ui.layout_text(&meta, &TextStyle::new(9.5).mono());

        let start_frac = ((sp.started_at_ms - trace_start).max(0) as f64 / total_span_ms)
            .clamp(0.0, 0.96) as f32;
        let dur_ms = if sp.latency_ms > 0.0 {
            sp.latency_ms
        } else {
            (sp.ended_at_ms - sp.started_at_ms).max(1) as f64
        };
        let max_w = (1.0 - f64::from(start_frac)).max(0.04);
        let width_frac = (dur_ms / total_span_ms).clamp(0.04, max_w) as f32;

        let bar_color = if !sp.status_ok {
            DOT_BAD
        } else if sp.span_kind.eq_ignore_ascii_case("TOOL") {
            SEMANTIC_AMBER
        } else if sp.span_kind.eq_ignore_ascii_case("CHAIN")
            || sp.span_kind.eq_ignore_ascii_case("AGENT")
        {
            SEMANTIC_PURPLE
        } else if !sp.node.eq_ignore_ascii_case("local") {
            SEMANTIC_TEAL
        } else {
            DOT_OK
        };

        let mut p = ui.painter();
        p.fill(
            r,
            7.0,
            if is_selected {
                BG_ACTIVE
            } else if resp.hovered {
                BG_ELEVATED.lerp(BG_ACTIVE, 0.4)
            } else {
                BG_ELEVATED
            },
        );
        p.stroke(
            r,
            7.0,
            1.0,
            if is_selected {
                SEMANTIC_TEAL.alpha(0.55)
            } else {
                BORDER_SUBTLE
            },
        );

        if *depth > 0 {
            let lx = r.min.x + indent;
            p.line(
                vec2(lx - 6.0, r.min.y + 4.0),
                vec2(lx - 6.0, r.max.y - 4.0),
                1.0,
                BORDER,
            );
        }

        let tx = r.min.x + 10.0 + indent;
        p.text(vec2(tx, r.min.y + 5.0), &title_lay, TEXT_PRIMARY);
        p.text(vec2(tx, r.min.y + 19.5), &meta_lay, TEXT_MUTED);

        let track_x = r.min.x + 10.0 + indent;
        let track_w = (r.max.x - 10.0 - track_x).max(40.0);
        let track = Rect::from_min_size(vec2(track_x, r.min.y + 35.0), vec2(track_w, 5.0));
        p.fill(track, Corner::Capsule, Color::white(0.08));
        p.fill(
            Rect::from_min_size(
                vec2(track.min.x + track_w * start_frac, track.min.y),
                vec2((track_w * width_frac).max(6.0), 5.0),
            ),
            Corner::Capsule,
            bar_color,
        );
    }
    ui.spacing = old_spacing;
}

fn draw_forensic_pane(
    ui: &mut Ui,
    state: &mut TracesTabState,
    span: &LlmSpanRecord,
    hardware: Option<&TraceHardwareContext>,
) {
    // Span metadata header pills
    ui.horizontal(|ui| {
        let is_remote = !span.node.eq_ignore_ascii_case("local");
        draw_rfc_pill(
            ui,
            &format!("[{}] {}", span.node, truncate_chars(&span.model, 28)),
            Some(if is_remote { SEMANTIC_TEAL } else { DOT_OK }),
            true,
        );
        ui.space(4.0);
        draw_rfc_pill(ui, &format_duration_ms(span.latency_ms), None, false);
        if let Some(ttft) = span.ttft_ms
            && ttft > 0.0
        {
            ui.space(4.0);
            draw_rfc_pill(ui, &format!("TTFT {ttft:.0}ms"), None, false);
        }
        if let Some(tps) = span.decode_tps
            && tps > 0.0
        {
            ui.space(4.0);
            draw_rfc_pill(ui, &format_tps(tps), Some(DOT_OK), false);
        }
        ui.space(4.0);
        draw_rfc_pill(
            ui,
            &format!(
                "{} in / {} out",
                format_compact_tokens(span.prompt_tokens),
                format_compact_tokens(span.completion_tokens)
            ),
            None,
            false,
        );
    });

    if let Some(ref err) = span.error_message
        && !err.trim().is_empty()
    {
        ui.space(6.0);
        draw_message_bubble(
            ui,
            "ERROR",
            DOT_BAD,
            err,
            ("span_err", span.span_id.as_str()),
        );
    }

    ui.space(6.0);
    ui.add(Segmented::new(&mut state.inspector_tab_idx, &INSPECTOR_TABS).fit());
    ui.space(8.0);

    match state.inspector_tab_idx {
        0 => draw_messages_pane(ui, span),
        1 => draw_reasoning_pane(ui, span),
        2 => draw_tools_pane(ui, span),
        3 => draw_attributes_pane(ui, span),
        _ => draw_hardware_pane(ui, span, hardware),
    }
}

fn draw_messages_pane(ui: &mut Ui, span: &LlmSpanRecord) {
    let mut rendered_any = false;
    if let Ok(JsonValue::Array(msgs)) = serde_json::from_str::<JsonValue>(&span.input_messages_json)
    {
        for (i, msg) in msgs.iter().enumerate() {
            let role = msg
                .get("role")
                .and_then(JsonValue::as_str)
                .unwrap_or("user")
                .to_ascii_uppercase();
            let content = msg
                .get("content")
                .and_then(JsonValue::as_str)
                .unwrap_or("");
            if content.trim().is_empty() {
                continue;
            }
            let color = match role.as_str() {
                "SYSTEM" => SEMANTIC_PURPLE,
                "USER" => SEMANTIC_TEAL,
                "TOOL" => SEMANTIC_AMBER,
                _ => SEMANTIC_BLUE,
            };
            draw_message_bubble(ui, &role, color, content, ("msg_in", span.span_id.as_str(), i));
            ui.space(6.0);
            rendered_any = true;
        }
    }

    if !span.output_content.trim().is_empty() {
        draw_message_bubble(
            ui,
            "ASSISTANT",
            DOT_OK,
            &span.output_content,
            ("msg_out", span.span_id.as_str()),
        );
        rendered_any = true;
    }

    if !rendered_any {
        ui.styled_text(
            "No message payload captured for this span.",
            TextStyle::new(12.0),
            TEXT_MUTED,
        );
    }
}

fn draw_reasoning_pane(ui: &mut Ui, span: &LlmSpanRecord) {
    if span.reasoning_content.trim().is_empty() {
        ui.styled_text(
            "No reasoning / <think> trace captured for this span.",
            TextStyle::new(12.0),
            TEXT_MUTED,
        );
        return;
    }
    let badge = if span.reasoning_tokens > 0 {
        format!("REASONING · ~{} tok", format_compact_tokens(span.reasoning_tokens))
    } else {
        "REASONING".to_string()
    };
    draw_message_bubble(
        ui,
        &badge,
        SEMANTIC_PURPLE,
        &span.reasoning_content,
        ("msg_rsn", span.span_id.as_str()),
    );
}

fn draw_tools_pane(ui: &mut Ui, span: &LlmSpanRecord) {
    let parsed = serde_json::from_str::<JsonValue>(&span.tool_calls_json).ok();
    let Some(JsonValue::Array(calls)) = parsed else {
        ui.styled_text(
            "No tool calls captured for this span.",
            TextStyle::new(12.0),
            TEXT_MUTED,
        );
        return;
    };
    if calls.is_empty() {
        ui.styled_text(
            "No tool calls captured for this span.",
            TextStyle::new(12.0),
            TEXT_MUTED,
        );
        return;
    }

    for (idx, tc) in calls.iter().enumerate() {
        let name = tc
            .get("name")
            .and_then(JsonValue::as_str)
            .unwrap_or("tool");
        let id = tc.get("id").and_then(JsonValue::as_str).unwrap_or("");
        let raw_args = tc
            .get("arguments")
            .and_then(JsonValue::as_str)
            .unwrap_or("");
        let pretty_args = serde_json::from_str::<JsonValue>(raw_args)
            .ok()
            .and_then(|v| serde_json::to_string_pretty(&v).ok())
            .unwrap_or_else(|| raw_args.to_string());
        let header = if id.is_empty() {
            format!("TOOL · {name}")
        } else {
            format!("TOOL · {name} ({id})")
        };
        draw_message_bubble(
            ui,
            &header,
            SEMANTIC_AMBER,
            &pretty_args,
            ("tool_call", span.span_id.as_str(), idx),
        );
        ui.space(6.0);
    }
}

fn draw_attributes_pane(ui: &mut Ui, span: &LlmSpanRecord) {
    let mut rows: BTreeMap<String, String> = BTreeMap::new();
    rows.insert("span_id".to_string(), span.span_id.clone());
    rows.insert("trace_id".to_string(), span.trace_id.clone());
    if let Some(ref pid) = span.parent_span_id {
        rows.insert("parent_span_id".to_string(), pid.clone());
    }
    rows.insert("source".to_string(), span.source.clone());
    rows.insert("provider".to_string(), span.provider.clone());
    rows.insert("project".to_string(), span.project_name.clone());
    if let Ok(JsonValue::Object(map)) = serde_json::from_str::<JsonValue>(&span.attributes_json) {
        for (k, v) in map {
            let val_s = match v {
                JsonValue::String(s) => s,
                other => other.to_string(),
            };
            rows.insert(k, val_s);
        }
    }

    let w = ui.available_width();
    let key_st = TextStyle::new(10.5).weight(Weight::Medium).mono();
    let val_st = TextStyle::new(10.5).mono();
    for (idx, (k, v)) in rows.iter().enumerate() {
        let r = ui.allocate(vec2(w, 22.0));
        let k_lay = ui.layout_text(&truncate_chars(k, 32), &key_st);
        let v_lay = ui.layout_text(&truncate_chars(v, 58), &val_st);
        let mut p = ui.painter();
        if idx % 2 == 0 {
            p.fill(r, 4.0, Color::white(0.02));
        }
        let cy = r.center().y;
        p.text(vec2(r.min.x + 8.0, cy - k_lay.size.y * 0.5), &k_lay, TEXT_MUTED);
        p.text(
            vec2(r.min.x + (w * 0.36).max(160.0), cy - v_lay.size.y * 0.5),
            &v_lay,
            TEXT_SECONDARY,
        );
    }
}

fn draw_hardware_pane(
    ui: &mut Ui,
    span: &LlmSpanRecord,
    hardware: Option<&TraceHardwareContext>,
) {
    let Some(hw) = hardware else {
        ui.styled_text(
            if span.node.eq_ignore_ascii_case("local") {
                "No local hardware telemetry samples recorded during this span's timestamp window."
            } else {
                "Remote span — local host hardware telemetry samples were not recorded for this window."
            },
            TextStyle::new(12.0),
            TEXT_SECONDARY,
        );
        return;
    };

    ui.styled_text(
        &format!(
            "Correlated from {} local telemetry sample{} during trace execution window:",
            hw.sample_count,
            if hw.sample_count == 1 { "" } else { "s" }
        ),
        TextStyle::new(11.0),
        TEXT_MUTED,
    );
    ui.space(6.0);

    let w = ui.available_width();
    let gap = 8.0;
    let cw = ((w - gap * 2.0) / 3.0).max(130.0);
    let metrics: [(&str, String, String, Color); 6] = [
        (
            "GPU TEMP",
            format!("{:.1}°C", hw.avg_gpu_temp_c),
            format!("peak {:.1}°C", hw.peak_gpu_temp_c),
            if hw.peak_gpu_temp_c >= 85.0 {
                DOT_BAD
            } else if hw.peak_gpu_temp_c >= 75.0 {
                DOT_WARN
            } else {
                DOT_OK
            },
        ),
        (
            "PPT POWER",
            format!("{:.1} W", hw.avg_power_w),
            format!("peak {:.1} W", hw.peak_power_w),
            SEMANTIC_AMBER,
        ),
        (
            "GPU UTIL",
            format!("{:.0}%", hw.avg_gpu_busy_pct),
            format!("peak {:.0}%", hw.peak_gpu_busy_pct),
            SEMANTIC_TEAL,
        ),
        (
            "VRAM + GTT",
            format!("{:.1} GiB", hw.avg_vram_used_gb + hw.avg_gtt_used_gb),
            format!(
                "{:.0}% of {:.0} GiB",
                hw.avg_mem_used_pct, hw.total_mem_gb
            ),
            SEMANTIC_BLUE,
        ),
        (
            "HOST LOAD 1M",
            format!("{:.2}", hw.avg_load_1m),
            "CPU scheduler".to_string(),
            TEXT_SECONDARY,
        ),
        (
            "HOST DECODE",
            format_tps(hw.avg_decode_tps),
            format!("peak {}", format_tps(hw.peak_decode_tps)),
            DOT_OK,
        ),
    ];

    let lbl_st = TextStyle::new(9.5).weight(Weight::Semibold).mono();
    let val_st = TextStyle::new(14.0).weight(Weight::Bold).mono();
    let sub_st = TextStyle::new(10.0).mono();

    for row in 0..2 {
        let rr = ui.allocate(vec2(w, 54.0));
        let mut lays = Vec::with_capacity(3);
        for col in 0..3 {
            let (l, v, s, _) = &metrics[row * 3 + col];
            lays.push((
                ui.layout_text(l, &lbl_st),
                ui.layout_text(v, &val_st),
                ui.layout_text(s, &sub_st),
            ));
        }
        let mut p = ui.painter();
        for col in 0..3 {
            let (_, _, _, dot) = &metrics[row * 3 + col];
            let (l_lay, v_lay, s_lay) = &lays[col];
            let r = Rect::from_min_size(
                vec2(rr.min.x + (col as f32) * (cw + gap), rr.min.y),
                vec2(cw, 54.0),
            );
            p.fill(r, 8.0, BG_ELEVATED);
            p.stroke(r, 8.0, 1.0, BORDER_SUBTLE);
            p.fill(
                Rect::from_center_size(vec2(r.min.x + 10.0, r.min.y + 12.0), Vec2::splat(5.5)),
                Corner::Capsule,
                *dot,
            );
            p.text(vec2(r.min.x + 18.0, r.min.y + 7.0), l_lay, TEXT_MUTED);
            p.text(vec2(r.min.x + 10.0, r.min.y + 20.0), v_lay, TEXT_PRIMARY);
            p.text(vec2(r.min.x + 10.0, r.min.y + 38.0), s_lay, TEXT_MUTED);
        }
        if row == 0 {
            ui.space(8.0);
        }
    }
}

fn draw_message_bubble(
    ui: &mut Ui,
    role_badge: &str,
    accent: Color,
    content: &str,
    id_salt: impl std::hash::Hash,
) {
    let w = ui.available_width();
    let display = truncate_chars(content.trim(), 1600);
    let body_st = TextStyle::new(11.5).mono().wrap((w - 24.0).max(160.0));
    let badge_st = TextStyle::new(9.5).weight(Weight::Semibold).mono();
    let body_lay = ui.layout_text(&display, &body_st);
    let badge_lay = ui.layout_text(role_badge, &badge_st);
    let box_h = (32.0 + body_lay.size.y + 12.0).clamp(60.0, 320.0);

    let r = ui.allocate(vec2(w, box_h));
    {
        let mut p = ui.painter();
        p.fill(r, 8.0, BG_CODE);
        p.stroke(r, 8.0, 1.0, BORDER_SUBTLE);
        // Subtle left accent stripe
        p.fill(
            Rect::from_min_size(vec2(r.min.x + 1.0, r.min.y + 6.0), vec2(2.5, box_h - 12.0)),
            Corner::Capsule,
            accent,
        );
        let b_rect = Rect::from_min_size(
            vec2(r.min.x + 11.0, r.min.y + 7.0),
            vec2(badge_lay.size.x + 12.0, 17.0),
        );
        p.fill(b_rect, 4.0, accent.alpha(0.14));
        p.text_centered(b_rect, &badge_lay, accent, 1.0);

        let body_clip = Rect::from_min_size(
            vec2(r.min.x + 11.0, r.min.y + 28.0),
            vec2(w - 22.0, box_h - 34.0),
        );
        let mut bp = ui.ctx.painter(ui.layer, body_clip.intersect(ui.clip));
        bp.text(body_clip.min, &body_lay, TEXT_PRIMARY);
    }

    // Compact Copy button in top-right corner of bubble
    let copy_rect = Rect::from_min_size(vec2(r.max.x - 56.0, r.min.y + 6.0), vec2(48.0, 20.0));
    ui.in_rect(id_salt, copy_rect, |ui| {
        let resp = ui.allocate_response(vec2(48.0, 20.0), Sense::Click);
        if resp.hovered {
            ui.ctx.cursor = Cursor::Pointer;
        }
        let lay = ui.layout_text("Copy", &TextStyle::new(9.5).weight(Weight::Medium));
        let mut p = ui.painter();
        p.fill(
            resp.rect,
            5.0,
            if resp.hovered { BG_ACTIVE } else { BG_ELEVATED },
        );
        p.stroke(
            resp.rect,
            5.0,
            1.0,
            if resp.hovered { BORDER_STRONG } else { BORDER },
        );
        p.text_centered(
            resp.rect,
            &lay,
            if resp.hovered { TEXT_PRIMARY } else { TEXT_SECONDARY },
            1.0,
        );
        if resp.clicked() {
            ui.ctx.copy_text(content.to_string());
            ui.ctx.toast(Some(Icon::Copy), format!("Copied {role_badge} content"));
        }
    });
}

fn draw_rollup_subview(
    ui: &mut Ui,
    analytics: Option<&TraceAnalyticsResponse>,
    tier: &murmur_core::CloudPriceTier,
) {
    let Some(an) = analytics else {
        rfc_card(ui, |ui| {
            ui.styled_text(
                "No analytics data recorded yet.",
                TextStyle::new(12.5),
                TEXT_SECONDARY,
            );
        });
        return;
    };

    // Time-bucketed token volume mini-bar chart
    if !an.series.is_empty() {
        rfc_card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.styled_text(
                    "Token & Call Activity",
                    TextStyle::new(13.0).weight(Weight::Semibold),
                    TEXT_PRIMARY,
                );
                ui.space(6.0);
                draw_rfc_pill(
                    ui,
                    &format!("{} buckets", an.series.len()),
                    Some(SEMANTIC_TEAL),
                    false,
                );
            });
            ui.space(6.0);
            let w = ui.available_width();
            let chart_h = 84.0;
            let rect = ui.allocate(vec2(w, chart_h));
            let max_tok = an
                .series
                .iter()
                .map(|b| b.prompt_tokens + b.completion_tokens)
                .max()
                .unwrap_or(1)
                .max(1) as f64;
            let n = an.series.len().max(1);
            let bar_step = w / n as f32;
            let bar_w = (bar_step * 0.70).clamp(4.0, 28.0);
            let mut p = ui.painter();
            p.fill(rect, 8.0, BG_CODE);
            p.stroke(rect, 8.0, 1.0, BORDER_SUBTLE);
            for (i, b) in an.series.iter().enumerate() {
                let frac = ((b.prompt_tokens + b.completion_tokens) as f64 / max_tok)
                    .clamp(0.05, 1.0) as f32;
                let bh = (chart_h - 16.0) * frac;
                let bx = rect.min.x + (i as f32 + 0.5) * bar_step - bar_w * 0.5;
                let by = rect.max.y - 8.0 - bh;
                let col = if b.error_calls > 0 {
                    DOT_WARN
                } else {
                    SEMANTIC_TEAL.alpha(0.85)
                };
                p.fill(Rect::from_min_size(vec2(bx, by), vec2(bar_w, bh)), 3.0, col);
            }
        });
        ui.space(6.0);
    }

    draw_breakdown_card(ui, "Model Scorecard", "MODEL", &an.by_model, tier);
    ui.space(6.0);
    draw_breakdown_card(ui, "Node Scorecard", "NODE", &an.by_node, tier);
}

fn draw_breakdown_card(
    ui: &mut Ui,
    title: &str,
    key_col_hdr: &str,
    rows: &[TraceBreakdownRow],
    tier: &murmur_core::CloudPriceTier,
) {
    rfc_card(ui, |ui| {
        ui.horizontal(|ui| {
            ui.styled_text(
                title,
                TextStyle::new(13.0).weight(Weight::Semibold),
                TEXT_PRIMARY,
            );
            ui.space(6.0);
            draw_rfc_pill(ui, &format!("{} tracked", rows.len()), None, false);
        });
        ui.space(6.0);

        let w = ui.available_width();
        let c_key = w * 0.28;
        let c_calls = w * 0.09;
        let c_err = w * 0.09;
        let c_ttft = w * 0.10;
        let c_tps = w * 0.11;
        let c_toks = w * 0.20;
        let c_saved = (w - c_key - c_calls - c_err - c_ttft - c_tps - c_toks).max(74.0);

        let hr = ui.allocate(vec2(w, 22.0));
        let hdr_st = TextStyle::new(10.0).weight(Weight::Semibold);
        let headers = [
            (key_col_hdr, 0.0),
            ("CALLS", c_key),
            ("ERR %", c_key + c_calls),
            ("AVG TTFT", c_key + c_calls + c_err),
            ("AVG TPS", c_key + c_calls + c_err + c_ttft),
            ("TOKENS (IN / OUT)", c_key + c_calls + c_err + c_ttft + c_tps),
            ("SAVED", c_key + c_calls + c_err + c_ttft + c_tps + c_toks),
        ];
        {
            let lays: Vec<_> = headers
                .iter()
                .map(|(t, _)| ui.layout_text(t, &hdr_st))
                .collect();
            let mut p = ui.painter();
            for ((_, off), lay) in headers.iter().zip(lays.iter()) {
                p.text(
                    vec2(hr.min.x + *off, hr.center().y - lay.size.y * 0.5),
                    lay,
                    TEXT_MUTED,
                );
            }
        }
        draw_rfc_divider(ui);

        if rows.is_empty() {
            ui.space(6.0);
            ui.styled_text("No traces recorded in this window.", TextStyle::new(12.0), TEXT_MUTED);
        } else {
            let name_st = TextStyle::new(12.0).weight(Weight::Semibold);
            let mono_st = TextStyle::new(11.0).weight(Weight::Medium).mono();
            for (idx, row) in rows.iter().enumerate() {
                let rr = ui.allocate(vec2(w, 34.0));
                let saved = estimate_cloud_cost_usd(
                    row.prompt_tokens,
                    row.completion_tokens,
                    tier.input_per_1m_usd,
                    tier.output_per_1m_usd,
                );
                let k_lay = ui.layout_text(&truncate_chars(&row.key, 32), &name_st);
                let calls_lay = ui.layout_text(&row.calls.to_string(), &mono_st);
                let err_lay = ui.layout_text(&format!("{:.1}%", row.error_rate_pct), &mono_st);
                let ttft_lay = ui.layout_text(
                    &if row.avg_ttft_ms > 0.0 {
                        format!("{:.0} ms", row.avg_ttft_ms)
                    } else {
                        "—".to_string()
                    },
                    &mono_st,
                );
                let tps_lay = ui.layout_text(&format_tps(row.avg_decode_tps), &mono_st);
                let toks_lay = ui.layout_text(
                    &format!(
                        "{} / {}",
                        format_compact_tokens(row.prompt_tokens),
                        format_compact_tokens(row.completion_tokens)
                    ),
                    &mono_st,
                );
                let sav_lay = ui.layout_text(&format_usd(saved), &mono_st);

                let mut p = ui.painter();
                let cy = rr.center().y;
                let x0 = rr.min.x;
                p.text(vec2(x0, cy - k_lay.size.y * 0.5), &k_lay, TEXT_PRIMARY);
                p.text(
                    vec2(x0 + c_key, cy - calls_lay.size.y * 0.5),
                    &calls_lay,
                    TEXT_PRIMARY,
                );
                p.text(
                    vec2(x0 + c_key + c_calls, cy - err_lay.size.y * 0.5),
                    &err_lay,
                    if row.error_calls > 0 { DOT_WARN } else { TEXT_SECONDARY },
                );
                p.text(
                    vec2(x0 + c_key + c_calls + c_err, cy - ttft_lay.size.y * 0.5),
                    &ttft_lay,
                    TEXT_SECONDARY,
                );
                p.text(
                    vec2(x0 + c_key + c_calls + c_err + c_ttft, cy - tps_lay.size.y * 0.5),
                    &tps_lay,
                    TEXT_PRIMARY,
                );
                p.text(
                    vec2(
                        x0 + c_key + c_calls + c_err + c_ttft + c_tps,
                        cy - toks_lay.size.y * 0.5,
                    ),
                    &toks_lay,
                    TEXT_SECONDARY,
                );
                let _ = c_saved;
                p.text(
                    vec2(
                        x0 + c_key + c_calls + c_err + c_ttft + c_tps + c_toks,
                        cy - sav_lay.size.y * 0.5,
                    ),
                    &sav_lay,
                    DOT_OK,
                );
                if idx + 1 < rows.len() {
                    draw_rfc_divider(ui);
                }
            }
        }
    });
}

fn format_compact_tokens(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.2}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}K", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

fn format_duration_ms(ms: f64) -> String {
    if ms <= 0.0 || !ms.is_finite() {
        "—".to_string()
    } else if ms >= 1000.0 {
        format!("{:.2}s", ms / 1000.0)
    } else {
        format!("{ms:.0} ms")
    }
}

fn format_usd(usd: f64) -> String {
    if usd >= 100.0 {
        format!("${usd:.1}")
    } else if usd >= 1.0 {
        format!("${usd:.2}")
    } else if usd >= 0.001 {
        format!("${usd:.3}")
    } else {
        "$0.00".to_string()
    }
}

fn format_short_time(ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ms)
        .map(|dt| dt.with_timezone(&Local).format("%H:%M:%S").to_string())
        .unwrap_or_else(|| "—".to_string())
}

fn cmp_f64(a: f64, b: f64) -> Ordering {
    a.partial_cmp(&b).unwrap_or(Ordering::Equal)
}

fn rfc_card<R>(ui: &mut Ui, f: impl FnOnce(&mut Ui) -> R) -> R {
    let id = ui.next_id();
    let w = ui.available_width();
    let start = ui.next_pos();
    let h_id = id.with("rfc_card_h");
    let prev_h: f32 = ui.ctx.get(h_id);
    let pad_x = 16.0;
    let pad_y = 14.0;
    if prev_h > 0.0 {
        let card_rect = Rect::from_min_size(start, vec2(w, prev_h));
        let mut p = ui.painter();
        draw_glass_card_frame(&mut p, card_rect, 12.0, false);
    }
    let inner = Rect {
        min: start + vec2(pad_x, pad_y),
        max: vec2(start.x + w - pad_x, ui.max_rect.max.y),
    };
    let (out, used_size) = ui.in_rect_sized(id, inner, f);
    let used_h = used_size.y + pad_y * 2.0;
    if (used_h - prev_h).abs() > 0.5 {
        ui.ctx.set(h_id, used_h);
        ui.ctx.request_relayout();
    }
    ui.allocate(vec2(w, used_h));
    out
}

fn draw_rfc_divider(ui: &mut Ui) {
    let w = ui.available_width();
    let r = ui.allocate(vec2(w, 1.0));
    ui.painter().fill(r, 0.0, BORDER_SUBTLE);
}

fn rfc_action_button(
    ui: &mut Ui,
    label: &str,
    dot: Option<Color>,
    width: f32,
    enabled: bool,
    primary: bool,
) -> bool {
    let sense = if enabled { Sense::Click } else { Sense::Hover };
    let resp = ui.allocate_response(vec2(width, 26.0), sense);
    if enabled && resp.hovered {
        ui.ctx.cursor = Cursor::Pointer;
    }
    let hov = if enabled {
        ui.ctx.animate_bool(resp.id.with("hov"), resp.hovered, Tuning::SNAP)
    } else {
        0.0
    };
    let st = TextStyle::new(11.0).weight(if primary {
        Weight::Semibold
    } else {
        Weight::Medium
    });
    let lay = ui.layout_text(label, &st);
    let dot_w = if dot.is_some() { 11.0 } else { 0.0 };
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
            Rect::from_center_size(vec2(tx + 3.0, cy), Vec2::splat(6.0)),
            Corner::Capsule,
            dot_col,
        );
        tx += 11.0;
    }
    p.text(vec2(tx, cy - lay.size.y * 0.5), &lay, fg);
    enabled && resp.clicked()
}
