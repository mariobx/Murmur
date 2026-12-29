#![forbid(unsafe_code)]

use murmur_core::{
    AppConfig, GCLOUD_ADC_ENV_MARKER, GoogleCloudStatusResponse, LocalEngineStatus,
    OrchestratorPreset, ProviderStatusEntry, ProviderTestRequest, RemoteNode, RemoteProtocol,
    default_local_engine_presets, default_orchestrator_presets, evaluate_provider_statuses,
};
use rust_glass::context::Cursor;
use rust_glass::input::Key;
use rust_glass::prelude::*;

use crate::platform;
use crate::brands::{BrandIconKey, BrandTextureAtlas};
use crate::client::{ClientCommand, LiveDataState};
use crate::theme::{
    AccentPreset, BG_ACTIVE, BG_CODE, BG_ELEVATED, BG_SURFACE, BORDER, BORDER_STRONG,
    BORDER_SUBTLE, DOT_BAD, DOT_IDLE, DOT_OK, DOT_WARN, SEMANTIC_AMBER, SEMANTIC_PURPLE,
    SEMANTIC_TEAL, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, draw_glass_card_frame, draw_rfc_pill,
    draw_rfc_pill_at, remote_health_color, remote_probe_tip, truncate_chars,
};

const LOGO_PNG_BYTES: &[u8] = include_bytes!("../../../assets/murmur-logo.png");
const PROTO_LABELS: [&str; 3] = ["OpenAI", "Anthropic", "Gemini"];
const STEP_LABELS: [&str; 3] = ["1. Local Engines", "2. Cloud & Custom", "3. Orchestrator"];

/// Decodes the embedded Warframe Infested Hive logo PNG into RGBA8 bytes.
pub fn decode_murmur_logo_rgba() -> Option<(u32, u32, Vec<u8>)> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(LOGO_PNG_BYTES));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let buf_len = reader.output_buffer_size()?;
    let mut buf = vec![0u8; buf_len];
    let info = reader.next_frame(&mut buf).ok()?;
    let bytes = &buf[..info.buffer_size()];
    let rgba = match info.color_type {
        png::ColorType::Rgba => bytes.to_vec(),
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for chunk in bytes.as_chunks::<3>().0 {
                out.extend_from_slice(&[chunk[0], chunk[1], chunk[2], 255]);
            }
            out
        }
        png::ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for chunk in bytes.as_chunks::<2>().0 {
                out.extend_from_slice(&[chunk[0], chunk[0], chunk[0], chunk[1]]);
            }
            out
        }
        png::ColorType::Grayscale => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for &g in bytes {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        }
        png::ColorType::Indexed => return None,
    };
    Some((info.width, info.height, rgba))
}

/// Safely opens an official HTTPS install URL in the user's default browser.
/// Rejects any non-HTTPS URL and passes the URL directly as an argv argument (no shell).
pub fn open_https_url(url: &str) -> bool {
    let trimmed = url.trim();
    if !trimmed.starts_with("https://") || trimmed.contains('\n') || trimmed.contains('\r') {
        return false;
    }
    platform::open_url(trimmed)
}

/// Reads plain text from the system clipboard across Wayland, X11, macOS, and Windows.
/// Tries `arboard` first (with `wayland-data-control` on Linux), then falls back to `wl-paste`.
pub fn read_system_clipboard() -> Option<String> {
    platform::read_clipboard()
}

/// Formats a safe, unmistakable preview pill confirming an API key was pasted or typed
/// (never exposing the full secret).
pub fn mask_key_preview(raw: &str) -> String {
    let t = raw.trim();
    let count = t.chars().count();
    if count == 0 {
        return String::new();
    }
    if count >= 10 {
        let tail: String = t
            .chars()
            .rev()
            .take(4)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        format!("Key ready ({count} chars, ends in ...{tail})")
    } else {
        format!("Key ready ({count} chars)")
    }
}

#[derive(Debug, Clone)]
pub struct SetupWizardState {
    pub open: bool,
    pub auto_prompted: bool,
    pub step: usize,
    pub node_name: String,
    pub node_url: String,
    pub protocol_idx: usize,
    pub env_key: String,
    pub secret_input: String,
    pub show_secret: bool,
    pub ephemeral: bool,
    pub custom_mode: bool,
    pub selected_orch_idx: usize,
    pub copied_orch_idx: Option<usize>,
}

impl Default for SetupWizardState {
    fn default() -> Self {
        Self {
            open: false,
            auto_prompted: false,
            step: 0,
            node_name: "nous".to_string(),
            node_url: "https://inference-api.nousresearch.com/v1".to_string(),
            protocol_idx: 0,
            env_key: "NOUS_API_KEY".to_string(),
            secret_input: String::new(),
            show_secret: false,
            ephemeral: true,
            custom_mode: false,
            selected_orch_idx: 0,
            copied_orch_idx: None,
        }
    }
}

impl SetupWizardState {
    pub fn open_at(&mut self, step: usize) {
        self.open = true;
        self.step = step.min(2);
        self.auto_prompted = true;
    }
}

