#![forbid(unsafe_code)]

use murmur_core::{BackendKind, MemoryFitStatus, RemoteNodeStatus, SlotResidencyStatus};
use rust_glass::prelude::*;
use rust_glass::Painter;
use std::rc::Rc;

// ---------------------------------------------------------------------------
// Pure OLED Apple Dark Mode design tokens (matched to RFC-LLM visualizer)
// ---------------------------------------------------------------------------

pub const BG_BLACK: Color = Color::hex(0x000000);
pub const BG_SURFACE: Color = Color::hex(0x121214);
pub const BG_ELEVATED: Color = Color::hex(0x18181B);
pub const BG_ACTIVE: Color = Color::hex(0x242428);
pub const BG_CODE: Color = Color::hex(0x070709);

pub const BORDER: Color = Color::white(0.21);
pub const BORDER_SUBTLE: Color = Color::white(0.13);
pub const BORDER_STRONG: Color = Color::white(0.46);

pub const TEXT_PRIMARY: Color = Color::hex(0xFCFCFF);
pub const TEXT_SECONDARY: Color = Color::hex(0xCDD1DB);
pub const TEXT_MUTED: Color = Color::hex(0xA9B0BF);

pub const DOT_OK: Color = Color::hex(0x30D158);
pub const DOT_BAD: Color = Color::hex(0xFF453A);
pub const DOT_WARN: Color = Color::hex(0xFFD60A);
pub const DOT_LIVE: Color = TEXT_PRIMARY;
pub const DOT_IDLE: Color = Color::hex(0x818897);

/// Primary semantic colors aligned with Apple Dark Mode HIG.
/// Kept exported for backward compatibility across tabs and charts.
pub const SEMANTIC_GREEN: Color = DOT_OK;
pub const SEMANTIC_AMBER: Color = Color::hex(0xFF9F0A);
pub const SEMANTIC_RED: Color = DOT_BAD;
pub const SEMANTIC_BLUE: Color = Color::hex(0x0A84FF);
pub const SEMANTIC_TEAL: Color = Color::hex(0x64D2FF);
pub const SEMANTIC_PURPLE: Color = Color::hex(0xBF5AF2);
pub const SEMANTIC_MUTED: Color = TEXT_MUTED;

/// Lift dark accent text on tinted glass. Leave the corresponding dots,
/// rims and material colors saturated. The painter handles focus and fading.
pub(crate) fn glass_label(color: Color) -> Color {
    let brightness = color.luma();
    let lift = ((0.76 - brightness) / (TEXT_PRIMARY.luma() - brightness).max(0.01))
        .clamp(0.0, 1.0);
    color.lerp(TEXT_PRIMARY, lift).alpha(1.0)
}

/// Selectable accent presets for the desktop shell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AccentPreset {
    #[default]
    ProMonochrome,
    AppleBlue,
    NocturnalAmber,
    NocturnalCrimson,
}

impl AccentPreset {
    pub const ALL: [Self; 4] = [
        Self::ProMonochrome,
        Self::AppleBlue,
        Self::NocturnalAmber,
        Self::NocturnalCrimson,
    ];

    pub const LABELS: [&'static str; 4] = ["OLED", "Blue", "Amber", "Crimson"];

    pub fn index(self) -> usize {
        match self {
            Self::ProMonochrome => 0,
            Self::AppleBlue => 1,
            Self::NocturnalAmber => 2,
            Self::NocturnalCrimson => 3,
        }
    }

    pub fn from_index(index: usize) -> Self {
        match index {
            1 => Self::AppleBlue,
            2 => Self::NocturnalAmber,
            3 => Self::NocturnalCrimson,
            _ => Self::ProMonochrome,
        }
    }

    pub fn label(self) -> &'static str {
        Self::LABELS[self.index()]
    }

