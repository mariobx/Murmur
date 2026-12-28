#![forbid(unsafe_code)]

use super::*;

#[derive(Debug, Clone)]
pub struct SwarmCanvasState {
    pub(super) mode: SwarmMode,
    pub(super) live_graph: SwarmGraph,
    pub(super) replay_graph: SwarmGraph,
    pub(super) replay: ReplayState,

    pub(super) last_seen_seq: u64,
    pub(super) last_hydration_gen: u64,
    pub(super) last_task_snapshot_gen: u64,
    /// Tracks latest ingested `updated_at_ms` per Core key so naturally faded idle Cores
    /// are never resurrected until a newer pulse/dispatch genuinely arrives.
    pub(super) last_ingested_orch_ts: HashMap<String, i64>,

    pub(super) camera: SwarmCamera,
    pub(super) selection: Option<SwarmSelection>,
    pub(super) last_drawn_selection: Option<SwarmSelection>,
    pub(super) focused_core_key: Option<String>,
    pub(super) hovered: HitTarget,
    pub(super) hovered_dock_node: Option<String>,
    pub(super) drag: Option<DragSession>,
    pub(super) inspector_stream_filter: InspectorStreamFilter,
    pub(super) chat: ChatState,

    pub auto_fit: bool,
    pub(super) auto_focus: bool,
    pub(super) pending_fit_all: bool,

    pub(super) anim_time: f32,
    pub(super) last_frame: Option<Instant>,
    pub(super) last_viewport_size: Vec2,
    pub(super) demo_sim: DemoSimState,
}

impl Default for SwarmCanvasState {
    fn default() -> Self {
        Self {
            mode: SwarmMode::Live,
            live_graph: SwarmGraph::default(),
            replay_graph: SwarmGraph::default(),
            replay: ReplayState::default(),
            last_seen_seq: 0,
            last_hydration_gen: 0,
            last_task_snapshot_gen: 0,
            last_ingested_orch_ts: HashMap::new(),
            camera: SwarmCamera::default(),
            selection: None,
            last_drawn_selection: None,
            focused_core_key: None,
            hovered: HitTarget::Background,
            hovered_dock_node: None,
            drag: None,
            inspector_stream_filter: InspectorStreamFilter::Split,
            chat: ChatState::default(),
            auto_fit: true,
            auto_focus: false,
            pending_fit_all: false,
            anim_time: 0.0,
            last_frame: None,
            last_viewport_size: vec2(1280.0, 800.0),
            demo_sim: DemoSimState::default(),
        }
    }
}

impl SwarmCanvasState {
    pub(super) fn active_graph(&self) -> &SwarmGraph {
        match self.mode {
            SwarmMode::Live => &self.live_graph,
            SwarmMode::Replay => &self.replay_graph,
        }
    }

    pub(super) fn active_graph_mut(&mut self) -> &mut SwarmGraph {
        match self.mode {
            SwarmMode::Live => &mut self.live_graph,
            SwarmMode::Replay => &mut self.replay_graph,
        }
    }

    /// Triggers a realistic multi-node, multi-brand + 4-thread local GPU animated simulation
    /// with distinct emblems, flying prompt capsule, and Tool/Verify sparks (zero LLM cost).
    /// Triggers or restarts the synthetic demo pulse burst (used by Diagnostics in Settings).
    pub fn trigger_test_pulse(&mut self, _snapshot: Option<&DashboardSnapshot>) {
        self.seed_demo_burst();
    }

    /// Returns true when the live synthetic demo simulation is currently running.
    pub fn is_demo_running(&self) -> bool {
        self.mode == SwarmMode::Live && self.demo_sim.active
    }

    /// Stops the live synthetic demo simulation and clears demo topology.
    pub fn stop_test_pulse(&mut self) {
        self.demo_sim.active = false;
        if self.mode == SwarmMode::Live {
            self.clear_active_topology();
        }
    }

