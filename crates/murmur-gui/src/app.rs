#![forbid(unsafe_code)]
// UI ARCHITECTURE RULE (STRICT): All top-level navigation, panels, overlays, and future tabs
// (including ACP support) MUST be rendered exclusively with `rust-glass` (`rust_glass::prelude::*`)
// and the shared obsidian liquid-glass theme helpers in `crate::theme`. Do NOT bypass `rust-glass`.

use std::collections::BTreeMap;

use murmur_core::{
    AppConfig, BackendHealth, BackendKind, BenchmarkRecord, CloudSavingsEstimate,
    CodingEvalSummary, CodingTaskBreakdown, DashboardSnapshot, GoogleCloudStatusResponse,
    HardwareSnapshot, HistoryBucket, HostProfile, InferenceMetrics, LlmSpanRecord, LlmSpanSummary,
    LocalEngineStatus, MemoryHeadroom, ModelSlotInfo, ModelType, RemoteNode, RemoteNodeStatus,
    SlotResidencyStatus, TelemetrySample, TraceAnalyticsResponse, TraceBreakdownRow,
    TraceDetailResponse, TraceFacets, TraceHardwareContext, TraceHardwarePoint, TraceTimeBucket,
    TracesListResponse, UnifiedModelInfo, WakeLockMode, WakeLockStatus,
    default_cloud_price_tiers, default_local_engine_presets, estimate_cloud_cost_usd,
};
use rust_glass::prelude::*;

use crate::brands::BrandTextureAtlas;
use crate::client::{ClientCommand, DaemonClientHandle, LiveDataState, NodeTarget};
use crate::tabs::swarm::{SwarmAction, SwarmCanvasState, show_swarm_fullscreen};
use crate::tabs::models_settings::{
    ModelsSettingsState, NodeEditAction, UiAppearanceState, show_models_tab, show_providers_tab,
};
use crate::tabs::performance::{PerfTabState, show_performance_tab};
use crate::tabs::slots::{SlotsTabState, show_slots_tab};
use crate::tabs::traces::{TracesTabState, show_traces_tab};
use crate::theme::{
    AccentPreset, BORDER_SUBTLE, DOT_BAD, DOT_IDLE, DOT_LIVE, DOT_OK, TEXT_MUTED, TEXT_PRIMARY,
    TEXT_SECONDARY, apply_theme, draw_ambient_backdrop, draw_header_stat_pill, draw_status_dot,
    draw_top_tab_bar, format_tps, header_glass_material, measure_top_tab_bar_width,
    truncate_chars,
};
use crate::wizard::{SetupWizardState, decode_murmur_logo_rgba, show_setup_wizard};

const TAB_COUNT: usize = 6;

struct StatPillSpec {
    label: Option<&'static str>,
    value: String,
    dot_color: Option<Color>,
    value_color: Color,
}

pub struct MurmurApp {
    config: AppConfig,
    nodes: Vec<NodeTarget>,
    selected_tab: usize,
    appearance: UiAppearanceState,
    perf_state: PerfTabState,
    slots_state: SlotsTabState,
    swarm_state: SwarmCanvasState,
    models_state: ModelsSettingsState,
    traces_state: TracesTabState,
    wizard_state: SetupWizardState,
    logo_id: Option<ImageId>,
    brands: BrandTextureAtlas,
    client: Option<DaemonClientHandle>,
    demo_state: Option<LiveDataState>,
    waker_registered: bool,
}

impl MurmurApp {
    /// Creates a live desktop app connected to the local daemon (and any remote nodes).
    pub fn new(config: AppConfig) -> Self {
        let base_url = format!("http://127.0.0.1:{}", config.port);
        Self::connected_to(config, base_url)
    }

    /// Creates a live app that uses the daemon at `base_url`.
    pub fn connected_to(config: AppConfig, base_url: String) -> Self {
        let mut nodes = vec![NodeTarget {
            name: "Local".to_string(),
            base_url,
        }];
        for rn in &config.remote_nodes {
            if !rn.ephemeral {
                nodes.push(NodeTarget {
                    name: rn.name.clone(),
                    base_url: rn.url.clone(),
                });
            }
        }

        let appearance = UiAppearanceState {
            accent_preset: AccentPreset::from_config_str(&config.ui.accent_preset),
            glass_tint: config.ui.glass_tint.clamp(0.0, 1.0),
            reduce_transparency: config.ui.reduce_transparency,
            reduce_motion: config.ui.reduce_motion,
        };

        // Never send this machine's local key to a node selected from the fleet.
        #[cfg(not(target_arch = "wasm32"))]
        let owner = nodes[0].base_url == format!("http://127.0.0.1:{}", config.port);
        #[cfg(target_arch = "wasm32")]
        let owner = web_sys::window().is_some_and(|w| {
            let loc = w.location();
            matches!(loc.hostname().as_deref(), Ok("localhost" | "127.0.0.1" | "[::1]"))
                && loc.origin().ok().as_deref() == Some(nodes[0].base_url.trim_end_matches('/'))
        });
        let client = DaemonClientHandle::start(nodes[0].clone(), owner);

        Self {
            config,
            nodes,
            selected_tab: 1, // Land on live Swarm view by default
            appearance,
            perf_state: PerfTabState::default(),
            slots_state: SlotsTabState::default(),
            swarm_state: SwarmCanvasState::default(),
            models_state: ModelsSettingsState::default(),
            traces_state: TracesTabState::default(),
            wizard_state: SetupWizardState::default(),
            logo_id: None,
            brands: BrandTextureAtlas::default(),
            client: Some(client),
            demo_state: None,
            waker_registered: false,
        }
    }

    /// Creates a deterministic, offline app populated with realistic demo
    /// telemetry for headless screenshot verification and UI layout testing.
    pub fn with_demo_data(tab: usize) -> Self {
        let config = AppConfig::default();
        let nodes = vec![
            NodeTarget {
                name: "Local".to_string(),
                base_url: "http://127.0.0.1:11435".to_string(),
            },
            NodeTarget {
                name: "GPU Box".to_string(),
                base_url: "http://100.64.0.10:11435".to_string(),
            },
        ];
        let mut swarm_state = SwarmCanvasState::default();
        swarm_state.seed_demo_burst();
        Self {
            config,
            nodes,
            selected_tab: tab.min(TAB_COUNT - 1),
            appearance: UiAppearanceState::default(),
            perf_state: PerfTabState::default(),
            slots_state: SlotsTabState::default(),
            swarm_state,
            models_state: ModelsSettingsState::default(),
            traces_state: TracesTabState::default(),
            wizard_state: SetupWizardState {
                auto_prompted: true,
                ..Default::default()
            },
            logo_id: None,
            brands: BrandTextureAtlas::default(),
            client: None,
            demo_state: Some(build_demo_live_state()),
            waker_registered: true,
        }
    }

    pub fn swarm_reset_idle(&mut self) {
        self.swarm_state = SwarmCanvasState::default();
    }

    #[doc(hidden)]
    pub fn swarm_preview_question(&mut self, expanded: bool) {
        if let Some(live) = self.demo_state.as_mut() {
            self.swarm_state = SwarmCanvasState::default();
            self.swarm_state.preview_question(live, expanded);
        }
    }

    #[doc(hidden)]
    pub fn swarm_seed_long_badge_idle(&mut self) {
        self.swarm_state = SwarmCanvasState::default();
        if let Some(ref mut live) = self.demo_state {
            live.orch_policies = vec![murmur_core::WorkspacePolicy {
                scope_key: "/home/mario/Work/Local-AI-Dash".to_string(),
                mode: murmur_core::OrchestratorMode::Orchestrate,
                silent: true,
                ..Default::default()
            }];
            let orch = murmur_core::SwarmOrchestratorState {
                name: "Antigravity".to_string(),
                workspace: Some("Local-AI-Dash".to_string()),
                active_sessions: vec![
                    "session-1".to_string(),
                    "session-2".to_string(),
                    "session-3".to_string(),
                ],
                status_report: Some(
                    "Running long visual invariant verification across headless GPU frames with marquee scrolling enabled."
                        .to_string(),
                ),
                status_report_ts_ms: 1_766_500_000_000,
                updated_at_ms: 1_766_500_000_000,
                ..Default::default()
            };
            live.swarm_orchestrator = orch.clone();
            live.swarm_orchestrators = vec![orch];
        }
    }

    pub fn swarm_seed_demo_burst(&mut self) {
        self.swarm_state.seed_demo_burst();
    }

    pub fn swarm_seed_multicore_demo(&mut self) {
        self.swarm_state.seed_multicore_demo();
    }

    pub fn open_wizard_for_demo(&mut self, step: usize) {
        self.wizard_state.open_at(step);
    }

    pub fn swarm_enter_replay_demo(&mut self) {
        let live = self.current_live_state();
        self.swarm_state.enter_replay_mode_for_demo(&live);
    }

    pub fn swarm_select_core(&mut self) {
        self.swarm_state.select_core();
    }

    pub fn swarm_select_first_wire(&mut self) {
        self.swarm_state.select_first_wire();
    }

    pub fn swarm_select_first_pod(&mut self) {
        self.swarm_state.select_first_pod();
    }

    pub fn set_accent_preset(&mut self, preset: AccentPreset) {
        self.appearance.accent_preset = preset;
    }

    pub fn set_tab(&mut self, tab: usize) {
        self.selected_tab = tab.min(TAB_COUNT - 1);
    }

    pub fn set_appearance(
        &mut self,
        preset: AccentPreset,
        glass_tint: f32,
        reduce_transparency: bool,
        reduce_motion: bool,
    ) {
        self.appearance.accent_preset = preset;
        self.appearance.glass_tint = glass_tint.clamp(0.0, 1.0);
        self.appearance.reduce_transparency = reduce_transparency;
        self.appearance.reduce_motion = reduce_motion;
    }

    fn current_live_state(&self) -> LiveDataState {
        if let Some(ref client) = self.client {
            client.snapshot_state()
        } else if let Some(ref demo) = self.demo_state {
            demo.clone()
        } else {
            LiveDataState::default()
        }
    }
}

fn measure_stat_pill(ui: &mut Ui, spec: &StatPillSpec) -> f32 {
    let lbl_st = TextStyle::new(10.5).weight(Weight::Medium).mono();
    let val_st = TextStyle::new(11.0).weight(Weight::Semibold).mono();
    let lbl_w = spec
        .label
        .map(|l| ui.layout_text(l, &lbl_st).size.x + 5.0)
        .unwrap_or(0.0);
    let val_w = ui.layout_text(&spec.value, &val_st).size.x;
    let dot_w = if spec.dot_color.is_some() { 12.0 } else { 0.0 };
    9.0 + dot_w + lbl_w + val_w + 9.0
}