    pub fn config_str(self) -> &'static str {
        match self {
            Self::ProMonochrome => "oled",
            Self::AppleBlue => "apple-blue",
            Self::NocturnalAmber => "nocturnal-amber",
            Self::NocturnalCrimson => "nocturnal-crimson",
        }
    }

    pub fn from_config_str(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "oled" | "mono" | "monochrome" | "pro-monochrome" | "" => Self::ProMonochrome,
            "blue" | "apple-blue" | "apple_blue" => Self::AppleBlue,
            "amber" | "nocturnal-amber" | "nocturnal_amber" => Self::NocturnalAmber,
            "crimson" | "red" | "nocturnal-crimson" | "nocturnal_crimson" => Self::NocturnalCrimson,
            _ => Self::ProMonochrome,
        }
    }

    pub fn is_monochrome(self) -> bool {
        matches!(self, Self::ProMonochrome)
    }

    pub fn accent_color(self) -> Color {
        match self {
            Self::ProMonochrome => TEXT_PRIMARY,
            Self::AppleBlue => Color::hex(0x0A84FF),
            Self::NocturnalAmber => Color::hex(0xFF9F0A),
            Self::NocturnalCrimson => Color::hex(0xFF453A),
        }
    }

    pub fn secondary_glow(self) -> Color {
        match self {
            Self::ProMonochrome => Color::white(0.14),
            Self::AppleBlue => Color::hex(0x5E5CE6),
            Self::NocturnalAmber => Color::hex(0xFF453A),
            Self::NocturnalCrimson => Color::hex(0xBF5AF2),
        }
    }

    pub fn tertiary_glow(self) -> Color {
        match self {
            Self::ProMonochrome => Color::white(0.08),
            Self::AppleBlue => DOT_OK,
            Self::NocturnalAmber => DOT_WARN,
            Self::NocturnalCrimson => Color::hex(0xFF9F0A),
        }
    }

    pub fn backdrop_base_top(self) -> Color {
        BG_BLACK
    }

    pub fn backdrop_base_bottom(self) -> Color {
        BG_BLACK
    }
}

/// Applies Pure OLED Apple Dark Mode + Liquid Glass theme parameters to the frame context.
pub fn apply_theme(
    ctx: &mut Context,
    preset: AccentPreset,
    glass_tint: f32,
    reduce_transparency: bool,
    reduce_motion: bool,
) {
    ctx.theme.dark = true;
    ctx.theme.accent = preset.accent_color();
    ctx.theme.glass_tint = glass_tint.clamp(0.0, 1.0);
    ctx.theme.reduce_transparency = reduce_transparency;
    ctx.theme.reduce_motion = reduce_motion;
    ctx.theme.adaptive = true;
    // Rust Glass strengthens the edge separately from the user's transparency setting.
    ctx.theme.increase_contrast = true;
    ctx.theme.body_size = 14.0;
    ctx.theme.caption_size = 12.0;
    ctx.theme.title_size = 20.0;
    ctx.theme.control_height = 32.0;

    let mut regular = Material::REGULAR;
    let mut thick = Material::THICK;

    if reduce_transparency {
        regular.blur = 0.5;
        thick.blur = 0.5;
        regular.dispersion = 0.0;
        thick.dispersion = 0.0;
        regular.light_range = (0.06, 0.14);
        regular.dark_range = (0.05, 0.11);
        thick.light_range = (0.05, 0.12);
        thick.dark_range = (0.04, 0.09);
        regular.rim = 0.34;
        regular.rim_base = 0.28;
        thick.rim = 0.36;
        thick.rim_base = 0.28;
        regular.tint = Some(BG_SURFACE.alpha(0.94));
        thick.tint = Some(BG_SURFACE.alpha(0.97));
    } else {
        let tint_shift = (glass_tint - 0.35).clamp(-0.35, 0.65);
        regular.blur = (14.0 + tint_shift * 10.0).clamp(8.0, 26.0);
        thick.blur = (22.0 + tint_shift * 10.0).clamp(14.0, 34.0);
        if preset.is_monochrome() {
            // Crisp neutral frosted silver-white glass with zero chromatic rainbow fringe.
            regular.saturation = 1.0;
            thick.saturation = 1.0;
            regular.dispersion = 0.02;
            thick.dispersion = 0.02;
            regular.shadow_tint = 0.0;
            thick.shadow_tint = 0.0;
            regular.dark_range = (0.04, 0.24);
            thick.dark_range = (0.03, 0.20);
            regular.tint = Some(BG_SURFACE.alpha(0.72));
            thick.tint = Some(BG_SURFACE.alpha(0.82));
        } else {
            regular.saturation = 1.15;
            thick.saturation = 1.12;
            regular.dispersion = 0.05;
            thick.dispersion = 0.04;
            regular.dark_range = (0.05, 0.28);
            thick.dark_range = (0.04, 0.24);
            regular.tint = Some(BG_SURFACE.alpha(0.66));
            thick.tint = Some(BG_SURFACE.alpha(0.76));
        }
        regular.rim = 0.42;
        regular.rim_base = 0.26;
        regular.dark_edge = 0.30;
        thick.rim = 0.40;
        thick.rim_base = 0.24;
        thick.dark_edge = 0.32;
    }

    ctx.theme.regular = regular;
    ctx.theme.thick = thick;
}