    pub fn seed_demo_burst(&mut self) {
        self.mode = SwarmMode::Live;
        self.clear_active_topology();
        self.demo_sim.burst_id += 1;
        let bid = self.demo_sim.burst_id;
        let base_ts = chrono::Utc::now().timestamp_millis();

        let pod1_req = format!("demo-{bid}-r1-local");
        let petal1a_req = format!("demo-{bid}-r2-sub-verify");
        let petal1b_req = format!("demo-{bid}-r2-sub-lint");
        let petal1c_req = format!("demo-{bid}-r2-sub-bench");
        let pod2_req = format!("demo-{bid}-r1-gpu-rig");
        let petal2a_req = format!("demo-{bid}-r2-sub-audit");
        let pod3_req = format!("demo-{bid}-r1-kimi");
        let pod4_req = format!("demo-{bid}-r1-claude");

        self.live_graph.ingest_event(
            &SwarmEvent::OrchestratorPulse {
                ts_ms: base_ts,
                orchestrator: "Antigravity".to_string(),
                goal: Some(
                    "Orchestrate multi-brand fleet synthesis, GPU audit & 4-thread verification"
                        .to_string(),
                ),
                status: "active".to_string(),
                active_task: Some("Parallel dispatch across local GPU, remote rig, Kimi & Claude".to_string()),
                detail: Some("Live Swarm synthetic telemetry pulse".to_string()),
                session_id: Some(format!("swarm-sim-{bid:03}")),
            },
            None,
        );

        // Ring 1 Pod 1 ([LOCAL] GPU chip emblem, Apple Emerald) — 4 concurrent live threads!
        self.live_graph.ingest_event(
            &SwarmEvent::Dispatch {
                ts_ms: base_ts,
                request_id: pod1_req.clone(),
                correlation_id: Some(format!("corr-{pod1_req}")),
                parent_request_id: None,
                orchestrator: "Antigravity".to_string(),
                agent_name: Some("lead-coder".to_string()),
                node: "local".to_string(),
                backend: BackendKind::Unsloth,
                model: "Coder-32B-Instruct".to_string(),
                asked_model: "local/Coder-32B-Instruct".to_string(),
                task_type: Some("code".to_string()),
                peer_access: None,
                route_reason: Some("Lowest TTFT on local GPU with warm KV slot".to_string()),
                attempt: Some(1),
                prompt_preview: "Implement non-overlapping AABB repulsion solver for radial 2-ring node graphs with spring damping and hit-testing.".to_string(),
                system_preview: Some("You are a senior systems Rust engineer. Enforce #![forbid(unsafe_code)] and clean modular math.".to_string()),
                stream: true,
                trace_id: Some(format!("demo-trace-{bid}-1")),
                span_id: Some("span-local-1".to_string()),
            },
            None,
        );
        self.live_graph.ingest_event(
            &SwarmEvent::Token {
                ts_ms: base_ts + 90,
                request_id: pod1_req.clone(),
                correlation_id: None,
                node: "local".to_string(),
                model: "Coder-32B-Instruct".to_string(),
                token_kind: SwarmTokenKind::Thinking,
                text: "Checking pairwise half-extents + 28pt padding.\nSeparating along minimum penetration axis keeps layout stable.".to_string(),
                decode_tps: 118.4,
            },
            None,
        );
        self.live_graph.ingest_event(
            &SwarmEvent::Token {
                ts_ms: base_ts + 210,
                request_id: pod1_req.clone(),
                correlation_id: None,
                node: "local".to_string(),
                model: "Coder-32B-Instruct".to_string(),
                token_kind: SwarmTokenKind::Output,
                text: "pub fn solve_repulsion(nodes: &mut [NodeBox], pad: f32) {\n    for _ in 0..24 {\n        for i in 0..nodes.len() { /* push min axis */ }\n    }\n}".to_string(),
                decode_tps: 126.8,
            },
            None,
        );

        // Ring 2 Petal 1A (child verifier)
        self.live_graph.ingest_event(
            &SwarmEvent::Dispatch {
                ts_ms: base_ts + 120,
                request_id: petal1a_req.clone(),
                correlation_id: Some(format!("corr-{petal1a_req}")),
                parent_request_id: Some(pod1_req.clone()),
                orchestrator: "Antigravity".to_string(),
                agent_name: Some("verifier-1".to_string()),
                node: "local".to_string(),
                backend: BackendKind::Unsloth,
                model: "Coder-32B-Instruct".to_string(),
                asked_model: "local/Coder-32B-Instruct".to_string(),
                task_type: Some("test".to_string()),
                peer_access: None,
                route_reason: Some("Spawned child verifier on parent endpoint".to_string()),
                attempt: Some(1),
                prompt_preview: "Generate boundary unit tests verifying zero AABB overlaps across 10 simultaneous nodes.".to_string(),
                system_preview: None,
                stream: true,
                trace_id: Some(format!("demo-trace-{bid}-1a")),
                span_id: Some("span-local-1a".to_string()),
            },
            None,
        );
        self.live_graph.ingest_event(
            &SwarmEvent::Token {
                ts_ms: base_ts + 240,
                request_id: petal1a_req.clone(),
                correlation_id: None,
                node: "local".to_string(),
                model: "Coder-32B-Instruct".to_string(),
                token_kind: SwarmTokenKind::Thinking,
                text: "Testing worst-case cluster: pods + petals + sparks starting coincident.\nVerifying core clearance >= 32pt and pair pad >= 28pt.".to_string(),
                decode_tps: 82.4,
            },
            None,
        );

        // Ring 2 Petal 1B (concurrent lint-pass)
        self.live_graph.ingest_event(
            &SwarmEvent::Dispatch {
                ts_ms: base_ts + 150,
                request_id: petal1b_req.clone(),
                correlation_id: Some(format!("corr-{petal1b_req}")),
                parent_request_id: None,
                orchestrator: "Antigravity".to_string(),
                agent_name: Some("lint-pass".to_string()),
                node: "local".to_string(),
                backend: BackendKind::Unsloth,
                model: "Coder-32B-Instruct".to_string(),
                asked_model: "local/Coder-32B-Instruct".to_string(),
                task_type: Some("review".to_string()),
                peer_access: None,
                route_reason: Some("Concurrent batch slot on local endpoint".to_string()),
                attempt: Some(1),
                prompt_preview: "Audit UTF-8 slicing boundaries and clippy warnings across canvas renderer.".to_string(),
                system_preview: None,
                stream: true,
                trace_id: Some(format!("demo-trace-{bid}-1b")),
                span_id: Some("span-local-1b".to_string()),
            },
            None,
        );
        self.live_graph.ingest_event(
            &SwarmEvent::Token {
                ts_ms: base_ts + 270,
                request_id: petal1b_req.clone(),
                correlation_id: None,
                node: "local".to_string(),
                model: "Coder-32B-Instruct".to_string(),
                token_kind: SwarmTokenKind::Output,
                text: "Checked char_indices truncation guards.\nZero unsafe blocks detected; all clips bounded.".to_string(),
                decode_tps: 96.5,
            },
            None,
        );

        // Ring 2 Petal 1C (4th concurrent local thread: bench-runner)
        self.live_graph.ingest_event(
            &SwarmEvent::Dispatch {
                ts_ms: base_ts + 175,
                request_id: petal1c_req.clone(),
                correlation_id: Some(format!("corr-{petal1c_req}")),
                parent_request_id: None,
                orchestrator: "Antigravity".to_string(),
                agent_name: Some("bench-runner".to_string()),
                node: "local".to_string(),
                backend: BackendKind::Unsloth,
                model: "Coder-32B-Instruct".to_string(),
                asked_model: "local/Coder-32B-Instruct".to_string(),
                task_type: Some("bench".to_string()),
                peer_access: None,
                route_reason: Some("4th parallel slot saturating local KV batching".to_string()),
                attempt: Some(1),
                prompt_preview: "Benchmark 60fps Bezier particle draw budget at 14 concurrent comets across 4 braided strands.".to_string(),
                system_preview: None,
                stream: true,
                trace_id: Some(format!("demo-trace-{bid}-1c")),
                span_id: Some("span-local-1c".to_string()),
            },
            None,
        );
        self.live_graph.ingest_event(
            &SwarmEvent::Token {
                ts_ms: base_ts + 295,
                request_id: petal1c_req.clone(),
                correlation_id: None,
                node: "local".to_string(),
                model: "Coder-32B-Instruct".to_string(),
                token_kind: SwarmTokenKind::Output,
                text: "bench_frame(strands=4, comets=42)\n=> frame_ms=1.84ms (540fps headroom)".to_string(),
                decode_tps: 93.5,
            },
            None,
        );

        // Ring 1 Pod 2 ([GPU-RIG] peer GPU in distinct Apple Purple) — Deep Thinking
        self.live_graph.ingest_event(
            &SwarmEvent::Dispatch {
                ts_ms: base_ts + 40,
                request_id: pod2_req.clone(),
                correlation_id: Some(format!("corr-{pod2_req}")),
                parent_request_id: None,
                orchestrator: "Antigravity".to_string(),
                agent_name: Some("architect".to_string()),
                node: "gpu-rig".to_string(),
                backend: BackendKind::Strata,
                model: "Reasoner-70B-MoE".to_string(),
                asked_model: "gpu-rig/Reasoner-70B-MoE".to_string(),
                task_type: Some("plan".to_string()),
                peer_access: None,
                route_reason: Some("Highest reasoning pass@1 on remote GPU cluster".to_string()),
                attempt: Some(1),
                prompt_preview: "Design refracting Liquid Glass paint order so glowing Bezier packets visibly bend behind frosted node rims.".to_string(),
                system_preview: Some("Evaluate shader compositing order, backdrop refraction depth, and OLED contrast.".to_string()),
                stream: true,
                trace_id: Some(format!("demo-trace-{bid}-2")),
                span_id: Some("span-rig-1".to_string()),
            },
            None,
        );
        self.live_graph.ingest_event(
            &SwarmEvent::Token {
                ts_ms: base_ts + 180,
                request_id: pod2_req.clone(),
                correlation_id: None,
                node: "gpu-rig".to_string(),
                model: "Reasoner-70B-MoE".to_string(),
                token_kind: SwarmTokenKind::Thinking,
                text: "1. Paint OLED dot-grid + radial ambient halo first.\n2. Paint braided Bezier wires + comets on same layer.\n3. Submit Glass::new().glow(entry_port, intensity) over conduits.".to_string(),
                decode_tps: 58.6,
            },
            None,
        );

        // Ring 2 Petal 2A (child subagent under gpu-rig)
        self.live_graph.ingest_event(
            &SwarmEvent::Dispatch {
                ts_ms: base_ts + 190,
                request_id: petal2a_req.clone(),
                correlation_id: Some(format!("corr-{petal2a_req}")),
                parent_request_id: Some(pod2_req.clone()),
                orchestrator: "Antigravity".to_string(),
                agent_name: Some("shader-audit".to_string()),
                node: "gpu-rig".to_string(),
                backend: BackendKind::Strata,
                model: "Reasoner-70B-MoE".to_string(),
                asked_model: "gpu-rig/Reasoner-70B-MoE".to_string(),
                task_type: Some("audit".to_string()),
                peer_access: None,
                route_reason: Some("Delegated WGSL refraction verification".to_string()),
                attempt: Some(1),
                prompt_preview: "Verify GlassInst glow_pos and rim_width scaling at 2x HiDPI.".to_string(),
                system_preview: None,
                stream: true,
                trace_id: Some(format!("demo-trace-{bid}-2a")),
                span_id: Some("span-rig-2a".to_string()),
            },
            None,
        );
        self.live_graph.ingest_event(
            &SwarmEvent::Token {
                ts_ms: base_ts + 290,
                request_id: petal2a_req.clone(),
                correlation_id: None,
                node: "gpu-rig".to_string(),
                model: "Reasoner-70B-MoE".to_string(),
                token_kind: SwarmTokenKind::ToolCall,
                text: "inspect_shader(pass=\"glass_refract\", hidpi=2.0)\n=> rim_width OK".to_string(),
                decode_tps: 44.1,
            },
            None,
        );

        // Ring 1 Pod 3 ([KIMI] crescent emblem in #38BDF8) — Prompting with flying PromptPacket!
        self.live_graph.ingest_event(
            &SwarmEvent::Dispatch {
                ts_ms: base_ts + 80,
                request_id: pod3_req.clone(),
                correlation_id: Some(format!("corr-{pod3_req}")),
                parent_request_id: None,
                orchestrator: "Antigravity".to_string(),
                agent_name: Some("doc-synth".to_string()),
                node: "kimi".to_string(),
                backend: BackendKind::Remote,
                model: "kimi-k2.5".to_string(),
                asked_model: "kimi/kimi-k2.5".to_string(),
                task_type: Some("review".to_string()),
                peer_access: None,
                route_reason: Some("Long-context cloud BYOK synthesis route".to_string()),
                attempt: Some(1),
                prompt_preview: "Summarize live endpoint latency percentiles and highlight any prompt anomalies across the fleet.".to_string(),
                system_preview: Some("Output concise engineering bullet points.".to_string()),
                stream: true,
                trace_id: Some(format!("demo-trace-{bid}-3")),
                span_id: Some("span-kimi-1".to_string()),
            },
            None,
        );

        // Ring 1 Pod 4 ([CLAUDE] terracotta 8-ray starburst #D97757) — Done
        self.live_graph.ingest_event(
            &SwarmEvent::Dispatch {
                ts_ms: base_ts - 640,
                request_id: pod4_req.clone(),
                correlation_id: Some(format!("corr-{pod4_req}")),
                parent_request_id: None,
                orchestrator: "Antigravity".to_string(),
                agent_name: Some("spec-review".to_string()),
                node: "claude".to_string(),
                backend: BackendKind::Remote,
                model: "claude-sonnet-4".to_string(),
                asked_model: "anthropic/claude-sonnet-4".to_string(),
                task_type: Some("plan".to_string()),
                peer_access: None,
                route_reason: Some("Architecture critique via cloud BYOK".to_string()),
                attempt: Some(1),
                prompt_preview: "Review replay idle-gap compression bounds and verify zero UI clutter in Live mode.".to_string(),
                system_preview: None,
                stream: true,
                trace_id: Some(format!("demo-trace-{bid}-4")),
                span_id: Some("span-claude-1".to_string()),
            },
            None,
        );
        self.live_graph.ingest_event(
            &SwarmEvent::Token {
                ts_ms: base_ts - 480,
                request_id: pod4_req.clone(),
                correlation_id: None,
                node: "claude".to_string(),
                model: "claude-sonnet-4".to_string(),
                token_kind: SwarmTokenKind::Output,
                text: "Replay compression approved: gaps >2.5s collapse to 0.5s.\nLive mode retains 0px bottom chrome.".to_string(),
                decode_tps: 148.0,
            },
            None,
        );
        self.live_graph.ingest_event(
            &SwarmEvent::Complete {
                ts_ms: base_ts - 110,
                request_id: pod4_req.clone(),
                correlation_id: None,
                node: "claude".to_string(),
                model: "claude-sonnet-4".to_string(),
                ok: true,
                status_code: 200,
                latency_ms: 530.0,
                ttft_ms: Some(46.0),
                decode_tps: 148.0,
                prompt_tokens: 312,
                completion_tokens: 94,
                reasoning_tokens: 0,
                error: None,
                trace_id: Some(format!("demo-trace-{bid}-4")),
            },
            None,
        );

        // Clean demo sparks: Core edit spark (tethered to Antigravity Core) + Local Pod verify PASS spark
        // Plus real flint-and-steel ballistic spark burst stepped ~0.12s forward for instant visual strike!
        self.live_graph.sparks.clear();
        self.live_graph.flint_particles.clear();
        self.live_graph.flint_flashes.clear();
        let agy_key = SwarmGraph::normalize_orch_key("Antigravity");
        self.live_graph.spawn_or_refresh_spark(
            SparkAnchor::Core(agy_key.clone()),
            SparkKind::Tool,
            "✎ swarm.rs".to_string(),
            "edit_file: crates/murmur-gui/src/tabs/swarm.rs — full-color logos, flint sparks & draggable Cores".to_string(),
            base_ts + 250,
        );
        let local_ep = pod_key_for_core(&agy_key, "local", "Coder-32B-Instruct");
        self.live_graph.spawn_or_refresh_spark(
            SparkAnchor::Pod(local_ep),
            SparkKind::VerifyPass,
            "✓ cargo test".to_string(),
            "Attempt 1 PASSED: cargo test -p murmur-gui --lib (all unit tests green)".to_string(),
            base_ts + 310,
        );

        let mut demo_pod_curves: Vec<(String, f32, bool)> = Vec::new();
        for pod in self.live_graph.pods.values() {
            let (active_threads, combined_tps, _) = self.live_graph.pod_endpoint_stats(pod);
            let peak = if combined_tps > 0.0 {
                combined_tps as f32
            } else {
                self.live_graph
                    .runs
                    .get(&pod.primary_run_id)
                    .map(|r| r.effective_tps() as f32)
                    .unwrap_or(0.0)
            };
            demo_pod_curves.push((pod.id.clone(), peak, active_threads > 0));
        }
        const DEMO_ACTIVE_SHAPE: [f32; 16] = [
            0.18, 0.34, 0.56, 0.72, 0.85, 0.91, 0.88, 0.95, 1.00, 0.94, 0.97, 0.92, 0.99, 0.96,
            1.02, 1.00,
        ];
        const DEMO_DONE_SHAPE: [f32; 16] = [
            0.15, 0.45, 0.82, 0.98, 1.00, 0.94, 0.96, 0.89, 0.76, 0.42, 0.12, 0.0, 0.0, 0.0, 0.0,
            0.0,
        ];
        for (pid, peak, is_active) in demo_pod_curves {
            if let Some(pod) = self.live_graph.pods.get_mut(&pid) {
                pod.spawn_t = 1.0;
                pod.fade_t = 1.0;
                pod.flash_t = 0.85;
                pod.tps_history.clear();
                if peak > 1.0 {
                    let shape = if is_active {
                        &DEMO_ACTIVE_SHAPE
                    } else {
                        &DEMO_DONE_SHAPE
                    };
                    for &m in shape {
                        pod.tps_history.push_back(peak * m);
                    }
                }
            }
        }
        let demo_fleet_peak: f32 = self
            .live_graph
            .runs
            .values()
            .filter(|r| !r.phase.is_terminal())
            .map(|r| r.effective_tps() as f32)
            .sum();
        self.live_graph.fleet_tps_history.clear();
        if demo_fleet_peak > 1.0 {
            for &m in &DEMO_ACTIVE_SHAPE {
                self.live_graph.fleet_tps_history.push_back(demo_fleet_peak * m);
            }
        }
        for petal in self.live_graph.petals.values_mut() {
            petal.spawn_t = 1.0;
            petal.fade_t = 1.0;
            petal.flash_t = 0.85;
        }
        for sp in self.live_graph.sparks.values_mut() {
            sp.spawn_t = 1.0;
            sp.fade_t = 1.0;
        }
        for wire in self.live_graph.wire_anims.values_mut() {
            wire.travel_t = 1.0;
            wire.impact_triggered = true;
            wire.prompt_packet = None;
        }
        if let Some(kimi_wire) = self.live_graph.wire_anims.get_mut(&pod3_req) {
            kimi_wire.prompt_packet = Some(PromptPacket {
                t: 0.55,
                speed: 0.95,
                snippet: "Summarize latency…".to_string(),
            });
        }

        self.live_graph.solve_layout_immediate(None);
        self.live_graph.seed_initial_particles_for_all_wires();
        self.pending_fit_all = true;

        self.demo_sim = DemoSimState {
            active: true,
            elapsed: 0.0,
            step_accum: 0.0,
            burst_id: bid,
            token_cursor: 0,
            spawned_followup: false,
            pod1_req,
            petal1a_req,
            petal1b_req,
            petal1c_req,
            pod2_req,
            petal2a_req,
            pod3_req,
        };
    }

    /// Enters Replay mode for headless screenshot verification (using `live.swarm_replay_spans`
    /// when present, or a realistic multi-brand overnight synthetic span trace when offline).
    pub fn enter_replay_mode_for_demo(&mut self, live: &LiveDataState) {
        self.mode = SwarmMode::Replay;
        self.selection = None;
        self.replay.window_idx = 1; // 6H
        self.replay.speed_idx = 1; // 30×
        self.replay.playing = true;

        if !live.swarm_replay_spans.is_empty() {
            self.replay.demo_synthetic = false;
            self.replay.last_replay_gen = live.swarm_replay_gen;
            self.replay.schedule = ReplaySchedule::build(&live.swarm_replay_spans);
        } else {
            self.replay.demo_synthetic = true;
            let synth = build_demo_replay_spans();
            self.replay.schedule = ReplaySchedule::build(&synth);
        }

        let target_s = (self.replay.schedule.total_compressed_s * 0.52).max(0.4);
        self.seek_replay(target_s, live.snapshot.as_ref());
        self.pending_fit_all = true;
    }

