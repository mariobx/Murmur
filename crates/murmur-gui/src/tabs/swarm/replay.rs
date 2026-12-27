#![forbid(unsafe_code)]

use super::*;

#[derive(Debug, Clone)]
pub(super) struct ReplayScheduleItem {
    pub(super) span: LlmSpanSummary,
    pub(super) comp_start_s: f32,
    pub(super) comp_token_s: f32,
    pub(super) comp_end_s: f32,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct ReplayTimeSegment {
    pub(super) comp_start_s: f32,
    pub(super) comp_end_s: f32,
    pub(super) wall_start_ms: i64,
    pub(super) wall_end_ms: i64,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct ReplayTick {
    pub(super) pos_frac: f32,
    pub(super) intensity: f32,
    pub(super) is_error: bool,
}

#[derive(Debug, Clone, Default)]
pub(super) struct ReplaySchedule {
    pub(super) items: Vec<ReplayScheduleItem>,
    pub(super) segments: Vec<ReplayTimeSegment>,
    /// Burst/error ticks (bucketed to <=96 histogram bars for large overnight runs).
    pub(super) density_ticks: Vec<ReplayTick>,
    pub(super) total_compressed_s: f32,
}

impl ReplaySchedule {
    pub(super) fn build(spans: &[LlmSpanSummary]) -> Self {
        let mut sorted: Vec<LlmSpanSummary> = spans
            .iter()
            .filter(|s| !s.span_kind.eq_ignore_ascii_case("TOOL"))
            .cloned()
            .collect();
        if sorted.is_empty() {
            return Self::default();
        }
        sorted.sort_by_key(|s| s.started_at_ms);

        // Merge overlapping active intervals so any silent gap > 2.5s collapses to 0.5s,
        // while keeping active runs at exact 1:1 wall-clock ratios so sequential calls
        // NEVER artificially overlap into fake concurrent subagent petals.
        let mut bursts: Vec<(i64, i64)> = Vec::new();
        for s in &sorted {
            let st = s.started_at_ms;
            let en = s
                .ended_at_ms
                .max(st + (s.latency_ms.round() as i64).max(1));
            if let Some(last) = bursts.last_mut()
                && st <= last.1 + REPLAY_IDLE_GAP_THRESHOLD_MS
            {
                last.1 = last.1.max(en);
            } else {
                bursts.push((st, en));
            }
        }

        let mut segments: Vec<ReplayTimeSegment> = Vec::new();
        let mut comp_cursor = 0.25_f32;
        for (idx, &(b_start, b_end)) in bursts.iter().enumerate() {
            if idx > 0 {
                let prev_end = bursts[idx - 1].1;
                let raw_gap_ms = (b_start - prev_end).max(0);
                let comp_gap = if raw_gap_ms > REPLAY_IDLE_GAP_THRESHOLD_MS {
                    REPLAY_COMPRESSED_GAP_S
                } else {
                    (raw_gap_ms as f32 / 1000.0).max(0.001)
                };
                segments.push(ReplayTimeSegment {
                    comp_start_s: comp_cursor,
                    comp_end_s: comp_cursor + comp_gap,
                    wall_start_ms: prev_end,
                    wall_end_ms: b_start,
                });
                comp_cursor += comp_gap;
            }
            let raw_dur_s = ((b_end - b_start).max(1) as f32 / 1000.0).max(0.05);
            segments.push(ReplayTimeSegment {
                comp_start_s: comp_cursor,
                comp_end_s: comp_cursor + raw_dur_s,
                wall_start_ms: b_start,
                wall_end_ms: b_end,
            });
            comp_cursor += raw_dur_s;
        }

        let map_wall_to_comp = |ts_ms: i64, segs: &[ReplayTimeSegment]| -> f32 {
            for seg in segs {
                if ts_ms <= seg.wall_start_ms {
                    return seg.comp_start_s;
                }
                if ts_ms <= seg.wall_end_ms {
                    let span_w = (seg.wall_end_ms - seg.wall_start_ms).max(1) as f32;
                    let frac = ((ts_ms - seg.wall_start_ms) as f32 / span_w).clamp(0.0, 1.0);
                    return lerp(seg.comp_start_s, seg.comp_end_s, frac);
                }
            }
            segs.last().map(|s| s.comp_end_s).unwrap_or(0.0)
        };

        let mut items: Vec<ReplayScheduleItem> = Vec::with_capacity(sorted.len());
        let mut max_comp = comp_cursor;
        for span in sorted {
            let st = map_wall_to_comp(span.started_at_ms, &segments);
            let raw_end = span
                .ended_at_ms
                .max(span.started_at_ms + (span.latency_ms.round() as i64).max(1));
            let en = map_wall_to_comp(raw_end, &segments).max(st + 0.001);
            let tok = lerp(st, en, 0.36);
            max_comp = max_comp.max(en + 0.6);
            items.push(ReplayScheduleItem {
                span,
                comp_start_s: st,
                comp_token_s: tok,
                comp_end_s: en,
            });
        }

        let total = max_comp.max(1.0);
        const MAX_HISTOGRAM_BUCKETS: usize = 96;
        let density_ticks: Vec<ReplayTick> = if items.len() <= 64 {
            items
                .iter()
                .map(|it| ReplayTick {
                    pos_frac: (it.comp_start_s / total).clamp(0.0, 1.0),
                    intensity: if it.span.status_ok { 0.70 } else { 1.0 },
                    is_error: !it.span.status_ok,
                })
                .collect()
        } else {
            let mut counts = [0u32; MAX_HISTOGRAM_BUCKETS];
            let mut errs = [false; MAX_HISTOGRAM_BUCKETS];
            for it in &items {
                let f = (it.comp_start_s / total).clamp(0.0, 0.9999);
                let b = ((f * MAX_HISTOGRAM_BUCKETS as f32) as usize).min(MAX_HISTOGRAM_BUCKETS - 1);
                counts[b] = counts[b].saturating_add(1);
                if !it.span.status_ok {
                    errs[b] = true;
                }
            }
            let max_c = counts.iter().copied().max().unwrap_or(1).max(1) as f32;
            let mut out = Vec::with_capacity(MAX_HISTOGRAM_BUCKETS);
            for b in 0..MAX_HISTOGRAM_BUCKETS {
                if counts[b] > 0 {
                    out.push(ReplayTick {
                        pos_frac: (b as f32 + 0.5) / MAX_HISTOGRAM_BUCKETS as f32,
                        intensity: (counts[b] as f32 / max_c).clamp(0.25, 1.0),
                        is_error: errs[b],
                    });
                }
            }
            out
        };

        Self {
            items,
            segments,
            density_ticks,
            total_compressed_s: total,
        }
    }

    /// Finds the active span covering `comp_s` (preferring an error span if multiple overlap),
    /// or the closest span in compressed timeline space for scrubber hover preview.
    pub(super) fn nearest_item_at(&self, comp_s: f32) -> Option<&ReplayScheduleItem> {
        let mut active_best: Option<&ReplayScheduleItem> = None;
        for it in &self.items {
            if comp_s >= it.comp_start_s && comp_s <= it.comp_end_s {
                match active_best {
                    None => active_best = Some(it),
                    Some(prev) => {
                        if (!it.span.status_ok && prev.span.status_ok)
                            || (it.span.status_ok == prev.span.status_ok
                                && (comp_s - it.comp_start_s).abs()
                                    < (comp_s - prev.comp_start_s).abs())
                        {
                            active_best = Some(it);
                        }
                    }
                }
            }
        }
        if active_best.is_some() {
            return active_best;
        }
        self.items.iter().min_by(|a, b| {
            let da = (comp_s - a.comp_start_s)
                .abs()
                .min((comp_s - a.comp_end_s).abs());
            let db = (comp_s - b.comp_start_s)
                .abs()
                .min((comp_s - b.comp_end_s).abs());
            da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
        })
    }

    pub(super) fn error_count(&self) -> usize {
        self.items.iter().filter(|it| !it.span.status_ok).count()
    }

    /// Returns the next error span after `comp_s` (wrapping cleanly to the first error).
    pub(super) fn next_error_after(&self, comp_s: f32) -> Option<&ReplayScheduleItem> {
        self.items
            .iter()
            .find(|it| !it.span.status_ok && it.comp_start_s > comp_s + 0.08)
            .or_else(|| self.items.iter().find(|it| !it.span.status_ok))
    }

    pub(super) fn wall_ms_at(&self, comp_s: f32) -> Option<i64> {
        let first = self.segments.first()?;
        if comp_s <= first.comp_start_s {
            return Some(first.wall_start_ms);
        }
        for seg in &self.segments {
            if comp_s <= seg.comp_end_s {
                let dur = (seg.comp_end_s - seg.comp_start_s).max(1e-4);
                let frac = ((comp_s - seg.comp_start_s) / dur).clamp(0.0, 1.0);
                let delta = (seg.wall_end_ms - seg.wall_start_ms) as f64 * frac as f64;
                return Some(seg.wall_start_ms + delta.round() as i64);
            }
        }
        self.segments.last().map(|s| s.wall_end_ms)
    }
}

#[derive(Debug, Clone)]
pub(super) struct ReplayState {
    pub(super) window_idx: usize,
    pub(super) speed_idx: usize,
    pub(super) playing: bool,
    pub(super) playhead_s: f32,
    pub(super) schedule: ReplaySchedule,
    pub(super) last_replay_gen: u64,
    pub(super) emitted_dispatches: HashSet<String>,
    pub(super) emitted_tokens: HashSet<String>,
    pub(super) emitted_completes: HashSet<String>,
    pub(super) scrub_dragging: bool,
    pub(super) demo_synthetic: bool,
}

impl Default for ReplayState {
    fn default() -> Self {
        Self {
            window_idx: 1, // 6H default
            speed_idx: 1,  // 30× default
            playing: true,
            playhead_s: 0.0,
            schedule: ReplaySchedule::default(),
            last_replay_gen: 0,
            emitted_dispatches: HashSet::new(),
            emitted_tokens: HashSet::new(),
            emitted_completes: HashSet::new(),
            scrub_dragging: false,
            demo_synthetic: false,
        }
    }
}

pub(super) fn compute_replay_since_ms(window_idx: usize) -> i64 {
    let secs = REPLAY_WINDOWS_SECS
        .get(window_idx)
        .copied()
        .unwrap_or(21_600);
    chrono::Utc::now().timestamp_millis() - secs * 1000
}

pub(super) fn format_hh_mm_ss(ts_ms: i64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp_millis(ts_ms)
        .map(|dt| {
            let local: chrono::DateTime<chrono::Local> = dt.into();
            local.format("%H:%M:%S").to_string()
        })
        .unwrap_or_else(|| "--:--:--".to_string())
}

pub(super) fn backend_from_provider_str(provider: &str) -> BackendKind {
    match provider.trim().to_ascii_lowercase().as_str() {
        "unsloth" => BackendKind::Unsloth,
        "strata" => BackendKind::Strata,
        "ollama" => BackendKind::Ollama,
        "llama-server" | "llama.cpp" | "llamacpp" => BackendKind::LlamaServer,
        _ => BackendKind::Remote,
    }
}

pub(super) fn span_to_dispatch_event(s: &LlmSpanSummary) -> SwarmEvent {
    let node = if s.node.trim().is_empty() {
        "local".to_string()
    } else {
        s.node.clone()
    };
    let model = if s.model.trim().is_empty() {
        s.asked_model.clone()
    } else {
        s.model.clone()
    };
    SwarmEvent::Dispatch {
        ts_ms: s.started_at_ms,
        request_id: s.span_id.clone(),
        correlation_id: None,
        parent_request_id: s.parent_span_id.clone(),
        orchestrator: if s.project_name.trim().is_empty() {
            "Replay".to_string()
        } else {
            s.project_name.clone()
        },
        agent_name: (!s.span_name.trim().is_empty()).then(|| s.span_name.clone()),
        node,
        backend: backend_from_provider_str(&s.provider),
        model,
        asked_model: s.asked_model.clone(),
        task_type: (!s.span_kind.trim().is_empty()).then(|| s.span_kind.clone()),
        peer_access: None,
        route_reason: Some(format!("Replayed span from {}", s.source)),
        attempt: Some(1),
        prompt_preview: s.input_preview.clone(),
        system_preview: None,
        stream: true,
        trace_id: Some(s.trace_id.clone()),
        span_id: Some(s.span_id.clone()),
    }
}

pub(super) fn span_to_token_event(s: &LlmSpanSummary) -> SwarmEvent {
    let kind = if s.has_tool_calls {
        SwarmTokenKind::ToolCall
    } else if s.has_reasoning && s.output_preview.trim().is_empty() {
        SwarmTokenKind::Thinking
    } else {
        SwarmTokenKind::Output
    };
    let text = if !s.output_preview.trim().is_empty() {
        s.output_preview.clone()
    } else if s.has_reasoning {
        "Reasoning tokens recorded in trace…".to_string()
    } else {
        "Streaming completion…".to_string()
    };
    SwarmEvent::Token {
        ts_ms: (s.started_at_ms + s.ended_at_ms) / 2,
        request_id: s.span_id.clone(),
        correlation_id: None,
        node: if s.node.trim().is_empty() {
            "local".to_string()
        } else {
            s.node.clone()
        },
        model: s.model.clone(),
        token_kind: kind,
        text,
        decode_tps: s.decode_tps.unwrap_or(68.0),
    }
}

pub(super) fn span_to_complete_event(s: &LlmSpanSummary) -> SwarmEvent {
    SwarmEvent::Complete {
        ts_ms: s.ended_at_ms,
        request_id: s.span_id.clone(),
        correlation_id: None,
        node: if s.node.trim().is_empty() {
            "local".to_string()
        } else {
            s.node.clone()
        },
        model: s.model.clone(),
        ok: s.status_ok,
        status_code: s.status_code.unwrap_or(if s.status_ok { 200 } else { 500 }),
        latency_ms: s.latency_ms,
        ttft_ms: s.ttft_ms,
        decode_tps: s.decode_tps.unwrap_or(0.0),
        prompt_tokens: s.prompt_tokens,
        completion_tokens: s.completion_tokens,
        reasoning_tokens: s.reasoning_tokens,
        error: s.error_message.clone(),
        trace_id: Some(s.trace_id.clone()),
    }
}

pub(super) fn build_demo_replay_spans() -> Vec<LlmSpanSummary> {
    let now = chrono::Utc::now().timestamp_millis();
    let t0 = now - 3 * 3_600_000; // 3 hours ago
    vec![
        LlmSpanSummary {
            span_id: "rep-1".to_string(),
            trace_id: "rep-trace-1".to_string(),
            span_name: "architect".to_string(),
            span_kind: "plan".to_string(),
            project_name: "Antigravity".to_string(),
            started_at_ms: t0,
            ended_at_ms: t0 + 4200,
            latency_ms: 4200.0,
            ttft_ms: Some(92.0),
            decode_tps: Some(64.0),
            node: "NYX".to_string(),
            provider: "strata".to_string(),
            model: "Reasoner-70B-MoE".to_string(),
            asked_model: "NYX/Reasoner-70B-MoE".to_string(),
            status_code: Some(200),
            status_ok: true,
            prompt_tokens: 820,
            completion_tokens: 280,
            reasoning_tokens: 190,
            total_tokens: 1290,
            has_reasoning: true,
            source: "sqlite".to_string(),
            input_preview: "Plan multi-node shader refraction architecture for OLED canvas".to_string(),
            output_preview: "Pass 1 dot-grid -> Pass 2 braided conduits -> Pass 3 Liquid Glass".to_string(),
            ..Default::default()
        },
        // 42-minute overnight silent gap -> compressed to 0.5s!
        LlmSpanSummary {
            span_id: "rep-2".to_string(),
            trace_id: "rep-trace-2".to_string(),
            span_name: "lead-coder".to_string(),
            span_kind: "code".to_string(),
            project_name: "Antigravity".to_string(),
            started_at_ms: t0 + 2_520_000,
            ended_at_ms: t0 + 2_525_800,
            latency_ms: 5800.0,
            ttft_ms: Some(44.0),
            decode_tps: Some(128.4),
            node: "local".to_string(),
            provider: "unsloth".to_string(),
            model: "Coder-32B-Instruct".to_string(),
            asked_model: "local/Coder-32B-Instruct".to_string(),
            status_code: Some(200),
            status_ok: true,
            prompt_tokens: 610,
            completion_tokens: 420,
            total_tokens: 1030,
            source: "sqlite".to_string(),
            input_preview: "Implement compressed ReplaySchedule with idle-gap collapsing".to_string(),
            output_preview: "pub fn build(spans: &[LlmSpanSummary]) -> ReplaySchedule { ... }".to_string(),
            ..Default::default()
        },
        LlmSpanSummary {
            span_id: "rep-3".to_string(),
            trace_id: "rep-trace-2".to_string(),
            parent_span_id: Some("rep-2".to_string()),
            span_name: "verifier-1".to_string(),
            span_kind: "test".to_string(),
            project_name: "Antigravity".to_string(),
            started_at_ms: t0 + 2_520_600,
            ended_at_ms: t0 + 2_524_900,
            latency_ms: 4300.0,
            ttft_ms: Some(58.0),
            decode_tps: Some(96.0),
            node: "local".to_string(),
            provider: "unsloth".to_string(),
            model: "Coder-32B-Instruct".to_string(),
            asked_model: "local/Coder-32B-Instruct".to_string(),
            status_code: Some(200),
            status_ok: true,
            prompt_tokens: 340,
            completion_tokens: 210,
            total_tokens: 550,
            source: "sqlite".to_string(),
            input_preview: "Verify zero overlap across pods, petals, sparks & pills".to_string(),
            output_preview: "All layout & hit-test assertions passed cleanly.".to_string(),
            ..Default::default()
        },
        LlmSpanSummary {
            span_id: "rep-4".to_string(),
            trace_id: "rep-trace-3".to_string(),
            span_name: "doc-synth".to_string(),
            span_kind: "review".to_string(),
            project_name: "Antigravity".to_string(),
            started_at_ms: t0 + 2_521_100,
            ended_at_ms: t0 + 2_526_200,
            latency_ms: 5100.0,
            ttft_ms: Some(140.0),
            decode_tps: Some(152.0),
            node: "kimi".to_string(),
            provider: "remote".to_string(),
            model: "kimi-k2.5".to_string(),
            asked_model: "kimi/kimi-k2.5".to_string(),
            status_code: Some(200),
            status_ok: true,
            prompt_tokens: 920,
            completion_tokens: 310,
            total_tokens: 1230,
            source: "sqlite".to_string(),
            input_preview: "Audit overnight fleet metrics across local & cloud endpoints".to_string(),
            output_preview: "Zero dropped spans; peak throughput 391 tok/s on local GPU.".to_string(),
            ..Default::default()
        },
        // Another 90-minute gap -> compressed to 0.5s!
        LlmSpanSummary {
            span_id: "rep-5".to_string(),
            trace_id: "rep-trace-4".to_string(),
            span_name: "spec-review".to_string(),
            span_kind: "plan".to_string(),
            project_name: "Antigravity".to_string(),
            started_at_ms: t0 + 7_920_000,
            ended_at_ms: t0 + 7_923_500,
            latency_ms: 3500.0,
            ttft_ms: Some(86.0),
            decode_tps: Some(118.0),
            node: "gemini".to_string(),
            provider: "remote".to_string(),
            model: "gemini-2.5-pro".to_string(),
            asked_model: "google/gemini-2.5-pro".to_string(),
            status_code: Some(200),
            status_ok: true,
            prompt_tokens: 510,
            completion_tokens: 240,
            total_tokens: 750,
            source: "sqlite".to_string(),
            input_preview: "Validate vector emblem geometry at 1x and 2x HiDPI".to_string(),
            output_preview: "All 11 vector emblems stay sharp at 1x and 2x scale.".to_string(),
            ..Default::default()
        },
    ]
}