/// Returns a refined dark frosted Liquid Glass material tuned for the floating top header bar
/// sitting directly over a pure `#000000` OLED canvas.
pub fn header_glass_material(
    preset: AccentPreset,
    glass_tint: f32,
    reduce_transparency: bool,
) -> Material {
    let mut m = Material::THICK;
    m.refraction = 14.0;
    m.depth = 12.0;
    m.outer_refraction = 2.0;
    m.outer_depth = 3.5;
    m.shadow = 0.38;
    m.shadow_radius = 18.0;
    m.shadow_y = 6.0;
    m.inner_glow = 0.14;
    m.inner_shadow = 0.08;
    m.light_spill = 0.16;

    if reduce_transparency {
        m.blur = 0.5;
        m.dispersion = 0.0;
        m.saturation = 1.0;
        m.shadow_tint = 0.0;
        m.dark_range = (0.05, 0.10);
        m.rim = 0.36;
        m.rim_base = 0.30;
        m.tint = Some(BG_SURFACE.alpha(0.96));
    } else {
        let tint_shift = (glass_tint - 0.35).clamp(-0.35, 0.65);
        m.blur = (20.0 + tint_shift * 12.0).clamp(12.0, 34.0);
        m.saturation = if preset.is_monochrome() { 1.0 } else { 1.15 };
        m.dispersion = if preset.is_monochrome() { 0.02 } else { 0.04 };
        m.shadow_tint = if preset.is_monochrome() { 0.0 } else { 0.18 };
        m.dark_range = (0.04, 0.24);
        m.rim = 0.50;
        m.rim_width = 0.9;
        m.rim_base = 0.28;
        m.dark_edge = 0.34;
        m.tint = Some(BG_SURFACE.alpha(if preset.is_monochrome() {
            0.78
        } else {
            0.72
        }));
    }
    m
}

/// Draws a pure `#000000` OLED canvas with restrained architectural lighting behind the
/// top Liquid Glass bar so rounded glass edges catch crisp silver-white specular highlights
/// without any indigo/rainbow haze.
pub fn draw_ambient_backdrop(ctx: &mut Context, preset: AccentPreset) {
    let screen = ctx.screen.expand(64.0);
    let w = ctx.screen.width();
    let h = ctx.screen.height();

    let mut p = ctx.background();
    p.fill(screen, 0.0, BG_BLACK);

    if preset.is_monochrome() {
        // Ultra-subtle neutral frosted silver-white highlight behind the top Liquid Glass bar.
        let top_bar_sheen = Rect::from_center_size(vec2(w * 0.50, 26.0), vec2(w * 0.86, 56.0));
        p.shadow(top_bar_sheen, Corner::Capsule, 120.0, Color::white(0.09));

        // Faint focused specular sheen near center of the top edge for crisp rim catch.
        let center_spec = Rect::from_center_size(vec2(w * 0.50, 6.0), vec2(w * 0.42, 18.0));
        p.shadow(center_spec, Corner::Capsule, 72.0, Color::white(0.06));

        // Hairline ambient horizon sheen along the top edge.
        p.line(
            vec2(0.0, 0.5),
            vec2(w, 0.5),
            1.0,
            Color::white(0.06),
        );

        // Restrained interior architectural light ribs (strictly away from OLED black gutters)
        // so frosted Liquid Glass cards across every tab refract crisp specular rim highlights.
        let rib_upper = Rect::from_center_size(vec2(w * 0.34, h * 0.36), vec2(w * 0.46, 36.0));
        p.shadow(rib_upper, Corner::Capsule, 110.0, Color::white(0.045));
        let rib_lower = Rect::from_center_size(vec2(w * 0.68, h * 0.72), vec2(w * 0.42, 34.0));
        p.shadow(rib_lower, Corner::Capsule, 110.0, Color::white(0.038));
    } else {
        let accent = preset.accent_color();
        let secondary = preset.secondary_glow();

        // Subtle neutral glass-catch strip directly behind the rounded header.
        let top_sheen = Rect::from_center_size(vec2(w * 0.50, 24.0), vec2(w * 0.82, 52.0));
        p.shadow(top_sheen, Corner::Capsule, 120.0, Color::white(0.06));

        // Very restrained top-corner edge glow — keeps the OLED center strictly pure black.
        let left_edge = Rect::from_center_size(vec2(-20.0, 44.0), vec2(w * 0.28, h * 0.20));
        p.shadow(left_edge, Corner::Capsule, 170.0, accent.alpha(0.11));

        let right_edge = Rect::from_center_size(vec2(w + 20.0, 68.0), vec2(w * 0.26, h * 0.22));
        p.shadow(right_edge, Corner::Capsule, 180.0, secondary.alpha(0.08));

        // Subtle interior ambient ribs for workspace glass card refraction.
        let rib_upper = Rect::from_center_size(vec2(w * 0.35, h * 0.38), vec2(w * 0.44, 34.0));
        p.shadow(rib_upper, Corner::Capsule, 120.0, accent.alpha(0.055));
        let rib_lower = Rect::from_center_size(vec2(w * 0.66, h * 0.74), vec2(w * 0.40, 32.0));
        p.shadow(rib_lower, Corner::Capsule, 120.0, secondary.alpha(0.045));

        p.line(
            vec2(0.0, 0.5),
            vec2(w, 0.5),
            1.0,
            Color::white(0.07),
        );
    }
}