    /// Selects the primary Orchestrator Core (opens the Core Inspector).
    pub fn select_core(&mut self) {
        let key = self
            .active_graph()
            .active_cores()
            .into_iter()
            .next()
            .map(|(k, _, _)| k)
            .unwrap_or_else(|| SwarmGraph::normalize_orch_key(&self.active_graph().orchestrator.name));
        self.selection = Some(SwarmSelection::Core(key));
        self.last_drawn_selection = self.selection.clone();
        self.camera.inspector_open_t = 1.0;
    }

    /// Selects the first visible Ring-1 wire (opens the Wire Route & Dispatch Inspector).
    pub fn select_first_wire(&mut self) {
        if let Some(pod) = self.active_graph().ordered_pods().into_iter().next() {
            self.selection = Some(SwarmSelection::Wire(pod.primary_run_id.clone()));
            self.last_drawn_selection = self.selection.clone();
            self.camera.inspector_open_t = 1.0;
        }
    }

    /// Selects the first visible Ring-1 Endpoint Pod (opens the Endpoint Stream Inspector).
    pub fn select_first_pod(&mut self) {
        if let Some(pod) = self.active_graph().ordered_pods().into_iter().next() {
            self.selection = Some(SwarmSelection::Pod(pod.id.clone()));
            self.last_drawn_selection = self.selection.clone();
            self.camera.inspector_open_t = 1.0;
        }
    }

    pub(super) fn clear_active_topology(&mut self) {
        self.active_graph_mut().clear();
        self.selection = None;
        self.focused_core_key = None;
        self.hovered = HitTarget::Background;
        self.drag = None;
        if self.mode == SwarmMode::Live {
            self.demo_sim.active = false;
        }
    }

    pub(super) fn dragged_entity_key(&self) -> Option<String> {
        let d = self.drag.as_ref()?;
        if !d.moved {
            return None;
        }
        match &d.target {
            HitTarget::Pod(id) => Some(format!("pod:{id}")),
            HitTarget::Petal(id) => Some(format!("petal:{id}")),
            HitTarget::TaskOrb(id) => Some(format!("task:{id}")),
            _ => None,
        }
    }

    // -----------------------------------------------------------------------
    // Live Data Ingestion & Replay Sync
    // -----------------------------------------------------------------------

    pub(super) fn upsert_live_orchestrator_if_newer(
        &mut self,
        orch: &SwarmOrchestratorState,
        force: bool,
    ) {
        let clean = orch.name.trim();
        if clean.is_empty() {
            return;
        }
        let key = SwarmGraph::normalize_orch_key(clean);
        let prev = self
            .last_ingested_orch_ts
            .get(&key)
            .copied()
            .unwrap_or(i64::MIN);
        if force || orch.updated_at_ms > prev {
            self.last_ingested_orch_ts
                .insert(key, orch.updated_at_ms.max(prev));
            self.live_graph.upsert_orchestrator(orch);
        }
    }

    pub(super) fn ingest_live(&mut self, live: &LiveDataState) {
        let snap = live.snapshot.as_ref();
        self.live_graph.refresh_pod_brands_from_snapshot(snap);

        if live.swarm_hydration_gen != self.last_hydration_gen {
            self.last_hydration_gen = live.swarm_hydration_gen;
            for orch in &live.swarm_orchestrators {
                self.upsert_live_orchestrator_if_newer(orch, true);
            }
            if live.swarm_orchestrator.updated_at_ms > 0 || !live.swarm_hydrated_runs.is_empty() {
                self.demo_sim.active = false;
                if live.swarm_orchestrator.updated_at_ms
                    >= self.live_graph.orchestrator.updated_at_ms
                {
                    self.live_graph.orchestrator = live.swarm_orchestrator.clone();
                    if live.swarm_orchestrators.is_empty() {
                        self.upsert_live_orchestrator_if_newer(&live.swarm_orchestrator, true);
                    }
                }
                self.live_graph
                    .hydrate_from_summaries(&live.swarm_hydrated_runs, snap);
            }
        } else {
            for orch in &live.swarm_orchestrators {
                self.upsert_live_orchestrator_if_newer(orch, false);
            }
            if live.swarm_orchestrator.updated_at_ms > self.live_graph.orchestrator.updated_at_ms {
                self.live_graph.orchestrator = live.swarm_orchestrator.clone();
            }
        }

        // /tasks is authoritative even with no runs or orchestrator pulses.
        // Apply only newer task events after a snapshot (e.g. when reopening the tab).
        if live.task_snapshot.is_some() && live.task_snapshot_gen != self.last_task_snapshot_gen {
            self.last_task_snapshot_gen = live.task_snapshot_gen;
            if !live.scheduled_tasks.is_empty() && self.demo_sim.active {
                self.demo_sim.active = false;
                self.live_graph.clear();
            }
            if !self.demo_sim.active {
                self.live_graph.sync_tasks(&live.scheduled_tasks);
            }
        }
        if live.swarm_last_seq < self.last_seen_seq {
            self.last_seen_seq = 0;
        }

        let mut ingested_any = false;
        for seq_ev in &live.swarm_events {
            if seq_ev.seq > self.last_seen_seq {
                self.last_seen_seq = seq_ev.seq;
                if matches!(seq_ev.event, SwarmEvent::TaskOrb { .. })
                    && live.task_snapshot.is_some_and(|seq| seq_ev.seq <= seq)
                {
                    continue;
                }
                if !ingested_any && self.demo_sim.active {
                    self.live_graph.clear();
                    self.demo_sim.active = false;
                }
                self.live_graph.ingest_event(&seq_ev.event, snap);
                ingested_any = true;
            }
        }

        if live.lending.is_none() && !self.live_graph.presence.connected.is_empty() && self.mode == SwarmMode::Live {
            if matches!(&self.selection, Some(SwarmSelection::Core(key)) if self.live_graph.presence.peer(key).is_some()) {
                self.selection = None;
                self.last_drawn_selection = None;
            }
            if self.focused_core_key.as_ref().is_some_and(|k| self.live_graph.presence.peer(k).is_some()) {
                self.focused_core_key = None;
            }
        }
        self.live_graph.sync_lending(live, chrono::Utc::now().timestamp().max(0) as u64);

        // Sync Replay schedule when fresh spans arrive from SQLite
        if live.swarm_replay_gen != self.replay.last_replay_gen {
            self.replay.last_replay_gen = live.swarm_replay_gen;
            self.replay.demo_synthetic = false;
            self.replay.schedule = ReplaySchedule::build(&live.swarm_replay_spans);
            if self.mode == SwarmMode::Replay {
                self.replay.playhead_s = 0.0;
                self.replay.playing = !self.replay.schedule.items.is_empty();
                self.seek_replay(0.0, snap);
                self.pending_fit_all = true;
            }
        }
    }