fn draw_stat_pills_in_rect(
    ui: &mut Ui,
    id_tag: &str,
    area: Rect,
    pills: &[StatPillSpec],
    show_refresh: bool,
    refresh_clicked: &mut bool,
) {
    let gap = 6.0;
    ui.row_in_rect(id_tag, area, |ui| {
        ui.spacing = 0.0;
        for (i, spec) in pills.iter().enumerate() {
            if i > 0 {
                ui.space(gap);
            }
            draw_header_stat_pill(
                ui,
                spec.label,
                &spec.value,
                spec.dot_color,
                spec.value_color,
            );
        }
        if show_refresh {
            ui.space(gap);
            if ui
                .icon_button(Icon::Forward)
                .on_hover_text(ui, "Refresh snapshot now")
                .clicked()
            {
                *refresh_clicked = true;
            }
        }
    });
}

impl App for MurmurApp {
    fn setup(&mut self, ctx: &mut Context) {
        apply_theme(
            ctx,
            self.appearance.accent_preset,
            self.appearance.glass_tint,
            self.appearance.reduce_transparency,
            self.appearance.reduce_motion,
        );
        if self.logo_id.is_none()
            && let Some((w, h, rgba)) = decode_murmur_logo_rgba()
        {
            self.logo_id = Some(ctx.add_image(w, h, rgba));
        }
        if !self.brands.is_loaded() {
            self.brands = BrandTextureAtlas::load(ctx);
        }
        if let Some(ref client) = self.client {
            client.set_waker(ctx.waker());
            self.waker_registered = true;
        }
    }