/// Ephemeral describes the kind of endpoint, never its current health.
pub(crate) fn remote_health_color(node: &RemoteNodeStatus) -> Color {
    match node.health_label() {
        "Online" if node.models.is_empty() => DOT_WARN,
        "Online" => DOT_OK,
        "Unconfirmed" => DOT_WARN,
        "Offline" => DOT_BAD,
        _ => DOT_IDLE,
    }
}

pub(crate) fn remote_probe_summary(node: &RemoteNodeStatus, now_ms: i64) -> String {
    let last = node.last_success_label(now_ms);
    match node.consecutive_failures {
        0 => last,
        1 => format!("{last} · 1 failed check"),
        n => format!("{last} · {n} failed checks"),
    }
}

/// Describe the last probe without exposing URLs or upstream error bodies.
pub(crate) fn remote_probe_tip(node: &RemoteNodeStatus) -> String {
    let mut status = format!("{} · {}", node.name, node.health_label());
    if node.online {
        let n = node.models.len();
        status.push_str(&format!(" · {n} model{}", if n == 1 { "" } else { "s" }));
    }
    let summary = remote_probe_summary(node, chrono::Utc::now().timestamp_millis());
    format!("{status}\n{summary}")
}

pub fn fit_status_color(status: MemoryFitStatus) -> Color {
    match status {
        MemoryFitStatus::Fits => DOT_OK,
        MemoryFitStatus::Tight => DOT_WARN,
        MemoryFitStatus::UnloadFirst => DOT_BAD,
        MemoryFitStatus::Loaded => SEMANTIC_BLUE,
        MemoryFitStatus::Unknown => DOT_IDLE,
    }
}

pub fn slot_status_color(status: SlotResidencyStatus) -> Color {
    match status {
        SlotResidencyStatus::Hot => DOT_OK,
        SlotResidencyStatus::Warm => SEMANTIC_AMBER,
        SlotResidencyStatus::Idle => DOT_IDLE,
    }
}

pub fn slot_status_label(status: SlotResidencyStatus) -> &'static str {
    match status {
        SlotResidencyStatus::Hot => "HOT",
        SlotResidencyStatus::Warm => "WARM",
        SlotResidencyStatus::Idle => "IDLE",
    }
}

pub fn backend_badge_color(backend: BackendKind) -> Color {
    match backend {
        BackendKind::Ollama => SEMANTIC_TEAL,
        BackendKind::LmStudio => Color::hex(0x64D2FF),
        BackendKind::LlamaServer => SEMANTIC_AMBER,
        BackendKind::Vllm => Color::hex(0x30D158),
        BackendKind::Sglang => Color::hex(0xFF9F0A),
        BackendKind::Mlx => Color::hex(0xA78BFA),
        BackendKind::Unsloth => SEMANTIC_BLUE,
        BackendKind::Strata => SEMANTIC_PURPLE,
        BackendKind::Remote => SEMANTIC_GREEN,
    }
}

pub fn backend_short_label(backend: BackendKind) -> &'static str {
    match backend {
        BackendKind::Ollama => "Ollama",
        BackendKind::LmStudio => "LM Studio",
        BackendKind::LlamaServer => "llama.cpp",
        BackendKind::Vllm => "vLLM",
        BackendKind::Sglang => "SGLang",
        BackendKind::Mlx => "MLX",
        BackendKind::Unsloth => "Unsloth",
        BackendKind::Strata => "Strata",
        BackendKind::Remote => "Remote",
    }
}