#[allow(clippy::too_many_arguments)]
pub fn show_setup_wizard(
    ctx: &mut Context,
    glass_mat: Material,
    accent: AccentPreset,
    logo_id: Option<ImageId>,
    brands: &BrandTextureAtlas,
    state: &mut SetupWizardState,
    config: &AppConfig,
    live: &LiveDataState,
    pending_cmds: &mut Vec<ClientCommand>,
) {
    if !state.open {
        return;
    }

    if ctx.input.take_key(Key::Escape) {
        state.open = false;
        state.secret_input.clear();
        pending_cmds.push(ClientCommand::CompleteOnboarding);
        return;
    }

    let screen = ctx.screen;
    // Full-screen translucent OLED backdrop dimmer on Modal layer to block underlying clicks
    let mut scrim_mat = Material::blur(0.0);
    scrim_mat.tint = Some(Color::rgba(0.0, 0.0, 0.0, 0.72));
    scrim_mat.refraction = 0.0;
    scrim_mat.rim = 0.0;
    Panel::new("wizard_scrim", screen)
        .corner(Corner::Radius(0.0))
        .material(scrim_mat)
        .padding(0.0)
        .order(Order::Modal)
        .show(ctx, |ui| {
            let _ = ui.interact(ui.make_id("wizard_scrim_catch"), screen, Sense::Click);
        });

    let modal_w = (screen.width() - 64.0).clamp(620.0, 920.0).min(screen.width() - 24.0);
    let modal_h = (screen.height() - 56.0).clamp(480.0, 670.0).min(screen.height() - 24.0);
    let modal_rect = Rect::from_center_size(screen.center(), vec2(modal_w, modal_h));

    let gateway_base_url = live
        .onboarding
        .as_ref()
        .map(|o| o.gateway_base_url.clone())
        .unwrap_or_else(|| format!("http://127.0.0.1:{}", config.port));

    let fallback_prov = evaluate_provider_statuses(config, &gateway_base_url);
    let providers: &[ProviderStatusEntry] = live
        .providers
        .as_ref()
        .map(|p| p.providers.as_slice())
        .unwrap_or(fallback_prov.providers.as_slice());

    let orchestrators: Vec<OrchestratorPreset> = live
        .providers
        .as_ref()
        .filter(|p| !p.orchestrators.is_empty())
        .map(|p| p.orchestrators.clone())
        .unwrap_or_else(|| default_orchestrator_presets(&gateway_base_url));

    let engines: Vec<LocalEngineStatus> = live
        .snapshot
        .as_ref()
        .filter(|s| !s.local_engines.is_empty())
        .map(|s| s.local_engines.clone())
        .unwrap_or_else(|| {
            default_local_engine_presets()
                .into_iter()
                .map(|p| LocalEngineStatus {
                    id: p.id,
                    label: p.label,
                    url: p.default_url,
                    install_url: p.install_url,
                    category: p.category,
                    description: p.description,
                    online: false,
                    latency_ms: 0.0,
                    models: Vec::new(),
                })
                .collect()
        });

    let mut close_and_complete = false;
    let mut modal_mat = glass_mat;
    if !ctx.theme.reduce_transparency {
        modal_mat.tint = Some(Color::rgba(0.06, 0.065, 0.08, 0.90));
        modal_mat.rim = 0.55;
    }

    Panel::new("murmur_setup_wizard", modal_rect)
        .corner(Corner::Radius(20.0))
        .material(modal_mat)
        .padding(0.0)
        .order(Order::Modal)
        .show(ctx, |ui| {
            let inner = ui.available().shrink2(vec2(22.0, 18.0));
            ui.in_rect("wizard_inner", inner, |ui| {
                // 1. Header bar with Warframe Logo + Title + Skip
                let hdr_w = ui.available_width();
                let hdr_r = ui.allocate(vec2(hdr_w, 42.0));
                let title_lay = ui.layout_text(
                    "Murmur Setup",
                    &TextStyle::new(16.0).weight(Weight::Bold),
                );
                let sub_lay = ui.layout_text(
                    "Connect local engines, cloud providers, or your coding tools.",
                    &TextStyle::new(11.0),
                );
                {
                    let mut p = ui.painter();
                    let text_x = if let Some(img) = logo_id {
                        let icon_r = Rect::from_min_size(hdr_r.min, vec2(36.0, 36.0));
                        p.image(icon_r, Corner::Radius(8.0), img, rect(0.0, 0.0, 1.0, 1.0), Color::WHITE);
                        hdr_r.min.x + 46.0
                    } else {
                        hdr_r.min.x
                    };
                    p.text(vec2(text_x, hdr_r.min.y + 1.0), &title_lay, TEXT_PRIMARY);
                    p.text(vec2(text_x, hdr_r.min.y + 22.0), &sub_lay, TEXT_MUTED);
                }
                let skip_w = 72.0;
                let skip_rect = Rect::from_min_size(
                    vec2(hdr_r.max.x - skip_w, hdr_r.min.y + 6.0),
                    vec2(skip_w, 28.0),
                );
                ui.in_rect("wizard_skip", skip_rect, |ui| {
                    if wizard_button(ui, "Skip", None, skip_w, true, false) {
                        close_and_complete = true;
                    }
                });

                ui.space(10.0);

                // 2. Stepper pills
                let step_w = ui.available_width();
                let step_r = ui.allocate(vec2(step_w, 32.0));
                let gap = 8.0;
                let pill_w = ((step_w - gap * 2.0) / 3.0).max(120.0);
                ui.row_in_rect("wizard_steps", step_r, |ui| {
                    ui.spacing = gap;
                    for (idx, lbl) in STEP_LABELS.iter().enumerate() {
                        let active = state.step == idx;
                        let done = idx < state.step;
                        let dot = if active {
                            if accent.is_monochrome() {
                                Some(DOT_OK)
                            } else {
                                Some(accent.accent_color())
                            }
                        } else if done {
                            Some(DOT_OK)
                        } else {
                            Some(DOT_IDLE)
                        };
                        if wizard_button(ui, lbl, dot, pill_w, true, active) {
                            state.step = idx;
                        }
                    }
                });

                ui.space(10.0);
                draw_wizard_divider(ui);
                ui.space(8.0);

                // 3. Scrollable step body (leaving 68pt for sticky footer with clean breathing room)
                let body_h = (ui.available_height() - 68.0).max(200.0);
                let body_rect = ui.allocate(vec2(ui.available_width(), body_h));
                let scroll_id = match state.step {
                    0 => "wizard_scroll_0",
                    1 => "wizard_scroll_1",
                    _ => "wizard_scroll_2",
                };
                ui.in_rect("wizard_body_box", body_rect, |ui| {
                    ScrollArea::new()
                        .id(scroll_id)
                        .insets(2.0, 10.0)
                        .show(ui, |ui| {
                            let content_w = (ui.available_width() - 14.0).max(260.0);
                            let start = ui.next_pos();
                            let pad_r = Rect {
                                min: start,
                                max: vec2(start.x + content_w, ui.max_rect.max.y),
                            };
                            let (_, used) = ui.in_rect_sized("wiz_scroll_pad", pad_r, |ui| {
                                match state.step {
                                    0 => draw_step1_local_engines(ui, brands, &engines, pending_cmds),
                                    1 => draw_step2_cloud_byok(
                                        ui,
                                        brands,
                                        state,
                                        config,
                                        live,
                                        providers,
                                        pending_cmds,
                                    ),
                                    _ => draw_step3_orchestrators(
                                        ui,
                                        brands,
                                        state,
                                        live,
                                        &gateway_base_url,
                                        &orchestrators,
                                        pending_cmds,
                                    ),
                                }
                            });
                            ui.allocate(vec2(content_w, used.y));
                        });
                });

                ui.space(6.0);
                draw_wizard_divider(ui);
                ui.space(10.0);

                // 4. Footer navigation
                let foot_w = ui.available_width();
                let foot_r = ui.allocate(vec2(foot_w, 30.0));
                ui.row_in_rect("wizard_footer", foot_r, |ui| {
                    ui.spacing = 0.0;
                    if state.step > 0 {
                        if wizard_button(ui, "← Back", None, 86.0, true, false) {
                            state.step = state.step.saturating_sub(1);
                        }
                    } else {
                        ui.space(86.0);
                    }

                    let next_w = if state.step == 2 { 154.0 } else { 112.0 };
                    let rem = (ui.available_width() - next_w).max(8.0);
                    let mid_r = ui.allocate(vec2(rem, 32.0));
                    let step_hint = format!("Step {} of 3", state.step + 1);
                    let hint_lay = ui.layout_text(&step_hint, &TextStyle::new(11.0).mono());
                    ui.painter()
                        .text_centered(mid_r, &hint_lay, TEXT_MUTED, 1.0);

                    if state.step < 2 {
                        if wizard_button(ui, "Next →", Some(DOT_OK), next_w, true, true) {
                            state.step += 1;
                        }
                    } else if wizard_button(
                        ui,
                        "Done · Enter Swarm",
                        Some(DOT_OK),
                        next_w,
                        true,
                        true,
                    ) {
                        close_and_complete = true;
                    }
                });
            });
        });

    if close_and_complete {
        state.open = false;
        state.secret_input.clear();
        pending_cmds.push(ClientCommand::CompleteOnboarding);
    }
}

fn draw_step1_local_engines(
    ui: &mut Ui,
    brands: &BrandTextureAtlas,
    engines: &[LocalEngineStatus],
    pending_cmds: &mut Vec<ClientCommand>,
) {
    let online_count = engines.iter().filter(|e| e.online).count();
    let w = ui.available_width();
    let hdr_r = ui.allocate(vec2(w, 28.0));
    ui.row_in_rect("wiz_s1_hdr", hdr_r, |ui| {
        ui.spacing = 8.0;
        ui.styled_text(
            "Local AI Engines (Auto-Probed)",
            TextStyle::new(13.0).weight(Weight::Semibold),
            TEXT_PRIMARY,
        );
        let badge = format!("{online_count}/{} online", engines.len());
        draw_rfc_pill(
            ui,
            &badge,
            Some(if online_count > 0 { DOT_OK } else { DOT_IDLE }),
            online_count > 0,
        );
        let btn_w = 92.0;
        let sp = (ui.available_width() - btn_w).max(6.0);
        ui.space(sp);
        if wizard_button(ui, "Re-scan", Some(SEMANTIC_TEAL), btn_w, true, false) {
            pending_cmds.push(ClientCommand::RefreshEngines);
        }
    });

    ui.styled_text(
        "Murmur auto-detects running local engines on localhost. Not installed yet? Click Install to open the official download page.",
        TextStyle::new(11.0),
        TEXT_MUTED,
    );
    ui.space(8.0);

    // 2-column grid of all 8 local engines
    for row in engines.chunks(2) {
        ui.grid(2, 10.0, |ui, col| {
            if let Some(eng) = row.get(col) {
                draw_engine_card(ui, brands, eng);
            }
        });
        ui.space(8.0);
    }
}