    pub(super) fn seek_replay(&mut self, target_s: f32, snapshot: Option<&DashboardSnapshot>) {
        let total = self.replay.schedule.total_compressed_s.max(0.0);
        let clamped = target_s.clamp(0.0, total);
        self.replay.playhead_s = clamped;
        self.replay.emitted_dispatches.clear();
        self.replay.emitted_tokens.clear();
        self.replay.emitted_completes.clear();
        self.replay_graph.clear();

        self.replay_graph.orchestrator = SwarmOrchestratorState {
            name: "Replay Timelapse".to_string(),
            goal: Some(format!(
                "{} spans across {} compressed timeline",
                self.replay.schedule.items.len(),
                REPLAY_WINDOW_LABELS[self.replay.window_idx]
            )),
            status: if self.replay.playing {
                "active".to_string()
            } else {
                "paused".to_string()
            },
            active_task: None,
            detail: None,
            session_id: Some("sqlite-replay".to_string()),
            updated_at_ms: self.replay.schedule.wall_ms_at(clamped).unwrap_or(0),
            ..Default::default()
        };

        // Process recent & active events in strict chronological order (Complete before Dispatch
        // on equal timestamps) so sequential calls NEVER overlap into fake Ring-2 petals.
        let items = self.replay.schedule.items.clone();
        let mut events: Vec<(f32, u8, usize)> = Vec::new();
        for (idx, item) in items.iter().enumerate() {
            if item.comp_start_s > clamped {
                continue;
            }
            let completed_ago = clamped - item.comp_end_s;
            if completed_ago > 18.0 {
                self.replay
                    .emitted_dispatches
                    .insert(item.span.span_id.clone());
                self.replay
                    .emitted_tokens
                    .insert(item.span.span_id.clone());
                self.replay
                    .emitted_completes
                    .insert(item.span.span_id.clone());
                continue;
            }
            events.push((item.comp_start_s, 1, idx));
            if item.comp_token_s <= clamped {
                events.push((item.comp_token_s, 2, idx));
            }
            if item.comp_end_s <= clamped {
                events.push((item.comp_end_s, 0, idx));
            }
        }
        events.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)).then_with(|| a.2.cmp(&b.2)));

        for (_, kind, idx) in events {
            let item = &items[idx];
            let sid = &item.span.span_id;
            match kind {
                0 => {
                    self.replay.emitted_completes.insert(sid.clone());
                    self.replay_graph
                        .ingest_event(&span_to_complete_event(&item.span), snapshot);
                }
                1 => {
                    self.replay.emitted_dispatches.insert(sid.clone());
                    self.replay_graph
                        .ingest_event(&span_to_dispatch_event(&item.span), snapshot);
                }
                _ => {
                    self.replay.emitted_tokens.insert(sid.clone());
                    self.replay_graph
                        .ingest_event(&span_to_token_event(&item.span), snapshot);
                }
            }
        }

        // Prune stale historical petals that already completed well before the seek head
        // (keep active petals, petals completed within 2.5s, and recent error petals within 5.0s).
        let stale_petals: Vec<String> = items
            .iter()
            .filter(|it| {
                let ago = clamped - it.comp_end_s;
                let max_trail = if !it.span.status_ok { 5.0 } else { 2.5 };
                ago > max_trail && self.replay_graph.petals.contains_key(&it.span.span_id)
            })
            .map(|it| it.span.span_id.clone())
            .collect();
        for sid in stale_petals {
            self.replay_graph.petals.remove(&sid);
            self.replay_graph.wire_anims.remove(&sid);
        }

        for item in &items {
            if item.comp_start_s > clamped {
                continue;
            }
            if let Some(w) = self.replay_graph.wire_anims.get_mut(&item.span.span_id) {
                if item.comp_end_s <= clamped {
                    w.travel_t = 1.0;
                    w.impact_triggered = true;
                    w.prompt_packet = None;
                } else {
                    let flight = clamped - item.comp_start_s;
                    w.travel_t = (flight / 0.35).clamp(0.35, 1.0);
                    w.impact_triggered = w.travel_t >= 0.95;
                    if flight < 0.95 {
                        w.prompt_packet = Some(PromptPacket {
                            t: (flight / 0.95).clamp(0.12, 0.88),
                            speed: 0.95,
                            snippet: truncate_chars(
                                &collapse_whitespace(&item.span.input_preview),
                                20,
                            ),
                        });
                    } else {
                        w.prompt_packet = None;
                    }
                }
            }
        }

        for pod in self.replay_graph.pods.values_mut() {
            pod.spawn_t = 1.0;
        }
        for petal in self.replay_graph.petals.values_mut() {
            petal.spawn_t = 1.0;
        }
        for sp in self.replay_graph.sparks.values_mut() {
            sp.spawn_t = 1.0;
        }
        self.replay_graph.solve_layout_immediate(None);
        self.replay_graph.seed_initial_particles_for_all_wires();
    }

    pub(super) fn advance_replay(&mut self, dt: f32, snapshot: Option<&DashboardSnapshot>) -> bool {
        if self.mode != SwarmMode::Replay
            || !self.replay.playing
            || self.replay.scrub_dragging
            || self.replay.schedule.items.is_empty()
        {
            return false;
        }
        let speed_rate = REPLAY_SPEEDS[self.replay.speed_idx];
        self.replay.playhead_s += dt * speed_rate;
        let total = self.replay.schedule.total_compressed_s;
        if self.replay.playhead_s >= total {
            self.replay.playhead_s = total;
            self.replay.playing = false;
        }

        let head = self.replay.playhead_s;
        let items = self.replay.schedule.items.clone();
        // Sort all due events chronologically (Complete=0 before Dispatch=1 before Token=2)
        // so high-speed frame steps faithfully preserve true wall-clock concurrency.
        let mut due: Vec<(f32, u8, usize)> = Vec::new();
        for (idx, item) in items.iter().enumerate() {
            let sid = &item.span.span_id;
            if item.comp_start_s <= head && !self.replay.emitted_dispatches.contains(sid) {
                due.push((item.comp_start_s, 1, idx));
            }
            if item.comp_token_s <= head && !self.replay.emitted_tokens.contains(sid) {
                due.push((item.comp_token_s, 2, idx));
            }
            if item.comp_end_s <= head && !self.replay.emitted_completes.contains(sid) {
                due.push((item.comp_end_s, 0, idx));
            }
        }
        due.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)).then_with(|| a.2.cmp(&b.2)));

        for (_, kind, idx) in due {
            let item = &items[idx];
            let sid = &item.span.span_id;
            match kind {
                0 => {
                    self.replay.emitted_completes.insert(sid.clone());
                    self.replay_graph
                        .ingest_event(&span_to_complete_event(&item.span), snapshot);
                }
                1 => {
                    self.replay.emitted_dispatches.insert(sid.clone());
                    self.replay_graph
                        .ingest_event(&span_to_dispatch_event(&item.span), snapshot);
                }
                _ => {
                    self.replay.emitted_tokens.insert(sid.clone());
                    self.replay_graph
                        .ingest_event(&span_to_token_event(&item.span), snapshot);
                }
            }
        }
        self.replay_graph.orchestrator.updated_at_ms =
            self.replay.schedule.wall_ms_at(head).unwrap_or(0);
        true
    }

    // -----------------------------------------------------------------------
    // Synthetic Demo Burst Simulation (~10s multi-node live token stream)
    // -----------------------------------------------------------------------

    pub(super) fn tick_demo_sim(&mut self, dt: f32) {
        if self.mode != SwarmMode::Live || !self.demo_sim.active {
            return;
        }
        self.demo_sim.elapsed += dt;
        self.demo_sim.step_accum += dt;

        const STEP_INTERVAL: f32 = 0.28;
        if self.demo_sim.step_accum < STEP_INTERVAL {
            return;
        }
        self.demo_sim.step_accum -= STEP_INTERVAL;
        self.demo_sim.token_cursor += 1;
        let step = self.demo_sim.token_cursor;
        let ts = chrono::Utc::now().timestamp_millis();

        const LOCAL_CODE_CHUNKS: &[&str] = &[
            "\n    let min_x = (a.size.x + b.size.x) * 0.5 + pad;",
            "\n    let min_y = (a.size.y + b.size.y) * 0.5 + pad;",
            "\n    let ox = min_x - dx.abs(); let oy = min_y - dy.abs();",
            "\n    if ox > 0.0 && oy > 0.0 { separate_axis(a, b, ox, oy); }",
            "\n    // Verified: zero overlaps across pods, petals & sparks",
        ];
        const VERIFIER_THINK_CHUNKS: &[&str] = &[
            "\nAsserting pairwise clearance >= 28.0pt across 10 nodes...",
            "\nCore clearance check: min dist = 36.4pt >= 32.0pt OK.",
            "\nChecking hover-pin freeze during cooldown fade...",
            "\nAll invariants passed deterministically.",
        ];
        const NYX_THINK_CHUNKS: &[&str] = &[
            "\nEvaluating Bezier tangent stiffness: k = (dist * 0.36).clamp(38, 140).",
            "\nEntry port glow feeds Glass::glow(port_px, 0.85) for real rim caustic.",
            "\nSubagent petal fan angle 0.56 rad prevents arc crossover.",
            "\nSwitching from reasoning to final architecture spec...",
        ];
        const NYX_OUT_CHUNKS: &[&str] = &[
            "Refracting Glass Pipeline Ready:\n",
            "- Pass 1: OLED #000000 dot-grid + radial Core aura\n",
            "- Pass 2: Braided Bezier conduits & kinetic comets\n",
            "- Pass 3: Liquid Glass nodes with brand medallions\n",
        ];
        const KIMI_OUT_CHUNKS: &[&str] = &[
            "Fleet Latency Summary:\n",
            "- [LOCAL] Coder-32B: 4 threads · 391 tok/s combined\n",
            "- [NYX] Reasoner-70B: deep reasoning 61 tok/s\n",
            "- [KIMI] kimi-k2.5: cloud BYOK stream nominal\n",
        ];

        if self.demo_sim.elapsed < 7.8 {
            let chunk = LOCAL_CODE_CHUNKS[step % LOCAL_CODE_CHUNKS.len()];
            let req = self.demo_sim.pod1_req.clone();
            self.live_graph.ingest_event(
                &SwarmEvent::Token {
                    ts_ms: ts,
                    request_id: req,
                    correlation_id: None,
                    node: "local".to_string(),
                    model: "Coder-32B-Instruct".to_string(),
                    token_kind: SwarmTokenKind::Output,
                    text: chunk.to_string(),
                    decode_tps: 122.0 + ((step % 5) as f64) * 3.1,
                },
                None,
            );
        } else if self
            .live_graph
            .runs
            .get(&self.demo_sim.pod1_req)
            .is_some_and(|r| !r.phase.is_terminal())
        {
            let req = self.demo_sim.pod1_req.clone();
            self.live_graph.ingest_event(
                &SwarmEvent::Complete {
                    ts_ms: ts,
                    request_id: req,
                    correlation_id: None,
                    node: "local".to_string(),
                    model: "Coder-32B-Instruct".to_string(),
                    ok: true,
                    status_code: 200,
                    latency_ms: 7820.0,
                    ttft_ms: Some(42.0),
                    decode_tps: 128.4,
                    prompt_tokens: 684,
                    completion_tokens: 412,
                    reasoning_tokens: 128,
                    error: None,
                    trace_id: None,
                },
                None,
            );
        }

        if self.demo_sim.elapsed < 3.6 {
            let chunk = VERIFIER_THINK_CHUNKS[step % VERIFIER_THINK_CHUNKS.len()];
            let req = self.demo_sim.petal1a_req.clone();
            self.live_graph.ingest_event(
                &SwarmEvent::Token {
                    ts_ms: ts,
                    request_id: req,
                    correlation_id: None,
                    node: "local".to_string(),
                    model: "Coder-32B-Instruct".to_string(),
                    token_kind: SwarmTokenKind::Thinking,
                    text: chunk.to_string(),
                    decode_tps: 76.0 + (step % 4) as f64 * 2.0,
                },
                None,
            );
        } else if self.demo_sim.elapsed < 5.8 {
            let req = self.demo_sim.petal1a_req.clone();
            self.live_graph.ingest_event(
                &SwarmEvent::Token {
                    ts_ms: ts,
                    request_id: req,
                    correlation_id: None,
                    node: "local".to_string(),
                    model: "Coder-32B-Instruct".to_string(),
                    token_kind: SwarmTokenKind::Output,
                    text: format!("\ntest swarm_case_{step} ... ok"),
                    decode_tps: 108.5,
                },
                None,
            );
        } else if self
            .live_graph
            .runs
            .get(&self.demo_sim.petal1a_req)
            .is_some_and(|r| !r.phase.is_terminal())
        {
            let req = self.demo_sim.petal1a_req.clone();
            self.live_graph.ingest_event(
                &SwarmEvent::Complete {
                    ts_ms: ts,
                    request_id: req,
                    correlation_id: None,
                    node: "local".to_string(),
                    model: "Coder-32B-Instruct".to_string(),
                    ok: true,
                    status_code: 200,
                    latency_ms: 5810.0,
                    ttft_ms: Some(64.0),
                    decode_tps: 104.2,
                    prompt_tokens: 248,
                    completion_tokens: 186,
                    reasoning_tokens: 92,
                    error: None,
                    trace_id: None,
                },
                None,
            );
        }

        if self.demo_sim.elapsed >= 4.6
            && self
                .live_graph
                .runs
                .get(&self.demo_sim.petal1b_req)
                .is_some_and(|r| !r.phase.is_terminal())
        {
            let req = self.demo_sim.petal1b_req.clone();
            self.live_graph.ingest_event(
                &SwarmEvent::Complete {
                    ts_ms: ts,
                    request_id: req,
                    correlation_id: None,
                    node: "local".to_string(),
                    model: "Coder-32B-Instruct".to_string(),
                    ok: true,
                    status_code: 200,
                    latency_ms: 4610.0,
                    ttft_ms: Some(58.0),
                    decode_tps: 98.1,
                    prompt_tokens: 196,
                    completion_tokens: 118,
                    reasoning_tokens: 0,
                    error: None,
                    trace_id: None,
                },
                None,
            );
        }

        if self.demo_sim.elapsed < 6.9 {
            let req = self.demo_sim.petal1c_req.clone();
            let kind = if self.demo_sim.elapsed < 3.4 {
                SwarmTokenKind::ToolCall
            } else {
                SwarmTokenKind::Output
            };
            let txt = if kind == SwarmTokenKind::ToolCall {
                format!("\nsample_gpu_pass({step}) => p99=2.1ms")
            } else {
                format!(
                    "\nThread #4 throughput: {:.1} tok/s",
                    92.0 + (step % 4) as f64 * 2.6
                )
            };
            self.live_graph.ingest_event(
                &SwarmEvent::Token {
                    ts_ms: ts,
                    request_id: req,
                    correlation_id: None,
                    node: "local".to_string(),
                    model: "Coder-32B-Instruct".to_string(),
                    token_kind: kind,
                    text: txt,
                    decode_tps: 92.0 + (step % 4) as f64 * 2.6,
                },
                None,
            );
        } else if self
            .live_graph
            .runs
            .get(&self.demo_sim.petal1c_req)
            .is_some_and(|r| !r.phase.is_terminal())
        {
            let req = self.demo_sim.petal1c_req.clone();
            self.live_graph.ingest_event(
                &SwarmEvent::Complete {
                    ts_ms: ts,
                    request_id: req,
                    correlation_id: None,
                    node: "local".to_string(),
                    model: "Coder-32B-Instruct".to_string(),
                    ok: true,
                    status_code: 200,
                    latency_ms: 6910.0,
                    ttft_ms: Some(52.0),
                    decode_tps: 96.4,
                    prompt_tokens: 224,
                    completion_tokens: 172,
                    reasoning_tokens: 0,
                    error: None,
                    trace_id: None,
                },
                None,
            );
        }

        if self.demo_sim.elapsed < 4.5 {
            let chunk = NYX_THINK_CHUNKS[step % NYX_THINK_CHUNKS.len()];
            let req = self.demo_sim.pod2_req.clone();
            self.live_graph.ingest_event(
                &SwarmEvent::Token {
                    ts_ms: ts,
                    request_id: req,
                    correlation_id: None,
                    node: "NYX".to_string(),
                    model: "Reasoner-70B-MoE".to_string(),
                    token_kind: SwarmTokenKind::Thinking,
                    text: chunk.to_string(),
                    decode_tps: 58.0 + (step % 4) as f64 * 1.8,
                },
                None,
            );
        } else if self.demo_sim.elapsed < 9.2 {
            let chunk = NYX_OUT_CHUNKS[step % NYX_OUT_CHUNKS.len()];
            let req = self.demo_sim.pod2_req.clone();
            self.live_graph.ingest_event(
                &SwarmEvent::Token {
                    ts_ms: ts,
                    request_id: req,
                    correlation_id: None,
                    node: "NYX".to_string(),
                    model: "Reasoner-70B-MoE".to_string(),
                    token_kind: SwarmTokenKind::Output,
                    text: chunk.to_string(),
                    decode_tps: 64.5,
                },
                None,
            );
        } else if self
            .live_graph
            .runs
            .get(&self.demo_sim.pod2_req)
            .is_some_and(|r| !r.phase.is_terminal())
        {
            let req = self.demo_sim.pod2_req.clone();
            self.live_graph.ingest_event(
                &SwarmEvent::Complete {
                    ts_ms: ts,
                    request_id: req,
                    correlation_id: None,
                    node: "NYX".to_string(),
                    model: "Reasoner-70B-MoE".to_string(),
                    ok: true,
                    status_code: 200,
                    latency_ms: 9210.0,
                    ttft_ms: Some(112.0),
                    decode_tps: 62.3,
                    prompt_tokens: 940,
                    completion_tokens: 340,
                    reasoning_tokens: 260,
                    error: None,
                    trace_id: None,
                },
                None,
            );
        }

        if self.demo_sim.elapsed >= 6.5
            && self
                .live_graph
                .runs
                .get(&self.demo_sim.petal2a_req)
                .is_some_and(|r| !r.phase.is_terminal())
        {
            let req = self.demo_sim.petal2a_req.clone();
            self.live_graph.ingest_event(
                &SwarmEvent::Complete {
                    ts_ms: ts,
                    request_id: req,
                    correlation_id: None,
                    node: "NYX".to_string(),
                    model: "Reasoner-70B-MoE".to_string(),
                    ok: true,
                    status_code: 200,
                    latency_ms: 6520.0,
                    ttft_ms: Some(88.0),
                    decode_tps: 46.8,
                    prompt_tokens: 310,
                    completion_tokens: 144,
                    reasoning_tokens: 36,
                    error: None,
                    trace_id: None,
                },
                None,
            );
        }

        if self.demo_sim.elapsed >= 2.2 && self.demo_sim.elapsed < 8.4 {
            let chunk = KIMI_OUT_CHUNKS[step % KIMI_OUT_CHUNKS.len()];
            let req = self.demo_sim.pod3_req.clone();
            self.live_graph.ingest_event(
                &SwarmEvent::Token {
                    ts_ms: ts,
                    request_id: req,
                    correlation_id: None,
                    node: "kimi".to_string(),
                    model: "kimi-k2.5".to_string(),
                    token_kind: SwarmTokenKind::Output,
                    text: chunk.to_string(),
                    decode_tps: 168.0 + (step % 3) as f64 * 6.5,
                },
                None,
            );
        } else if self.demo_sim.elapsed >= 8.4
            && self
                .live_graph
                .runs
                .get(&self.demo_sim.pod3_req)
                .is_some_and(|r| !r.phase.is_terminal())
        {
            let req = self.demo_sim.pod3_req.clone();
            self.live_graph.ingest_event(
                &SwarmEvent::Complete {
                    ts_ms: ts,
                    request_id: req,
                    correlation_id: None,
                    node: "kimi".to_string(),
                    model: "kimi-k2.5".to_string(),
                    ok: true,
                    status_code: 200,
                    latency_ms: 8410.0,
                    ttft_ms: Some(184.0),
                    decode_tps: 174.5,
                    prompt_tokens: 418,
                    completion_tokens: 288,
                    reasoning_tokens: 0,
                    error: None,
                    trace_id: None,
                },
                None,
            );
        }

        if !self.demo_sim.spawned_followup && self.demo_sim.elapsed >= 1.4 {
            self.demo_sim.spawned_followup = true;
            let bid = self.demo_sim.burst_id;
            let req = format!("demo-{bid}-r2-sub-spec");
            let parent = self.demo_sim.pod2_req.clone();
            self.live_graph.ingest_event(
                &SwarmEvent::Dispatch {
                    ts_ms: ts,
                    request_id: req,
                    correlation_id: None,
                    parent_request_id: Some(parent),
                    orchestrator: "Antigravity".to_string(),
                    agent_name: Some("spec-check".to_string()),
                    node: "NYX".to_string(),
                    backend: BackendKind::Strata,
                    model: "Reasoner-70B-MoE".to_string(),
                    asked_model: "NYX/Reasoner-70B-MoE".to_string(),
                    task_type: Some("verify".to_string()),
                    peer_access: None,
                    route_reason: Some("Live dynamic child route deployment".to_string()),
                    attempt: Some(1),
                    prompt_preview: "Cross-check token ratio rings against live telemetry".to_string(),
                    system_preview: None,
                    stream: true,
                    trace_id: Some(format!("demo-trace-{bid}-2b")),
                    span_id: None,
                },
                None,
            );
        }

        if self.demo_sim.elapsed >= 10.0 {
            self.demo_sim.active = false;
            self.live_graph.orchestrator.status = "idle".to_string();
        }
    }

    pub(super) fn tick(&mut self, dt: f32, snapshot: Option<&DashboardSnapshot>) -> bool {
        self.anim_time += dt;
        self.tick_demo_sim(dt);
        let replay_advanced = self.advance_replay(dt, snapshot);

        let pinned_key = self.dragged_entity_key();
        let hovered = self.hovered.clone();
        let anim_time = self.anim_time;
        let mut sel = self.selection.clone();
        let mut focused_core = self.focused_core_key.clone();

        let replay_exit_scale = if !self.replay.playing {
            0.0
        } else {
            let speed = REPLAY_SPEEDS[self.replay.speed_idx];
            (speed / 10.0).powf(0.45).clamp(1.0, 3.2)
        };

        let graph_moving = match self.mode {
            SwarmMode::Live => self.live_graph.tick(
                dt,
                anim_time,
                1.0,
                pinned_key.as_deref(),
                &hovered,
                &mut sel,
                &mut focused_core,
            ),
            SwarmMode::Replay => self.replay_graph.tick(
                dt,
                anim_time,
                replay_exit_scale,
                pinned_key.as_deref(),
                &hovered,
                &mut sel,
                &mut focused_core,
            ),
        };
        self.selection = sel;
        self.focused_core_key = focused_core;

        let mut needs_fast_repaint = graph_moving || replay_advanced || self.demo_sim.active;

        // Smooth camera pan momentum, spring zoom & inspector slide-in
        let is_panning = self.drag.as_ref().is_some_and(|d| {
            d.moved
                && matches!(
                    d.target,
                    HitTarget::Background
                    | HitTarget::Wire(_)
                    | HitTarget::Spark(_)
                    | HitTarget::TaskOrb(_)
                )
        });
        if !is_panning && self.camera.pan_vel.length() > 1.5 {
            self.camera.target_pan += self.camera.pan_vel * dt;
            self.camera.pan_vel = self.camera.pan_vel * (-dt * 7.5).exp();
            needs_fast_repaint = true;
        } else if !is_panning {
            self.camera.pan_vel = Vec2::ZERO;
        }

        let cam_k = 1.0 - (-dt * 11.0).exp();
        let pan_diff = self.camera.target_pan - self.camera.pan;
        if pan_diff.length() > 0.2 {
            self.camera.pan += pan_diff * cam_k;
            needs_fast_repaint = true;
        } else {
            self.camera.pan = self.camera.target_pan;
        }

        let zoom_diff = self.camera.target_zoom - self.camera.zoom;
        if zoom_diff.abs() > 0.0015 {
            self.camera.zoom += zoom_diff * cam_k;
            needs_fast_repaint = true;
        } else {
            self.camera.zoom = self.camera.target_zoom;
        }

        let insp_target = if self.selection.is_some() { 1.0 } else { 0.0 };
        let insp_k = 1.0 - (-dt * 12.5).exp();
        if (insp_target - self.camera.inspector_open_t).abs() > 0.002 {
            self.camera.inspector_open_t += (insp_target - self.camera.inspector_open_t) * insp_k;
            needs_fast_repaint = true;
        } else {
            self.camera.inspector_open_t = insp_target;
            if self.selection.is_none() {
                self.last_drawn_selection = None;
            }
        }

        if self.selection.is_some() {
            self.last_drawn_selection = self.selection.clone();
        }

        needs_fast_repaint
    }

    pub(super) fn auto_arrange(&mut self) {
        let g = self.active_graph_mut();
        g.core_user_offsets.clear();
        for pod in g.pods.values_mut() {
            pod.user_offset = Vec2::ZERO;
        }
        for petal in g.petals.values_mut() {
            petal.user_offset = Vec2::ZERO;
        }
        for orb in g.task_orbs.values_mut() {
            orb.user_offset = Vec2::ZERO;
        }
        g.compute_desired_targets();
        g.resolve_layout_overlaps(true, None);
    }

    /// Seeds a 2-Project Same-Harness Multi-Core + Shared Endpoint Pod + Chained Sub-Orchestrator demo:
    /// - Core 1: `Antigravity · Local-AI-Dash` (`2 chats` badge) -> shared `[LOCAL] Qwen3-Coder-32B` & `[NOUS] Hermes-4-70B`
    /// - Core 2: `Antigravity · FuzzerLLM` -> shared `[LOCAL] Qwen3-Coder-32B` (dual color-coded wires!), `[COLAB] Ornith-1.5-122B`, & `[KIMI] kimi-k2.5` -> chained `[GEMINI] gemini-2.5-pro`
    /// - Both Cores strike fresh flint-and-steel command sparks tethered to their exact owning Core rims!
    pub fn seed_multicore_demo(&mut self) {
        self.mode = SwarmMode::Live;
        self.clear_active_topology();
        let ts = chrono::Utc::now().timestamp_millis();

        // Core 1: Antigravity · Local-AI-Dash (2 concurrent chat tabs merged into 1 Project Core!)
        self.live_graph.ingest_event(
            &SwarmEvent::OrchestratorPulse {
                ts_ms: ts,
                orchestrator: "Antigravity · Local-AI-Dash".to_string(),
                goal: Some("Multi-project Swarm UI, full-color logos & flint sparks".to_string()),
                status: "active".to_string(),
                active_task: Some("edit_file swarm.rs".to_string()),
                detail: Some("Upgrading multi-project Cores and flint-and-steel command sparks".to_string()),
                session_id: Some("agy-dash-chat-1".to_string()),
            },
            None,
        );
        self.live_graph.ingest_event(
            &SwarmEvent::OrchestratorPulse {
                ts_ms: ts + 5,
                orchestrator: "Antigravity · Local-AI-Dash".to_string(),
                goal: Some("Multi-project Swarm UI, full-color logos & flint sparks".to_string()),
                status: "active".to_string(),
                active_task: Some("edit_file swarm.rs".to_string()),
                detail: Some("Second chat tab verifying headless screenshots".to_string()),
                session_id: Some("agy-dash-chat-2".to_string()),
            },
            None,
        );
        self.live_graph.ingest_event(
            &SwarmEvent::Dispatch {
                ts_ms: ts + 10,
                request_id: "mc-agy-local".to_string(),
                correlation_id: Some("mc-agy-local".to_string()),
                parent_request_id: None,
                orchestrator: "Antigravity · Local-AI-Dash".to_string(),
                agent_name: Some("rust-worker".to_string()),
                node: "local".to_string(),
                backend: BackendKind::LlamaServer,
                model: "Qwen3-Coder-32B".to_string(),
                asked_model: "local/Qwen3-Coder-32B".to_string(),
                task_type: Some("code".to_string()),
                peer_access: None,
                route_reason: Some("Warm local llama.cpp slot shared across projects".to_string()),
                attempt: Some(1),
                prompt_preview: "Implement zero-copy SSE stream parser for OpenAI & Anthropic chunks.".to_string(),
                system_preview: None,
                stream: true,
                trace_id: Some("mc-trace-1".to_string()),
                span_id: None,
            },
            None,
        );
        self.live_graph.ingest_event(
            &SwarmEvent::Token {
                ts_ms: ts + 80,
                request_id: "mc-agy-local".to_string(),
                correlation_id: None,
                node: "local".to_string(),
                model: "Qwen3-Coder-32B".to_string(),
                token_kind: SwarmTokenKind::Output,
                text: "pub fn parse_sse_frame(buf: &[u8]) -> Option<Frame> { ... }".to_string(),
                decode_tps: 112.4,
            },
            None,
        );
        self.live_graph.ingest_event(
            &SwarmEvent::Dispatch {
                ts_ms: ts + 20,
                request_id: "mc-agy-nous".to_string(),
                correlation_id: Some("mc-agy-nous".to_string()),
                parent_request_id: None,
                orchestrator: "Antigravity · Local-AI-Dash".to_string(),
                agent_name: Some("nous-architect".to_string()),
                node: "nous".to_string(),
                backend: BackendKind::Remote,
                model: "Hermes-4-70B".to_string(),
                asked_model: "nous/Hermes-4-70B".to_string(),
                task_type: Some("plan".to_string()),
                peer_access: None,
                route_reason: Some("BYOK Nous Research reasoning endpoint".to_string()),
                attempt: Some(1),
                prompt_preview: "Audit loopback + Origin CSRF security invariants across local admin APIs.".to_string(),
                system_preview: None,
                stream: true,
                trace_id: Some("mc-trace-2".to_string()),
                span_id: None,
            },
            None,
        );
        self.live_graph.ingest_event(
            &SwarmEvent::Token {
                ts_ms: ts + 95,
                request_id: "mc-agy-nous".to_string(),
                correlation_id: None,
                node: "nous".to_string(),
                model: "Hermes-4-70B".to_string(),
                token_kind: SwarmTokenKind::Thinking,
                text: "Checking peer IP loopback guard + strict Origin allowlist on /api/v1/secrets.".to_string(),
                decode_tps: 74.2,
            },
            None,
        );

        // Core 2: Antigravity · FuzzerLLM (hits the SAME local GPU + Colab + Kimi -> Gemini!)
        self.live_graph.ingest_event(
            &SwarmEvent::OrchestratorPulse {
                ts_ms: ts + 30,
                orchestrator: "Antigravity · FuzzerLLM".to_string(),
                goal: Some("Fuzz harness synthesis across shared local GPU, Colab & Kimi".to_string()),
                status: "active".to_string(),
                active_task: Some("pytest harnesses".to_string()),
                detail: Some("Running Atheris grammar validation suite".to_string()),
                session_id: Some("agy-fuzz-chat-1".to_string()),
            },
            None,
        );
        // Contention on the SAME local GPU pod -> dual color-coded wires converge into ONE shared pod!
        self.live_graph.ingest_event(
            &SwarmEvent::Dispatch {
                ts_ms: ts + 35,
                request_id: "mc-fuzz-local-shared".to_string(),
                correlation_id: Some("mc-fuzz-local-shared".to_string()),
                parent_request_id: None,
                orchestrator: "Antigravity · FuzzerLLM".to_string(),
                agent_name: Some("fuzz-mutator".to_string()),
                node: "local".to_string(),
                backend: BackendKind::LlamaServer,
                model: "Qwen3-Coder-32B".to_string(),
                asked_model: "local/Qwen3-Coder-32B".to_string(),
                task_type: Some("fuzz".to_string()),
                peer_access: None,
                route_reason: Some("Shared local GPU concurrent KV slot".to_string()),
                attempt: Some(1),
                prompt_preview: "Mutate AST harness grammar to maximize branch coverage.".to_string(),
                system_preview: None,
                stream: true,
                trace_id: Some("mc-trace-shared".to_string()),
                span_id: None,
            },
            None,
        );
        self.live_graph.ingest_event(
            &SwarmEvent::Token {
                ts_ms: ts + 98,
                request_id: "mc-fuzz-local-shared".to_string(),
                correlation_id: None,
                node: "local".to_string(),
                model: "Qwen3-Coder-32B".to_string(),
                token_kind: SwarmTokenKind::Output,
                text: "def mutate_fdp(data): return fdp.ConsumeBytes(64)".to_string(),
                decode_tps: 94.6,
            },
            None,
        );
        self.live_graph.ingest_event(
            &SwarmEvent::Dispatch {
                ts_ms: ts + 38,
                request_id: "mc-fuzz-colab".to_string(),
                correlation_id: Some("mc-fuzz-colab".to_string()),
                parent_request_id: None,
                orchestrator: "Antigravity · FuzzerLLM".to_string(),
                agent_name: Some("colab-triage".to_string()),
                node: "colab".to_string(),
                backend: BackendKind::Remote,
                model: "Ornith-1.5-122B".to_string(),
                asked_model: "colab/Ornith-1.5-122B".to_string(),
                task_type: Some("triage".to_string()),
                peer_access: None,
                route_reason: Some("Ephemeral Google Colab Ultra GPU via :8000".to_string()),
                attempt: Some(1),
                prompt_preview: "Cluster sanitizer stack traces and rank exploitable root causes.".to_string(),
                system_preview: None,
                stream: true,
                trace_id: Some("mc-trace-colab".to_string()),
                span_id: None,
            },
            None,
        );
        self.live_graph.ingest_event(
            &SwarmEvent::Token {
                ts_ms: ts + 104,
                request_id: "mc-fuzz-colab".to_string(),
                correlation_id: None,
                node: "colab".to_string(),
                model: "Ornith-1.5-122B".to_string(),
                token_kind: SwarmTokenKind::Output,
                text: "Cluster #1: heap-buffer-overflow in decode_varint (high)".to_string(),
                decode_tps: 44.8,
            },
            None,
        );
        self.live_graph.ingest_event(
            &SwarmEvent::Dispatch {
                ts_ms: ts + 40,
                request_id: "mc-cc-kimi".to_string(),
                correlation_id: Some("mc-cc-kimi".to_string()),
                parent_request_id: None,
                orchestrator: "Antigravity · FuzzerLLM".to_string(),
                agent_name: Some("kimi-lead".to_string()),
                node: "kimi".to_string(),
                backend: BackendKind::Remote,
                model: "kimi-k2.5".to_string(),
                asked_model: "kimi/kimi-k2.5".to_string(),
                task_type: Some("orchestrate".to_string()),
                peer_access: None,
                route_reason: Some("Long-context sub-orchestrator delegated by FuzzerLLM".to_string()),
                attempt: Some(1),
                prompt_preview: "Synthesize workspace test coverage and dispatch Gemini to verify docs.".to_string(),
                system_preview: None,
                stream: true,
                trace_id: Some("mc-trace-3".to_string()),
                span_id: None,
            },
            None,
        );
        self.live_graph.ingest_event(
            &SwarmEvent::Token {
                ts_ms: ts + 110,
                request_id: "mc-cc-kimi".to_string(),
                correlation_id: None,
                node: "kimi".to_string(),
                model: "kimi-k2.5".to_string(),
                token_kind: SwarmTokenKind::Output,
                text: "Dispatching child verification pass to Gemini 2.5 Pro...".to_string(),
                decode_tps: 88.6,
            },
            None,
        );
        self.live_graph.ingest_event(
            &SwarmEvent::Dispatch {
                ts_ms: ts + 130,
                request_id: "mc-kimi-gemini-child".to_string(),
                correlation_id: Some("mc-kimi-gemini-child".to_string()),
                parent_request_id: Some("mc-cc-kimi".to_string()),
                orchestrator: "Antigravity · FuzzerLLM".to_string(),
                agent_name: Some("gemini-check".to_string()),
                node: "gemini".to_string(),
                backend: BackendKind::Remote,
                model: "gemini-2.5-pro".to_string(),
                asked_model: "gemini/gemini-2.5-pro".to_string(),
                task_type: Some("verify".to_string()),
                peer_access: None,
                route_reason: Some("Child subagent spawned by Kimi sub-orchestrator".to_string()),
                attempt: Some(1),
                prompt_preview: "Verify README install commands and MCP endpoint JSON schemas.".to_string(),
                system_preview: None,
                stream: true,
                trace_id: Some("mc-trace-3".to_string()),
                span_id: None,
            },
            None,
        );
        self.live_graph.ingest_event(
            &SwarmEvent::Token {
                ts_ms: ts + 190,
                request_id: "mc-kimi-gemini-child".to_string(),
                correlation_id: None,
                node: "gemini".to_string(),
                model: "gemini-2.5-pro".to_string(),
                token_kind: SwarmTokenKind::Output,
                text: "All 4 MCP tool schemas and install URLs verified.".to_string(),
                decode_tps: 104.2,
            },
            None,
        );

        self.live_graph.ingest_event(
            &SwarmEvent::TaskOrb {
                ts_ms: ts + 200,
                task: Box::new(ScheduledTaskRecord {
                    id: "mc-task-scan".to_string(),
                    name: "Log Scanner (5m)".to_string(),
                    orchestrator: "Antigravity · Local-AI-Dash".to_string(),
                    workspace: Some("Local-AI-Dash".to_string()),
                    trigger_kind: TaskTriggerKind::Cron,
                    action_kind: murmur_core::TaskActionKind::External,
                    cron_expr: Some("*/5 * * * *".to_string()),
                    state: TaskOrbState::Armed,
                    is_external: true,
                    next_run_at_ms: Some(ts + 215_000),
                    last_run_at_ms: Some(ts - 85_000),
                    run_count: 4,
                    ..Default::default()
                }),
                heartbeat: false,
            },
            None,
        );
        self.live_graph.ingest_event(
            &SwarmEvent::TaskOrb {
                ts_ms: ts + 205,
                task: Box::new(ScheduledTaskRecord {
                    id: "mc-task-fix".to_string(),
                    name: "Issue Fixer (20m)".to_string(),
                    orchestrator: "Antigravity · Local-AI-Dash".to_string(),
                    workspace: Some("Local-AI-Dash".to_string()),
                    trigger_kind: TaskTriggerKind::ConditionCheck,
                    action_kind: murmur_core::TaskActionKind::External,
                    cron_expr: Some("*/20 * * * *".to_string()),
                    state: TaskOrbState::Armed,
                    is_external: true,
                    next_run_at_ms: Some(ts + 940_000),
                    last_run_at_ms: Some(ts - 260_000),
                    run_count: 1,
                    ..Default::default()
                }),
                heartbeat: false,
            },
            None,
        );

        self.live_graph.solve_layout_immediate(None);
        for pod in self.live_graph.pods.values_mut() {
            pod.spawn_t = 1.0;
            pod.fade_t = 1.0;
        }
        for petal in self.live_graph.petals.values_mut() {
            petal.spawn_t = 1.0;
            petal.fade_t = 1.0;
        }
        for sp in self.live_graph.sparks.values_mut() {
            sp.spawn_t = 1.0;
            sp.fade_t = 1.0;
        }
        for orb in self.live_graph.task_orbs.values_mut() {
            orb.spawn_t = 1.0;
            orb.fade_t = 1.0;
        }
        for wire in self.live_graph.wire_anims.values_mut() {
            wire.travel_t = 1.0;
            wire.impact_triggered = true;
            wire.prompt_packet = None;
        }
        // Re-strike flint bursts from final solved Core positions so spark streaks shoot directly off each Core rim!
        self.live_graph.flint_particles.clear();
        self.live_graph.flint_flashes.clear();
        let spark_bursts: Vec<(SparkAnchor, Vec2, SparkKind, u64)> = self
            .live_graph
            .sparks
            .values()
            .map(|s| (s.anchor.clone(), s.pos, s.kind, s.order_idx))
            .collect();
        for (anchor, tpos, kind, seed) in spark_bursts {
            self.live_graph.emit_flint_burst(&anchor, tpos, kind, seed);
        }
        self.live_graph.seed_initial_particles_for_all_wires();
        self.pending_fit_all = true;
    }

    pub(super) fn fit_all(&mut self, viewport_size: Vec2) {
        let g = self.active_graph();
        let cores = g.active_cores();
        let focused = self.focused_core_key.as_deref();
        let first_core = focused
            .and_then(|fk| cores.iter().find(|(k, _, _)| k == fk).map(|(_, p, _)| *p))
            .or_else(|| cores.first().map(|(_, p, _)| *p))
            .unwrap_or(Vec2::ZERO);
        let mut bounds = Rect::from_center_size(first_core, CORE_SIZE);
        for (ck, core_pos, _) in &cores {
            if focused.is_none_or(|fk| fk == ck) {
                bounds = bounds.union(Rect::from_center_size(*core_pos, CORE_SIZE));
            }
        }
        for pod in g.pods.values() {
            let matches_focus = focused.is_none_or(|fk| {
                g.pod_owning_cores(pod, &cores).iter().any(|(ck, _)| ck == fk)
            });
            if matches_focus {
                bounds = bounds.union(Rect::from_center_size(pod.target_pos, POD_SIZE));
            }
        }
        for petal in g.petals.values() {
            let matches_focus = focused.is_none_or(|fk| {
                g.runs
                    .get(&petal.request_id)
                    .is_some_and(|r| SwarmGraph::normalize_orch_key(&r.orchestrator) == fk)
            });
            if matches_focus {
                bounds = bounds.union(Rect::from_center_size(petal.target_pos, PETAL_SIZE));
            }
        }
        for sp in g.sparks.values() {
            let matches_focus = focused.is_none_or(|fk| match &sp.anchor {
                SparkAnchor::Core(ck) => ck == fk,
                SparkAnchor::Pod(ep) => g
                    .pods
                    .get(ep)
                    .is_some_and(|p| g.pod_owning_cores(p, &cores).iter().any(|(ck, _)| ck == fk)),
                SparkAnchor::Petal(rid) => g
                    .runs
                    .get(rid)
                    .is_some_and(|r| SwarmGraph::normalize_orch_key(&r.orchestrator) == fk),
            });
            if matches_focus {
                bounds = bounds.union(Rect::from_center_size(sp.target_pos, SPARK_SIZE));
            }
        }
        let pad = 96.0;
        let bw = (bounds.width() + pad * 2.0).max(260.0);
        let bh = (bounds.height() + pad * 2.0).max(260.0);
        let vw = viewport_size.x.max(320.0);
        let vh = viewport_size.y.max(240.0);
        let zoom = (vw / bw).min(vh / bh).clamp(MIN_ZOOM, 1.15);
        self.camera.target_pan = bounds.center();
        self.camera.target_zoom = zoom;
        self.camera.pan_vel = Vec2::ZERO;
    }

    pub(super) fn focus_entity(&mut self, target: &SwarmSelection) {
        let g = self.active_graph();
        match target {
            SwarmSelection::Core(core_key) => {
                self.camera.target_pan = g.core_pos_for_key(core_key);
                self.camera.target_zoom = 1.18;
            }
            SwarmSelection::Pod(ep_id) => {
                if let Some(pod) = g.pods.get(ep_id) {
                    self.camera.target_pan = pod.pos;
                    self.camera.target_zoom = 1.24;
                }
            }
            SwarmSelection::Petal(req_id) => {
                if let Some(petal) = g.petals.get(req_id) {
                    self.camera.target_pan = petal.pos;
                    self.camera.target_zoom = 1.38;
                }
            }
            SwarmSelection::Wire(req_id) => {
                if let Some(mid) = g.wire_midpoint_world(req_id) {
                    self.camera.target_pan = mid;
                    self.camera.target_zoom = 1.22;
                }
            }
            SwarmSelection::Spark(sid) => {
                if let Some(sp) = g.sparks.get(sid) {
                    self.camera.target_pan = sp.pos;
                    self.camera.target_zoom = 1.35;
                }
            }
            SwarmSelection::TaskOrb(tid) => {
                if let Some(orb) = g.task_orbs.get(tid) {
                    self.camera.target_pan = orb.pos;
                    self.camera.target_zoom = 1.28;
                }
            }
        }
        self.camera.pan_vel = Vec2::ZERO;
    }
}