pub fn backend_color_from_str(engine: &str) -> Color {
    match engine.trim().to_ascii_lowercase().as_str() {
        "ollama" => SEMANTIC_TEAL,
        "lmstudio" | "lm-studio" => Color::hex(0x64D2FF),
        "llama-server" | "llama.cpp" | "llamacpp" => SEMANTIC_AMBER,
        "vllm" => Color::hex(0x30D158),
        "sglang" => Color::hex(0xFF9F0A),
        "mlx" => Color::hex(0xA78BFA),
        "unsloth" => SEMANTIC_BLUE,
        "strata" => SEMANTIC_PURPLE,
        s if s.starts_with("remote") => SEMANTIC_GREEN,
        _ => DOT_IDLE,
    }
}

pub fn bench_status_color(status: &str) -> Color {
    match status.trim().to_ascii_uppercase().as_str() {
        "PASSED" | "OK" | "SUCCESS" => DOT_OK,
        "RUNNING" | "PARTIAL" | "WARM" | "SKIPPED" => DOT_WARN,
        "FAILED" | "ERROR" | "TIMEOUT" | "OOM" => DOT_BAD,
        _ => DOT_IDLE,
    }
}

/// Draws a crisp RFC-LLM monochrome pill with an optional tiny semantic status dot.
pub fn draw_rfc_pill(
    ui: &mut Ui,
    text: &str,
    dot_color: Option<Color>,
    strong: bool,
) -> Response {
    let style = TextStyle::new(11.0)
        .weight(if strong {
            Weight::Semibold
        } else {
            Weight::Medium
        })
        .mono();
    let layout = ui.layout_text(text, &style);
    let extra_w = if dot_color.is_some() { 26.0 } else { 16.0 };
    let size = vec2(layout.size.x + extra_w, 21.0);
    let r = ui.allocate_response(size, Sense::Hover);
    draw_rfc_pill_at(&mut ui.painter(), r.rect, &layout, dot_color, strong);
    r
}

/// Paints a crisp RFC-LLM monochrome pill inside an explicit `rect`.
pub fn draw_rfc_pill_at(
    p: &mut Painter<'_>,
    rect: Rect,
    layout: &Rc<rust_glass::text::TextLayout>,
    dot_color: Option<Color>,
    strong: bool,
) {
    let bg = if strong { BG_ACTIVE } else { BG_BLACK };
    let border = if strong { BORDER_STRONG } else { BORDER };
    let fg = if strong { TEXT_PRIMARY } else { TEXT_SECONDARY };
    let corner = Corner::Radius(6.0);

    p.fill(rect, corner, bg);
    p.stroke(rect, corner, 1.0, border);

    if let Some(dc) = dot_color {
        let dot_x = rect.min.x + 9.0;
        let dot_y = rect.center().y;
        p.fill(
            Rect::from_center_size(vec2(dot_x, dot_y), Vec2::splat(6.0)),
            Corner::Capsule,
            dc,
        );
        let text_x = dot_x + 7.5;
        let text_y = rect.center().y - layout.size.y * 0.5;
        p.text(vec2(text_x, text_y), layout, fg);
    } else {
        p.text_centered(rect, layout, fg, 1.0);
    }
}

/// Draws a rounded monochrome status badge pill inline in the current `Ui`
/// with a restrained semantic status dot.
pub fn draw_pill(ui: &mut Ui, text: &str, color: Color) -> Response {
    let style = TextStyle::new(10.5).weight(Weight::Semibold).mono();
    let layout = ui.layout_text(text, &style);
    let size = vec2(layout.size.x + 26.0, 21.0);
    let r = ui.allocate_response(size, Sense::Hover);
    draw_rfc_pill_at(&mut ui.painter(), r.rect, &layout, Some(color), false);
    r
}

/// Paints a monochrome status badge pill inside an explicit `rect`.
/// Automatically includes a leading semantic dot when `rect` has enough room.
pub fn draw_pill_at(
    p: &mut Painter<'_>,
    rect: Rect,
    layout: &Rc<rust_glass::text::TextLayout>,
    color: Color,
) {
    let has_dot_room = rect.width() >= layout.size.x + 23.0;
    if has_dot_room {
        draw_rfc_pill_at(p, rect, layout, Some(color), false);
    } else {
        let corner = Corner::Radius(6.0);
        p.fill(rect, corner, BG_ELEVATED);
        p.stroke(rect, corner, 1.0, BORDER);
        let fg = glass_label(color);
        p.text_centered(rect, layout, fg, 1.0);
    }
}