fn draw_engine_card(ui: &mut Ui, brands: &BrandTextureAtlas, eng: &LocalEngineStatus) {
    let w = ui.available_width();
    let card_h = 84.0;
    let card_r = ui.allocate(vec2(w, card_h));
    let id = ui.make_id(("wiz_eng_card", eng.id.as_str()));
    let resp = ui.interact(id, card_r, Sense::Hover);

    let brand_img = brands.image_for(&eng.id, &eng.label, Some(&eng.url), None);
    let title_lay = ui.layout_text(&eng.label, &TextStyle::new(12.5).weight(Weight::Semibold));
    let cat_lay = ui.layout_text(&eng.category, &TextStyle::new(9.5).mono());
    let status_txt = if eng.online {
        let m = eng.models.len();
        format!(
            "ONLINE · {:.0}ms · {m} model{}",
            eng.latency_ms,
            if m == 1 { "" } else { "s" }
        )
    } else {
        "NOT RUNNING".to_string()
    };
    let status_lay = ui.layout_text(&status_txt, &TextStyle::new(9.5).weight(Weight::Medium).mono());
    let desc_lay = ui.layout_text(
        &truncate_chars(&eng.description, 52),
        &TextStyle::new(10.5),
    );
    let url_lay = ui.layout_text(&truncate_chars(&eng.url, 32), &TextStyle::new(10.0).mono());

    {
        let mut p = ui.painter();
        draw_glass_card_frame(&mut p, card_r, 10.0, resp.hovered);
        if eng.online {
            p.stroke(card_r, 10.0, 1.1, DOT_OK.alpha(0.45));
        }
        let x0 = card_r.min.x + 12.0;
        let y0 = card_r.min.y + 10.0;

        // Line 1: dot + optional full-color engine logo + label + category + status pill
        p.fill(
            Rect::from_center_size(vec2(x0 + 3.5, y0 + 8.0), Vec2::splat(7.0)),
            Corner::Capsule,
            if eng.online { DOT_OK } else { DOT_IDLE },
        );
        let mut tx = x0 + 13.0;
        if let Some(img) = brand_img {
            let ir = Rect::from_min_size(vec2(tx, y0), vec2(16.0, 16.0));
            p.image(ir, Corner::Radius(3.0), img, rect(0.0, 0.0, 1.0, 1.0), Color::WHITE);
            tx += 21.0;
        }
        p.text(vec2(tx, y0), &title_lay, TEXT_PRIMARY);

        let st_w = (status_lay.size.x + 22.0).min(card_r.width() * 0.52);
        let st_r = Rect::from_min_size(
            vec2(card_r.max.x - 10.0 - st_w, y0 - 1.5),
            vec2(st_w, 19.0),
        );
        draw_rfc_pill_at(
            &mut p,
            st_r,
            &status_lay,
            Some(if eng.online { DOT_OK } else { DOT_IDLE }),
            eng.online,
        );

        let cat_x = tx + title_lay.size.x + 8.0;
        if cat_x + cat_lay.size.x + 6.0 < st_r.min.x {
            p.text(vec2(cat_x, y0 + 2.0), &cat_lay, TEXT_MUTED);
        }

        // Line 2: description
        p.text(vec2(x0, y0 + 24.0), &desc_lay, TEXT_SECONDARY);

        // Line 3: endpoint url left
        p.text(vec2(x0, card_r.max.y - 22.0), &url_lay, TEXT_MUTED);
    }

    // Bottom-right Install button when offline (or Docs when online)
    let btn_w = 78.0;
    let btn_r = Rect::from_min_size(
        vec2(card_r.max.x - 10.0 - btn_w, card_r.max.y - 29.0),
        vec2(btn_w, 22.0),
    );
    ui.in_rect(("wiz_eng_inst", eng.id.as_str()), btn_r, |ui| {
        let lbl = if eng.online { "Docs →" } else { "Install →" };
        if wizard_mini_button(ui, lbl, !eng.online) {
            if open_https_url(&eng.install_url) {
                ui.ctx
                    .toast(Some(Icon::Link), format!("Opened {}", eng.install_url));
            } else {
                ui.ctx.copy_text(eng.install_url.clone());
                ui.ctx
                    .toast(Some(Icon::Copy), format!("Copied {}", eng.install_url));
            }
        }
    });
}

const COLAB_GPU_CHOICES: [&str; 6] = ["auto", "A100", "L4", "T4", "G4", "H100"];
const COLAB_TUNNEL_CHOICES: [&str; 2] = ["ssh", "cloudflared"];
const COLAB_FALLBACK_PRESETS: [(&str, &str); 12] = [
    ("auto", "Auto (Best for GPU)"),
    ("qwen4-agentic387", "Qwen4-35B-Agentic387"),
    ("gemma4-26b", "gemma-4-26B-A4B-it"),
    ("qwen3.8-27b-coder390", "Qwen3.8-27B-Coder390"),
    ("muse-coder393", "Muse-30B-Coder393"),
    ("agent-venus-35b", "Agent-Venus-35BA3B"),
    ("qwen3.8-flash-coder", "Qwen3.8-Flash-Coder"),
    ("qwen4-opencode", "Qwen4-35B-opencode Q8"),
    ("ornith-35b", "Ornith-1.5-35B-A3B"),
    ("gemma4-12b-agentic", "gemma-4-12B-agentic (T4)"),
    ("qwen3.5-9b", "Qwen3.5-9B (T4)"),
    ("ornith-9b", "Ornith-1.5-9B (T4)"),
];

fn default_google_status() -> GoogleCloudStatusResponse {
    GoogleCloudStatusResponse {
        gcloud_installed: false,
        authenticated: false,
        account: None,
        project_id: None,
        region: "us-central1".to_string(),
        vertex_openai_url: None,
        colab_notebook_url:
            "https://colab.research.google.com/github/mariobx/Murmur/blob/main/contrib/colab-serve.ipynb"
                .to_string(),
        colab_local_online: false,
        colab_connected_url: None,
        colab_models: Vec::new(),
        colab_cli_installed: false,
        colab_cli_sessions: Vec::new(),
        colab_presets: Vec::new(),
        ai_studio_key_set: false,
        ai_studio_key_url: "https://aistudio.google.com/apikey".to_string(),
        gcloud_install_url: "https://cloud.google.com/sdk/docs/install".to_string(),
    }
}