    fn update(&mut self, ctx: &mut Context, _info: &FrameInfo) {
        if !self.waker_registered
            && let Some(ref client) = self.client
        {
            client.set_waker(ctx.waker());
            self.waker_registered = true;
        }

        // Apply latest appearance settings before drawing any layer.
        apply_theme(
            ctx,
            self.appearance.accent_preset,
            self.appearance.glass_tint,
            self.appearance.reduce_transparency,
            self.appearance.reduce_motion,
        );

        // Drain any background toast notifications.
        if let Some(ref client) = self.client
            && let Some(toast) = client.take_toast()
        {
            ctx.toast(Some(Icon::Info), toast);
        }

        if let Some(client) = &self.client {
            for node in client.take_saved_nodes() {
                self.config.remote_nodes.retain(|n| !n.name.eq_ignore_ascii_case(&node.name));
                if let Some(pos) = self.nodes.iter().enumerate().skip(1)
                    .find(|(_, n)| n.name.eq_ignore_ascii_case(&node.name)).map(|(i, _)| i)
                {
                    self.nodes.remove(pos);
                }
                if !node.ephemeral {
                    self.nodes.push(NodeTarget { name: node.name.clone(), base_url: node.url.clone() });
                }
                self.config.remote_nodes.push(node);
            }
        }
        let live = self.current_live_state();
        if !self.wizard_state.auto_prompted
            && live
                .onboarding
                .as_ref()
                .is_some_and(|o| o.should_show_wizard)
        {
            self.wizard_state.open_at(0);
        }
        let mut pending_cmds: Vec<ClientCommand> = Vec::new();
        let mut pending_window: Option<String> = None;

        // 1. Pure #000000 OLED backdrop with subtle top highlight for frosted glass rim catch
        draw_ambient_backdrop(ctx, self.appearance.accent_preset);

        let screen = ctx.screen;
        let is_wide = screen.width() >= 1080.0;
        let pad_x = if is_wide { 18.0 } else { 12.0 };
        let header_h = if is_wide { 58.0 } else { 96.0 };
        let header_rect = rect(pad_x, 10.0, screen.width() - pad_x * 2.0, header_h);
        let main_rect = rect(pad_x, 0.0, screen.width() - pad_x * 2.0, screen.height());

        let header_mat = header_glass_material(
            self.appearance.accent_preset,
            self.appearance.glass_tint,
            self.appearance.reduce_transparency,
        );

        // 2. Main workspace — Swarm (Live / Replay) takes the full viewport; other tabs use ScrollArea.
        if self.selected_tab == 1 {
            let peek_rect = rect(
                pad_x,
                header_h + 18.0,
                screen.width() - pad_x * 2.0,
                (screen.height() - header_h - 30.0).max(200.0),
            );
            match show_swarm_fullscreen(
                ctx,
                peek_rect,
                header_mat,
                self.appearance.accent_preset,
                &self.brands,
                &mut self.swarm_state,
                &live,
            ) {
                SwarmAction::None => {}
                SwarmAction::JumpToTrace { trace_id } => {
                    self.selected_tab = 5;
                    self.traces_state.selected_trace_id = Some(trace_id.clone());
                    self.traces_state.selected_span_id = None;
                    pending_cmds.push(ClientCommand::FetchTraceDetail(trace_id));
                }
                SwarmAction::FetchReplayTraces { since_ms } => {
                    pending_cmds.push(ClientCommand::FetchReplayTraces { since_ms });
                }
                SwarmAction::OpenWizard => {
                    self.wizard_state.open_at(0);
                }
                SwarmAction::UpdateOrchMode(req) => {
                    pending_cmds.push(ClientCommand::UpdateOrchMode(req));
                }
                SwarmAction::TaskAction { task_id, action } => {
                    pending_cmds.push(ClientCommand::TaskAction { task_id, action });
                }
                SwarmAction::SetTasksGlobalPaused(paused) => {
                    pending_cmds.push(ClientCommand::SetTasksGlobalPaused(paused));
                }
                SwarmAction::Agent(command) => {
                    pending_cmds.push(ClientCommand::Agent(command));
                }
            }
        } else {
            let scroll_id = match self.selected_tab {
                0 => "main_scroll_slots",
                2 => "main_scroll_perf",
                3 => "main_scroll_models",
                4 => "main_scroll_providers",
                _ => "main_scroll_traces",
            };
            region(ctx, "main_page", main_rect, |ui| {
                ScrollArea::new()
                    .id(scroll_id)
                    .insets(header_h + 22.0, 20.0)
                    .fade(14.0, 10.0)
                    .show(ui, |ui| {
                        // Reserve a dedicated 14pt right rail so the vertical scrollbar never
                        // sits on top of card borders, badges, or right-aligned action buttons.
                        let content_w = (ui.available_width() - 14.0).max(280.0);
                        let start = ui.next_pos();
                        let inner_rect = Rect {
                            min: start,
                            max: vec2(start.x + content_w, ui.max_rect.max.y),
                        };
                        let (_, used) = ui.in_rect_sized((scroll_id, "gutter"), inner_rect, |ui| {
                            match self.selected_tab {
                                0 => show_slots_tab(
                                    ui,
                                    &mut self.slots_state,
                                    &live,
                                    &mut pending_cmds,
                                ),
                                2 => show_performance_tab(
                                    ui,
                                    &mut self.perf_state,
                                    &live,
                                    &mut pending_window,
                                ),
                                3 => show_models_tab(
                                    ui,
                                    &self.brands,
                                    &mut self.models_state,
                                    &mut self.appearance,
                                    &self.config,
                                    &live,
                                    self.swarm_state.is_demo_running(),
                                    &mut pending_cmds,
                                ),
                                4 => show_providers_tab(
                                    ui,
                                    &self.brands,
                                    &mut self.models_state,
                                    &self.config,
                                    &live,
                                    &mut pending_cmds,
                                ),
                                5 => show_traces_tab(
                                    ui,
                                    &mut self.traces_state,
                                    &live,
                                    &mut pending_cmds,
                                ),
                                _ => {}
                            }
                        });
                        ui.allocate(vec2(ui.available_width(), used.y));
                    });
            });
        }

        // Precompute header data cleanly before entering panel closure.
        let snap = live.snapshot.as_ref();
        let slots_count = snap.map(|s| s.slots.len()).unwrap_or(0);
        let models_count = snap.map(|s| s.models.len()).unwrap_or(0);
        let providers_count = snap
            .map(|s| s.remote_nodes.len())
            .filter(|&n| n > 0)
            .unwrap_or_else(|| self.config.effective_remote_nodes().len());
        let traces_count = live
            .trace_analytics
            .as_ref()
            .map(|a| a.total_calls)
            .or_else(|| live.traces_list.as_ref().map(|t| t.total))
            .unwrap_or(0);
        let tabs: [(Icon, &str, Option<usize>); TAB_COUNT] = [
            (Icon::Flash, "Slots", Some(slots_count)),
            (Icon::Eye, "Swarm", None),
            (Icon::Sliders, "Performance", None),
            (Icon::Layers, "Models", Some(models_count)),
            (
                Icon::Link,
                "Providers",
                (providers_count > 0).then_some(providers_count),
            ),
            (
                Icon::Search,
                "Traces",
                (traces_count > 0).then_some(traces_count),
            ),
        ];

        let active_model = snap
            .and_then(|s| {
                s.slots
                    .iter()
                    .find(|sl| sl.status == SlotResidencyStatus::Hot)
                    .or_else(|| {
                        s.slots
                            .iter()
                            .find(|sl| sl.status == SlotResidencyStatus::Warm)
                    })
            })
            .map(|s| truncate_chars(&s.id, 12));
        let tps = snap.map(|s| s.inference.decode_tps).unwrap_or(0.0);
        let (used_gb, total_gb) = snap
            .map(|s| {
                let used =
                    (s.headroom.total_gpu_pool_gb - s.headroom.available_gpu_pool_gb).max(0.0);
                (used, s.headroom.total_gpu_pool_gb)
            })
            .unwrap_or((0.0, 0.0));
        let power_w = snap.and_then(|s| s.hardware.gpu_power_w).unwrap_or(0.0);
        let wl_active = snap.map(|s| s.wake_lock.active).unwrap_or(false);
        let accent = self.appearance.accent_preset.accent_color();
        let is_mono = self.appearance.accent_preset.is_monochrome();
        let active_value_color = if is_mono {
            TEXT_PRIMARY
        } else {
            accent.lerp(Color::WHITE, 0.22)
        };
        let show_refresh = self.client.is_some();

        let mut tab_changed = false;
        let mut refresh_clicked = false;
        let connected = live.connected;

        // 3. Top Rounded Liquid Glass Header Bar with Integrated Segmented Navigation
        Panel::new("header_bar", header_rect)
            .corner(Corner::Radius(16.0))
            .material(header_mat)
            .padding(0.0)
            .show(ctx, |ui| {
                let avail = ui.available();
                let side_pad = 14.0;
                let title_st = TextStyle::new(14.0).weight(Weight::Bold);
                let title_w = ui.layout_text("Murmur", &title_st).size.x;
                let logo_w = if self.logo_id.is_some() { 26.0 } else { 0.0 };
                let left_w = logo_w + 10.0 + 7.0 + title_w + 4.0;
                let tab_w = measure_top_tab_bar_width(ui, &tabs);

                if is_wide {
                    let row_cy = avail.center().y;
                    let row_h = 34.0;
                    let row_y = row_cy - row_h * 0.5;
                    let use_full_kpis = avail.width() >= 1135.0;

                    let pills = if use_full_kpis {
                        let model_tps = match (active_model.as_deref(), tps > 0.0) {
                            (Some(m), true) => format!("{m} · {}", format_tps(tps)),
                            (Some(m), false) => m.to_string(),
                            (None, _) => "Idle".to_string(),
                        };
                        let mut v = vec![
                            StatPillSpec {
                                label: None,
                                value: model_tps,
                                dot_color: Some(if tps > 0.0 { DOT_OK } else { DOT_IDLE }),
                                value_color: if active_model.is_some() {
                                    active_value_color
                                } else {
                                    TEXT_SECONDARY
                                },
                            },
                            StatPillSpec {
                                label: Some("UMA"),
                                value: if total_gb > 0.0 {
                                    format!("{used_gb:.1}/{total_gb:.0} GiB")
                                } else {
                                    "—".to_string()
                                },
                                dot_color: None,
                                value_color: TEXT_PRIMARY,
                            },
                            StatPillSpec {
                                label: None,
                                value: if power_w > 0.0 {
                                    format!("{power_w:.0} W")
                                } else {
                                    "—".to_string()
                                },
                                dot_color: None,
                                value_color: TEXT_SECONDARY,
                            },
                            StatPillSpec {
                                label: None,
                                value: if wl_active {
                                    "ON".to_string()
                                } else {
                                    "OFF".to_string()
                                },
                                dot_color: Some(if wl_active { DOT_OK } else { DOT_IDLE }),
                                value_color: if wl_active { TEXT_PRIMARY } else { TEXT_MUTED },
                            },
                        ];
                        // Keep the top tab bar mathematically centered; drop power pill if keeping it
                        // would collide or push the segmented tab bar off-center.
                        let est_right: f32 = v.iter().map(|s| measure_stat_pill(ui, s)).sum::<f32>()
                            + (v.len().saturating_sub(1) as f32) * 6.0
                            + if show_refresh { 36.0 } else { 0.0 };
                        let right_budget = avail.width() * 0.5 - side_pad - tab_w * 0.5 - 12.0;
                        if est_right > right_budget
                            || side_pad * 2.0 + left_w + tab_w + est_right + 32.0 > avail.width()
                        {
                            v.remove(2);
                        }
                        v
                    } else {
                        vec![
                            StatPillSpec {
                                label: None,
                                value: if tps > 0.0 {
                                    format!("{tps:.1} t/s")
                                } else {
                                    active_model.clone().unwrap_or_else(|| "Idle".to_string())
                                },
                                dot_color: Some(if tps > 0.0 { DOT_OK } else { DOT_IDLE }),
                                value_color: if tps > 0.0 || active_model.is_some() {
                                    TEXT_PRIMARY
                                } else {
                                    TEXT_SECONDARY
                                },
                            },
                            StatPillSpec {
                                label: None,
                                value: if total_gb > 0.0 {
                                    format!("{used_gb:.0}/{total_gb:.0}G")
                                } else {
                                    "—".to_string()
                                },
                                dot_color: None,
                                value_color: TEXT_SECONDARY,
                            },
                            StatPillSpec {
                                label: None,
                                value: if wl_active {
                                    "ON".to_string()
                                } else {
                                    "OFF".to_string()
                                },
                                dot_color: Some(if wl_active { DOT_OK } else { DOT_IDLE }),
                                value_color: if wl_active { TEXT_PRIMARY } else { TEXT_MUTED },
                            },
                        ]
                    };

                    let right_w: f32 = pills.iter().map(|s| measure_stat_pill(ui, s)).sum::<f32>()
                        + (pills.len().saturating_sub(1) as f32) * 6.0
                        + if show_refresh { 36.0 } else { 0.0 };

                    let left_rect = rect(avail.min.x + side_pad, row_y, left_w, row_h);
                    let right_x = (avail.max.x - side_pad - right_w).max(left_rect.max.x + 12.0);
                    let right_rect = rect(right_x, row_y, right_w, row_h);

                    // Center tab bar mathematically without ever colliding with left or right groups.
                    let ideal_tab_x = avail.center().x - tab_w * 0.5;
                    let min_tab_x = left_rect.max.x + 12.0;
                    let max_tab_x = (right_rect.min.x - 12.0 - tab_w).max(min_tab_x);
                    let tab_x = ideal_tab_x.clamp(min_tab_x, max_tab_x);
                    let tab_rect = rect(tab_x, row_y, tab_w, row_h);

                    // Left: embedded Warframe logo + live status dot + brand
                    let logo_img = self.logo_id;
                    ui.row_in_rect("hdr_left", left_rect, |ui| {
                        ui.spacing = 0.0;
                        if let Some(img) = logo_img {
                            let lr = ui.allocate(vec2(22.0, 22.0));
                            ui.painter().image(
                                lr,
                                Corner::Radius(5.0),
                                img,
                                rect(0.0, 0.0, 1.0, 1.0),
                                Color::WHITE,
                            );
                            ui.space(4.0);
                        }
                        let dot_r = ui.allocate(vec2(10.0, 22.0));
                        let dot_color = if connected { DOT_OK } else { DOT_BAD };
                        draw_status_dot(&mut ui.painter(), dot_r.center(), 3.6, dot_color);
                        ui.space(7.0);
                        ui.styled_text("Murmur", title_st, TEXT_PRIMARY);
                    });

                    // Center: RFC-LLM recessed segmented navigation
                    ui.row_in_rect("hdr_tabs", tab_rect, |ui| {
                        if draw_top_tab_bar(ui, &mut self.selected_tab, &tabs, accent) {
                            tab_changed = true;
                        }
                    });

                    // Right: compact monochrome .hdr-stat-pill readouts
                    draw_stat_pills_in_rect(
                        ui,
                        "hdr_right",
                        right_rect,
                        &pills,
                        show_refresh,
                        &mut refresh_clicked,
                    );
                } else {
                    // Compact 2-row 96pt top Liquid Glass bar (e.g., 960x640 laptop window)
                    let row1_y = avail.min.y + 8.0;
                    let row1_h = 34.0;
                    let div_y = avail.min.y + 47.5;
                    let row2_y = avail.min.y + 53.0;
                    let row2_h = 34.0;

                    let left_rect = rect(avail.min.x + side_pad, row1_y, left_w, row1_h);
                    let pills = vec![
                        StatPillSpec {
                            label: None,
                            value: if tps > 0.0 {
                                format_tps(tps)
                            } else {
                                active_model.clone().unwrap_or_else(|| "Idle".to_string())
                            },
                            dot_color: Some(if tps > 0.0 {
                                DOT_OK
                            } else if active_model.is_some() {
                                DOT_LIVE
                            } else {
                                DOT_IDLE
                            }),
                            value_color: if tps > 0.0 || active_model.is_some() {
                                TEXT_PRIMARY
                            } else {
                                TEXT_SECONDARY
                            },
                        },
                        StatPillSpec {
                            label: Some("UMA"),
                            value: if total_gb > 0.0 {
                                format!("{used_gb:.0}/{total_gb:.0} GiB")
                            } else {
                                "—".to_string()
                            },
                            dot_color: None,
                            value_color: TEXT_SECONDARY,
                        },
                        StatPillSpec {
                            label: None,
                            value: if wl_active {
                                "ON".to_string()
                            } else {
                                "OFF".to_string()
                            },
                            dot_color: Some(if wl_active { DOT_OK } else { DOT_IDLE }),
                            value_color: if wl_active { TEXT_PRIMARY } else { TEXT_MUTED },
                        },
                    ];

                    let right_w: f32 = pills.iter().map(|s| measure_stat_pill(ui, s)).sum::<f32>()
                        + (pills.len().saturating_sub(1) as f32) * 6.0
                        + if show_refresh { 36.0 } else { 0.0 };
                    let right_rect = rect(
                        (avail.max.x - side_pad - right_w).max(left_rect.max.x + 10.0),
                        row1_y,
                        right_w,
                        row1_h,
                    );

                    // Row 1: Embedded Warframe logo + Brand + right-aligned KPI pills
                    let logo_img = self.logo_id;
                    ui.row_in_rect("hdr_c_left", left_rect, |ui| {
                        ui.spacing = 0.0;
                        if let Some(img) = logo_img {
                            let lr = ui.allocate(vec2(22.0, 22.0));
                            ui.painter().image(
                                lr,
                                Corner::Radius(5.0),
                                img,
                                rect(0.0, 0.0, 1.0, 1.0),
                                Color::WHITE,
                            );
                            ui.space(4.0);
                        }
                        let dot_r = ui.allocate(vec2(10.0, 22.0));
                        let dot_color = if connected { DOT_OK } else { DOT_BAD };
                        draw_status_dot(&mut ui.painter(), dot_r.center(), 3.6, dot_color);
                        ui.space(7.0);
                        ui.styled_text("Murmur", title_st, TEXT_PRIMARY);
                    });

                    draw_stat_pills_in_rect(
                        ui,
                        "hdr_c_right",
                        right_rect,
                        &pills,
                        show_refresh,
                        &mut refresh_clicked,
                    );

                    // Subtle hairline separator between Row 1 and Row 2
                    ui.painter().line(
                        vec2(avail.min.x + side_pad, div_y),
                        vec2(avail.max.x - side_pad, div_y),
                        1.0,
                        BORDER_SUBTLE,
                    );

                    // Row 2: centered top segmented tab bar
                    let tab_x = (avail.center().x - tab_w * 0.5).max(avail.min.x + side_pad);
                    let tab_rect = rect(tab_x, row2_y, tab_w, row2_h);
                    ui.row_in_rect("hdr_c_tabs", tab_rect, |ui| {
                        if draw_top_tab_bar(ui, &mut self.selected_tab, &tabs, accent) {
                            tab_changed = true;
                        }
                    });
                }
            });

        if tab_changed {
            ctx.request_relayout();
        }
        if refresh_clicked {
            pending_cmds.push(ClientCommand::RefreshNow);
        }
        if self.models_state.open_wizard_requested {
            self.models_state.open_wizard_requested = false;
            self.wizard_state.open_at(0);
        }
        if self.models_state.test_pulse_requested {
            self.models_state.test_pulse_requested = false;
            if self.swarm_state.is_demo_running() {
                self.swarm_state.stop_test_pulse();
            } else {
                self.swarm_state.trigger_test_pulse(live.snapshot.as_ref());
                self.selected_tab = 1;
            }
        }

        // 4. First-Run / On-Demand 3-Step Apple Dark Liquid Glass Setup Wizard (Order::Modal)
        show_setup_wizard(
            ctx,
            header_mat,
            self.appearance.accent_preset,
            self.logo_id,
            &self.brands,
            &mut self.wizard_state,
            &self.config,
            &live,
            &mut pending_cmds,
        );

        // Handle Add/Remove Remote Node edits cleanly and persist in live mode
        if let Some(action) = self.models_state.node_action.take() {
            match action {
                NodeEditAction::Add {
                    name,
                    url,
                    ephemeral,
                    api_key_env,
                    secret,
                    protocol,
                } => {
                    let valid_scheme =
                        url.starts_with("http://") || url.starts_with("https://");
                    if !valid_scheme {
                        ctx.toast(
                            Some(Icon::Warning),
                            "Node URL must start with http:// or https://",
                        );
                    } else if self
                        .config
                        .remote_nodes
                        .iter()
                        .any(|r| r.name.eq_ignore_ascii_case(&name))
                    {
                        ctx.toast(
                            Some(Icon::Warning),
                            format!("Node '{name}' already exists"),
                        );
                    } else {
                        let new_node = RemoteNode {
                            name: name.clone(),
                            url: url.clone(),
                            ephemeral,
                            api_key_env,
                            protocol,
                        };
                        if self.client.is_none() {
                            self.config.remote_nodes.push(new_node.clone());
                        }
                        if self.client.is_none() && !ephemeral {
                            self.nodes.push(NodeTarget {
                                name: name.clone(),
                                base_url: url,
                            });
                        }
                        self.models_state.new_node_name.clear();
                        self.models_state.new_node_url.clear();
                        self.models_state.new_node_ephemeral = false;
                        self.models_state.new_node_api_key_env.clear();
                        self.models_state.new_node_protocol_idx = 0;
                        if self.client.is_some() {
                            pending_cmds.push(ClientCommand::SaveRemoteNode(new_node, secret));
                        } else if let Some(ref mut demo) = self.demo_state
                            && let Some(ref mut snap) = demo.snapshot
                        {
                            snap.remote_nodes.push(RemoteNodeStatus {
                                checked_at_ms: None, last_success_ms: None, consecutive_failures: 0,
                                name: name.clone(),
                                url: self
                                    .config
                                    .remote_nodes
                                    .last()
                                    .map(|n| n.url.clone())
                                    .unwrap_or_default(),
                                ephemeral,
                                dynamic: false,
                                online: false,
                                latency_ms: 0.0,
                                models: Vec::new(),
                                active_requests: 0,
                                decode_tps: 0.0,
                                error: None,
                            });
                        }
                    }
                }
                NodeEditAction::Remove(name) => {
                    let removed_cfg = self
                        .config
                        .remote_nodes
                        .iter()
                        .position(|r| r.name.eq_ignore_ascii_case(&name))
                        .map(|i| self.config.remote_nodes.remove(i));
                    if let Some(pos) = self
                        .nodes
                        .iter()
                        .enumerate()
                        .skip(1)
                        .find(|(_, n)| n.name.eq_ignore_ascii_case(&name))
                        .map(|(i, _)| i)
                    {
                        self.nodes.remove(pos);
                    }
                    if let Some(removed) = removed_cfg {
                        if self.client.is_some() {
                            pending_cmds.push(ClientCommand::DeleteRemoteNode(removed.name.clone(), Some(removed)));
                        } else if let Some(ref mut demo) = self.demo_state
                            && let Some(ref mut snap) = demo.snapshot
                        {
                            snap.remote_nodes
                                .retain(|r| !r.name.eq_ignore_ascii_case(&removed.name));
                        }
                    }
                }
            }
        }
        // Dispatch UI side effects cleanly outside borrow closures
        if let Some(win) = pending_window {
            pending_cmds.push(ClientCommand::FetchHistory(win));
        }
        if let Some(ref client) = self.client {
            for cmd in pending_cmds {
                client.send(cmd);
            }
        } else if !pending_cmds.is_empty() {
            // In demo mode surface feedback via toast so controls still feel alive.
            for cmd in pending_cmds {
                match cmd {
                    ClientCommand::LoadModel { model, .. } => {
                        ctx.toast(Some(Icon::Check), format!("Demo: load requested for {model}"));
                    }
                    ClientCommand::UnloadModel { model, .. } => {
                        ctx.toast(Some(Icon::Info), format!("Demo: unload requested for {model}"));
                    }
                    ClientCommand::RunBenchmark { model, max_tokens, .. } => {
                        ctx.toast(
                            Some(Icon::Play),
                            format!("Demo: benchmark {model} ({max_tokens} tok)"),
                        );
                    }
                    ClientCommand::SendQuickPrompt { model, .. } => {
                        ctx.toast(Some(Icon::Flash), format!("Demo: prompt queued for {model}"));
                    }
                    ClientCommand::FetchHistory(win) => {
                        if let Some(ref mut demo) = self.demo_state {
                            demo.current_window = win;
                        }
                    }
                    ClientCommand::ExportTraces { format, .. } => {
                        ctx.toast(
                            Some(Icon::Check),
                            format!("Demo: exported traces as {}", format.to_ascii_uppercase()),
                        );
                    }
                    ClientCommand::PruneTraces { .. } => {
                        ctx.toast(Some(Icon::Info), "Demo: trace retention prune simulated");
                    }
                    ClientCommand::TriggerGoogleLogin => {
                        ctx.toast(Some(Icon::Link), "Demo: official Google Cloud ADC sign-in");
                    }
                    ClientCommand::ConnectColab { .. } => {
                        ctx.toast(Some(Icon::Check), "Demo: connected Colab GPU endpoint");
                    }
                    ClientCommand::LaunchColabGpu { gpu, model, .. } => {
                        ctx.toast(
                            Some(Icon::Check),
                            format!("Demo: launched headless Colab GPU ({gpu} · {model})"),
                        );
                    }
                    ClientCommand::StopColabGpu { .. } => {
                        ctx.toast(Some(Icon::Info), "Demo: stopped Colab GPU session");
                    }
                    _ => {}
                }
            }
        }
    }
}