/// Draws a crisp status dot (only functional color signal outside monochrome palette).
pub fn draw_status_dot(p: &mut Painter<'_>, center: Vec2, radius: f32, color: Color) {
    p.fill(
        Rect::from_center_size(center, Vec2::splat(radius * 2.8)),
        Corner::Capsule,
        color.alpha(0.22),
    );
    p.fill(
        Rect::from_center_size(center, Vec2::splat(radius * 2.0)),
        Corner::Capsule,
        color,
    );
}

/// Draws a compact monochrome KPI chip suitable for summary strips and header bars.
pub fn draw_kpi_chip(ui: &mut Ui, label: &str, value: &str, value_color: Color) {
    let label_st = TextStyle::new(10.0).weight(Weight::Semibold);
    let val_st = TextStyle::new(11.5).weight(Weight::Semibold).mono();
    let l_lay = ui.layout_text(label, &label_st);
    let v_lay = ui.layout_text(value, &val_st);
    let w = (l_lay.size.x.max(v_lay.size.x) + 18.0).max(58.0);
    let r = ui.allocate(vec2(w, 34.0));
    let corner = Corner::Radius(7.0);
    let mut p = ui.painter();
    p.fill(r, corner, BG_BLACK);
    p.stroke(r, corner, 1.0, BORDER);
    let lx = r.min.x + 9.0;
    p.text(vec2(lx, r.min.y + 4.0), &l_lay, TEXT_MUTED);
    p.text(vec2(lx, r.min.y + 16.5), &v_lay, glass_label(value_color));
}

/// Draws a single-line monochrome `.hdr-stat-pill` matching RFC-LLM's header readouts.
pub fn draw_header_stat_pill(
    ui: &mut Ui,
    label: Option<&str>,
    value: &str,
    dot_color: Option<Color>,
    value_color: Color,
) {
    let lbl_st = TextStyle::new(10.5).weight(Weight::Medium).mono();
    let val_st = TextStyle::new(11.0).weight(Weight::Semibold).mono();
    let l_lay = label.map(|l| ui.layout_text(l, &lbl_st));
    let v_lay = ui.layout_text(value, &val_st);

    let dot_w = if dot_color.is_some() { 12.0 } else { 0.0 };
    let lbl_w = l_lay.as_ref().map(|l| l.size.x + 5.0).unwrap_or(0.0);
    let w = 9.0 + dot_w + lbl_w + v_lay.size.x + 9.0;
    let r = ui.allocate(vec2(w, 26.0));
    let corner = Corner::Radius(6.0);

    let mut p = ui.painter();
    p.fill(r, corner, BG_BLACK);
    p.stroke(r, corner, 1.0, BORDER);

    let mut x = r.min.x + 9.0;
    let cy = r.center().y;
    if let Some(dc) = dot_color {
        p.fill(
            Rect::from_center_size(vec2(x + 3.0, cy), Vec2::splat(6.0)),
            Corner::Capsule,
            dc,
        );
        x += dot_w;
    }
    if let Some(ref ll) = l_lay {
        p.text(vec2(x, cy - ll.size.y * 0.5), ll, TEXT_MUTED);
        x += ll.size.x + 5.0;
    }
    p.text(vec2(x, cy - v_lay.size.y * 0.5), &v_lay, glass_label(value_color));
}

/// Returns a refined dark OLED frosted Liquid Glass material tuned for dashboard cards,
/// fleet strips, chart surfaces, and inspector tiles (respects `reduce_transparency` inside `Painter::glass`).
pub fn card_glass_material(active: bool) -> Material {
    let mut m = Material::REGULAR;
    m.blur = if active { 18.0 } else { 15.0 };
    m.refraction = if active { 10.0 } else { 7.5 };
    m.depth = if active { 10.0 } else { 8.0 };
    m.outer_refraction = 1.6;
    m.outer_depth = 2.6;
    m.dispersion = 0.025;
    m.saturation = 1.08;
    m.dark_range = (0.04, 0.20);
    m.rim = if active { 0.50 } else { 0.38 };
    m.rim_width = 0.85;
    m.rim_base = if active { 0.28 } else { 0.20 };
    m.dark_edge = 0.30;
    m.inner_glow = if active { 0.14 } else { 0.09 };
    m.inner_shadow = 0.06;
    m.light_spill = if active { 0.14 } else { 0.10 };
    m.shadow = 0.26;
    m.shadow_radius = 12.0;
    m.shadow_y = 4.0;
    m.tint = Some(if active {
        BG_ACTIVE.alpha(0.76)
    } else {
        BG_SURFACE.alpha(0.74)
    });
    m
}