/// Official Hybrid Google Cloud (Vertex AI / `gcloud` ADC + AI Studio) & 1-Click Colab Companion card.
pub(crate) fn draw_google_colab_companion_card(
    ui: &mut Ui,
    brands: &BrandTextureAtlas,
    live: &LiveDataState,
    pending_cmds: &mut Vec<ClientCommand>,
) {
    let fallback = default_google_status();
    let gs = live.google_status.as_ref().unwrap_or(&fallback);

    let card_w = ui.available_width();
    let card_start = ui.next_pos();
    let card_id = ui.make_id("google_colab_companion_card");
    let prev_h: f32 = ui.ctx.get(card_id);
    if prev_h > 0.0 {
        let cr = Rect::from_min_size(card_start, vec2(card_w, prev_h));
        let mut p = ui.painter();
        draw_glass_card_frame(&mut p, cr, 12.0, false);
        p.stroke(cr, 12.0, 1.0, Color::hex(0x4E8CFF).alpha(0.32));
    }
    let inner = Rect {
        min: card_start + vec2(12.0, 10.0),
        max: vec2(card_start.x + card_w - 12.0, ui.max_rect.max.y),
    };
    let (_, used) = ui.in_rect_sized("google_colab_inner", inner, |ui| {
        // Header row with Gemini + Colab + Vertex full-color icons
        let hdr_w = ui.available_width();
        let hdr_r = ui.allocate(vec2(hdr_w, 22.0));
        let title_lay = ui.layout_text(
            "Google Cloud & Colab",
            &TextStyle::new(12.0).weight(Weight::Semibold),
        );
        let badge_lay = ui.layout_text(
            "GOOGLE OAUTH",
            &TextStyle::new(9.0).weight(Weight::Medium).mono(),
        );
        {
            let mut p = ui.painter();
            let cy = hdr_r.center().y;
            let mut x = hdr_r.min.x;
            for key in [BrandIconKey::Gemini, BrandIconKey::Colab, BrandIconKey::Vertex] {
                if let Some(img) = brands.get(key) {
                    let ir = Rect::from_center_size(vec2(x + 8.0, cy), Vec2::splat(16.0));
                    p.image(ir, Corner::Radius(3.0), img, rect(0.0, 0.0, 1.0, 1.0), Color::WHITE);
                    x += 20.0;
                }
            }
            p.text(vec2(x + 4.0, cy - title_lay.size.y * 0.5), &title_lay, TEXT_PRIMARY);
            let bw = badge_lay.size.x + 16.0;
            if x + 4.0 + title_lay.size.x + 10.0 + bw <= hdr_r.max.x {
                let br = Rect::from_min_size(vec2(hdr_r.max.x - bw, cy - 9.0), vec2(bw, 18.0));
                draw_rfc_pill_at(&mut p, br, &badge_lay, None, false);
            }
        }
        ui.space(6.0);

        // Row 1: Official Google Cloud (`gcloud` ADC -> Vertex AI / Colab Enterprise)
        let avail_w = ui.available_width();
        let compact_card = avail_w < 610.0;
        let wrap_row1 = avail_w < 540.0;
        let status_txt = if gs.authenticated {
            let acct = gs.account.as_deref().unwrap_or("Signed in");
            let proj = gs.project_id.as_deref().unwrap_or("no project");
            if compact_card {
                format!(
                    "ADC: {} · {}",
                    truncate_chars(acct, 13),
                    truncate_chars(proj, 10)
                )
            } else {
                format!(
                    "ADC: {} · {}",
                    truncate_chars(acct, 18),
                    truncate_chars(proj, 14)
                )
            }
        } else if gs.gcloud_installed {
            "gcloud installed · not signed in".to_string()
        } else {
            "gcloud CLI not installed".to_string()
        };
        let status_dot = if gs.authenticated {
            DOT_OK
        } else if gs.gcloud_installed {
            DOT_WARN
        } else {
            DOT_IDLE
        };
        let draw_row1_actions = |ui: &mut Ui, pending_cmds: &mut Vec<ClientCommand>| {
            if gs.gcloud_installed {
                let btn_lbl = if gs.authenticated {
                    if compact_card { "Re-auth" } else { "Re-auth Google" }
                } else {
                    "Sign in with Google"
                };
                let auth_w = if gs.authenticated && compact_card {
                    76.0
                } else {
                    136.0
                };
                if wizard_button(
                    ui,
                    btn_lbl,
                    Some(Color::hex(0x4E8CFF)),
                    auth_w,
                    true,
                    !gs.authenticated,
                ) {
                    pending_cmds.push(ClientCommand::TriggerGoogleLogin);
                }
                if let Some(ref vurl) = gs.vertex_openai_url
                    && wizard_button(
                        ui,
                        if compact_card { "Add Vertex" } else { "Add Vertex AI" },
                        Some(DOT_OK),
                        if compact_card { 92.0 } else { 110.0 },
                        true,
                        true,
                    )
                {
                    pending_cmds.push(ClientCommand::SaveRemoteNode(RemoteNode {
                        name: "vertex".to_string(),
                        url: vurl.clone(),
                        ephemeral: true,
                        api_key_env: Some(GCLOUD_ADC_ENV_MARKER.to_string()),
                        protocol: RemoteProtocol::OpenAi,
                    }, None));
                }
            } else if wizard_button(
                ui,
                "Install gcloud →",
                Some(Color::hex(0x4E8CFF)),
                122.0,
                true,
                false,
            ) {
                if open_https_url(&gs.gcloud_install_url) {
                    ui.ctx.toast(Some(Icon::Link), "Opened Google Cloud SDK install page");
                } else {
                    ui.ctx.copy_text(gs.gcloud_install_url.clone());
                }
            }

            if wizard_button(
                ui,
                if gs.ai_studio_key_set {
                    if compact_card { "AI Studio ✓" } else { "AI Studio Key ✓" }
                } else if compact_card {
                    "Gemini Key →"
                } else {
                    "Get Gemini Key →"
                },
                Some(if gs.ai_studio_key_set {
                    DOT_OK
                } else {
                    SEMANTIC_PURPLE
                }),
                if compact_card { 100.0 } else { 126.0 },
                true,
                false,
            ) && open_https_url(&gs.ai_studio_key_url)
            {
                ui.ctx.toast(Some(Icon::Link), "Opened Google AI Studio API keys");
            }
        };

        if wrap_row1 {
            draw_rfc_pill(ui, &status_txt, Some(status_dot), gs.authenticated);
            ui.space(4.0);
            ui.horizontal(|ui| {
                ui.spacing = 6.0;
                draw_row1_actions(ui, pending_cmds);
            });
        } else {
            ui.horizontal(|ui| {
                ui.spacing = 6.0;
                draw_rfc_pill(ui, &status_txt, Some(status_dot), gs.authenticated);
                draw_row1_actions(ui, pending_cmds);
            });
        }

        ui.space(6.0);

        // Row 2: 1-Click Google Colab GPU Companion Notebook + Paste & Connect
        let colab_paste_id = ui.make_id("colab_quick_connect_input");
        let mut colab_input: String = ui.ctx.get(colab_paste_id);

        let colab_txt = if gs.colab_local_online {
            if let Some(first_model) = gs.colab_models.first() {
                format!("Colab ONLINE · {}", truncate_chars(first_model, 22))
            } else {
                "Colab ONLINE".to_string()
            }
        } else {
            "Colab GPU standby".to_string()
        };
        let colab_dot = if gs.colab_local_online {
            DOT_OK
        } else {
            SEMANTIC_AMBER
        };
        let colab_pill_w = ui
            .layout_text(&colab_txt, &TextStyle::new(10.0).weight(Weight::Medium).mono())
            .size
            .x
            + 28.0;
        let row2_btns_w = 116.0 + 118.0 + 74.0 + 62.0 + 18.0;
        let wrap_row2 = colab_pill_w + 6.0 + row2_btns_w > avail_w;
        let paste_btn_lbl = if live.colab_connecting {
            "Connecting..."
        } else {
            "Paste & Connect"
        };
        let draw_row2_actions = |ui: &mut Ui,
                                 colab_input: &mut String,
                                 pending_cmds: &mut Vec<ClientCommand>| {
            if wizard_button(
                ui,
                "Open in Colab →",
                Some(SEMANTIC_AMBER),
                116.0,
                true,
                !gs.colab_local_online,
            ) {
                if open_https_url(&gs.colab_notebook_url) {
                    ui.ctx.toast(
                        Some(Icon::Link),
                        "Opened Colab notebook — click Runtime -> Run all, then Paste & Connect",
                    );
                } else {
                    ui.ctx.copy_text(gs.colab_notebook_url.clone());
                }
            }
            if wizard_button(
                ui,
                paste_btn_lbl,
                Some(DOT_OK),
                118.0,
                !live.colab_connecting,
                true,
            ) {
                let candidate = if !colab_input.trim().is_empty() {
                    Some(colab_input.trim().to_string())
                } else {
                    read_system_clipboard()
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                };
                if let Some(raw) = candidate {
                    colab_input.clear();
                    pending_cmds.push(ClientCommand::ConnectColab { input: raw });
                } else {
                    ui.ctx.toast(
                        None,
                        "Copy the murmur-colab:// line from Colab Cell 3 first",
                    );
                }
            }
            if wizard_button(ui, "Use :8000", Some(SEMANTIC_TEAL), 74.0, true, false) {
                pending_cmds.push(ClientCommand::ConnectColab {
                    input: "http://127.0.0.1:8000/v1".to_string(),
                });
            }
            if wizard_button(ui, "Refresh", None, 62.0, true, false) {
                pending_cmds.push(ClientCommand::FetchGoogleStatus);
            }
        };
        if wrap_row2 {
            draw_rfc_pill(ui, &colab_txt, Some(colab_dot), gs.colab_local_online);
            ui.space(4.0);
            ui.horizontal(|ui| {
                ui.spacing = 6.0;
                draw_row2_actions(ui, &mut colab_input, pending_cmds);
            });
        } else {
            ui.horizontal(|ui| {
                ui.spacing = 6.0;
                draw_rfc_pill(ui, &colab_txt, Some(colab_dot), gs.colab_local_online);
                draw_row2_actions(ui, &mut colab_input, pending_cmds);
            });
        }

        ui.space(5.0);

        // Row 2.5: Headless 1-Click Colab GPU Launcher (google-colab-cli + native SSH forward)
        let gpu_idx_id = ui.make_id("colab_headless_gpu_idx");
        let preset_idx_id = ui.make_id("colab_headless_preset_idx");
        let tunnel_idx_id = ui.make_id("colab_headless_tunnel_idx");
        let mut gpu_idx: usize = ui.ctx.get(gpu_idx_id);
        let mut preset_idx: usize = ui.ctx.get(preset_idx_id);
        let mut tunnel_idx: usize = ui.ctx.get(tunnel_idx_id);
        gpu_idx %= COLAB_GPU_CHOICES.len();
        tunnel_idx %= COLAB_TUNNEL_CHOICES.len();
        let preset_count = if gs.colab_presets.is_empty() {
            COLAB_FALLBACK_PRESETS.len()
        } else {
            gs.colab_presets.len()
        };
        preset_idx %= preset_count;
        let (preset_id, preset_label): (String, String) = if let Some(p) = gs.colab_presets.get(preset_idx) {
            (p.id.clone(), p.label.clone())
        } else {
            let (id, lbl) = COLAB_FALLBACK_PRESETS[preset_idx];
            (id.to_string(), lbl.to_string())
        };
        let selected_gpu = COLAB_GPU_CHOICES[gpu_idx];
        let selected_tunnel = COLAB_TUNNEL_CHOICES[tunnel_idx];

        let cli_badge = if gs.colab_cli_installed {
            if gs.colab_cli_sessions.is_empty() {
                "colab CLI ✓".to_string()
            } else {
                format!("colab CLI · {}", gs.colab_cli_sessions.len())
            }
        } else {
            "colab CLI missing".to_string()
        };
        let wrap_row25 = avail_w < 645.0;
        let draw_row25_pickers = |ui: &mut Ui, gpu_idx: &mut usize, preset_idx: &mut usize| {
            let gpu_lbl = format!("GPU: {}", selected_gpu.to_ascii_uppercase());
            if wizard_button(ui, &gpu_lbl, Some(SEMANTIC_AMBER), 82.0, true, false) {
                *gpu_idx = (*gpu_idx + 1) % COLAB_GPU_CHOICES.len();
            }
            let model_lbl = format!("Model: {}", truncate_chars(&preset_label, 19));
            if wizard_button(ui, &model_lbl, Some(SEMANTIC_PURPLE), 178.0, true, false) {
                *preset_idx = (*preset_idx + 1) % preset_count;
            }
        };
        let draw_row25_actions = |ui: &mut Ui,
                                  tunnel_idx: &mut usize,
                                  pending_cmds: &mut Vec<ClientCommand>| {
            let tun_lbl = if selected_tunnel == "ssh" {
                "Tunnel: SSH"
            } else {
                "Tunnel: CF"
            };
            if wizard_button(ui, tun_lbl, Some(SEMANTIC_TEAL), 86.0, true, false) {
                *tunnel_idx = (*tunnel_idx + 1) % COLAB_TUNNEL_CHOICES.len();
            }
            if gs.colab_cli_installed {
                if wizard_button(
                    ui,
                    if live.colab_connecting { "Launching..." } else { "Launch GPU" },
                    Some(DOT_OK),
                    92.0,
                    !live.colab_connecting,
                    !gs.colab_local_online,
                ) {
                    pending_cmds.push(ClientCommand::LaunchColabGpu {
                        gpu: selected_gpu.to_string(),
                        model: preset_id.clone(),
                        engine: "auto".to_string(),
                        tunnel: selected_tunnel.to_string(),
                    });
                }
                if wizard_button(
                    ui,
                    "Stop GPU",
                    Some(DOT_WARN),
                    72.0,
                    !live.colab_connecting,
                    false,
                ) {
                    pending_cmds.push(ClientCommand::StopColabGpu { session: None });
                }
            } else if wizard_button(
                ui,
                "Copy CLI Install",
                Some(Color::hex(0x4E8CFF)),
                114.0,
                true,
                false,
            ) {
                ui.ctx.copy_text("uv tool install google-colab-cli".to_string());
                ui.ctx.toast(
                    Some(Icon::Check),
                    "Copied: uv tool install google-colab-cli",
                );
            }
        };

        if wrap_row25 {
            ui.horizontal(|ui| {
                ui.spacing = 6.0;
                draw_rfc_pill(
                    ui,
                    &cli_badge,
                    Some(if gs.colab_cli_installed { DOT_OK } else { DOT_IDLE }),
                    gs.colab_cli_installed,
                );
                draw_row25_pickers(ui, &mut gpu_idx, &mut preset_idx);
            });
            ui.space(4.0);
            ui.horizontal(|ui| {
                ui.spacing = 6.0;
                draw_row25_actions(ui, &mut tunnel_idx, pending_cmds);
            });
        } else {
            ui.horizontal(|ui| {
                ui.spacing = 6.0;
                draw_rfc_pill(
                    ui,
                    &cli_badge,
                    Some(if gs.colab_cli_installed { DOT_OK } else { DOT_IDLE }),
                    gs.colab_cli_installed,
                );
                draw_row25_pickers(ui, &mut gpu_idx, &mut preset_idx);
                draw_row25_actions(ui, &mut tunnel_idx, pending_cmds);
            });
        }
        ui.ctx.set(gpu_idx_id, gpu_idx);
        ui.ctx.set(preset_idx_id, preset_idx);
        ui.ctx.set(tunnel_idx_id, tunnel_idx);

        ui.space(4.0);
        ui.styled_text(
            "Headless: click Launch GPU (uses google-colab-cli + direct SSH tunnel, zero browser). Or use Open in Colab -> Run all -> Paste & Connect.",
            TextStyle::new(10.0),
            TEXT_MUTED,
        );
        ui.space(3.0);
        // Row 3: Manual 1-paste connect box (accepts murmur-colab://, raw cell output, or plain URL)
        let connect_btn_w = 74.0;
        let input_w = (avail_w - connect_btn_w - 6.0).max(120.0);
        ui.horizontal(|ui| {
            ui.spacing = 6.0;
            ui.add(
                TextEdit::new(&mut colab_input)
                    .hint("Paste murmur-colab:// link or Colab cell output (Ctrl+V)")
                    .width(input_w),
            );
            let can_submit = !live.colab_connecting && !colab_input.trim().is_empty();
            if wizard_button(
                ui,
                if live.colab_connecting { "..." } else { "Connect" },
                Some(DOT_OK),
                connect_btn_w,
                can_submit,
                can_submit,
            ) {
                let raw = colab_input.trim().to_string();
                colab_input.clear();
                pending_cmds.push(ClientCommand::ConnectColab { input: raw });
            }
        });
        ui.ctx.set(colab_paste_id, colab_input);

        if let Some(ref msg) = live.google_login_msg {
            ui.space(4.0);
            ui.styled_text(msg, TextStyle::new(10.0).mono(), SEMANTIC_TEAL);
        }
    });
    let total_h = used.y + 20.0;
    if (total_h - prev_h).abs() > 0.5 {
        ui.ctx.set(card_id, total_h);
        ui.ctx.request_relayout();
    }
    ui.allocate(vec2(card_w, total_h));
}