// ---------------------------------------------------------------------------
// Public Entry Point
// ---------------------------------------------------------------------------

pub(super) fn inspector_width(width: f32, chat: bool) -> f32 {
    let preferred = if chat {
        (width * 0.39).clamp(336.0, 464.0)
    } else {
        (width * 0.34).clamp(310.0, 392.0)
    };
    preferred.min((width - 280.0).max(0.0))
}

#[test]
fn chat_width_preserves_the_canvas_and_the_overview() {
    assert_eq!(inspector_width(1280.0, true), 464.0);
    assert_eq!(inspector_width(1280.0, false), 392.0);
    assert_eq!(inspector_width(800.0, true), 336.0);
    for w in [0.0, 250.0, 540.0, 565.0, 640.0, 960.0, 1440.0] {
        let chat = inspector_width(w, true);
        assert!(chat >= inspector_width(w, false));
        assert!((0.0..=(w - 280.0).max(0.0)).contains(&chat));
    }
}

/// Renders the full-viewport 60fps Liquid Glass Swarm canvas (`Order::Content`)
/// with brand emblems, refracting braided conduits, context-anchored Tool/Verify sparks,
/// floating top HUD (`Live | Replay`), bottom Quick-Timelapse Scrubber in Replay mode,
/// and click-everywhere slide-out Liquid Glass Inspectors (`Order::Bar`).
#[allow(clippy::too_many_arguments)]
pub fn show_swarm_fullscreen(
    ctx: &mut Context,
    area: Rect,
    glass_mat: Material,
    accent: AccentPreset,
    brands: &BrandTextureAtlas,
    state: &mut SwarmCanvasState,
    live: &LiveDataState,
) -> SwarmAction {
    state.ingest_live(live);

    let now = Instant::now();
    let wall_dt = state
        .last_frame
        .map(|prev| now.saturating_duration_since(prev).as_secs_f32())
        .unwrap_or(0.0);
    state.last_frame = Some(now);
    let dt = wall_dt.max(ctx.dt).clamp(0.001, 0.05);

    let hud_h = 46.0;
    let inset_x = 14.0;
    let hud_rect = Rect::from_min_size(
        vec2(area.min.x + inset_x, area.min.y + 10.0),
        vec2((area.width() - inset_x * 2.0).max(260.0), hud_h),
    );

    let chat_open = state.chat.open && state.mode == SwarmMode::Live
        && matches!(state.selection.as_ref().or(state.last_drawn_selection.as_ref()),
            Some(SwarmSelection::Core(key)) if !murmur_core::swarm::is_thisbe_peer(key));
    let inspector_w = inspector_width(area.width(), chat_open);
    let can_show_inspector = inspector_w >= 260.0;

    let needs_fast_repaint = state.tick(dt, live.snapshot.as_ref());

    let inspector_slide = if can_show_inspector {
        state.camera.inspector_open_t
    } else {
        0.0
    };
    let usable_w = (area.width() - (inspector_w + 14.0) * inspector_slide).max(220.0);
    let canvas_top_clear = hud_rect.max.y + 6.0;
    let bottom_reserve = if state.mode == SwarmMode::Replay {
        52.0
    } else if !state.active_graph().pods.is_empty()
        || live
            .snapshot
            .as_ref()
            .is_some_and(|s| !s.remote_nodes.is_empty() || !s.host.hostname.is_empty())
    {
        44.0
    } else {
        0.0
    };
    let usable_h = (area.max.y - canvas_top_clear - bottom_reserve).max(160.0);
    state.last_viewport_size = vec2(usable_w, usable_h);

    if state.pending_fit_all {
        state.pending_fit_all = false;
        state.fit_all(state.last_viewport_size);
        state.camera.pan = state.camera.target_pan;
        state.camera.zoom = state.camera.target_zoom;
    } else if state.auto_fit
        && state.drag.is_none()
        && !(state.auto_focus && state.selection.is_some())
    {
        state.fit_all(state.last_viewport_size);
    }

    let viewport_center = vec2(
        area.min.x + usable_w * 0.5,
        canvas_top_clear + usable_h * 0.5,
    );

    let mut action = SwarmAction::None;
    state.chat.answers.questions.sync(ctx, live, state.mode == SwarmMode::Live);
    // While a text field has the keyboard, letters belong to it.
    let typing = std::mem::take(&mut state.chat.typing);
    let no_mods = !typing && !ctx.input.modifiers.ctrl && !ctx.input.modifiers.alt && !ctx.input.modifiers.command;

    if !typing && ctx.input.take_key(Key::Escape) {
        if state.selection.is_some() {
            state.selection = None;
            ctx.request_repaint();
        } else if state.focused_core_key.is_some() {
            state.focused_core_key = None;
            state.pending_fit_all = true;
            ctx.request_repaint();
        }
    }
    if no_mods && ctx.input.take_key(Key::Char('0')) {
        state.auto_fit = true;
        state.fit_all(state.last_viewport_size);
        ctx.request_repaint();
    }
    if no_mods && ctx.input.take_key(Key::Char('f')) {
        state.auto_fit = !state.auto_fit;
        if state.auto_fit {
            state.fit_all(state.last_viewport_size);
        }
        ctx.request_repaint();
    }
    if no_mods && ctx.input.take_key(Key::Char('r')) {
        state.selection = None;
        state.mode = match state.mode {
            SwarmMode::Live => SwarmMode::Replay,
            SwarmMode::Replay => SwarmMode::Live,
        };
        if state.mode == SwarmMode::Replay {
            let since_ms = compute_replay_since_ms(state.replay.window_idx);
            action = SwarmAction::FetchReplayTraces { since_ms };
            if !live.swarm_replay_spans.is_empty() && state.replay.schedule.items.is_empty() {
                state.replay.schedule = ReplaySchedule::build(&live.swarm_replay_spans);
                state.seek_replay(0.0, live.snapshot.as_ref());
            }
        }
        state.pending_fit_all = true;
        ctx.request_repaint();
    }
    if no_mods && state.mode == SwarmMode::Replay {
        if ctx.input.take_key(Key::Space) {
            if state.replay.playhead_s >= state.replay.schedule.total_compressed_s - 0.01 {
                state.seek_replay(0.0, live.snapshot.as_ref());
                state.replay.playing = true;
            } else {
                state.replay.playing = !state.replay.playing;
            }
            ctx.request_repaint();
        }
        let step_s = (REPLAY_SPEEDS[state.replay.speed_idx] * 2.0)
            .min((state.replay.schedule.total_compressed_s * 0.15).max(1.5))
            .max(1.5);
        if ctx.input.take_key(Key::Left) {
            let target = (state.replay.playhead_s - step_s).max(0.0);
            state.seek_replay(target, live.snapshot.as_ref());
            ctx.request_repaint();
        }
        if ctx.input.take_key(Key::Right) {
            let target = (state.replay.playhead_s + step_s)
                .min(state.replay.schedule.total_compressed_s);
            state.seek_replay(target, live.snapshot.as_ref());
            ctx.request_repaint();
        }
    }
    if no_mods && ctx.input.take_key(Key::Tab) {
        let reverse = ctx.input.modifiers.shift;
        if let Some(next_sel) = cycle_swarm_selection(
            state.active_graph(),
            state.selection.as_ref(),
            reverse,
        ) {
            state.selection = Some(next_sel.clone());
            if state.auto_focus {
                state.focus_entity(&next_sel);
            }
            ctx.request_repaint();
        }
    }

    // If focused_core_key no longer exists in active_cores, auto-clear it cleanly
    if let Some(ref fk) = state.focused_core_key {
        let still_exists = state
            .active_graph()
            .active_cores()
            .iter()
            .any(|(k, _, _)| k == fk);
        if !still_exists {
            state.focused_core_key = None;
        }
    }

    let wires = state.active_graph().build_wire_geometries(
        state.camera,
        viewport_center,
        &state.selection,
        &state.hovered,
        state.hovered_dock_node.as_deref(),
        state.focused_core_key.as_deref(),
    );
    let agg = state.active_graph().aggregate_metrics();

    // 5. Full-screen OLED Interactive Canvas (Order::Content)
    region(ctx, "swarm_canvas", area, |ui| {
        let clip = area.intersect(ui.clip);
        let canvas_id = ui.make_id("swarm_canvas_interact");
        let scroll_id = ui.make_id("swarm_canvas_zoom");

        let canvas_resp = ui.interact(canvas_id, area, Sense::Drag);
        let wheel = ui.scroll_wheel(scroll_id, area, true, true);

        if wheel.y.abs() > 0.01
            && let Some(ptr) = ui.ctx.input.pointer
        {
            let factor = (1.0 + wheel.y * 0.0022).clamp(0.75, 1.35);
            let old_target = state.camera.target_zoom;
            let new_target = (old_target * factor).clamp(MIN_ZOOM, MAX_ZOOM);
            if (new_target - old_target).abs() > 1e-4 {
                let world_before = state.camera.screen_to_world(ptr, viewport_center);
                state.auto_fit = false;
                state.camera.target_zoom = new_target;
                state.camera.target_pan = world_before - (ptr - viewport_center) / new_target;
                state.camera.pan_vel = Vec2::ZERO;
                ui.ctx.request_repaint();
            }
        }

        if canvas_resp.hovered
            && let Some(ptr) = canvas_resp.pointer
        {
            state.hovered =
                state
                    .active_graph()
                    .hit_test(state.camera, ptr, viewport_center, &wires);
            ui.ctx.cursor = match &state.hovered {
                HitTarget::Background => {
                    if canvas_resp.held {
                        Cursor::Grab
                    } else {
                        Cursor::Default
                    }
                }
                HitTarget::Core(_)
                | HitTarget::Pod(_)
                | HitTarget::Petal(_)
                | HitTarget::TaskOrb(_) => {
                    if canvas_resp.held {
                        Cursor::Grab
                    } else {
                        Cursor::Pointer
                    }
                }
                HitTarget::Wire(_) | HitTarget::Spark(_) => Cursor::Pointer,
            };
        } else if !canvas_resp.held {
            state.hovered = HitTarget::Background;
        }

        if canvas_resp.pressed
            && let Some(ptr) = canvas_resp.pointer
        {
            let hit = state
                .active_graph()
                .hit_test(state.camera, ptr, viewport_center, &wires);
            if canvas_resp.double_clicked {
                match &hit {
                    HitTarget::Core(key) => {
                        state.auto_fit = false;
                        let sel = SwarmSelection::Core(if state.mode == SwarmMode::Live { state.chat.clicked_core(key, live) } else { key.clone() });
                        state.selection = Some(sel.clone());
                        state.focus_entity(&sel);
                    }
                    HitTarget::Pod(id) => {
                        state.auto_fit = false;
                        let sel = SwarmSelection::Pod(id.clone());
                        state.selection = Some(sel.clone());
                        state.focus_entity(&sel);
                    }
                    HitTarget::Petal(id) => {
                        state.auto_fit = false;
                        let sel = SwarmSelection::Petal(id.clone());
                        state.selection = Some(sel.clone());
                        state.focus_entity(&sel);
                    }
                    HitTarget::Wire(id) => {
                        state.auto_fit = false;
                        let sel = SwarmSelection::Wire(id.clone());
                        state.selection = Some(sel.clone());
                        state.focus_entity(&sel);
                    }
                    HitTarget::Spark(id) => {
                        state.auto_fit = false;
                        let sel = SwarmSelection::Spark(id.clone());
                        state.selection = Some(sel.clone());
                        state.focus_entity(&sel);
                    }
                    HitTarget::TaskOrb(id) => {
                        state.auto_fit = false;
                        let sel = SwarmSelection::TaskOrb(id.clone());
                        state.selection = Some(sel.clone());
                        state.focus_entity(&sel);
                    }
                    HitTarget::Background => {
                        state.auto_fit = true;
                        state.fit_all(state.last_viewport_size);
                    }
                }
                state.drag = None;
                ui.ctx.request_repaint();
            } else {
                state.drag = Some(DragSession {
                    target: hit,
                    origin_screen: ptr,
                    moved: false,
                });
            }
        }

        if canvas_resp.held
            && let Some(ptr) = canvas_resp.pointer
            && let Some(ref mut drag) = state.drag
        {
            if !drag.moved && (ptr - drag.origin_screen).length() >= DRAG_THRESHOLD_PT {
                drag.moved = true;
            }
            if drag.moved {
                let delta_world = canvas_resp.delta / state.camera.zoom.max(0.05);
                let target_clone = drag.target.clone();
                match target_clone {
                    HitTarget::Core(core_key) => {
                        let g = state.active_graph_mut();
                        let entry = g
                            .core_user_offsets
                            .entry(core_key)
                            .or_insert(Vec2::ZERO);
                        *entry += delta_world;
                        ui.ctx.cursor = Cursor::Grab;
                    }
                    HitTarget::Pod(ep_id) => {
                        if let Some(pod) = state.active_graph_mut().pods.get_mut(&ep_id) {
                            pod.user_offset += delta_world;
                            pod.pos += delta_world;
                            pod.target_pos += delta_world;
                        }
                        ui.ctx.cursor = Cursor::Grab;
                    }
                    HitTarget::Petal(req_id) => {
                        if let Some(petal) = state.active_graph_mut().petals.get_mut(&req_id) {
                            petal.user_offset += delta_world;
                            petal.pos += delta_world;
                            petal.target_pos += delta_world;
                        }
                        ui.ctx.cursor = Cursor::Grab;
                    }
                    HitTarget::TaskOrb(task_id) => {
                        if let Some(orb) = state.active_graph_mut().task_orbs.get_mut(&task_id) {
                            orb.user_offset += delta_world;
                            orb.pos += delta_world;
                            orb.target_pos += delta_world;
                        }
                        ui.ctx.cursor = Cursor::Grab;
                    }
                    HitTarget::Background | HitTarget::Wire(_) | HitTarget::Spark(_) => {
                        state.auto_fit = false;
                        state.camera.target_pan -= delta_world;
                        state.camera.pan = state.camera.target_pan;
                        state.camera.pan_vel = -delta_world / dt.max(0.008);
                        ui.ctx.cursor = Cursor::Grab;
                    }
                }
                ui.ctx.request_repaint();
            }
        }

        if canvas_resp.released
            && let Some(drag) = state.drag.take()
            && !drag.moved
        {
            let new_sel = match drag.target {
                HitTarget::Core(key) if state.mode == SwarmMode::Live => Some(SwarmSelection::Core(state.chat.clicked_core(&key, live))),
                HitTarget::Core(key) => Some(SwarmSelection::Core(key)),
                HitTarget::Pod(id) => Some(SwarmSelection::Pod(id)),
                HitTarget::Petal(id) => Some(SwarmSelection::Petal(id)),
                HitTarget::Wire(id) => Some(SwarmSelection::Wire(id)),
                HitTarget::Spark(id) => Some(SwarmSelection::Spark(id)),
                HitTarget::TaskOrb(id) => Some(SwarmSelection::TaskOrb(id)),
                HitTarget::Background => None,
            };
            state.selection = new_sel.clone();
            if state.auto_focus
                && let Some(ref sel) = new_sel
            {
                state.focus_entity(sel);
            }
            ui.ctx.request_repaint();
        }

        let graph = state.active_graph();

        // ---------------- PAINT ORDER (CRITICAL FOR GLASS REFRACTION) ----------------
        // Pass 1: Pure #000000 OLED canvas + OLED dot-grid + subtle Core aura
        {
            let mut p = ui.ctx.painter(ui.layer, clip);
            draw_oled_dot_grid(
                &mut p,
                area,
                viewport_center,
                state.camera,
                accent,
                agg.active_routes > 0,
                state.anim_time,
            );
        }

        // Pass 2: Braided Bezier conduits, traveling route beams, comet trails & spark tethers
        {
            let mut p = ui.ctx.painter(ui.layer, clip);
            draw_all_conduits(
                &mut p,
                &wires,
                &graph.wire_anims,
                state.camera.zoom,
                accent,
                state.anim_time,
            );
            draw_spark_tethers(&mut p, graph, state.camera, viewport_center);
            draw_task_orb_conduits(
                &mut p,
                graph,
                state,
                viewport_center,
                state.anim_time,
            );
        }

        // Pass 3 + 4: Refracting Liquid Glass Core, Endpoint Pods (with full-color brand logos & GPU micro-footer),
        // Subagent Petals, and Context-Anchored Tool/Verify Sparks ON TOP of conduits!
        let card_mat = swarm_card_glass_material(glass_mat, accent, ui.ctx.theme.reduce_transparency);

        draw_center_core(
            ui,
            clip,
            viewport_center,
            card_mat,
            accent,
            brands,
            state,
            graph,
            live,
            agg,
        );

        draw_endpoint_pods(
            ui,
            clip,
            viewport_center,
            card_mat,
            accent,
            brands,
            state,
            graph,
            live,
            &wires,
        );

        draw_subagent_petals(
            ui,
            clip,
            viewport_center,
            card_mat,
            accent,
            brands,
            state,
            graph,
            &wires,
        );

        // Keep the impact on the rim, behind the command labels and task controls.
        if !ui.ctx.theme.reduce_motion && (!graph.flint_particles.is_empty() || !graph.flint_flashes.is_empty()) {
            let mut p = ui.ctx.painter(ui.layer, clip);
            draw_flint_particles(&mut p, graph, state.camera, viewport_center);
        }

        draw_tool_sparks(
            ui,
            clip,
            viewport_center,
            glass_mat,
            state,
            graph,
        );

        draw_task_orbs(
            ui,
            graph,
            state,
            card_mat,
            viewport_center,
            clip,
        );

        // Pass 5: Clickable mid-wire glass pills
        draw_wire_pills(
            ui,
            clip,
            glass_mat,
            accent,
            &wires,
            &graph.wire_anims,
            state.camera.zoom,
        );

        // Pass 5B: Traveling mini Liquid Glass Prompt Capsules gliding Orchestrator -> Endpoint
        draw_traveling_prompt_capsules(
            ui,
            clip,
            glass_mat,
            &wires,
            &graph.wire_anims,
            state.camera.zoom,
        );
    });

    // 6. Floating Top Liquid Glass HUD Bar (`Live | Replay`)
    let hud_action = draw_floating_hud_bar(ctx, hud_rect, glass_mat, accent, state, live, agg);
    if hud_action != SwarmAction::None {
        action = hud_action;
    }

    // 6B. Bottom Floating Bar:
    //   - Replay mode: Slim 38pt Floating Quick-Timelapse Scrubber
    //   - Live mode: Compact centered Apple Dark Liquid Glass Fleet Legend & Quick-Jump Dock
    let mut hovered_dock: Option<(FleetDockEntry, Rect)> = None;
    if state.mode == SwarmMode::Replay {
        let scrub_w = (usable_w - 36.0).clamp(430.0, 740.0).min(area.width() - 28.0);
        let scrub_h = 38.0;
        let scrub_x = (area.min.x + (usable_w - scrub_w) * 0.5)
            .clamp(area.min.x + 14.0, (area.max.x - 14.0 - scrub_w).max(area.min.x + 14.0));
        let scrub_y = area.max.y - scrub_h - 12.0;
        let scrub_rect = Rect::from_min_size(vec2(scrub_x, scrub_y), vec2(scrub_w, scrub_h));

        let scrub_action = draw_replay_scrubber_bar(ctx, area, scrub_rect, glass_mat, accent, state, live);
        if scrub_action != SwarmAction::None {
            action = scrub_action;
        }
        state.hovered_dock_node = None;
    } else {
        hovered_dock = draw_live_fleet_dock(ctx, area, usable_w, glass_mat, brands, state, live);
        let next_dock = hovered_dock.as_ref().map(|(e, _)| e.node_key.clone());
        if state.hovered_dock_node != next_dock {
            state.hovered_dock_node = next_dock;
            ctx.request_repaint();
        }
    }

    // 6C. Transient Zoom-Level / Return-to-Fit Pill (0px chrome while Auto-Fit is ON!)
    if !state.auto_fit && usable_w >= 260.0 {
        draw_manual_zoom_pill(ctx, area, usable_w, hud_rect.max.y + 10.0, glass_mat, state);
    }

    // 7. Right-Side Slide-Out Liquid Glass Inspector (Order::Bar, strictly below HUD bar)
    if can_show_inspector && inspector_slide > 0.02 {
        let target_x = area.max.x - inset_x - inspector_w;
        let slide_x = lerp(area.max.x + 28.0, target_x, ease_out_cubic(inspector_slide));
        let insp_top = hud_rect.max.y + 10.0;
        let insp_h = (area.max.y - insp_top - 12.0).max(160.0);
        let inspector_rect = Rect::from_min_size(vec2(slide_x, insp_top), vec2(inspector_w, insp_h));

        let insp_action = draw_right_inspector_panel(
            ctx,
            inspector_rect,
            glass_mat,
            accent,
            brands,
            state,
            live,
            agg,
        );
        if insp_action != SwarmAction::None {
            action = insp_action;
        }
    }

    if state.mode == SwarmMode::Live && !live.agents.lost {
        let bounds = Rect {
            min: vec2(area.min.x + inset_x, hud_rect.max.y + 10.0),
            max: vec2(area.min.x + usable_w - inset_x, area.max.y - 52.0),
        };
        if let Some(command) = draw_questions(ctx, bounds, viewport_center, state, live, brands) {
            action = SwarmAction::Agent(command);
        } else if action == SwarmAction::None && let Some(refresh) = state.chat.question_refresh(live) {
            action = SwarmAction::Agent(refresh);
        }
    }

    // 7B. Floating Apple Dark Liquid Glass Hover Tooltip (Order::Tooltip, non-blocking)
    if state.drag.is_none() && !state.replay.scrub_dragging {
        draw_swarm_hover_tooltip(
            ctx,
            area,
            glass_mat,
            accent,
            state,
            live,
            hovered_dock.as_ref(),
        );
    }

    // 8. 60fps repaint during activity/motion/replay, ~20fps breathing at idle
    if needs_fast_repaint || state.drag.is_some() || state.replay.scrub_dragging {
        ctx.request_repaint();
    } else if !ctx.theme.reduce_motion {
        ctx.request_repaint_after(Duration::from_millis(50));
    }

    action
}

// ---------------------------------------------------------------------------
// Pass 1: Pure #000000 OLED Canvas + Moving Dot-Grid + Core Ambient Halo
// ---------------------------------------------------------------------------