fn gib(v: f64) -> u64 {
    (v * 1024.0 * 1024.0 * 1024.0) as u64
}

pub(crate) fn build_demo_live_state() -> LiveDataState {
    let hw = HardwareSnapshot {
        ts_epoch: 1_766_500_000.0,
        cpu_busy_pct: 28.4,
        cpu_freq_mhz: Some(4650.0),
        load_1m: 2.14,
        load_5m: 1.88,
        load_15m: 1.62,
        mem_total_bytes: gib(54.7),
        mem_available_bytes: gib(26.8),
        mem_free_bytes: gib(11.4),
        mem_used_bytes: gib(27.9),
        cached_bytes: gib(15.4),
        buffers_bytes: gib(0.8),
        swap_total_bytes: gib(54.7),
        swap_used_bytes: gib(0.0),
        gpu_busy_pct: Some(74.2),
        vram_total_bytes: gib(8.0),
        vram_used_bytes: gib(6.8),
        gtt_total_bytes: gib(27.36),
        gtt_used_bytes: gib(14.9),
        sclk_mhz: Some(2540.0),
        gpu_power_w: Some(82.5),
        vddgfx_mv: Some(985.0),
        vddnb_mv: Some(812.0),
        gpu_temp_c: Some(67.4),
        cpu_temp_c: Some(71.2),
        ram_temp_c: Some(46.0),
        nvme_temp_c: Some(41.5),
        ambient_temp_c: Some(29.0),
        fans_rpm: vec![("Fan 1".to_string(), 2480), ("Fan 2".to_string(), 2390)],
        max_fan_rpm: Some(2480),
        disk_read_mb_s: 142.0,
        disk_write_mb_s: 18.5,
        net_rx_mb_s: 4.2,
        net_tx_mb_s: 1.1,
        zfs_arc: None,
        battery: None,
        sensors: Vec::new(),
    };
    let headroom = MemoryHeadroom::from_hardware(&hw);

    let mut backends = BTreeMap::new();
    backends.insert(
        "unsloth".to_string(),
        BackendHealth {
            online: true,
            models: 6,
            url: Some("http://127.0.0.1:8888".to_string()),
        },
    );
    backends.insert(
        "strata".to_string(),
        BackendHealth {
            online: true,
            models: 2,
            url: Some("http://127.0.0.1:11436".to_string()),
        },
    );
    backends.insert(
        "ollama".to_string(),
        BackendHealth {
            online: true,
            models: 3,
            url: Some("http://127.0.0.1:11434".to_string()),
        },
    );

    let slots = vec![
        ModelSlotInfo {
            id: "qwen4".to_string(),
            display_name: "Qwen4 35B-A3B MoE".to_string(),
            backend: BackendKind::Unsloth,
            status: SlotResidencyStatus::Hot,
            vram_gb: 21.4,
            size_gb: 20.1,
            context_length: Some(65536),
            decode_tps: 48.6,
            prefill_tps: 1120.0,
            active_requests: 1,
            node: None,
            ephemeral: false,
        },
        ModelSlotInfo {
            id: "gpu-tunnel/demo-org/Remote-122B".to_string(),
            display_name: "demo-org/Remote-122B".to_string(),
            backend: BackendKind::Remote,
            status: SlotResidencyStatus::Hot,
            vram_gb: 0.0,
            size_gb: 0.0,
            context_length: Some(32768),
            decode_tps: 38.4,
            prefill_tps: 640.0,
            active_requests: 1,
            node: Some("gpu-tunnel".to_string()),
            ephemeral: true,
        },
        ModelSlotInfo {
            id: "ling".to_string(),
            display_name: "Strata Ling 3.2 Air".to_string(),
            backend: BackendKind::Strata,
            status: SlotResidencyStatus::Warm,
            vram_gb: 9.8,
            size_gb: 9.1,
            context_length: Some(32768),
            decode_tps: 0.0,
            prefill_tps: 0.0,
            active_requests: 0,
            node: None,
            ephemeral: false,
        },
        ModelSlotInfo {
            id: "qwen3:8b".to_string(),
            display_name: "Qwen3 8B Instruct".to_string(),
            backend: BackendKind::Ollama,
            status: SlotResidencyStatus::Idle,
            vram_gb: 0.0,
            size_gb: 5.2,
            context_length: Some(16384),
            decode_tps: 0.0,
            prefill_tps: 0.0,
            active_requests: 0,
            node: None,
            ephemeral: false,
        },
    ];

    let mk_model = |id: &str,
                    backend: BackendKind,
                    loaded: bool,
                    available: bool,
                    size_gb: f64,
                    aliases: &[&str],
                    desc: &str| UnifiedModelInfo {
        id: id.to_string(),
        object: "model".to_string(),
        created: 1_766_400_000,
        owned_by: backend,
        backend,
        backend_online: true,
        loaded,
        available,
        upstream_id: id.to_string(),
        folder: Some(id.to_string()),
        size_gb,
        aliases: aliases.iter().map(|s| (*s).to_string()).collect(),
        description: desc.to_string(),
        model_type: ModelType::Chat,
        node: None,
        ephemeral: false,
        online: Some(true),
    };

    let models = vec![
        mk_model(
            "qwen4",
            BackendKind::Unsloth,
            true,
            true,
            20.1,
            &["qwen4-35b", "qwen4-gguf"],
            "Qwen4 35B-A3B MoE (UD-Q4_K_XL, vision+MTP)",
        ),
        mk_model(
            "ling",
            BackendKind::Strata,
            true,
            true,
            9.1,
            &["ling-air", "strata-ling"],
            "Strata Ling 3.2 Air (.strata pack)",
        ),
        mk_model(
            "swarm",
            BackendKind::Unsloth,
            false,
            true,
            9.4,
            &["smolswarm"],
            "HuggingFaceSwarms 9B (Q8_0)",
        ),
        mk_model(
            "inkling",
            BackendKind::Unsloth,
            false,
            true,
            11.2,
            &["inkling-2", "inkling-mini"],
            "Inkling 2 Mini (UD-Q4_K_XL, vision+DSpark)",
        ),
        mk_model(
            "muse",
            BackendKind::Unsloth,
            false,
            true,
            18.4,
            &["muse-glimmer", "glimmer"],
            "Meta Muse Glimmer 1.5 30B dense (UD-Q4_K_XL)",
        ),
        mk_model(
            "cascade",
            BackendKind::Unsloth,
            false,
            true,
            31.5,
            &["nemotron", "cascade-3"],
            "NVIDIA Nemotron Cascade 3 30B-A3B (Q8_0)",
        ),
        mk_model(
            "mistral-large-95b",
            BackendKind::Unsloth,
            false,
            true,
            49.2,
            &["mistral", "large-95b"],
            "Mistral Large 95B-A7B MoE (UD-Q8_K_XL)",
        ),
        mk_model(
            "qwen3:8b",
            BackendKind::Ollama,
            false,
            true,
            5.2,
            &["qwen3"],
            "Qwen3 8B Q4_K_M local Ollama model",
        ),
        UnifiedModelInfo {
            id: "gpu-tunnel/demo-org/Remote-122B".to_string(),
            object: "model".to_string(),
            created: 1_766_400_000,
            owned_by: BackendKind::Remote,
            backend: BackendKind::Remote,
            backend_online: true,
            loaded: true,
            available: true,
            upstream_id: "demo-org/Remote-122B".to_string(),
            folder: None,
            size_gb: 0.0,
            aliases: Vec::new(),
            description: "Remote GPU node gpu-tunnel (ephemeral)".to_string(),
            model_type: ModelType::Chat,
            node: Some("gpu-tunnel".to_string()),
            ephemeral: true,
            online: Some(true),
        },
    ];

    let remote_nodes = vec![
        RemoteNodeStatus {
            checked_at_ms: None, last_success_ms: None, consecutive_failures: 0,
            name: "gpu-tunnel".to_string(),
            url: "http://127.0.0.1:8000/v1".to_string(),
            ephemeral: true,
            dynamic: true,
            online: true,
            latency_ms: 14.0,
            models: vec!["demo-org/Remote-122B".to_string()],
            active_requests: 1,
            decode_tps: 38.4,
            error: None,
        },
        RemoteNodeStatus {
            checked_at_ms: None, last_success_ms: None, consecutive_failures: 0,
            name: "burst-gpu".to_string(),
            url: "http://127.0.0.1:8001/v1".to_string(),
            ephemeral: true,
            dynamic: true,
            online: false,
            latency_ms: 0.0,
            models: Vec::new(),
            active_requests: 0,
            decode_tps: 0.0,
            error: None,
        },
        RemoteNodeStatus {
            checked_at_ms: None, last_success_ms: None, consecutive_failures: 0,
            name: "GPU Box".to_string(),
            url: "http://100.64.0.10:11435".to_string(),
            ephemeral: false,
            dynamic: false,
            online: true,
            latency_ms: 8.0,
            models: vec!["gemma-4-26b".to_string()],
            active_requests: 0,
            decode_tps: 0.0,
            error: None,
        },
    ];

    let snapshot = DashboardSnapshot {
        ts_epoch: hw.ts_epoch,
        host: HostProfile {
            hostname: "workstation".to_string(),
            cpu_model: "AMD Ryzen 7 7840HS w/ Radeon 780M".to_string(),
            cpu_cores: 16,
            drm_card_name: Some("card1".to_string()),
            gpu_vendor: Some("AMD".to_string()),
            gpu_device: Some("Radeon 780M".to_string()),
            gpu_driver: Some("amdgpu".to_string()),
            total_ram_bytes: gib(54.7),
            vram_total_bytes: gib(8.0),
            gtt_total_bytes: gib(27.36),
            has_zfs: false,
            is_laptop: false,
        },
        hardware: hw,
        headroom,
        inference: InferenceMetrics {
            ai_mem_gb: 21.4,
            strata_mem_gb: 9.8,
            ollama_mem_gb: 0.0,
            decode_tps: 48.6,
            prefill_tps: 1120.0,
            strata_decode_tps: 0.0,
            ollama_decode_tps: 0.0,
            ms_per_tok: 20.6,
            mtp_accept_pct: 68.5,
            unsloth_online: true,
            unsloth_latency_ms: 4.2,
            local_gguf_count: 14,
        },
        wake_lock: WakeLockStatus {
            mode: WakeLockMode::OnInference,
            active: true,
            inhibitor_who: "murmur".to_string(),
            error: None,
        },
        backends,
        local_engines: default_local_engine_presets()
            .into_iter()
            .map(|p| {
                let (online, latency_ms, models) = match p.id.as_str() {
                    "ollama" => (true, 2.4, vec!["qwen3:8b".to_string(), "llama3.3:70b".to_string()]),
                    "lmstudio" => (true, 3.1, vec!["qwen3-coder-32b".to_string()]),
                    "llama-server" => (true, 1.8, vec!["mistral-small-24b".to_string()]),
                    "unsloth" => (true, 4.2, vec!["qwen4".to_string()]),
                    "strata" => (true, 3.6, vec!["ling".to_string()]),
                    _ => (false, 0.0, Vec::new()),
                };
                LocalEngineStatus {
                    id: p.id,
                    label: p.label,
                    url: p.default_url,
                    install_url: p.install_url,
                    category: p.category,
                    description: p.description,
                    online,
                    latency_ms,
                    models,
                }
            })
            .collect(),
        slots,
        models,
        remote_nodes,
    };

    // 60 realistic history buckets spanning 15 minutes
    let mut history = Vec::with_capacity(60);
    let base_ts = snapshot.ts_epoch - 900.0;
    for i in 0..60 {
        let t = i as f64;
        let burst = if (18..=32).contains(&i) || i >= 46 {
            1.0
        } else {
            0.18
        };
        let wave = (t * 0.25).sin();
        let gpu_busy = (12.0 + burst * 66.0 + wave * 6.5).clamp(2.0, 99.0);
        let decode_tps = if burst > 0.5 {
            (46.0 + (t * 0.4).cos() * 4.5).max(0.0)
        } else {
            0.0
        };
        let prefill_tps = if (18..=21).contains(&i) || (46..=49).contains(&i) {
            1080.0 + (t * 0.7).sin() * 90.0
        } else {
            0.0
        };
        let power_w = 24.0 + burst * 62.0 + wave * 5.0;
        let avg = TelemetrySample {
            ts: base_ts + t * 15.0,
            total_mem_gb: 54.7,
            ai_mem_gb: if i < 16 { 9.8 } else { 21.4 },
            strata_mem_gb: 9.8,
            ollama_mem_gb: 0.0,
            system_mem_gb: 6.4 + wave * 0.4,
            free_mem_gb: (54.7_f64 - (if i < 16 { 16.2 } else { 27.8 })).max(4.0),
            gtt_used_gb: if i < 16 { 5.4 } else { 14.9 },
            vram_used_gb: if i < 16 { 3.1 } else { 6.8 },
            cached_gb: 15.4,
            swap_used_gb: 0.0,
            zfs_arc_gb: 0.0,
            decode_tps,
            prefill_tps,
            strata_decode_tps: 0.0,
            ollama_decode_tps: 0.0,
            ms_per_tok: if decode_tps > 0.0 {
                1000.0 / decode_tps
            } else {
                0.0
            },
            mtp_accept_pct: if decode_tps > 0.0 {
                67.0 + wave * 4.0
            } else {
                0.0
            },
            energy_tok_per_w: if power_w > 0.0 && decode_tps > 0.0 {
                decode_tps / power_w
            } else {
                0.0
            },
            gpu_busy,
            sclk_mhz: 1100.0 + burst * 1450.0,
            power_w,
            vddgfx_mv: 780.0 + burst * 210.0,
            vddnb_mv: 790.0 + burst * 24.0,
            gpu_temp: 44.0 + burst * 24.0 + wave * 1.8,
            cpu_busy: 14.0 + burst * 18.0 + (t * 0.31).cos() * 4.0,
            cpu_freq_mhz: 3600.0 + burst * 1050.0,
            load_1m: 1.2 + burst * 1.1,
            cpu_temp: 47.0 + burst * 23.0 + wave * 1.5,
            ram_temp: 39.0 + burst * 7.0,
            nvme_temp: 38.0 + burst * 3.5,
            ambient_temp: 28.5 + wave * 0.4,
            fan_rpm: 1150.0 + burst * 1350.0,
            disk_read_mb_s: if i == 16 || i == 17 {
                1480.0
            } else {
                14.0 + wave.abs() * 18.0
            },
            disk_write_mb_s: 6.0 + (t * 0.5).sin().abs() * 12.0,
            net_rx_mb_s: 2.2 + wave.abs() * 3.4,
            net_tx_mb_s: 0.9 + (t * 0.3).cos().abs() * 1.4,
            unsloth_online: 1.0,
            unsloth_latency_ms: 3.8 + wave.abs() * 1.2,
            local_gguf_count: 14.0,
        };
        let mut max = avg.clone();
        max.gpu_busy = (avg.gpu_busy + 5.5).min(100.0);
        max.decode_tps = if avg.decode_tps > 0.0 {
            avg.decode_tps + 3.2
        } else {
            0.0
        };
        max.power_w = avg.power_w + 6.5;
        let mut min = avg.clone();
        min.gpu_busy = (avg.gpu_busy - 4.0).max(0.0);
        history.push(HistoryBucket {
            ts: avg.ts,
            sample_count: 15,
            avg,
            max,
            min,
        });
    }

    let benchmarks = vec![
        BenchmarkRecord {
            engine: "strata".to_string(),
            model_id: "ling".to_string(),
            display_name: "Strata Ling 3.2 Air".to_string(),
            quant: "Strata-Q4".to_string(),
            size_gb: 9.1,
            context_tested: 32768,
            total_tokens: 256,
            decode_tok_s: 74.8,
            prefill_tok_s: 1640.0,
            ttft_ms: 148.0,
            elapsed_s: 3.57,
            draft_accept_pct: 0.0,
            peak_mem_gb: 11.4,
            avg_power_w: 71.0,
            tok_per_w: 1.05,
            joules_per_tok: 0.95,
            status: "PASSED".to_string(),
            error: String::new(),
            tags: vec!["fast".to_string()],
            last_tested: "2026-12-23T14:20:00Z".to_string(),
        },
        BenchmarkRecord {
            engine: "ollama".to_string(),
            model_id: "qwen3:8b".to_string(),
            display_name: "Qwen3 8B Instruct".to_string(),
            quant: "Q4_K_M".to_string(),
            size_gb: 5.2,
            context_tested: 16384,
            total_tokens: 256,
            decode_tok_s: 61.3,
            prefill_tok_s: 1320.0,
            ttft_ms: 184.0,
            elapsed_s: 4.35,
            draft_accept_pct: 0.0,
            peak_mem_gb: 7.4,
            avg_power_w: 62.5,
            tok_per_w: 0.98,
            joules_per_tok: 1.02,
            status: "PASSED".to_string(),
            error: String::new(),
            tags: Vec::new(),
            last_tested: "2026-12-23T12:15:00Z".to_string(),
        },
        BenchmarkRecord {
            engine: "unsloth".to_string(),
            model_id: "qwen4".to_string(),
            display_name: "Qwen4 35B-A3B MoE".to_string(),
            quant: "UD-Q4_K_XL".to_string(),
            size_gb: 20.1,
            context_tested: 65536,
            total_tokens: 256,
            decode_tok_s: 48.6,
            prefill_tok_s: 1120.0,
            ttft_ms: 215.0,
            elapsed_s: 5.48,
            draft_accept_pct: 68.5,
            peak_mem_gb: 23.8,
            avg_power_w: 82.5,
            tok_per_w: 0.59,
            joules_per_tok: 1.70,
            status: "PASSED".to_string(),
            error: String::new(),
            tags: vec!["mtp".to_string()],
            last_tested: "2026-12-23T16:10:00Z".to_string(),
        },
        BenchmarkRecord {
            engine: "unsloth".to_string(),
            model_id: "inkling".to_string(),
            display_name: "Inkling 2 Mini".to_string(),
            quant: "UD-Q4_K_XL".to_string(),
            size_gb: 11.2,
            context_tested: 32768,
            total_tokens: 256,
            decode_tok_s: 42.1,
            prefill_tok_s: 980.0,
            ttft_ms: 242.0,
            elapsed_s: 6.32,
            draft_accept_pct: 54.0,
            peak_mem_gb: 13.6,
            avg_power_w: 76.0,
            tok_per_w: 0.55,
            joules_per_tok: 1.81,
            status: "PASSED".to_string(),
            error: String::new(),
            tags: Vec::new(),
            last_tested: "2026-12-23T11:40:00Z".to_string(),
        },
        BenchmarkRecord {
            engine: "unsloth".to_string(),
            model_id: "muse".to_string(),
            display_name: "Muse Glimmer 1.5 30B".to_string(),
            quant: "UD-Q4_K_XL".to_string(),
            size_gb: 18.4,
            context_tested: 32768,
            total_tokens: 256,
            decode_tok_s: 21.4,
            prefill_tok_s: 690.0,
            ttft_ms: 392.0,
            elapsed_s: 12.35,
            draft_accept_pct: 0.0,
            peak_mem_gb: 22.9,
            avg_power_w: 94.0,
            tok_per_w: 0.23,
            joules_per_tok: 4.39,
            status: "PASSED".to_string(),
            error: String::new(),
            tags: Vec::new(),
            last_tested: "2026-12-23T10:05:00Z".to_string(),
        },
        BenchmarkRecord {
            engine: "unsloth".to_string(),
            model_id: "mistral-large-95b".to_string(),
            display_name: "Mistral Large 95B".to_string(),
            quant: "UD-Q8_K_XL".to_string(),
            size_gb: 49.2,
            context_tested: 32768,
            total_tokens: 0,
            decode_tok_s: 0.0,
            prefill_tok_s: 0.0,
            ttft_ms: 0.0,
            elapsed_s: 0.0,
            draft_accept_pct: 0.0,
            peak_mem_gb: 34.8,
            avg_power_w: 0.0,
            tok_per_w: 0.0,
            joules_per_tok: 0.0,
            status: "FAILED".to_string(),
            error: "Insufficient GPU pool headroom".to_string(),
            tags: Vec::new(),
            last_tested: "2026-12-22T22:50:00Z".to_string(),
        },
        BenchmarkRecord {
            engine: "remote:gpu-tunnel".to_string(),
            model_id: "gpu-tunnel/demo-org/Remote-122B".to_string(),
            display_name: "Remote-122B (gpu-tunnel)".to_string(),
            quant: "EPHEMERAL".to_string(),
            size_gb: 0.0,
            context_tested: 32768,
            total_tokens: 256,
            decode_tok_s: 38.4,
            prefill_tok_s: 0.0,
            ttft_ms: 285.0,
            elapsed_s: 6.95,
            draft_accept_pct: 0.0,
            peak_mem_gb: 0.0,
            avg_power_w: 0.0,
            tok_per_w: 0.0,
            joules_per_tok: 0.0,
            status: "PASSED".to_string(),
            error: String::new(),
            tags: vec!["remote".to_string(), "ephemeral".to_string()],
            last_tested: "2026-12-23T17:00:00Z".to_string(),
        },
    ];

    let mut qwen4_tasks = BTreeMap::new();
    qwen4_tasks.insert(
        "fix".to_string(),
        CodingTaskBreakdown {
            runs: 6,
            attempt_1_pass_rate: 0.833,
            final_pass_rate: 1.0,
            avg_attempts: 1.17,
            avg_effective_tok_s: 44.8,
            profile_score: Some(0.86),
        },
    );
    qwen4_tasks.insert(
        "code".to_string(),
        CodingTaskBreakdown {
            runs: 5,
            attempt_1_pass_rate: 0.80,
            final_pass_rate: 0.80,
            avg_attempts: 1.40,
            avg_effective_tok_s: 41.2,
            profile_score: Some(0.84),
        },
    );
    qwen4_tasks.insert(
        "test".to_string(),
        CodingTaskBreakdown {
            runs: 3,
            attempt_1_pass_rate: 1.0,
            final_pass_rate: 1.0,
            avg_attempts: 1.0,
            avg_effective_tok_s: 47.0,
            profile_score: Some(0.82),
        },
    );
    qwen4_tasks.insert(
        "security".to_string(),
        CodingTaskBreakdown {
            runs: 0,
            attempt_1_pass_rate: 0.0,
            final_pass_rate: 0.0,
            avg_attempts: 0.0,
            avg_effective_tok_s: 0.0,
            profile_score: Some(0.88),
        },
    );

    let mut remote_tasks = BTreeMap::new();
    remote_tasks.insert(
        "fix".to_string(),
        CodingTaskBreakdown {
            runs: 5,
            attempt_1_pass_rate: 0.80,
            final_pass_rate: 1.0,
            avg_attempts: 1.2,
            avg_effective_tok_s: 36.1,
            profile_score: Some(0.92),
        },
    );
    remote_tasks.insert(
        "security".to_string(),
        CodingTaskBreakdown {
            runs: 4,
            attempt_1_pass_rate: 1.0,
            final_pass_rate: 1.0,
            avg_attempts: 1.0,
            avg_effective_tok_s: 34.8,
            profile_score: Some(0.93),
        },
    );
    remote_tasks.insert(
        "architecture".to_string(),
        CodingTaskBreakdown {
            runs: 3,
            attempt_1_pass_rate: 0.667,
            final_pass_rate: 1.0,
            avg_attempts: 1.33,
            avg_effective_tok_s: 33.4,
            profile_score: Some(0.91),
        },
    );
    remote_tasks.insert(
        "code".to_string(),
        CodingTaskBreakdown {
            runs: 2,
            attempt_1_pass_rate: 1.0,
            final_pass_rate: 1.0,
            avg_attempts: 1.0,
            avg_effective_tok_s: 37.5,
            profile_score: Some(0.92),
        },
    );

    let mut ling_tasks = BTreeMap::new();
    ling_tasks.insert(
        "markdown".to_string(),
        CodingTaskBreakdown {
            runs: 4,
            attempt_1_pass_rate: 0.75,
            final_pass_rate: 1.0,
            avg_attempts: 1.25,
            avg_effective_tok_s: 69.0,
            profile_score: Some(0.78),
        },
    );
    ling_tasks.insert(
        "test".to_string(),
        CodingTaskBreakdown {
            runs: 2,
            attempt_1_pass_rate: 0.50,
            final_pass_rate: 0.50,
            avg_attempts: 1.50,
            avg_effective_tok_s: 64.0,
            profile_score: Some(0.72),
        },
    );

    let coding_evals = vec![
        CodingEvalSummary {
            model_id: "Remote-122B".to_string(),
            display_name: "Remote-122B".to_string(),
            aliases: vec!["demo-org/Remote-122B".to_string()],
            runs: 14,
            attempt_1_pass_rate: 0.857,
            final_pass_rate: 0.929,
            avg_attempts: 1.14,
            avg_effective_tok_s: 35.4,
            total_output_tokens: 18_420,
            by_task: remote_tasks,
            best_tasks: vec!["security".to_string(), "fix".to_string()],
            last_run: Some("2026-12-23T17:12:00Z".to_string()),
            profile_notes: Some("Strong multi-file refactor and security audit accuracy on remote GPU.".to_string()),
            profile_source: Some("empirical".to_string()),
            prefer_no_think: Some(false),
        },
        CodingEvalSummary {
            model_id: "qwen4".to_string(),
            display_name: "Qwen4 35B-A3B MoE".to_string(),
            aliases: vec!["qwen4-35b".to_string()],
            runs: 14,
            attempt_1_pass_rate: 0.857,
            final_pass_rate: 0.929,
            avg_attempts: 1.21,
            avg_effective_tok_s: 44.0,
            total_output_tokens: 15_100,
            by_task: qwen4_tasks,
            best_tasks: vec!["test".to_string(), "fix".to_string()],
            last_run: Some("2026-12-23T16:40:00Z".to_string()),
            profile_notes: Some("Fast local MoE default for fixes and unit tests.".to_string()),
            profile_source: Some("empirical".to_string()),
            prefer_no_think: Some(false),
        },
        CodingEvalSummary {
            model_id: "ling".to_string(),
            display_name: "Strata Ling 3.2 Air".to_string(),
            aliases: vec!["ling-air".to_string()],
            runs: 6,
            attempt_1_pass_rate: 0.667,
            final_pass_rate: 0.833,
            avg_attempts: 1.33,
            avg_effective_tok_s: 67.3,
            total_output_tokens: 4_890,
            by_task: ling_tasks,
            best_tasks: vec!["markdown".to_string()],
            last_run: Some("2026-12-23T15:05:00Z".to_string()),
            profile_notes: Some("Ultra-fast docs and boilerplate generation.".to_string()),
            profile_source: Some("prior".to_string()),
            prefer_no_think: Some(true),
        },
    ];

    let demo_peek = "\
    missing = sorted(expected - live)
    extra = sorted(live - expected)
    detail += f\"; missing={missing} extra={extra}\"
    return {\"name\": \"atheris\", \"ok\": ok, \"detail\": detail}
```

## Updated Health Probe

Replaced the strict check with an **optional dependency guard** so `check_atheris()` degrades gracefully when `atheris` is absent:

- Preserves exact `dict[str, Any]` response shape across all local runners
- Marks missing fuzzers as `\"optional\": True` instead of failing startup
- Streams live output over WebSocket with bounded overnight RAM usage

```python
def _check_atheris() -> dict[str, Any]:
    try:
        import atheris
        from fuzzer_llm.intermediate_representation.harness_ast_validator import (
            VALID_FDP_METHODS,
        )
    except ImportError as exc:
        return {
            \"name\": \"atheris\",
            \"ok\": False,
            \"optional\": True,
            \"detail\": f\"not installed (optional): {exc}\",
        }
```

Verification passed across **all 11 local models** with zero memory growth and low first-token latency."
        .to_string();
    let mut peek_buffers = BTreeMap::new();
    peek_buffers.insert("gpu-tunnel/demo-org/Remote-122B".to_string(), demo_peek.clone());
    peek_buffers.insert(
        "qwen4".to_string(),
        "Local Unsloth decoding active with clean prompt reuse and low first-token latency across the local router.".to_string(),
    );
    let mut peek_model_tps = BTreeMap::new();
    peek_model_tps.insert("gpu-tunnel/demo-org/Remote-122B".to_string(), 38.4);
    peek_model_tps.insert("qwen4".to_string(), 48.6);
    let mut peek_labels = BTreeMap::new();
    peek_labels.insert(
        "gpu-tunnel/demo-org/Remote-122B".to_string(),
        "[gpu-tunnel] demo-org/Remote-122B".to_string(),
    );
    let mut peek_nodes = BTreeMap::new();
    peek_nodes.insert(
        "gpu-tunnel/demo-org/Remote-122B".to_string(),
        "gpu-tunnel".to_string(),
    );

    let demo_trace_ts = (snapshot.ts_epoch * 1000.0) as i64 - 45_000;
    let demo_spans = vec![
        LlmSpanRecord {
            span_id: "a1b2c3d400000001".to_string(),
            trace_id: "00112233445566778899aabbccddeeff".to_string(),
            parent_span_id: None,
            span_name: "Agent.Plan".to_string(),
            span_kind: "AGENT".to_string(),
            project_name: "murmur".to_string(),
            started_at_ms: demo_trace_ts,
            ended_at_ms: demo_trace_ts + 3_400,
            latency_ms: 3400.0,
            ttft_ms: Some(165.0),
            decode_tps: Some(48.6),
            node: "local".to_string(),
            provider: "unsloth".to_string(),
            model: "qwen4".to_string(),
            asked_model: "qwen4".to_string(),
            status_code: Some(200),
            status_ok: true,
            error_message: None,
            prompt_tokens: 1_840,
            completion_tokens: 412,
            reasoning_tokens: 128,
            total_tokens: 2_252,
            input_messages_json: r#"[{"role":"system","content":"You are a meticulous Rust systems engineer."},{"role":"user","content":"Audit the SQLite FTS5 indexing path for lock contention."}]"#.to_string(),
            output_content: "Batching FTS5 deletes and inserts inside the same WAL transaction eliminates write amplification and keeps lock duration under 0.4ms.".to_string(),
            reasoning_content: "Checking WAL mode + prepare_cached inside transaction. Keeping FTS updates off the proxy hot path via bounded mpsc guarantees zero tail-latency impact.".to_string(),
            tool_calls_json: r#"[{"id":"call_audit_1","name":"read_file","arguments":"{\"path\":\"crates/murmur-core/src/traces.rs\",\"start_line\":380}"}]"#.to_string(),
            attributes_json: r#"{"openinference.span.kind":"AGENT","llm.invocation_parameters":"{\"temperature\":0.2,\"stream\":true}"}"#.to_string(),
            source: "proxy".to_string(),
        },
        LlmSpanRecord {
            span_id: "a1b2c3d400000002".to_string(),
            trace_id: "00112233445566778899aabbccddeeff".to_string(),
            parent_span_id: Some("a1b2c3d400000001".to_string()),
            span_name: "ChatCompletion".to_string(),
            span_kind: "LLM".to_string(),
            project_name: "murmur".to_string(),
            started_at_ms: demo_trace_ts + 420,
            ended_at_ms: demo_trace_ts + 2_680,
            latency_ms: 2260.0,
            ttft_ms: Some(245.0),
            decode_tps: Some(38.4),
            node: "gpu-tunnel".to_string(),
            provider: "remote:gpu-tunnel".to_string(),
            model: "demo-org/Remote-122B".to_string(),
            asked_model: "gpu-tunnel/demo-org/Remote-122B".to_string(),
            status_code: Some(200),
            status_ok: true,
            error_message: None,
            prompt_tokens: 3_200,
            completion_tokens: 680,
            reasoning_tokens: 210,
            total_tokens: 3_880,
            input_messages_json: r#"[{"role":"user","content":"Generate FTS5 query sanitizer edge-case tests."}]"#.to_string(),
            output_content: "Added 6 sanitizer tests covering punctuation, quotes, multi-word AND prefix queries, and LIKE fallback.".to_string(),
            reasoning_content: "Double quotes inside FTS5 tokens must be doubled to avoid syntax errors on pasted Rust paths.".to_string(),
            tool_calls_json: "[]".to_string(),
            attributes_json: r#"{"openinference.span.kind":"LLM","local_ai.node":"gpu-tunnel"}"#.to_string(),
            source: "proxy".to_string(),
        },
        LlmSpanRecord {
            span_id: "a1b2c3d400000003".to_string(),
            trace_id: "00112233445566778899aabbccddeeff".to_string(),
            parent_span_id: Some("a1b2c3d400000001".to_string()),
            span_name: "Verify.Tool".to_string(),
            span_kind: "TOOL".to_string(),
            project_name: "murmur".to_string(),
            started_at_ms: demo_trace_ts + 2_720,
            ended_at_ms: demo_trace_ts + 3_320,
            latency_ms: 600.0,
            ttft_ms: Some(92.0),
            decode_tps: Some(74.8),
            node: "local".to_string(),
            provider: "strata".to_string(),
            model: "ling".to_string(),
            asked_model: "ling".to_string(),
            status_code: Some(200),
            status_ok: true,
            error_message: None,
            prompt_tokens: 640,
            completion_tokens: 180,
            reasoning_tokens: 0,
            total_tokens: 820,
            input_messages_json: r#"[{"role":"user","content":"Summarize cargo test output."}]"#.to_string(),
            output_content: "All 32 unit tests passed in 0.03s.".to_string(),
            reasoning_content: String::new(),
            tool_calls_json: "[]".to_string(),
            attributes_json: r#"{"openinference.span.kind":"TOOL"}"#.to_string(),
            source: "otlp_ingest".to_string(),
        },
    ];
    let demo_summaries: Vec<LlmSpanSummary> = demo_spans
        .iter()
        .map(|s| LlmSpanSummary {
            span_id: s.span_id.clone(),
            trace_id: s.trace_id.clone(),
            parent_span_id: s.parent_span_id.clone(),
            span_name: s.span_name.clone(),
            span_kind: s.span_kind.clone(),
            project_name: s.project_name.clone(),
            started_at_ms: s.started_at_ms,
            ended_at_ms: s.ended_at_ms,
            latency_ms: s.latency_ms,
            ttft_ms: s.ttft_ms,
            decode_tps: s.decode_tps,
            node: s.node.clone(),
            provider: s.provider.clone(),
            model: s.model.clone(),
            asked_model: s.asked_model.clone(),
            status_code: s.status_code,
            status_ok: s.status_ok,
            error_message: s.error_message.clone(),
            prompt_tokens: s.prompt_tokens,
            completion_tokens: s.completion_tokens,
            reasoning_tokens: s.reasoning_tokens,
            total_tokens: s.total_tokens,
            has_reasoning: !s.reasoning_content.is_empty(),
            has_tool_calls: s.tool_calls_json != "[]",
            source: s.source.clone(),
            input_preview: "Audit the SQLite FTS5 indexing path for lock contention.".to_string(),
            output_preview: s.output_content.clone(),
        })
        .collect();
    let demo_hw_ctx = TraceHardwareContext {
        sample_count: 4,
        avg_gpu_temp_c: 67.4,
        peak_gpu_temp_c: 70.1,
        avg_power_w: 82.5,
        peak_power_w: 89.0,
        avg_gpu_busy_pct: 74.2,
        peak_gpu_busy_pct: 84.0,
        avg_vram_used_gb: 6.8,
        avg_gtt_used_gb: 14.9,
        total_mem_gb: 54.7,
        avg_mem_used_pct: 39.7,
        avg_load_1m: 2.14,
        avg_decode_tps: 48.6,
        peak_decode_tps: 54.2,
        samples: vec![TraceHardwarePoint {
            ts_ms: demo_trace_ts,
            gpu_temp_c: 67.4,
            power_w: 82.5,
            gpu_busy_pct: 74.2,
            vram_used_gb: 6.8,
            gtt_used_gb: 14.9,
            total_mem_gb: 54.7,
            load_1m: 2.14,
            decode_tps: 48.6,
        }],
    };
    let demo_prompt_total = 142_800u64;
    let demo_comp_total = 48_600u64;
    let demo_cloud_savings: Vec<CloudSavingsEstimate> = default_cloud_price_tiers()
        .into_iter()
        .map(|t| CloudSavingsEstimate {
            estimated_usd: estimate_cloud_cost_usd(
                demo_prompt_total,
                demo_comp_total,
                t.input_per_1m_usd,
                t.output_per_1m_usd,
            ),
            tier_id: t.id,
            label: t.label,
            input_per_1m_usd: t.input_per_1m_usd,
            output_per_1m_usd: t.output_per_1m_usd,
        })
        .collect();
    let mut demo_replay_spans = demo_summaries.clone();
    demo_replay_spans.push(LlmSpanSummary {
        span_id: "a1b2c3d400000004".to_string(),
        trace_id: "00112233445566778899aabbccddeeff".to_string(),
        parent_span_id: None,
        span_name: "ChatCompletion".to_string(),
        span_kind: "LLM".to_string(),
        project_name: "Antigravity".to_string(),
        started_at_ms: demo_trace_ts + 4_200,
        ended_at_ms: demo_trace_ts + 6_100,
        latency_ms: 1900.0,
        ttft_ms: Some(210.0),
        decode_tps: Some(86.4),
        node: "kimi".to_string(),
        provider: "remote:kimi".to_string(),
        model: "k3.1-pro".to_string(),
        asked_model: "kimi/k3.1-pro".to_string(),
        status_code: Some(200),
        status_ok: true,
        error_message: None,
        prompt_tokens: 2_100,
        completion_tokens: 490,
        reasoning_tokens: 160,
        total_tokens: 2_590,
        has_reasoning: true,
        has_tool_calls: false,
        source: "proxy".to_string(),
        input_preview: "Review cross-PC WebSocket deduplication edge cases.".to_string(),
        output_preview: "Deduplication via X-Murmur-Correlation-Id cleanly prevents double counting across peer hops.".to_string(),
    });
    demo_replay_spans.sort_by_key(|s| s.started_at_ms);

    let traces_list = Some(TracesListResponse {
        total: 42,
        limit: 100,
        offset: 0,
        spans: demo_summaries,
        facets: TraceFacets {
            nodes: vec!["local".to_string(), "gpu-tunnel".to_string(), "GPU Box".to_string()],
            models: vec![
                "qwen4".to_string(),
                "demo-org/Remote-122B".to_string(),
                "ling".to_string(),
            ],
            projects: vec!["murmur".to_string()],
        },
    });
    let trace_analytics = Some(TraceAnalyticsResponse {
        window: "24h".to_string(),
        total_calls: 42,
        error_calls: 1,
        error_rate_pct: 2.4,
        prompt_tokens: demo_prompt_total,
        completion_tokens: demo_comp_total,
        reasoning_tokens: 14_200,
        total_tokens: demo_prompt_total + demo_comp_total,
        p50_latency_ms: 1480.0,
        p95_latency_ms: 3620.0,
        p50_ttft_ms: 185.0,
        avg_decode_tps: 46.8,
        by_node: vec![
            TraceBreakdownRow {
                key: "local".to_string(),
                calls: 28,
                error_calls: 0,
                error_rate_pct: 0.0,
                prompt_tokens: 82_000,
                completion_tokens: 28_400,
                reasoning_tokens: 7_200,
                total_tokens: 110_400,
                avg_latency_ms: 1290.0,
                p50_latency_ms: 1180.0,
                avg_ttft_ms: 158.0,
                avg_decode_tps: 51.4,
            },
            TraceBreakdownRow {
                key: "gpu-tunnel".to_string(),
                calls: 14,
                error_calls: 1,
                error_rate_pct: 7.1,
                prompt_tokens: 60_800,
                completion_tokens: 20_200,
                reasoning_tokens: 7_000,
                total_tokens: 81_000,
                avg_latency_ms: 2140.0,
                p50_latency_ms: 2020.0,
                avg_ttft_ms: 242.0,
                avg_decode_tps: 38.4,
            },
        ],
        by_model: vec![
            TraceBreakdownRow {
                key: "qwen4".to_string(),
                calls: 22,
                error_calls: 0,
                error_rate_pct: 0.0,
                prompt_tokens: 68_000,
                completion_tokens: 23_400,
                reasoning_tokens: 7_200,
                total_tokens: 91_400,
                avg_latency_ms: 1420.0,
                p50_latency_ms: 1360.0,
                avg_ttft_ms: 170.0,
                avg_decode_tps: 48.6,
            },
            TraceBreakdownRow {
                key: "demo-org/Remote-122B".to_string(),
                calls: 14,
                error_calls: 1,
                error_rate_pct: 7.1,
                prompt_tokens: 60_800,
                completion_tokens: 20_200,
                reasoning_tokens: 7_000,
                total_tokens: 81_000,
                avg_latency_ms: 2140.0,
                p50_latency_ms: 2020.0,
                avg_ttft_ms: 242.0,
                avg_decode_tps: 38.4,
            },
            TraceBreakdownRow {
                key: "ling".to_string(),
                calls: 6,
                error_calls: 0,
                error_rate_pct: 0.0,
                prompt_tokens: 14_000,
                completion_tokens: 5_000,
                reasoning_tokens: 0,
                total_tokens: 19_000,
                avg_latency_ms: 680.0,
                p50_latency_ms: 620.0,
                avg_ttft_ms: 112.0,
                avg_decode_tps: 74.8,
            },
        ],
        series: (0..8)
            .map(|i| TraceTimeBucket {
                bucket_start_ms: demo_trace_ts - (7 - i) * 3_600_000,
                calls: (4 + (i % 5)) as usize,
                error_calls: usize::from(i == 5),
                prompt_tokens: (12_000 + i * 2_400) as u64,
                completion_tokens: (4_200 + (i % 4) * 1_600) as u64,
                reasoning_tokens: (1_200 + (i % 3) * 600) as u64,
                avg_decode_tps: 44.0 + (i as f64) * 0.8,
                avg_latency_ms: 1300.0 + (i as f64) * 90.0,
            })
            .collect(),
        cloud_savings: demo_cloud_savings,
    });
    let selected_trace_detail = Some(TraceDetailResponse {
        trace_id: "00112233445566778899aabbccddeeff".to_string(),
        spans: demo_spans,
        hardware: Some(demo_hw_ctx),
    });

    LiveDataState {
        snapshot: Some(snapshot),
        history,
        current_window: "15m".to_string(),
        benchmarks,
        coding_evals,
        coding_evals_total: 34,
        traces_list,
        trace_analytics,
        selected_trace_detail,
        peek_buffer: demo_peek,
        peek_model: "gpu-tunnel/demo-org/Remote-122B".to_string(),
        peek_tps: 38.4,
        peek_buffers,
        peek_model_tps,
        peek_labels,
        peek_nodes,
        connected: true,
        last_error: None,
        quick_prompt_output: String::new(),
        quick_prompt_running: false,
        benchmark_running: false,
        benchmark_progress: None,
        status_toast: None,
        active_node_name: "Local".to_string(),
        active_node_url: "http://127.0.0.1:11435".to_string(),
        swarm_replay_spans: demo_replay_spans,
        swarm_replay_gen: 1,
        google_status: Some(GoogleCloudStatusResponse {
            gcloud_installed: true,
            authenticated: true,
            account: Some("dev@example.com".to_string()),
            project_id: Some("murmur-ai-lab".to_string()),
            region: "us-central1".to_string(),
            vertex_openai_url: Some(
                "https://us-central1-aiplatform.googleapis.com/v1/projects/murmur-ai-lab/locations/us-central1/endpoints/openapi"
                    .to_string(),
            ),
            colab_notebook_url:
                "https://colab.research.google.com/github/mariobx/Murmur/blob/main/contrib/colab-serve.ipynb"
                    .to_string(),
            colab_local_online: true,
            colab_connected_url: Some("http://127.0.0.1:18000/v1".to_string()),
            colab_models: vec!["Qwen4-35B-A3B-Agentic387".to_string()],
            colab_cli_installed: true,
            colab_cli_sessions: vec!["murmur-gpu".to_string()],
            colab_presets: Vec::new(),
            ai_studio_key_set: true,
            ai_studio_key_url: "https://aistudio.google.com/apikey".to_string(),
            gcloud_install_url: "https://cloud.google.com/sdk/docs/install".to_string(),
        }),
        subscriptions: vec![
            murmur_core::SubscriptionBridgeStatus {
                kind: murmur_core::SubscriptionBridgeKind::ClaudeCli,
                display_name: "Claude Code CLI".to_string(),
                node_name: "claude-cli".to_string(),
                binary_path: Some("/usr/local/bin/claude".to_string()),
                installed: true,
                logged_in: true,
                account_hint: Some("Claude Pro/Max CLI".to_string()),
                install_url: "https://docs.anthropic.com/en/docs/claude-code".to_string(),
                login_command: "claude auth login".to_string(),
                default_models: vec![
                    "default".to_string(),
                    "sonnet".to_string(),
                    "opus".to_string(),
                    "haiku".to_string(),
                ],
            },
            murmur_core::SubscriptionBridgeStatus {
                kind: murmur_core::SubscriptionBridgeKind::CodexCli,
                display_name: "OpenAI Codex CLI".to_string(),
                node_name: "codex-cli".to_string(),
                binary_path: None,
                installed: false,
                logged_in: false,
                account_hint: None,
                install_url: "https://github.com/openai/codex".to_string(),
                login_command: "codex login".to_string(),
                default_models: vec!["default".to_string()],
            },
        ],
        harnesses: vec![
            murmur_core::HarnessStatus {
                kind: murmur_core::HarnessKind::Antigravity,
                display_name: "Antigravity".to_string(),
                installed: true,
                detected: true,
                mcp_configured: true,
                hooks_configured: true,
                config_path: "~/.gemini/config/mcp_config.json".to_string(),
                detail: String::new(),
            },
            murmur_core::HarnessStatus {
                kind: murmur_core::HarnessKind::Hermes,
                display_name: "Hermes".to_string(),
                installed: true,
                detected: true,
                mcp_configured: true,
                hooks_configured: true,
                config_path: "~/.hermes/config.yaml".to_string(),
                detail: String::new(),
            },
            murmur_core::HarnessStatus {
                kind: murmur_core::HarnessKind::Codex,
                display_name: "Codex".to_string(),
                installed: false,
                detected: false,
                mcp_configured: false,
                hooks_configured: false,
                config_path: "~/.codex/config.toml".to_string(),
                detail: String::new(),
            },
        ],
        ..Default::default()
    }
}