#[allow(clippy::too_many_arguments)]
fn draw_step2_cloud_byok(
    ui: &mut Ui,
    brands: &BrandTextureAtlas,
    state: &mut SetupWizardState,
    config: &AppConfig,
    live: &LiveDataState,
    providers: &[ProviderStatusEntry],
    pending_cmds: &mut Vec<ClientCommand>,
) {
    draw_google_colab_companion_card(ui, brands, live, pending_cmds);
    ui.space(10.0);

    ui.styled_text(
        "Vendor Presets & Custom Endpoints",
        TextStyle::new(13.0).weight(Weight::Semibold),
        TEXT_PRIMARY,
    );
    ui.styled_text(
        "Pick a vendor preset (Nous Research, OpenRouter, Kimi, Claude, Gemini, Vertex, Colab) or add a custom endpoint. API keys stay saved locally on this machine.",
        TextStyle::new(11.0),
        TEXT_MUTED,
    );
    ui.space(8.0);

    // Preset chip flow + Custom Endpoint chip (with full-color vendor logos!)
    let flow_w = ui.available_width().max(240.0);
    let chip_h = 26.0;
    let gap_x = 6.0;
    let gap_y = 6.0;
    let label_st = TextStyle::new(11.0).weight(Weight::Medium);

    struct ChipItem {
        id: String,
        label: String,
        brand_img: Option<ImageId>,
        detected: bool,
        configured: bool,
        is_custom: bool,
        preset_idx: Option<usize>,
    }
    let mut chips: Vec<ChipItem> = providers
        .iter()
        .enumerate()
        .map(|(i, p)| ChipItem {
            id: p.preset.id.clone(),
            label: p.preset.label.clone(),
            brand_img: brands.image_for(&p.preset.id, &p.preset.label, Some(&p.preset.default_url), None),
            detected: p.key_detected,
            configured: p.configured,
            is_custom: false,
            preset_idx: Some(i),
        })
        .collect();
    chips.push(ChipItem {
        id: "__custom__".to_string(),
        label: "+ Custom Endpoint".to_string(),
        brand_img: None,
        detected: false,
        configured: false,
        is_custom: true,
        preset_idx: None,
    });

    let mut placements = Vec::with_capacity(chips.len());
    let mut layouts = Vec::with_capacity(chips.len());
    let mut cx = 0.0f32;
    let mut cy = 0.0f32;
    for (idx, item) in chips.iter().enumerate() {
        let lay = ui.layout_text(&item.label, &label_st);
        let icon_extra = if item.brand_img.is_some() { 16.0 } else { 0.0 };
        let cw = (24.0 + icon_extra + lay.size.x + if item.configured { 14.0 } else { 0.0 }).min(flow_w);
        if cx > 0.0 && cx + cw > flow_w {
            cx = 0.0;
            cy += chip_h + gap_y;
        }
        placements.push((idx, cx, cy, cw));
        layouts.push(lay);
        cx += cw + gap_x;
    }
    let flow_r = ui.allocate(vec2(flow_w, cy + chip_h));

    for (idx, rx, ry, rw) in placements {
        let item = &chips[idx];
        let lay = &layouts[idx];
        let cr = Rect::from_min_size(vec2(flow_r.min.x + rx, flow_r.min.y + ry), vec2(rw, chip_h));
        let cid = ui.make_id(("wiz_byok_chip", item.id.as_str()));
        let resp = ui.interact(cid, cr, Sense::Click);
        if resp.hovered {
            ui.ctx.cursor = Cursor::Pointer;
        }
        let selected = if item.is_custom {
            state.custom_mode
        } else {
            !state.custom_mode && state.node_name.trim().eq_ignore_ascii_case(&item.id)
        };
        let dot_col = if item.is_custom {
            SEMANTIC_TEAL
        } else if item.detected {
            DOT_OK
        } else {
            DOT_IDLE
        };
        {
            let mut p = ui.painter();
            let bg = if selected {
                BG_ACTIVE
            } else if resp.hovered {
                BG_ELEVATED.lerp(BG_ACTIVE, 0.5)
            } else {
                BG_ELEVATED
            };
            let border = if selected {
                if item.is_custom {
                    SEMANTIC_TEAL.alpha(0.85)
                } else {
                    BORDER_STRONG
                }
            } else if item.detected {
                DOT_OK.alpha(0.42)
            } else {
                BORDER
            };
            p.fill(cr, 7.0, bg);
            p.stroke(cr, 7.0, 1.0, border);
            let mid_y = cr.center().y;
            let mut tx = cr.min.x + 8.0;
            p.fill(
                Rect::from_center_size(vec2(tx + 3.0, mid_y), Vec2::splat(5.5)),
                Corner::Capsule,
                dot_col,
            );
            tx += 10.0;
            if let Some(img) = item.brand_img {
                let ir = Rect::from_center_size(vec2(tx + 7.0, mid_y), Vec2::splat(13.0));
                p.image(ir, Corner::Radius(2.0), img, rect(0.0, 0.0, 1.0, 1.0), Color::WHITE);
                tx += 17.0;
            }
            p.text(
                vec2(tx, mid_y - lay.size.y * 0.5),
                lay,
                if selected || resp.hovered || item.is_custom {
                    TEXT_PRIMARY
                } else {
                    TEXT_SECONDARY
                },
            );
            if item.configured {
                p.icon(vec2(cr.max.x - 10.0, mid_y), 10.0, Icon::Check, DOT_OK);
            }
        }
        if resp.clicked() {
            if let Some(pidx) = item.preset_idx {
                let entry = &providers[pidx];
                state.custom_mode = false;
                (state.node_name, state.env_key) = crate::tabs::models_settings::provider_slot(
                    entry, config, &config.effective_remote_nodes_with_source(),
                );
                state.node_url = entry.preset.default_url.clone();
                state.show_secret = false;
                state.protocol_idx = match entry.preset.protocol {
                    RemoteProtocol::OpenAi => 0,
                    RemoteProtocol::Anthropic => 1,
                    RemoteProtocol::Gemini => 2,
                };
                state.ephemeral = true;
                state.secret_input.clear();
            } else {
                state.custom_mode = true;
                state.node_name = "my-gpu".to_string();
                state.node_url = "https://".to_string();
                state.env_key = "CUSTOM_API_KEY".to_string();
                state.protocol_idx = 0;
                state.ephemeral = true;
                state.secret_input.clear();
            }
        }
    }

    ui.space(10.0);

    // Inline BYOK / Custom Endpoint Form Card
    let env_name = state.env_key.trim().to_string();
    let key_detected_info = providers.iter().find(|p| {
        p.key_detected
            && p.detected_env_key
                .as_deref()
                .is_some_and(|k| k == env_name)
    });
    let key_found = key_detected_info.is_some()
        || (!env_name.is_empty() && config.resolve_env_secret(&env_name).is_some());

    let form_w = ui.available_width();
    let form_start = ui.next_pos();
    let form_id = ui.make_id("wiz_s2_form");
    let prev_h: f32 = ui.ctx.get(form_id);
    if prev_h > 0.0 {
        let fr = Rect::from_min_size(form_start, vec2(form_w, prev_h));
        let mut p = ui.painter();
        draw_glass_card_frame(&mut p, fr, 12.0, false);
    }
    let form_inner = Rect {
        min: form_start + vec2(14.0, 12.0),
        max: vec2(form_start.x + form_w - 14.0, ui.max_rect.max.y),
    };
    let (_, used) = ui.in_rect_sized("wiz_s2_form_inner", form_inner, |ui| {
        ui.horizontal(|ui| {
            ui.styled_text(
                if state.custom_mode {
                    "Configure Custom Inference Endpoint"
                } else {
                    "Configure Provider & API Key"
                },
                TextStyle::new(12.0).weight(Weight::Semibold),
                TEXT_PRIMARY,
            );
            ui.space(8.0);
            if !env_name.is_empty() {
                let txt = if let Some(info) = key_detected_info
                    && let Some(ref src) = info.key_source
                {
                    format!("{env_name} ready ({src})")
                } else if key_found {
                    format!("{env_name} ready")
                } else {
                    format!("{env_name} not set")
                };
                draw_rfc_pill(
                    ui,
                    &txt,
                    Some(if key_found { DOT_OK } else { DOT_WARN }),
                    key_found,
                );
            }
        });

        ui.space(6.0);
        // Row 1: Name + URL
        ui.horizontal(|ui| {
            ui.spacing = 8.0;
            let aw = ui.available_width();
            let name_w = (aw * 0.25).clamp(110.0, 175.0);
            let url_w = (aw - name_w - 8.0).max(160.0);
            ui.add(
                TextEdit::new(&mut state.node_name)
                    .hint("Node name (e.g. nous)")
                    .width(name_w),
            );
            ui.add(
                TextEdit::new(&mut state.node_url)
                    .hint("https://inference-api.nousresearch.com/v1")
                    .width(url_w),
            );
        });

        ui.space(6.0);
        // Row 2: Env var name + Protocol selector
        ui.horizontal(|ui| {
            ui.spacing = 8.0;
            let aw = ui.available_width();
            let seg_w = 224.0;
            let env_w = (aw - seg_w - 8.0).max(140.0);
            ui.add(
                TextEdit::new(&mut state.env_key)
                    .hint("Env var (optional for keyless endpoints)")
                    .width(env_w),
            );
            ui.add(Segmented::new(&mut state.protocol_idx, &PROTO_LABELS).width(seg_w));
        });

        ui.space(6.0);
        // Row 3: API Key input + Paste + Show/Hide + Save Key
        ui.horizontal(|ui| {
            ui.spacing = 6.0;
            let aw = ui.available_width();
            let paste_w = 56.0;
            let show_w = 50.0;
            let save_w = 82.0;
            let key_w = (aw - paste_w - show_w - save_w - 18.0).max(120.0);
            let field = TextEdit::new(&mut state.secret_input)
                .hint("API key")
                .width(key_w);
            if state.show_secret {
                ui.add(field);
            } else {
                ui.add(field.password());
            }
            if wizard_button(ui, "Paste", Some(SEMANTIC_TEAL), paste_w, true, false) {
                if let Some(clip) = read_system_clipboard() {
                    let cleaned = clip.trim().to_string();
                    let n = cleaned.chars().count();
                    if n > 0 {
                        state.secret_input = cleaned;
                        ui.ctx.toast(Some(Icon::Check), format!("Pasted key ({n} chars)"));
                    } else {
                        ui.ctx.toast(None, "Clipboard is empty");
                    }
                } else {
                    ui.ctx.toast(None, "Could not read clipboard");
                }
            }
            if wizard_button(
                ui,
                if state.show_secret { "Hide" } else { "Show" },
                None,
                show_w,
                !state.secret_input.is_empty(),
                state.show_secret,
            ) {
                state.show_secret = !state.show_secret;
            }
            let can_save = !state.env_key.trim().is_empty() && !state.secret_input.trim().is_empty();
            if wizard_button(ui, "Save Key", Some(DOT_OK), save_w, can_save, can_save) {
                pending_cmds.push(ClientCommand::SaveSecret {
                    env_key: state.env_key.trim().to_string(),
                    value: state.secret_input.trim().to_string(),
                });
                state.secret_input.clear();
                state.show_secret = false;
            }
        });
        if !state.secret_input.trim().is_empty() {
            ui.space(4.0);
            draw_rfc_pill(
                ui,
                &mask_key_preview(&state.secret_input),
                Some(DOT_OK),
                true,
            );
        }

        ui.space(8.0);
        // Row 4: Test Connection + Add to Fleet + live test result pill
        let proto = match state.protocol_idx {
            1 => RemoteProtocol::Anthropic,
            2 => RemoteProtocol::Gemini,
            _ => RemoteProtocol::OpenAi,
        };
        let valid_url = {
            let u = state.node_url.trim().to_ascii_lowercase();
            u.starts_with("http://") || u.starts_with("https://")
        };
        let name = state.node_name.trim();
        let env = state.env_key.trim();
        let can_add = !name.is_empty() && name.len() <= 64 && !name.contains('/') && valid_url
            && !config.effective_remote_nodes().iter().any(|n| n.name.eq_ignore_ascii_case(name))
            && (state.secret_input.trim().is_empty() || (env != GCLOUD_ADC_ENV_MARKER
                && murmur_core::validate_env_key(env).is_ok()
                && config.resolve_env_secret_source(env).is_none()));
        ui.horizontal(|ui| {
            ui.spacing = 8.0;
            if wizard_button(
                ui,
                if live.provider_testing {
                    "Testing…"
                } else {
                    "Test Connection"
                },
                Some(SEMANTIC_TEAL),
                132.0,
                valid_url && !live.provider_testing,
                false,
            ) {
                pending_cmds.push(ClientCommand::TestProvider {
                    label: state.node_name.trim().to_string(),
                    req: ProviderTestRequest {
                        url: state.node_url.trim().to_string(),
                        protocol: proto,
                        api_key_env: (!state.env_key.trim().is_empty())
                            .then(|| state.env_key.trim().to_string()),
                        api_key_override: (!state.secret_input.trim().is_empty())
                            .then(|| state.secret_input.trim().to_string()),
                    },
                });
            }
            if wizard_button(ui, "Add to Fleet", Some(DOT_OK), 118.0, can_add, can_add) {
                let secret = (!state.secret_input.trim().is_empty())
                    .then(|| murmur_core::SecretString::new(state.secret_input.trim()));
                state.secret_input.clear();
                state.show_secret = false;
                pending_cmds.push(ClientCommand::SaveRemoteNode(RemoteNode {
                    name: state.node_name.trim().to_string(),
                    url: state.node_url.trim().trim_end_matches('/').to_string(),
                    ephemeral: state.ephemeral,
                    api_key_env: (!state.env_key.trim().is_empty())
                        .then(|| state.env_key.trim().to_string()),
                    protocol: proto,
                }, secret));
            }
        });
        if let Some((ref label, ref res)) = live.provider_test_result
            && label == state.node_name.trim()
        {
            if res.ok {
                let msg = format!("{label}: OK · {:.0}ms · {} models", res.latency_ms, res.models_count);
                draw_rfc_pill(ui, &truncate_chars(&msg, 42), Some(DOT_OK), true);
            } else {
                let err = res.error.as_deref().unwrap_or("connection failed");
                ui.styled_text(&format!("{label}: {err}"), TextStyle::new(12.0), DOT_BAD);
            }
        }
    });
    let total_h = used.y + 24.0;
    if (total_h - prev_h).abs() > 0.5 {
        ui.ctx.set(form_id, total_h);
        ui.ctx.request_relayout();
    }
    ui.allocate(vec2(form_w, total_h));

    // Configured endpoints summary strip
    let active_nodes = live
        .snapshot
        .as_ref()
        .map(|s| s.remote_nodes.as_slice())
        .unwrap_or(&[]);
    if !active_nodes.is_empty() {
        ui.space(8.0);
        ui.styled_text(
            "Configured Remote / Cloud Endpoints",
            TextStyle::new(11.5).weight(Weight::Semibold),
            TEXT_SECONDARY,
        );
        ui.space(4.0);
        for rn in active_nodes {
            let row_w = ui.available_width();
            let rr = ui.allocate(vec2(row_w, 28.0));
            let dot = remote_health_color(rn);
            let st_txt = if rn.online {
                let n = rn.models.len();
                format!("Online · {n} model{}", if n == 1 { "" } else { "s" })
            } else {
                rn.health_label().to_owned()
            };
            let st_lay = ui.layout_text(&st_txt, &TextStyle::new(9.5).mono());
            let st_w = st_lay.size.x + 24.0;
            let rm_reserve = if rn.dynamic { 8.0 } else { 76.0 };
            let text_space = (row_w - st_w - rm_reserve - 30.0).max(0.0);
            let name = truncate_chars(&rn.name, ((text_space / 8.0) as usize).min(22));
            let name_lay = ui.layout_text(&name, &TextStyle::new(11.5).weight(Weight::Semibold));
            let url_lay = ui.layout_text(&truncate_chars(&rn.url, 44), &TextStyle::new(10.5).mono());
            let hover_area = Rect::from_min_size(rr.min, vec2(row_w - rm_reserve, rr.height()));
            let hover = ui.interact(ui.make_id(("wiz_health", rn.name.as_str())), hover_area, Sense::Hover);
            if hover.hovered {
                let _ = hover.on_hover_text(ui, &remote_probe_tip(rn));
            }
            {
                let mut p = ui.painter();
                p.fill(rr, 6.0, BG_SURFACE);
                p.stroke(rr, 6.0, 1.0, BORDER_SUBTLE);
                let cy = rr.center().y;
                p.fill(
                    Rect::from_center_size(vec2(rr.min.x + 12.0, cy), Vec2::splat(6.0)),
                    Corner::Capsule,
                    dot,
                );
                p.text(vec2(rr.min.x + 22.0, cy - name_lay.size.y * 0.5), &name_lay, TEXT_PRIMARY);
                if name_lay.size.x + 10.0 + url_lay.size.x <= text_space {
                    p.text(
                        vec2(rr.min.x + 22.0 + name_lay.size.x + 10.0, cy - url_lay.size.y * 0.5),
                        &url_lay,
                        TEXT_MUTED,
                    );
                }
                let st_r = Rect::from_min_size(
                    vec2(rr.max.x - rm_reserve - st_w, cy - 9.0),
                    vec2(st_w, 18.0),
                );
                draw_rfc_pill_at(
                    &mut p,
                    st_r,
                    &st_lay,
                    Some(dot),
                    rn.online && !rn.models.is_empty(),
                );
            }
            if !rn.dynamic {
                let rm_r = Rect::from_min_size(vec2(rr.max.x - 68.0, rr.min.y + 3.0), vec2(62.0, 22.0));
                ui.in_rect(("wiz_rm_node", rn.name.as_str()), rm_r, |ui| {
                    if wizard_mini_button(ui, "Remove", false) {
                        pending_cmds.push(ClientCommand::DeleteRemoteNode(rn.name.clone(), None));
                    }
                });
            }
            ui.space(4.0);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_step3_orchestrators(
    ui: &mut Ui,
    brands: &BrandTextureAtlas,
    state: &mut SetupWizardState,
    live: &LiveDataState,
    gateway_base_url: &str,
    orchestrators: &[OrchestratorPreset],
    pending_cmds: &mut Vec<ClientCommand>,
) {
    // Live connection detection status
    let mut detected: Vec<String> = live
        .onboarding
        .as_ref()
        .map(|o| o.detected_orchestrators.clone())
        .unwrap_or_default();
    for o in &live.swarm_orchestrators {
        if o.updated_at_ms > 0
            && !detected.iter().any(|d| d.eq_ignore_ascii_case(&o.name))
        {
            detected.push(o.name.clone());
        }
    }
    let has_ping = !detected.is_empty();

    let hdr_w = ui.available_width();
    let hdr_r = ui.allocate(vec2(hdr_w, 28.0));
    ui.row_in_rect("wiz_s3_hdr", hdr_r, |ui| {
        ui.spacing = 8.0;
        ui.styled_text(
            "Connect Your Orchestrator",
            TextStyle::new(13.0).weight(Weight::Semibold),
            TEXT_PRIMARY,
        );
        let status_lbl = if has_ping {
            format!("Connected: {}", truncate_chars(&detected.join(", "), 28))
        } else {
            "Waiting for first ping…".to_string()
        };
        draw_rfc_pill(
            ui,
            &status_lbl,
            Some(if has_ping { DOT_OK } else { DOT_WARN }),
            has_ping,
        );
        let mcp_lbl = format!("MCP: {gateway_base_url}/mcp");
        if ui.available_width() > 210.0 {
            draw_rfc_pill(ui, &mcp_lbl, Some(SEMANTIC_TEAL), false);
        }
    });

    ui.styled_text(
        "Any orchestrator can drive any local or cloud endpoint through Murmur's OpenAI/Anthropic/Gemini gateway, MCP server, or hooks.",
        TextStyle::new(11.0),
        TEXT_MUTED,
    );
    ui.space(8.0);

    // Orchestrator selector chips (with full-color harness brand logos!)
    let flow_w = ui.available_width().max(240.0);
    let chip_h = 28.0;
    let gap = 6.0;
    let st = TextStyle::new(11.0).weight(Weight::Medium);
    let mut cx = 0.0f32;
    let mut cy = 0.0f32;
    let mut placements = Vec::with_capacity(orchestrators.len());
    let mut layouts = Vec::with_capacity(orchestrators.len());
    let mut imgs = Vec::with_capacity(orchestrators.len());
    for (idx, orch) in orchestrators.iter().enumerate() {
        let lay = ui.layout_text(&orch.label, &st);
        let img = brands.image_for(&orch.id, &orch.label, None, None);
        let cw = (24.0 + if img.is_some() { 16.0 } else { 0.0 } + lay.size.x).min(flow_w);
        if cx > 0.0 && cx + cw > flow_w {
            cx = 0.0;
            cy += chip_h + gap;
        }
        placements.push((idx, cx, cy, cw));
        layouts.push(lay);
        imgs.push(img);
        cx += cw + gap;
    }
    let flow_r = ui.allocate(vec2(flow_w, cy + chip_h));
    if state.selected_orch_idx >= orchestrators.len() {
        state.selected_orch_idx = 0;
    }
    for (idx, rx, ry, rw) in placements {
        let orch = &orchestrators[idx];
        let lay = &layouts[idx];
        let img = imgs[idx];
        let cr = Rect::from_min_size(vec2(flow_r.min.x + rx, flow_r.min.y + ry), vec2(rw, chip_h));
        let resp = ui.interact(ui.make_id(("wiz_orch_chip", orch.id.as_str())), cr, Sense::Click);
        if resp.hovered {
            ui.ctx.cursor = Cursor::Pointer;
        }
        let selected = state.selected_orch_idx == idx;
        {
            let mut p = ui.painter();
            p.fill(
                cr,
                7.0,
                if selected {
                    BG_ACTIVE
                } else if resp.hovered {
                    BG_ELEVATED.lerp(BG_ACTIVE, 0.5)
                } else {
                    BG_ELEVATED
                },
            );
            p.stroke(
                cr,
                7.0,
                1.0,
                if selected {
                    SEMANTIC_TEAL.alpha(0.85)
                } else {
                    BORDER
                },
            );
            let dot = if orch.auto_config_target.is_some() {
                SEMANTIC_TEAL
            } else {
                SEMANTIC_PURPLE
            };
            let mid_y = cr.center().y;
            let mut tx = cr.min.x + 8.0;
            p.fill(
                Rect::from_center_size(vec2(tx + 3.0, mid_y), Vec2::splat(5.5)),
                Corner::Capsule,
                dot,
            );
            tx += 10.0;
            if let Some(b_img) = img {
                let ir = Rect::from_center_size(vec2(tx + 7.0, mid_y), Vec2::splat(13.0));
                p.image(ir, Corner::Radius(2.0), b_img, rect(0.0, 0.0, 1.0, 1.0), Color::WHITE);
                tx += 17.0;
            }
            p.text(
                vec2(tx, mid_y - lay.size.y * 0.5),
                lay,
                if selected || resp.hovered {
                    TEXT_PRIMARY
                } else {
                    TEXT_SECONDARY
                },
            );
        }
        if resp.clicked() {
            state.selected_orch_idx = idx;
            state.copied_orch_idx = None;
        }
    }

    ui.space(10.0);

    // Selected Orchestrator Instructions + Snippet + Explicit Opt-In Auto-Configure
    if let Some(orch) = orchestrators.get(state.selected_orch_idx) {
        let card_w = ui.available_width();
        let card_start = ui.next_pos();
        let card_id = ui.make_id(("wiz_orch_card", orch.id.as_str()));
        let prev_h: f32 = ui.ctx.get(card_id);
        if prev_h > 0.0 {
            let mut p = ui.painter();
            draw_glass_card_frame(&mut p, Rect::from_min_size(card_start, vec2(card_w, prev_h)), 12.0, false);
        }
        let inner = Rect {
            min: card_start + vec2(14.0, 12.0),
            max: vec2(card_start.x + card_w - 14.0, ui.max_rect.max.y),
        };
        let (_, used) = ui.in_rect_sized("wiz_orch_detail", inner, |ui| {
            ui.horizontal(|ui| {
                ui.styled_text(
                    &orch.label,
                    TextStyle::new(13.5).weight(Weight::Semibold),
                    TEXT_PRIMARY,
                );
                ui.space(8.0);
                draw_rfc_pill(ui, &orch.snippet_title, Some(SEMANTIC_AMBER), false);
            });
            ui.space(4.0);
            ui.styled_text(&orch.summary, TextStyle::new(11.0), TEXT_SECONDARY);
            if let Some(ref hint) = orch.config_path_hint {
                ui.space(2.0);
                ui.styled_text(
                    &format!("Config target: {hint}"),
                    TextStyle::new(10.0).mono(),
                    TEXT_MUTED,
                );
            }
            ui.space(8.0);

            // Recessed code block
            let code_w = ui.available_width();
            let code_st = TextStyle::new(10.5).mono().wrap((code_w - 20.0).max(120.0));
            let code_lay = ui.layout_text(&orch.snippet, &code_st);
            let code_r = ui.allocate(vec2(code_w, (code_lay.size.y + 16.0).max(46.0)));
            {
                let mut p = ui.painter();
                p.fill(code_r, 8.0, BG_CODE);
                p.stroke(code_r, 8.0, 1.0, BORDER_SUBTLE);
                p.text(
                    vec2(code_r.min.x + 10.0, code_r.min.y + 8.0),
                    &code_lay,
                    TEXT_PRIMARY.alpha(0.92),
                );
            }

            ui.space(8.0);
            let auto_target = orch.auto_config_target.clone();
            ui.horizontal(|ui| {
                ui.spacing = 8.0;
                let copied = state.copied_orch_idx == Some(state.selected_orch_idx);
                if wizard_button(
                    ui,
                    if copied { "Copied!" } else { "Copy Snippet" },
                    Some(if copied { DOT_OK } else { SEMANTIC_TEAL }),
                    118.0,
                    true,
                    copied,
                ) {
                    ui.ctx.copy_text(orch.snippet.clone());
                    ui.ctx
                        .toast(Some(Icon::Copy), format!("Copied {} config snippet", orch.label));
                    state.copied_orch_idx = Some(state.selected_orch_idx);
                }

                if let Some(ref target_id) = auto_target {
                    if wizard_button(
                        ui,
                        if live.auto_config_busy {
                            "Loading…"
                        } else {
                            "Preview Config"
                        },
                        Some(SEMANTIC_AMBER),
                        126.0,
                        !live.auto_config_busy,
                        false,
                    ) {
                        pending_cmds.push(ClientCommand::AutoConfigure {
                            target: target_id.clone(),
                            dry_run: true,
                        });
                    }

                    let preview_matches = live
                        .auto_config_preview
                        .as_ref()
                        .is_some_and(|p| p.target.eq_ignore_ascii_case(target_id) && p.ok);
                    if preview_matches
                        && wizard_button(
                            ui,
                            "Apply (with .murmur.bak)",
                            Some(DOT_OK),
                            178.0,
                            !live.auto_config_busy,
                            true,
                        )
                    {
                        pending_cmds.push(ClientCommand::AutoConfigure {
                            target: target_id.clone(),
                            dry_run: false,
                        });
                    }
                }
            });

            // Show explicit diff/file preview when user clicked Preview Config
            if let Some(ref target_id) = auto_target
                && let Some(ref prev) = live.auto_config_preview
                && prev.target.eq_ignore_ascii_case(target_id)
            {
                ui.space(8.0);
                let col = if prev.ok {
                    if prev.applied { DOT_OK } else { SEMANTIC_TEAL }
                } else {
                    DOT_BAD
                };
                ui.styled_text(
                    &prev.message,
                    TextStyle::new(11.0).weight(Weight::Medium),
                    col,
                );
                for f in &prev.files {
                    ui.space(4.0);
                    let status = if f.existed {
                        "merge + backup .murmur.bak"
                    } else {
                        "create new"
                    };
                    ui.styled_text(
                        &format!("{} ({status})", f.path),
                        TextStyle::new(10.0).mono(),
                        TEXT_MUTED,
                    );
                }
            }
        });
        let total_h = used.y + 24.0;
        if (total_h - prev_h).abs() > 0.5 {
            ui.ctx.set(card_id, total_h);
            ui.ctx.request_relayout();
        }
        ui.allocate(vec2(card_w, total_h));
    }
}

fn draw_wizard_divider(ui: &mut Ui) {
    let r = ui.allocate(vec2(ui.available_width(), 1.0));
    ui.painter().fill(r, 0.0, BORDER_SUBTLE);
}

fn wizard_button(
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
    let st = TextStyle::new(11.0).weight(if primary {
        Weight::Semibold
    } else {
        Weight::Medium
    });
    let lay = ui.layout_text(label, &st);
    let dot_w = if dot.is_some() { 11.0 } else { 0.0 };
    let start_x = resp.rect.center().x - (dot_w + lay.size.x) * 0.5;
    let cy = resp.rect.center().y;
    let bg = if !enabled {
        BG_SURFACE
    } else if primary {
        BG_ACTIVE
    } else if resp.hovered {
        BG_ELEVATED.lerp(BG_ACTIVE, 0.65)
    } else {
        BG_ELEVATED
    };
    let border = if !enabled {
        BORDER_SUBTLE
    } else if primary || resp.hovered {
        BORDER_STRONG
    } else {
        BORDER
    };
    let fg = if !enabled {
        TEXT_MUTED.alpha(0.55)
    } else if primary || resp.hovered {
        TEXT_PRIMARY
    } else {
        TEXT_SECONDARY
    };
    let mut p = ui.painter();
    p.fill(resp.rect, 7.0, bg);
    p.stroke(resp.rect, 7.0, 1.0, border);
    let mut tx = start_x;
    if let Some(dc) = dot {
        p.fill(
            Rect::from_center_size(vec2(tx + 3.0, cy), Vec2::splat(6.0)),
            Corner::Capsule,
            if enabled { dc } else { dc.alpha(0.35) },
        );
        tx += 11.0;
    }
    p.text(vec2(tx, cy - lay.size.y * 0.5), &lay, fg);
    enabled && resp.clicked()
}

fn wizard_mini_button(ui: &mut Ui, label: &str, accent_border: bool) -> bool {
    let w = ui.available_width();
    let h = ui.available_height().min(22.0);
    let resp = ui.allocate_response(vec2(w, h), Sense::Click);
    if resp.hovered {
        ui.ctx.cursor = Cursor::Pointer;
    }
    let lay = ui.layout_text(label, &TextStyle::new(10.0).weight(Weight::Semibold));
    let mut p = ui.painter();
    p.fill(
        resp.rect,
        6.0,
        if resp.hovered { BG_ACTIVE } else { BG_ELEVATED },
    );
    p.stroke(
        resp.rect,
        6.0,
        1.0,
        if resp.hovered {
            BORDER_STRONG
        } else if accent_border {
            SEMANTIC_TEAL.alpha(0.50)
        } else {
            BORDER
        },
    );
    p.text_centered(
        resp.rect,
        &lay,
        if resp.hovered || accent_border {
            TEXT_PRIMARY
        } else {
            TEXT_SECONDARY
        },
        1.0,
    );
    resp.clicked()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_warframe_logo_decodes_cleanly_to_rgba() {
        let (w, h, rgba) = decode_murmur_logo_rgba().expect("logo png must decode");
        assert_eq!(w, 256);
        assert_eq!(h, 256);
        assert_eq!(rgba.len(), (w * h * 4) as usize);
    }
}
