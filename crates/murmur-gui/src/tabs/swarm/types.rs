#![forbid(unsafe_code)]

use super::*;

#[derive(Debug, Clone, PartialEq)]
pub enum SwarmAction {
    None,
    /// User clicked "View in Traces" inside a wire/pod inspector.
    JumpToTrace { trace_id: String },
    /// User entered Replay mode or changed replay window -> fetch spans once from SQLite.
    FetchReplayTraces { since_ms: i64 },
    /// User clicked the "Connect" button in the Swarm HUD to launch the Setup Wizard.
    OpenWizard,
    /// User clicked a quick Orchestrator Mode override button inside the Core inspector.
    UpdateOrchMode(murmur_core::OrchestratorModeUpdateRequest),
    /// User clicked Run Now / Pause / Resume / Kill on a Task Orb inside the inspector.
    TaskAction { task_id: String, action: String },
    /// User toggled global pause/resume for all scheduled tasks.
    SetTasksGlobalPaused(bool),
    /// User started, messaged or stopped an agent in the Chat view of a Core.
    Agent(crate::agents::AgentCommand),
}

/// Matches a Swarm Core's optional workspace name against live `orch_policies`
/// (exact basename match on `scope_key`, falling back to `"global"`).
pub(super) fn match_orch_policy<'a>(
    policies: &'a [murmur_core::WorkspacePolicy],
    workspace: Option<&str>,
) -> Option<&'a murmur_core::WorkspacePolicy> {
    if let Some(ws) = workspace.map(str::trim).filter(|s| !s.is_empty())
        && let Some(exact) = policies.iter().find(|p| {
            let base = std::path::Path::new(&p.scope_key)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(&p.scope_key);
            base.eq_ignore_ascii_case(ws) || p.scope_key.eq_ignore_ascii_case(ws)
        })
    {
        return Some(exact);
    }
    policies
        .iter()
        .find(|p| p.scope_key.eq_ignore_ascii_case("global"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum SwarmMode {
    #[default]
    Live,
    Replay,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum EndpointBrand {
    Antigravity,
    Nous,
    OpenRouter,
    Kimi,
    Anthropic,
    Gemini,
    OpenAi,
    Copilot,
    DeepSeek,
    Xai,
    Mistral,
    /// Other recognizable model makers already represented in the offline brand atlas.
    Model(BrandIconKey),
    LocalGpu,
    CloudTunnel,
    Generic,
}

impl EndpointBrand {
    pub(super) fn vendor_color(self) -> Option<Color> {
        match self {
            Self::Antigravity => Some(Color::hex(0x4285F4)),
            Self::Nous => Some(Color::hex(0xF59E0B)),
            Self::OpenRouter => Some(Color::hex(0x6366F1)),
            Self::Kimi => Some(Color::hex(0x2563EB)),
            Self::Anthropic => Some(Color::hex(0xEA723D)),
            Self::Gemini => Some(Color::hex(0x4E8CFF)),
            Self::OpenAi => Some(Color::WHITE),
            Self::Copilot => Some(Color::hex(0x58A6FF)),
            Self::DeepSeek => Some(Color::hex(0x4D6BFE)),
            Self::Xai => Some(Color::hex(0xE4E4E7)),
            Self::Mistral => Some(Color::hex(0xFF7000)),
            Self::Model(key) => key.signature_color(),
            Self::LocalGpu | Self::CloudTunnel | Self::Generic => None,
        }
    }

    /// Secondary highlight sheen paired with `vendor_color()` for dual-tone box rims.
    pub(super) fn highlight_color(self, fallback: Color) -> Color {
        match self {
            Self::Kimi => Color::hex(0x60A5FA),       // Ice-cobalt highlight over Moonshot black-blue
            Self::Anthropic => Color::hex(0xFDBA74),  // Warm peach-orange highlight over Anthropic terracotta
            Self::OpenAi => Color::hex(0xD4D4D4),     // Silver on black glass
            Self::DeepSeek => Color::hex(0x93C5FD),   // Luminous periwinkle highlight
            Self::Nous => Color::hex(0xFDE68A),       // Warm gold sheen
            Self::OpenRouter => Color::hex(0xA5B4FC), // Indigo-lavender highlight
            Self::Mistral => Color::hex(0xFDE047),    // Solar amber highlight
            Self::Xai => Color::WHITE,                // Titanium highlight
            Self::Gemini | Self::Antigravity => Color::hex(0x60A5FA),
            Self::Copilot => Color::hex(0x93C5FD),
            Self::Model(_) | Self::LocalGpu | Self::CloudTunnel | Self::Generic => {
                fallback.lerp(Color::WHITE, 0.32)
            }
        }
    }

    /// Subtle signature dark-glass interior tint so Kimi feels like Moonshot black-blue,
    /// Claude glows warm dark-terracotta, and local GPUs carry a crisp hardware sheen.
    pub(super) fn card_glass_tint(self, base: Color) -> Color {
        match self {
            Self::Kimi => Color::hex(0x040A18),       // Deep Moonshot black + midnight cobalt
            Self::Anthropic => Color::hex(0x190B05),  // Deep warm espresso-orange
            Self::OpenAi => Color::BLACK,
            Self::DeepSeek => Color::hex(0x080D20),   // Deep indigo-obsidian
            Self::Mistral => Color::hex(0x1A0C04),    // Deep blaze-obsidian
            Self::Nous => Color::hex(0x171005),       // Deep gold-obsidian
            _ => BG_SURFACE.lerp(base, 0.08),
        }
    }

    pub(super) fn is_cloud_vendor(self) -> bool {
        matches!(
            self,
            Self::Nous
                | Self::OpenRouter
                | Self::Kimi
                | Self::Anthropic
                | Self::Gemini
                | Self::OpenAi
                | Self::Copilot
                | Self::DeepSeek
                | Self::Xai
                | Self::Mistral
        )
    }

    pub(super) fn display_label(self) -> &'static str {
        match self {
            Self::Antigravity => "Antigravity",
            Self::Nous => "Nous Research",
            Self::OpenRouter => "OpenRouter",
            Self::Kimi => "Kimi",
            Self::Anthropic => "Anthropic",
            Self::Gemini => "Gemini",
            Self::OpenAi => "OpenAI",
            Self::Copilot => "Copilot",
            Self::DeepSeek => "DeepSeek",
            Self::Xai => "xAI",
            Self::Mistral => "Mistral",
            Self::Model(key) => match key {
                BrandIconKey::Qwen => "Qwen",
                BrandIconKey::Meta => "Meta",
                BrandIconKey::Nvidia => "NVIDIA",
                BrandIconKey::Gemma => "Gemma",
                BrandIconKey::Zhipu => "Zhipu",
                BrandIconKey::MiniMax => "MiniMax",
                BrandIconKey::Cursor => "Cursor",
                BrandIconKey::Cohere => "Cohere",
                BrandIconKey::Perplexity => "Perplexity",
                BrandIconKey::Ibm => "IBM",
                BrandIconKey::Microsoft => "Microsoft",
                BrandIconKey::StepFun => "StepFun",
                BrandIconKey::ByteDance => "ByteDance",
                BrandIconKey::Yi => "Yi",
                BrandIconKey::Nova => "Nova",
                BrandIconKey::InternLm => "InternLM",
                BrandIconKey::Liquid => "Liquid",
                BrandIconKey::Ai2 => "Ai2",
                BrandIconKey::Flux => "Flux",
                BrandIconKey::Ai21 => "AI21",
                BrandIconKey::Baichuan => "Baichuan",
                BrandIconKey::Inflection => "Inflection",
                _ => "Model",
            },
            Self::LocalGpu => "GPU Node",
            Self::CloudTunnel => "Cloud Tunnel",
            Self::Generic => "Endpoint",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum SwarmSelection {
    Core(String),
    Pod(String),
    Petal(String),
    Wire(String),
    Spark(String),
    TaskOrb(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum InspectorStreamFilter {
    #[default]
    Split,
    Prompt,
    Thinking,
    Output,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum PetalParent {
    Pod(String),
    Petal(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum SparkAnchor {
    Core(String),
    Pod(String),
    Petal(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SparkKind {
    Tool,
    Mcp,
    Skill,
    Read,
    Write,
    Compact,
    Permission,
    VerifyPass,
    VerifyFail,
}

impl SparkKind {
    pub(super) fn status_label(self) -> &'static str {
        match self {
            Self::Tool => "TOOL",
            Self::Mcp => "MCP CALL",
            Self::Skill => "SKILL",
            Self::Read => "READ",
            Self::Write => "WRITE",
            Self::Compact => "COMPACT",
            Self::Permission => "REQUEST",
            Self::VerifyPass => "PASS",
            Self::VerifyFail => "FAIL",
        }
    }

    pub(super) fn accent_color(self) -> Color {
        match self {
            Self::Tool => Color::hex(0xFDE047),
            Self::Mcp => Color::hex(0x2CD9FA),
            Self::Skill => Color::hex(0xAF86FF),
            Self::Read => Color::hex(0x63DECB),
            Self::Write => Color::hex(0xF8A461),
            Self::Compact => SEMANTIC_PURPLE,
            Self::Permission => SEMANTIC_AMBER,
            Self::VerifyPass => DOT_OK,
            Self::VerifyFail => DOT_BAD,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum HitTarget {
    Background,
    Core(String),
    Pod(String),
    Petal(String),
    Wire(String),
    Spark(String),
    TaskOrb(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum TaskOrbAnchor {
    Core(String),
    Pod(String),
    Petal(String),
}

#[derive(Debug, Clone)]
pub(super) struct TaskOrbNode {
    pub(super) pending_strike: Option<SparkKind>,
    pub(super) task: ScheduledTaskRecord,
    pub(super) anchor: TaskOrbAnchor,
    pub(super) pos: Vec2,
    pub(super) target_pos: Vec2,
    pub(super) user_offset: Vec2,
    pub(super) spawn_t: f32,
    pub(super) fade_t: f32,
    pub(super) heartbeat_t: f32,
    pub(super) cooldown_elapsed: f32,
    pub(super) order_idx: u64,
}

// ---------------------------------------------------------------------------
// Internal Topology, Replay & Animation Models
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(super) struct SwarmRun {
    pub(super) request_id: String,
    pub(super) correlation_id: Option<String>,
    pub(super) parent_request_id: Option<String>,
    pub(super) orchestrator: String,
    pub(super) agent_name: Option<String>,
    pub(super) node: String,
    pub(super) backend: BackendKind,
    pub(super) model: String,
    pub(super) brand: EndpointBrand,
    pub(super) asked_model: String,
    pub(super) task_type: Option<String>,
    pub(super) peer_access: Option<murmur_core::PeerAccess>,
    pub(super) route_reason: Option<String>,
    pub(super) attempt: Option<u32>,
    pub(super) phase: SwarmPhase,
    pub(super) started_at_ms: i64,
    pub(super) ended_at_ms: Option<i64>,
    pub(super) prompt_preview: String,
    pub(super) system_preview: Option<String>,
    pub(super) thinking_buf: String,
    pub(super) output_buf: String,
    pub(super) tool_buf: String,
    pub(super) decode_tps: f64,
    pub(super) latency_ms: f64,
    pub(super) ttft_ms: Option<f64>,
    pub(super) prompt_tokens: u64,
    pub(super) completion_tokens: u64,
    pub(super) reasoning_tokens: u64,
    pub(super) private_chunks: u64,
    pub(super) streamed_chunks: u64,
    pub(super) streamed_bytes_acc: f64,
    pub(super) reasoning_bytes_acc: f64,
    pub(super) status_code: u16,
    pub(super) error: Option<String>,
    pub(super) trace_id: Option<String>,
    pub(super) endpoint_id: String,
    pub(super) is_petal: bool,
    pub(super) order_idx: u64,
    pub(super) started_instant: Instant,
    pub(super) streaming: bool,
    pub(super) burst: Option<StreamBurst>,
    pub(super) last_activity: Instant,
}

/// Arrival time expires live telemetry. Source timestamps measure the stream
/// itself, even when several chunks reach the GUI during a single frame.
#[derive(Debug, Clone, Copy)]
pub(super) struct StreamBurst {
    start_ms: i64,
    last_ms: i64,
    baseline_bytes: f64,
    pub(super) received: Instant,
}

const STREAM_IDLE: Duration = Duration::from_secs(3);

impl SwarmRun {
    pub(super) fn note_text(&mut self, ts_ms: i64, now: Instant, bytes: usize, tps: f64) {
        self.streamed_bytes_acc += bytes as f64;
        self.streamed_chunks = (self.streamed_bytes_acc / 3.6).round().max(1.0) as u64;
        if !self.streaming {
            return;
        }
        if self.ttft_ms.is_none() && ts_ms > self.started_at_ms {
            self.ttft_ms = Some(ts_ms.saturating_sub(self.started_at_ms) as f64);
        }
        if self.burst.is_none_or(|b| {
            now.saturating_duration_since(b.received) >= STREAM_IDLE
                || ts_ms.saturating_sub(b.last_ms) >= STREAM_IDLE.as_millis() as i64
                || ts_ms < b.last_ms
        }) {
            self.burst = Some(StreamBurst {
                start_ms: ts_ms,
                last_ms: ts_ms,
                baseline_bytes: self.streamed_bytes_acc,
                received: now,
            });
        } else if let Some(burst) = &mut self.burst {
            burst.last_ms = ts_ms;
            burst.received = now;
        }
        self.decode_tps = tps;
    }

    pub(super) fn effective_completion_tokens(&self) -> u64 {
        if self.phase.is_terminal() && self.completion_tokens > 0 {
            self.completion_tokens
        } else {
            self.completion_tokens.max(self.streamed_chunks)
        }
    }

    pub(super) fn effective_latency_ms(&self) -> f64 {
        if self.latency_ms > 0.0 {
            self.latency_ms
        } else if let Some(end) = self.ended_at_ms {
            (end - self.started_at_ms).max(0) as f64
        } else {
            self.started_instant.elapsed().as_secs_f64() * 1000.0
        }
    }

    pub(super) fn effective_tps(&self) -> f64 {
        let reported = self.decode_tps.is_finite() && self.decode_tps > 0.0;
        if self.phase.is_terminal() {
            return if reported { self.decode_tps } else { 0.0 };
        }
        let Some(burst) = self.burst else { return 0.0 };
        if burst.received.elapsed() >= STREAM_IDLE {
            return 0.0;
        }
        if reported {
            return self.decode_tps;
        }
        // A single final message, or a batch with the same timestamp, has no rate.
        let elapsed_ms = burst.last_ms.saturating_sub(burst.start_ms);
        if elapsed_ms < 100 { return 0.0; }
        (self.streamed_bytes_acc - burst.baseline_bytes).max(0.0) / 3.6 * 1000.0 / elapsed_ms as f64
    }
}

#[derive(Debug, Clone)]
pub(super) struct EndpointPod {
    pub(super) id: String,
    pub(super) node: String,
    pub(super) model: String,
    pub(super) backend: BackendKind,
    pub(super) brand: EndpointBrand,
    pub(super) color: Color,
    pub(super) primary_run_id: String,
    pub(super) run_ids: Vec<String>,
    pub(super) order_idx: u64,
    pub(super) pos: Vec2,
    pub(super) target_pos: Vec2,
    pub(super) user_offset: Vec2,
    pub(super) spawn_t: f32,
    pub(super) fade_t: f32,
    pub(super) cooldown_elapsed: f32,
    pub(super) flash_t: f32,
    pub(super) selected_run_override: Option<String>,
    /// Bounded live throughput ECG ring buffer (`tok/s` sampled every `TPS_SPARKLINE_SAMPLE_DT`).
    pub(super) tps_history: VecDeque<f32>,
}

#[derive(Debug, Clone)]
pub(super) struct SubagentPetal {
    pub(super) request_id: String,
    pub(super) endpoint_id: String,
    pub(super) parent: PetalParent,
    pub(super) badge_label: String,
    pub(super) order_idx: u64,
    pub(super) pos: Vec2,
    pub(super) target_pos: Vec2,
    pub(super) user_offset: Vec2,
    pub(super) spawn_t: f32,
    pub(super) fade_t: f32,
    pub(super) cooldown_elapsed: f32,
    pub(super) flash_t: f32,
}

#[derive(Debug, Clone)]
pub(super) struct ToolSpark {
    pub(super) id: String,
    pub(super) anchor: SparkAnchor,
    pub(super) label: String,
    pub(super) detail: String,
    pub(super) kind: SparkKind,
    pub(super) ts_ms: i64,
    pub(super) pos: Vec2,
    pub(super) target_pos: Vec2,
    pub(super) spawn_t: f32,
    pub(super) fade_t: f32,
    pub(super) cooldown_elapsed: f32,
    pub(super) order_idx: u64,
}

/// Ballistic flint-and-steel ember streak emitted when a command or verify spark strikes.
#[derive(Debug, Clone, Copy)]
pub(super) struct FlintParticle {
    pub(super) pos: Vec2,
    pub(super) prev_pos: Vec2,
    pub(super) vel: Vec2,
    pub(super) age: f32,
    pub(super) lifetime: f32,
    pub(super) size: f32,
    pub(super) accent: Color,
    pub(super) split_done: bool,
}

/// Incandescent white-gold impact star & shock-ring at the exact Core/Pod rim strike point.
#[derive(Debug, Clone, Copy)]
pub(super) struct FlintStrikeFlash {
    pub(super) pos: Vec2,
    pub(super) age: f32,
    pub(super) duration: f32,
    pub(super) color: Color,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct WireParticle {
    pub(super) t: f32,
    pub(super) speed: f32,
    /// +1.0 moves outward (Orchestrator -> Endpoint), -1.0 moves inward (return token streak).
    pub(super) dir: f32,
    pub(super) size: f32,
    pub(super) phase_offset: f32,
    pub(super) strand: u8,
}

#[derive(Debug, Clone)]
pub(super) struct PromptPacket {
    pub(super) t: f32,
    pub(super) speed: f32,
    pub(super) snippet: String,
}

#[derive(Debug, Clone)]
pub(super) struct WireAnimState {
    pub(super) particles: Vec<WireParticle>,
    pub(super) spawn_accum: f32,
    pub(super) spawn_seq: u32,
    /// Traveling route deployment progress (`0.0 -> 1.0` over ~0.38s on new Dispatch).
    pub(super) travel_t: f32,
    pub(super) impact_triggered: bool,
    /// Traveling mini Liquid Glass prompt capsule gliding `0.0 -> 1.0` along the Bezier wire.
    pub(super) prompt_packet: Option<PromptPacket>,
    pub(super) flash_t: f32,
    pub(super) flash_is_error: bool,
    pub(super) retry: bool,
    pub(super) sweep: super::brand_ink::OutputSweep,
}

impl Default for WireAnimState {
    fn default() -> Self {
        Self {
            particles: Vec::new(),
            spawn_accum: 0.0,
            spawn_seq: 0,
            travel_t: 1.0,
            impact_triggered: true,
            prompt_packet: None,
            flash_t: 0.0,
            flash_is_error: false,
            retry: false,
            sweep: Default::default(),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct SwarmCamera {
    pub(super) pan: Vec2,
    pub(super) target_pan: Vec2,
    pub(super) pan_vel: Vec2,
    pub(super) zoom: f32,
    pub(super) target_zoom: f32,
    pub(super) inspector_open_t: f32,
}

impl Default for SwarmCamera {
    fn default() -> Self {
        Self {
            pan: Vec2::ZERO,
            target_pan: Vec2::ZERO,
            pan_vel: Vec2::ZERO,
            zoom: 0.90,
            target_zoom: 0.90,
            inspector_open_t: 0.0,
        }
    }
}

impl SwarmCamera {
    pub(super) fn world_to_screen(&self, world: Vec2, viewport_center: Vec2) -> Vec2 {
        viewport_center + (world - self.pan) * self.zoom
    }

    pub(super) fn screen_to_world(&self, screen: Vec2, viewport_center: Vec2) -> Vec2 {
        self.pan + (screen - viewport_center) / self.zoom.max(0.01)
    }

    pub(super) fn world_rect_to_screen(
        &self,
        center_world: Vec2,
        size_world: Vec2,
        viewport_center: Vec2,
    ) -> Rect {
        let sc = self.world_to_screen(center_world, viewport_center);
        Rect::from_center_size(sc, size_world * self.zoom)
    }
}

#[derive(Debug, Clone)]
pub(super) struct DragSession {
    pub(super) target: HitTarget,
    pub(super) origin_screen: Vec2,
    pub(super) moved: bool,
}

#[derive(Debug, Clone, Default)]
pub(super) struct DemoSimState {
    pub(super) active: bool,
    pub(super) elapsed: f32,
    pub(super) step_accum: f32,
    pub(super) burst_id: u64,
    pub(super) token_cursor: usize,
    pub(super) spawned_followup: bool,
    pub(super) pod1_req: String,
    pub(super) petal1a_req: String,
    pub(super) petal1b_req: String,
    pub(super) petal1c_req: String,
    pub(super) pod2_req: String,
    pub(super) petal2a_req: String,
    pub(super) pod3_req: String,
}

#[derive(Debug, Clone)]
pub(super) struct ComputedWireGeom {
    pub(super) wire_key: String,
    pub(super) request_id: String,
    pub(super) brand: EndpointBrand,
    pub(super) palette_seed: u64,
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) owner_core_key: String,
    pub(super) is_ring2: bool,
    pub(super) thread_count: usize,
    pub(super) node_color: Color,
    pub(super) p0_screen: Vec2,
    pub(super) p1_screen: Vec2,
    pub(super) p2_screen: Vec2,
    pub(super) p3_screen: Vec2,
    pub(super) pill_rect: Rect,
    pub(super) pill_label: String,
    pub(super) alpha: f32,
    pub(super) phase: SwarmPhase,
    pub(super) is_selected: bool,
    pub(super) is_hovered: bool,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct FleetAggregate {
    pub(super) active_routes: usize,
    pub(super) total_routes: usize,
    pub(super) aggregate_tps: f64,
    pub(super) total_prompt_tokens: u64,
    pub(super) total_completion_tokens: u64,
    pub(super) total_reasoning_tokens: u64,
    pub(super) error_count: usize,
    pub(super) completed_count: usize,
}

impl FleetAggregate {
    pub(super) fn error_rate_pct(self) -> f64 {
        let denom = (self.completed_count + self.error_count).max(self.total_routes);
        if denom == 0 {
            0.0
        } else {
            (self.error_count as f64 / denom as f64) * 100.0
        }
    }
}