/// Paints a refracting OLED Liquid Glass card frame with a `1pt` specular hairline rim.
pub fn draw_glass_card_frame(p: &mut Painter<'_>, rect: Rect, radius: f32, active: bool) {
    let corner = Corner::Radius(radius);
    let glass = Glass::new(rect, corner, card_glass_material(active)).darkness(1.0);
    p.glass(&glass);
    let border = if active { BORDER_STRONG } else { BORDER };
    p.stroke(rect, corner, 1.0, border);
}

/// Paints a frosted OLED Liquid Glass card frame (alias kept for compatibility across tabs/charts).
pub fn draw_surface_card_frame(p: &mut Painter<'_>, rect: Rect, radius: f32, active: bool) {
    draw_glass_card_frame(p, rect, radius, active);
}

/// Returns true if `color` is close to monochrome silver-white.
fn is_mono_accent(color: Color) -> bool {
    let r = color.r;
    let g = color.g;
    let b = color.b;
    let max_c = r.max(g).max(b);
    let min_c = r.min(g).min(b);
    max_c > 0.80 && (max_c - min_c) < 0.10
}

/// Measures the exact pixel width of `draw_top_tab_bar` so callers can center it precisely.
pub fn measure_top_tab_bar_width(
    ui: &mut Ui,
    tabs: &[(Icon, &str, Option<usize>)],
) -> f32 {
    let label_st = TextStyle::new(12.0).weight(Weight::Semibold);
    let count_st = TextStyle::new(10.5).weight(Weight::Medium).mono();
    let pad_outer = 3.0;
    let gap = 3.0;
    let mut total = pad_outer * 2.0;
    for (idx, (_, label, count)) in tabs.iter().enumerate() {
        let l_lay = ui.layout_text(label, &label_st);
        let mut bw = 11.0 + 13.0 + 6.0 + l_lay.size.x + 11.0;
        if let Some(n) = count {
            let c_text = n.to_string();
            let c_lay = ui.layout_text(&c_text, &count_st);
            bw += 6.0 + c_lay.size.x;
        }
        total += bw;
        if idx + 1 < tabs.len() {
            total += gap;
        }
    }
    total
}

/// Draws RFC-LLM's recessed `.top-segment-group` tab control with rounded `#000000` track,
/// icons, labels, and optional monospace count badges.
/// Returns `true` if `selected_tab` changed.
pub fn draw_top_tab_bar(
    ui: &mut Ui,
    selected_tab: &mut usize,
    tabs: &[(Icon, &str, Option<usize>)],
    accent: Color,
) -> bool {
    let pad_outer = 3.0;
    let gap = 3.0;
    let bar_h = 34.0;
    let btn_h = bar_h - pad_outer * 2.0;
    let mono = is_mono_accent(accent);

    let active_st = TextStyle::new(12.0).weight(Weight::Semibold);
    let inactive_st = TextStyle::new(12.0).weight(Weight::Medium);
    let count_st = TextStyle::new(10.5).weight(Weight::Medium).mono();

    let mut items = Vec::with_capacity(tabs.len());
    let mut total_w = pad_outer * 2.0;
    for (idx, &(icon, label, count)) in tabs.iter().enumerate() {
        let is_active = *selected_tab == idx;
        let l_lay = ui.layout_text(
            label,
            if is_active { &active_st } else { &inactive_st },
        );
        let measure_lay = ui.layout_text(label, &active_st);
        let c_lay = count.map(|n| ui.layout_text(&n.to_string(), &count_st));
        let mut bw = 11.0 + 13.0 + 6.0 + measure_lay.size.x + 11.0;
        if let Some(ref cl) = c_lay {
            bw += 6.0 + cl.size.x;
        }
        total_w += bw;
        if idx + 1 < tabs.len() {
            total_w += gap;
        }
        items.push((idx, icon, l_lay, c_lay, bw));
    }

    let container = ui.allocate(vec2(total_w, bar_h));
    {
        let mut p = ui.painter();
        p.fill(container, Corner::Radius(10.0), BG_BLACK);
        p.stroke(container, Corner::Radius(10.0), 1.0, BORDER);
    }

    let mut changed = false;
    let mut x = container.min.x + pad_outer;
    let y = container.min.y + pad_outer;

    for (idx, icon, l_lay, c_lay, bw) in items {
        let btn_rect = rect(x, y, bw, btn_h);
        let id = ui.make_id(("top_tab_btn", idx));
        let resp = ui.interact(id, btn_rect, Sense::Click);

        if resp.clicked() && *selected_tab != idx {
            *selected_tab = idx;
            changed = true;
        }

        let is_active_now = *selected_tab == idx;
        let corner = Corner::Radius(7.0);
        let mut p = ui.painter();

        if is_active_now {
            let fill = if mono {
                BG_ACTIVE
            } else {
                BG_ACTIVE.lerp(accent, 0.14)
            };
            let stroke = if mono {
                BORDER_STRONG
            } else {
                accent.alpha(0.62)
            };
            p.fill(btn_rect, corner, fill);
            p.stroke(btn_rect, corner, 1.0, stroke);
        } else if resp.hovered() {
            p.fill(btn_rect, corner, Color::white(0.05));
        }

        let fg = if is_active_now || resp.hovered() {
            TEXT_PRIMARY
        } else {
            TEXT_SECONDARY
        };
        let count_fg = if is_active_now {
            TEXT_PRIMARY.alpha(0.86)
        } else {
            TEXT_MUTED
        };
        let icon_fg = if is_active_now {
            if mono { TEXT_PRIMARY } else { accent }
        } else if resp.hovered() {
            TEXT_PRIMARY
        } else {
            TEXT_SECONDARY
        };

        let cy = btn_rect.center().y;
        let mut cx = btn_rect.min.x + 11.0;
        p.icon(vec2(cx + 6.5, cy), 13.0, icon, icon_fg);
        cx += 13.0 + 6.0;
        p.text(vec2(cx, cy - l_lay.size.y * 0.5), &l_lay, fg);
        cx += l_lay.size.x;
        if let Some(ref cl) = c_lay {
            cx += 6.0;
            p.text(vec2(cx, cy - cl.size.y * 0.5), cl, count_fg);
        }

        x += bw + gap;
    }

    changed
}

