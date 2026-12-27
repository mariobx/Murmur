#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::f32::consts::{FRAC_PI_2, PI, TAU};
use std::rc::Rc;
use std::time::Duration;
use web_time::Instant;

use murmur_core::{
    BackendKind, BenchmarkRecord, CodingEvalSummary, DashboardSnapshot, LlmSpanSummary,
    ScheduledTaskRecord, SwarmEvent, SwarmOrchestratorState, SwarmPhase, SwarmRunSummary,
    SwarmTokenKind, TaskOrbState, TaskTriggerKind, TraceAnalyticsResponse,
    format_countdown, split_orchestrator_id, truncate_utf8,
};
#[cfg(test)]
use murmur_core::TaskActionKind;
use rust_glass::Painter;
use rust_glass::context::Cursor;
use rust_glass::geometry::lerp;
use rust_glass::input::Key;
use rust_glass::prelude::*;
use rust_glass::text::TextLayout;

use crate::brands::{BrandIconKey, BrandTextureAtlas, draw_brand_texture_medallion};
use crate::client::LiveDataState;
use crate::theme::{
    AccentPreset, BG_ACTIVE, BG_BLACK, BG_ELEVATED, BG_SURFACE, BORDER, BORDER_STRONG,
    BORDER_SUBTLE, DOT_BAD, DOT_IDLE, DOT_OK, DOT_WARN, SEMANTIC_AMBER, SEMANTIC_BLUE,
    SEMANTIC_PURPLE, SEMANTIC_TEAL, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, backend_badge_color,
    backend_short_label, card_glass_material, draw_glass_card_frame, draw_rfc_pill, format_tps,
    truncate_chars,
};

// ---------------------------------------------------------------------------
// Geometry, Physics & OLED Palette Constants
// ---------------------------------------------------------------------------

const CORE_SIZE: Vec2 = vec2(176.0, 176.0);
const POD_SIZE: Vec2 = vec2(216.0, 140.0);
const PETAL_SIZE: Vec2 = vec2(172.0, 94.0);
const SPARK_SIZE: Vec2 = vec2(142.0, 24.0);
pub(super) const TASK_ORB_SIZE: Vec2 = vec2(194.0, 64.0);
pub(super) const LIVE_ONESHOT_TASK_EXIT_SECS: f32 = 8.0;
pub(super) const TASK_KILLED_FADE_SECS: f32 = 0.6;

const RING1_BASE_RADIUS: f32 = 292.0;
const RING2_OFFSET_RADIUS: f32 = 204.0;

const MIN_NODE_PAD: f32 = 28.0;
const MIN_CORE_CLEARANCE: f32 = 34.0;
const MIN_SPARK_PAD: f32 = 12.0;

const MIN_ZOOM: f32 = 0.38;
const MAX_ZOOM: f32 = 2.20;
const DRAG_THRESHOLD_PT: f32 = 5.0;
const WIRE_HIT_THRESHOLD_PT: f32 = 13.0;
const BEZIER_SEGMENTS: usize = 26;

/// True-to-life exit timings: nodes stay solid while active, flash briefly on completion,
/// then glide out naturally (hover or selection pauses fade cleanly at full opacity).
const LIVE_EXIT_HOLD_SECS: f32 = 0.45;
const LIVE_EXIT_FADE_SECS: f32 = 1.80;
const LIVE_ERROR_HOLD_SECS: f32 = 0.85;
const LIVE_ERROR_EXIT_SECS: f32 = 2.80;
const CORE_IDLE_EXIT_SECS: f32 = 4.0;
const CORE_EXIT_FADE_SECS: f32 = 1.4;

/// Command/verify spark pills ("after words") stay on for 4.0s max (paused on hover/select).
const SPARK_COOLDOWN_SECS: f32 = 4.0;
const SPARK_FADE_SECS: f32 = 1.2;

const REPLAY_WINDOWS_SECS: [i64; 3] = [3_600, 21_600, 86_400];
const REPLAY_WINDOW_LABELS: [&str; 3] = ["1H", "6H", "24H"];
const REPLAY_SPEEDS: [f32; 4] = [10.0, 30.0, 60.0, 120.0];
const REPLAY_SPEED_LABELS: [&str; 4] = ["10×", "30×", "60×", "120×"];
const REPLAY_IDLE_GAP_THRESHOLD_MS: i64 = 2_500;
const REPLAY_COMPRESSED_GAP_S: f32 = 0.5;

const MAX_STREAM_BUF_BYTES: usize = 16_384;
const MAX_RETAINED_RUNS: usize = 64;
const TPS_SPARKLINE_CAP: usize = 36;
const TPS_SPARKLINE_SAMPLE_DT: f32 = 0.45;
const ORCH_STALE_IDLE_SECS: f32 = 90.0;

const SWARM_OUTPUT_INK: Color = Color::hex(0xE8E8ED);
const SWARM_THINK_INK: Color = Color::hex(0xC4B5FD);
const SWARM_TOOL_INK: Color = Color::hex(0x7DD3FC);
const SWARM_DOT_GRID: Color = Color::white(0.042);

/// Curated 8-color hardware-exclusive palette for local & remote GPU nodes.
/// Deliberately avoids Kimi cobalt blue (#2563EB) and Claude terracotta orange (#EA723D)
/// so local/remote hardware boxes NEVER collide with cloud vendor outlines!
const DISTINCT_NODE_PALETTE: [Color; 8] = [
    Color::hex(0x30D158), // Hardware Emerald
    Color::hex(0xD946EF), // Hardware Electric Orchid
    Color::hex(0xA3E635), // Hardware Acid Lime
    Color::hex(0xFF375F), // Hardware Neon Coral
    Color::hex(0x2DD4BF), // Hardware Seafoam Teal
    Color::hex(0xFACC15), // Hardware Solar Gold
    Color::hex(0xC084FC), // Hardware Lavender Violet
    Color::hex(0xFB7185), // Hardware Rose
];

/// Signature Google 4-color wave palette for Antigravity Core & Gemini highlights.
const GOOGLE_WAVE_COLORS: [Color; 4] = [
    Color::hex(0x4285F4), // Google Blue
    Color::hex(0xEA4335), // Google Red
    Color::hex(0xFBBC05), // Google Yellow
    Color::hex(0x34A853), // Google Green
];

mod answer;
mod brand_ink;
mod canvas;
mod chat;
mod graph;
mod helpers;
mod inspector;
mod markdown;
mod presence;
mod render;
mod replay;
mod types;

#[cfg(test)]
mod tests;

use answer::*;
use chat::*;
use graph::*;
use helpers::*;
use inspector::*;
use markdown::draw_markdown;
use render::*;
use replay::*;
use types::*;

pub use canvas::{SwarmCanvasState, show_swarm_fullscreen};
pub use types::SwarmAction;