/// Draws a subtle elevated surface hairline divider.
pub fn draw_subtle_divider(ui: &mut Ui) {
    let w = ui.available_width();
    let r = ui.allocate(vec2(w, 1.0));
    ui.painter().fill(r, 0.0, BORDER_SUBTLE);
}

/// Formats bytes or GiB cleanly with one decimal place.
pub fn format_gb(gb: f64) -> String {
    if gb >= 100.0 {
        format!("{gb:.0} GiB")
    } else {
        format!("{gb:.1} GiB")
    }
}

/// Formats a token rate cleanly.
pub fn format_tps(tps: f64) -> String {
    if tps <= 0.0 || !tps.is_finite() {
        "—".to_string()
    } else if tps >= 100.0 {
        format!("{tps:.0} tok/s")
    } else {
        format!("{tps:.1} tok/s")
    }
}

/// Truncates a string to `max_chars` with an ellipsis if needed.
pub fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let taken: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{}…", taken.trim_end())
    } else {
        taken
    }
}

#[cfg(test)]
mod contrast_tests {
    use super::*;

    fn luminance(c: Color) -> f32 {
        let linear = |x: f32| {
            if x <= 0.04045 {
                x / 12.92
            } else {
                ((x + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(c.r) + 0.7152 * linear(c.g) + 0.0722 * linear(c.b)
    }

    #[test]
    fn dark_surface_text_and_tinted_labels_remain_readable() {
        // Check actual palette values, including representative blue and
        // green glass fills. Moving highlights can vary with the backdrop.
        for bg in [BG_BLACK, BG_CODE, BG_SURFACE, BG_ELEVATED, BG_ACTIVE,
                   Color::hex(0x193758), Color::hex(0x163F35)] {
            for fg in [TEXT_PRIMARY, TEXT_SECONDARY, TEXT_MUTED, glass_label(SEMANTIC_BLUE),
                       glass_label(DOT_OK), glass_label(DOT_BAD), glass_label(DOT_IDLE)] {
                let ratio = (luminance(fg) + 0.05) / (luminance(bg) + 0.05);
                assert!(ratio >= 4.5, "{fg:?} on {bg:?} has contrast {ratio}");
            }
        }
        assert_eq!(glass_label(TEXT_PRIMARY), TEXT_PRIMARY);
        assert!(glass_label(DOT_OK).g > glass_label(DOT_OK).r);
        assert!(glass_label(SEMANTIC_BLUE).b > glass_label(SEMANTIC_BLUE).g);
    }
}
